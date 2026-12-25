package top.akadesk.app.controller

import akadesk.v1.IceCandidate as ProtoIceCandidate
import akadesk.v1.WebRtcOffer
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.SurfaceHolder
import android.view.SurfaceView
import org.webrtc.AudioTrack
import org.webrtc.DataChannel
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.MediaStream
import org.webrtc.MediaStreamTrack
import org.webrtc.PeerConnection
import org.webrtc.PeerConnectionFactory
import org.webrtc.RtpReceiver
import org.webrtc.RtpTransceiver
import org.webrtc.SdpObserver
import org.webrtc.SessionDescription
import org.webrtc.audio.JavaAudioDeviceModule
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/**
 * Route A media session:
 * - WebRTC PeerConnection carries ICE/DTLS + Opus audio + SCTP data channels.
 * - Video flows over the unreliable, unordered `video` DataChannel (`akadesk.video.v1`)
 *   using RFC 7798 (HEVC) / RFC 6184 (H.264) packetization into native MediaCodec Surface decoding.
 */
class AndroidWebRtcSession(
    appContext: Context,
    private val sessionId: String,
    private val callbacks: Callbacks,
) {
    private data class PendingRemoteCandidate(
        val candidate: IceCandidate,
        val attempts: Int,
    )

    interface Callbacks {
        fun onStateChanged(sessionId: String, detail: String)
        fun onLocalAnswer(sessionId: String, sdp: String)
        fun onLocalIceCandidate(
            sessionId: String,
            candidate: String,
            sdpMid: String,
            sdpMlineIndex: Int,
        )
        fun onRemoteVideoTrack(sessionId: String)
        fun onRemoteAudioTrack(sessionId: String)
        fun onRemoteVideoFirstFrame(sessionId: String, width: Int, height: Int)
        fun onRemoteVideoSizeChanged(sessionId: String, width: Int, height: Int) {}
        fun onRemoteVideoStalled(sessionId: String, stalledForMs: Long, frameCount: Int)
        fun onRemoteVideoFlowResumed(sessionId: String, width: Int, height: Int, frameCount: Int)
        fun onFailure(sessionId: String, message: String)
        fun onInputStateChanged(sessionId: String, ready: Boolean) {}
        fun onInputResult(sessionId: String, result: akadesk.v1.InputResult) {}
        fun onInputError(sessionId: String) {}
        fun onToolsStateChanged(sessionId: String, ready: Boolean) {}
    }

    private val peerConnectionFactory: PeerConnectionFactory
    private val peerConnection: PeerConnection
    private val audioDeviceModule: JavaAudioDeviceModule
    private val candidateLock = Any()
    private val pendingRemoteCandidates = mutableListOf<PendingRemoteCandidate>()
    private val pendingRemoteCandidateKeys = mutableSetOf<String>()
    private val appliedRemoteCandidateKeys = mutableSetOf<String>()
    private val renderLock = Any()
    private val mainHandler = Handler(Looper.getMainLooper())

    val input = RemoteInputChannel(
        sessionId,
        onReady = { callbacks.onInputStateChanged(sessionId, it) },
        onResult = { callbacks.onInputResult(sessionId, it) },
        onError = { callbacks.onInputError(sessionId) },
    )
    val tools = RemoteToolsChannel(sessionId) { callbacks.onToolsStateChanged(sessionId, it) }

    @Volatile
    private var videoChannel: DataChannel? = null

    @Volatile
    private var closed = false

    @Volatile
    private var remoteDescriptionApplied = false

    @Volatile
    private var localAnswerSent = false

    @Volatile
    private var remoteOfferSetInFlight = false

    @Volatile
    private var remoteOfferSdp: String? = null

    private val remoteFrameCount = AtomicInteger(0)
    private val remoteFirstFrameReported = AtomicBoolean(false)
    private val remoteVideoStalled = AtomicBoolean(false)
    private val lastRemoteFrameAtMs = AtomicLong(0L)
    private val remoteFrameSize = AtomicLong(0L)

    private val videoDepacketizer = RtpVideoDepacketizer(
        onKeyframeRequest = { sendKeyframeRequest("rtp_depacketizer") },
        onReceiverFeedback = { feedback -> sendReceiverFeedback(feedback) },
    )
    private val hardwareDecoder = HardwareVideoDecoder(
        onFirstFrame = { width, height ->
            if (!closed && remoteFirstFrameReported.compareAndSet(false, true)) {
                val stats = nativeVideoStats()
                android.util.Log.i(
                    "AkaDeskVideo",
                    "FIRST_FRAME session=$sessionId codec=${stats.activeCodec} decoder=${stats.decoderName} size=${width}x$height",
                )
                callbacks.onRemoteVideoFirstFrame(sessionId, width, height)
                callbacks.onStateChanged(sessionId, "已收到远端硬解首帧 ${width}x${height}")
            }
        },
        onSizeChanged = { width, height ->
            if (!closed) {
                val size = (width.toLong() shl 32) or height.toLong()
                if (remoteFrameSize.getAndSet(size) != size) {
                    callbacks.onRemoteVideoSizeChanged(sessionId, width, height)
                }
            }
        },
        onFrameDecoded = { width, height ->
            if (closed) return@HardwareVideoDecoder
            lastRemoteFrameAtMs.set(SystemClock.elapsedRealtime())
            val frameIndex = remoteFrameCount.incrementAndGet()
            if (remoteVideoStalled.compareAndSet(true, false)) {
                callbacks.onRemoteVideoFlowResumed(sessionId, width, height, frameIndex)
                callbacks.onStateChanged(sessionId, "远端视频流已恢复 ${width}x${height}")
            }
            scheduleRemoteVideoStallCheck()
        },
        onRequestKeyframe = { sendKeyframeRequest("decoder") },
        onError = { message ->
            if (!closed) {
                callbacks.onStateChanged(sessionId, message)
            }
        },
    )

    private val remoteVideoStallCheck = Runnable {
        if (closed || !remoteFirstFrameReported.get()) {
            return@Runnable
        }
        val stalledForMs = SystemClock.elapsedRealtime() - lastRemoteFrameAtMs.get()
        val frameCount = remoteFrameCount.get()
        if (stalledForMs >= REMOTE_VIDEO_STALL_TIMEOUT_MS &&
            frameCount > 0 &&
            remoteVideoStalled.compareAndSet(false, true)
        ) {
            callbacks.onRemoteVideoStalled(sessionId, stalledForMs, frameCount)
            callbacks.onStateChanged(
                sessionId,
                "远端视频流疑似停滞，最近 $stalledForMs ms 未收到新帧",
            )
            sendKeyframeRequest("stall_check")
        }
    }
    private val remoteCandidateRetry = Runnable {
        if (closed) return@Runnable
        drainPendingRemoteCandidates()
    }

    private var surfaceView: SurfaceView? = null
    private var renderFps = 30
    private var renderSurfaceCallback: SurfaceHolder.Callback? = null
    private var remoteAudioTrack: AudioTrack? = null
    private var localAudioMuted = false
    private val audioPlayoutStarted = AtomicBoolean(false)

    fun setRenderFrameRate(fps: Int) {
        val next = fps.coerceIn(1, 120)
        if (next == renderFps) return
        renderFps = next
        synchronized(renderLock) {
            surfaceView?.let(::applyRenderFrameRate)
        }
    }

    private fun applyRenderFrameRate(target: SurfaceView) {
        if (android.os.Build.VERSION.SDK_INT >= 30 && target.holder.surface.isValid) {
            target.holder.surface.setFrameRate(
                renderFps.toFloat(),
                android.view.Surface.FRAME_RATE_COMPATIBILITY_DEFAULT,
            )
        }
    }

    init {
        ensurePeerConnectionFactoryInitialized(appContext.applicationContext)
        audioDeviceModule = JavaAudioDeviceModule.builder(appContext.applicationContext)
            .setUseStereoOutput(true)
            .setUseHardwareAcousticEchoCanceler(false)
            .setUseHardwareNoiseSuppressor(false)
            .setAudioTrackStateCallback(object : JavaAudioDeviceModule.AudioTrackStateCallback {
                override fun onWebRtcAudioTrackStart() {
                    audioPlayoutStarted.set(true)
                }

                override fun onWebRtcAudioTrackStop() {
                    audioPlayoutStarted.set(false)
                }
            })
            .setAudioTrackErrorCallback(object : JavaAudioDeviceModule.AudioTrackErrorCallback {
                override fun onWebRtcAudioTrackInitError(error: String) = audioFailure(error)
                override fun onWebRtcAudioTrackStartError(
                    code: JavaAudioDeviceModule.AudioTrackStartErrorCode,
                    error: String,
                ) = audioFailure(error)

                override fun onWebRtcAudioTrackError(error: String) = audioFailure(error)
            })
            .createAudioDeviceModule()
        peerConnectionFactory = PeerConnectionFactory.builder()
            .setAudioDeviceModule(audioDeviceModule)
            .createPeerConnectionFactory()
        peerConnection = createPeerConnection()
        peerConnection.setAudioRecording(false)
        requireNotNull(
            peerConnection.addTransceiver(
                MediaStreamTrack.MediaType.MEDIA_TYPE_AUDIO,
                RtpTransceiver.RtpTransceiverInit(RtpTransceiver.RtpTransceiverDirection.RECV_ONLY),
            )
        )
        callbacks.onStateChanged(sessionId, "Android 媒体会话已创建（路线 A 原生硬解），等待远端 Offer")
    }

    fun applyRemoteOffer(offer: WebRtcOffer) {
        if (closed) return
        if (remoteOfferSetInFlight) {
            callbacks.onStateChanged(sessionId, "当前正在应用远端 Offer，已忽略重复 Offer")
            return
        }
        if (remoteDescriptionApplied) {
            if (!localAnswerSent) {
                callbacks.onStateChanged(sessionId, "本地 Answer 生成中，已忽略重复 Offer")
                return
            }
            if (offer.sdp != remoteOfferSdp) {
                callbacks.onStateChanged(sessionId, "当前会话暂不支持重协商，新的远端 Offer 已忽略")
                return
            }
            return
        }
        remoteOfferSdp = offer.sdp
        remoteOfferSetInFlight = true
        callbacks.onStateChanged(sessionId, "已收到远端 Offer，正在设置描述")
        peerConnection.setRemoteDescription(
            loggingSdpObserver(
                action = "set remote offer",
                onSetSuccess = {
                    remoteOfferSetInFlight = false
                    remoteDescriptionApplied = true
                    drainPendingRemoteCandidates()
                    callbacks.onStateChanged(sessionId, "远端 Offer 已应用，正在生成 Answer")
                    peerConnection.createAnswer(
                        loggingSdpObserver(
                            action = "create local answer",
                            onCreateSuccess = { description ->
                                peerConnection.setLocalDescription(
                                    loggingSdpObserver(
                                        action = "set local answer",
                                        onSetSuccess = {
                                            if (!localAnswerSent) {
                                                localAnswerSent = true
                                                drainPendingRemoteCandidates()
                                                callbacks.onLocalAnswer(sessionId, description.description)
                                                callbacks.onStateChanged(
                                                    sessionId,
                                                    "本地 Answer 已回传，等待 Host 侧视频通道",
                                                )
                                            }
                                        },
                                    ),
                                    description,
                                )
                            },
                        ),
                        MediaConstraints(),
                    )
                },
            ),
            SessionDescription(SessionDescription.Type.OFFER, offer.sdp),
        )
    }

    fun addRemoteIceCandidate(candidate: ProtoIceCandidate) {
        if (closed) return
        val nativeCandidate = IceCandidate(
            candidate.sdpMid,
            candidate.sdpMlineIndex,
            candidate.candidate,
        )
        val candidateKey = remoteCandidateKey(nativeCandidate)
        synchronized(candidateLock) {
            if (candidateKey in appliedRemoteCandidateKeys || candidateKey in pendingRemoteCandidateKeys) {
                return
            }
            if (!remoteDescriptionApplied) {
                pendingRemoteCandidates += PendingRemoteCandidate(nativeCandidate, 0)
                pendingRemoteCandidateKeys += candidateKey
                return
            }
        }
        applyRemoteIceCandidate(
            nativeCandidate,
            candidateKey,
            attempts = 0,
            allowDeferredRetry = true,
        )
    }

    fun bindRenderer(target: SurfaceView) {
        if (closed) return
        synchronized(renderLock) {
            if (surfaceView === target) return
            detachRendererLocked()
            surfaceView = target
            val callback = object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {
                    applyRenderFrameRate(target)
                    hardwareDecoder.attachSurface(holder.surface)
                }

                override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                    applyRenderFrameRate(target)
                    if (holder.surface.isValid) {
                        hardwareDecoder.attachSurface(holder.surface)
                    }
                }

                override fun surfaceDestroyed(holder: SurfaceHolder) {
                    hardwareDecoder.detachSurface(holder.surface)
                }
            }
            renderSurfaceCallback = callback
            target.holder.addCallback(callback)
            if (target.holder.surface?.isValid == true) {
                applyRenderFrameRate(target)
                hardwareDecoder.attachSurface(target.holder.surface)
            }
        }
        callbacks.onStateChanged(sessionId, "原生硬解 Surface 已绑定，等待关键帧")
    }

    fun releaseRenderer(target: SurfaceView) {
        synchronized(renderLock) {
            if (surfaceView === target) {
                detachRendererLocked()
            } else {
                target.holder.surface?.let(hardwareDecoder::detachSurface)
            }
        }
    }

    fun hasRemoteVideoTrack(): Boolean = videoChannel?.state() == DataChannel.State.OPEN

    internal fun nativeVideoStats(): NativeVideoStats =
        hardwareDecoder.snapshotStats(videoDepacketizer.snapshotCounters())

    fun setLocalAudioMuted(muted: Boolean) {
        synchronized(renderLock) {
            if (closed) return
            localAudioMuted = muted
            remoteAudioTrack?.setVolume(if (muted) 0.0 else 1.0)
        }
    }

    internal fun hasAudioPlayoutStarted(): Boolean = audioPlayoutStarted.get()

    internal fun collectStats(callback: (org.webrtc.RTCStatsReport) -> Unit) {
        if (!closed) {
            peerConnection.getStats(callback)
        }
    }

    private fun attachVideoDataChannel(channel: DataChannel) {
        videoChannel?.unregisterObserver()
        videoChannel = channel
        channel.registerObserver(object : DataChannel.Observer {
            override fun onBufferedAmountChange(previousAmount: Long) = Unit

            override fun onStateChange() {
                if (closed) return
                when (channel.state()) {
                    DataChannel.State.OPEN -> {
                        callbacks.onRemoteVideoTrack(sessionId)
                        callbacks.onStateChanged(sessionId, "视频通道已连接，请求硬解关键帧")
                        sendKeyframeRequest("dc_open")
                    }
                    DataChannel.State.CLOSED -> {
                        videoDepacketizer.reset()
                    }
                    else -> Unit
                }
            }

            override fun onMessage(buffer: DataChannel.Buffer) {
                if (closed || !buffer.binary) return
                val accessUnit = videoDepacketizer.pushBuffer(buffer.data) ?: return
                hardwareDecoder.enqueueAccessUnit(accessUnit)
            }
        })
        if (channel.state() == DataChannel.State.OPEN) {
            callbacks.onRemoteVideoTrack(sessionId)
            sendKeyframeRequest("dc_attached_open")
        }
    }

    private val lastKeyframeSentMs = AtomicLong(0L)

    private fun sendKeyframeRequest(reason: String = "unspecified") {
        val channel = videoChannel ?: return
        if (closed || channel.state() != DataChannel.State.OPEN) return
        val now = SystemClock.elapsedRealtime()
        val prev = lastKeyframeSentMs.get()
        if (prev != 0L && now - prev < 250L) return
        if (!lastKeyframeSentMs.compareAndSet(prev, now)) return
        val bytes = RtpVideoDepacketizer.encodeKeyframeRequest()
        runCatching {
            channel.send(DataChannel.Buffer(ByteBuffer.wrap(bytes), true))
        }
    }

    private fun sendReceiverFeedback(feedback: ReceiverFeedback) {
        val channel = videoChannel ?: return
        if (closed || channel.state() != DataChannel.State.OPEN) return
        val bytes = feedback.encode()
        runCatching {
            channel.send(DataChannel.Buffer(ByteBuffer.wrap(bytes), true))
        }
    }

    private fun audioFailure(error: String) {
        if (!closed) callbacks.onFailure(sessionId, "Audio playback failed: $error")
    }

    private fun attachRemoteAudioTrack(track: AudioTrack) {
        synchronized(renderLock) {
            if (closed || remoteAudioTrack === track) return
            remoteAudioTrack?.setVolume(0.0)
            remoteAudioTrack = track
            track.setEnabled(true)
            track.setVolume(if (localAudioMuted) 0.0 else 1.0)
        }
        callbacks.onRemoteAudioTrack(sessionId)
    }

    fun close() {
        if (closed) return
        closed = true
        input.close()
        tools.close()
        videoChannel?.let {
            runCatching { it.unregisterObserver() }
            runCatching { it.close() }
        }
        videoChannel = null
        synchronized(candidateLock) {
            pendingRemoteCandidates.clear()
            pendingRemoteCandidateKeys.clear()
            appliedRemoteCandidateKeys.clear()
        }
        mainHandler.removeCallbacks(remoteCandidateRetry)
        mainHandler.removeCallbacks(remoteVideoStallCheck)
        synchronized(renderLock) {
            detachRendererLocked()
            remoteAudioTrack?.setVolume(0.0)
            remoteAudioTrack = null
            remoteFirstFrameReported.set(false)
            remoteFrameCount.set(0)
            remoteVideoStalled.set(false)
            lastRemoteFrameAtMs.set(0L)
        }
        hardwareDecoder.close()
        peerConnection.close()
        peerConnection.dispose()
        peerConnectionFactory.dispose()
        audioDeviceModule.release()
    }

    private fun createPeerConnection(): PeerConnection {
        val config = PeerConnection.RTCConfiguration(emptyList()).apply {
            sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
        }
        return requireNotNull(
            peerConnectionFactory.createPeerConnection(config, object : PeerConnection.Observer {
                override fun onSignalingChange(newState: PeerConnection.SignalingState?) = Unit
                override fun onIceConnectionChange(newState: PeerConnection.IceConnectionState?) = Unit
                override fun onStandardizedIceConnectionChange(newState: PeerConnection.IceConnectionState?) {
                    newState?.let { callbacks.onStateChanged(sessionId, "ICE 状态=${it.name}") }
                }

                override fun onConnectionChange(newState: PeerConnection.PeerConnectionState?) {
                    newState?.let {
                        callbacks.onStateChanged(sessionId, "PeerConnection 状态=${it.name}")
                    }
                }

                override fun onIceConnectionReceivingChange(receiving: Boolean) = Unit
                override fun onIceGatheringChange(newState: PeerConnection.IceGatheringState?) {
                    newState?.let {
                        callbacks.onStateChanged(sessionId, "ICE 收集状态=${it.name}")
                    }
                }

                override fun onIceCandidate(candidate: IceCandidate?) {
                    if (closed || candidate == null) return
                    callbacks.onLocalIceCandidate(
                        sessionId = sessionId,
                        candidate = candidate.sdp,
                        sdpMid = candidate.sdpMid.orEmpty(),
                        sdpMlineIndex = candidate.sdpMLineIndex,
                    )
                }

                override fun onIceCandidatesRemoved(candidates: Array<out IceCandidate>?) = Unit
                override fun onAddStream(stream: MediaStream?) = Unit
                override fun onRemoveStream(stream: MediaStream?) = Unit

                override fun onDataChannel(dataChannel: DataChannel?) {
                    if (dataChannel == null) return
                    when (dataChannel.label()) {
                        RtpVideoDepacketizer.VIDEO_CHANNEL_LABEL -> attachVideoDataChannel(dataChannel)
                        "tools" -> tools.attach(dataChannel)
                        else -> input.attach(dataChannel)
                    }
                }

                override fun onRenegotiationNeeded() {
                    callbacks.onStateChanged(sessionId, "远端请求重协商，当前 Android 侧暂未扩展该路径")
                }

                override fun onAddTrack(receiver: RtpReceiver?, mediaStreams: Array<out MediaStream>?) {
                    val track = receiver?.track()
                    if (track is AudioTrack) attachRemoteAudioTrack(track)
                }

                override fun onTrack(transceiver: RtpTransceiver?) {
                    val track = transceiver?.receiver?.track()
                    if (track is AudioTrack) attachRemoteAudioTrack(track)
                }
            })
        ) {
            "Failed to create PeerConnection for session $sessionId"
        }
    }

    private fun drainPendingRemoteCandidates() {
        val candidatesToReplay = synchronized(candidateLock) {
            if (pendingRemoteCandidates.isEmpty()) return
            val replay = pendingRemoteCandidates.toList()
            pendingRemoteCandidates.clear()
            pendingRemoteCandidateKeys.clear()
            replay
        }
        candidatesToReplay.forEach { pending ->
            applyRemoteIceCandidate(
                pending.candidate,
                remoteCandidateKey(pending.candidate),
                attempts = pending.attempts,
                allowDeferredRetry = true,
            )
        }
    }

    private fun applyRemoteIceCandidate(
        candidate: IceCandidate,
        candidateKey: String,
        attempts: Int,
        allowDeferredRetry: Boolean,
    ) {
        val mid = RemoteIceMedia.resolveMid(remoteOfferSdp.orEmpty(), candidate.sdpMid, candidate.sdpMLineIndex)
        if (mid == null || candidate.sdp.isBlank()) {
            callbacks.onFailure(sessionId, "远端 ICE candidate 的媒体标识无效")
            return
        }
        val accepted = peerConnection.addIceCandidate(IceCandidate(mid, candidate.sdpMLineIndex, candidate.sdp))
        if (accepted) {
            synchronized(candidateLock) {
                appliedRemoteCandidateKeys += candidateKey
                pendingRemoteCandidateKeys -= candidateKey
            }
        } else if (allowDeferredRetry && attempts < MAX_REMOTE_CANDIDATE_RETRIES) {
            synchronized(candidateLock) {
                if (candidateKey !in pendingRemoteCandidateKeys) {
                    pendingRemoteCandidates += PendingRemoteCandidate(candidate, attempts + 1)
                    pendingRemoteCandidateKeys += candidateKey
                }
            }
            scheduleRemoteCandidateRetry()
        } else {
            synchronized(candidateLock) {
                pendingRemoteCandidateKeys -= candidateKey
            }
        }
    }

    private fun remoteCandidateKey(candidate: IceCandidate): String = buildString {
        append(candidate.sdp)
        append('|')
        append(candidate.sdpMid.orEmpty())
        append('|')
        append(candidate.sdpMLineIndex)
    }

    private fun detachRendererLocked() {
        surfaceView?.let { target ->
            renderSurfaceCallback?.let(target.holder::removeCallback)
            renderSurfaceCallback = null
            if (android.os.Build.VERSION.SDK_INT >= 30 && target.holder.surface.isValid) {
                target.holder.surface.setFrameRate(
                    0f,
                    android.view.Surface.FRAME_RATE_COMPATIBILITY_DEFAULT,
                )
            }
            target.holder.surface?.let(hardwareDecoder::detachSurface)
        }
        surfaceView = null
    }

    private fun scheduleRemoteCandidateRetry() {
        mainHandler.removeCallbacks(remoteCandidateRetry)
        mainHandler.postDelayed(remoteCandidateRetry, REMOTE_CANDIDATE_RETRY_DELAY_MS)
    }

    private fun scheduleRemoteVideoStallCheck() {
        mainHandler.removeCallbacks(remoteVideoStallCheck)
        mainHandler.postDelayed(remoteVideoStallCheck, REMOTE_VIDEO_STALL_TIMEOUT_MS)
    }

    private fun loggingSdpObserver(
        action: String,
        onCreateSuccess: ((SessionDescription) -> Unit)? = null,
        onSetSuccess: (() -> Unit)? = null,
    ): SdpObserver = object : SdpObserver {
        override fun onCreateSuccess(description: SessionDescription?) {
            if (closed) return
            if (description == null) {
                callbacks.onFailure(sessionId, "$action returned null SDP")
                return
            }
            onCreateSuccess?.invoke(description)
        }

        override fun onSetSuccess() {
            if (closed) return
            onSetSuccess?.invoke()
        }

        override fun onCreateFailure(error: String?) {
            if (closed) return
            if (action == "set remote offer") remoteOfferSetInFlight = false
            callbacks.onFailure(sessionId, "$action failed: ${error ?: "unknown"}")
        }

        override fun onSetFailure(error: String?) {
            if (closed) return
            if (action == "set remote offer") remoteOfferSetInFlight = false
            callbacks.onFailure(sessionId, "$action failed: ${error ?: "unknown"}")
        }
    }

    companion object {
        private const val MAX_REMOTE_CANDIDATE_RETRIES = 6
        private const val REMOTE_CANDIDATE_RETRY_DELAY_MS = 250L
        private const val REMOTE_VIDEO_STALL_TIMEOUT_MS = 2_500L

        @Volatile
        private var peerConnectionFactoryInitialized = false

        private fun ensurePeerConnectionFactoryInitialized(context: Context) {
            if (peerConnectionFactoryInitialized) return
            synchronized(AndroidWebRtcSession::class.java) {
                if (peerConnectionFactoryInitialized) return
                PeerConnectionFactory.initialize(
                    PeerConnectionFactory.InitializationOptions.builder(context)
                        .createInitializationOptions()
                )
                peerConnectionFactoryInitialized = true
            }
        }
    }
}
