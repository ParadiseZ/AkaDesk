package top.akadesk.app.controller

import akadesk.v1.*
import android.os.Bundle
import android.util.Log
import android.view.SurfaceView
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

/**
 * Live end-to-end verification of Route A (HEVC + H.264 hardware encode/decode + BWE/jitter stats)
 * against the isolated Windows `m9_controller_fixture`.
 */
@RunWith(AndroidJUnit4::class)
class Phase1RouteAInstrumentedTest {
    private data class SessionReport(
        val stats: NativeVideoStats,
        val firstFrameMs: Long,
        val pairToken: String?,
    )

    @Test
    fun realDeviceDecodesHevcAndFallsBackToH264OnHardwareSurface() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val args = InstrumentationRegistry.getArguments()
        assumeTrue("Requires m9HostId and m9PairCode args", args.containsKey("m9HostId") && args.containsKey("m9PairCode"))

        val hostAddress = args.getString("m9HostAddress") ?: "127.0.0.1"
        val hostPort = args.getString("m9HostPort")?.toIntOrNull() ?: 46671
        val hostId = args.getString("m9HostId")!!
        val pairCode = args.getString("m9PairCode")!!

        val probed = HardwareVideoDecoder.probeHardwareDecodeCodecs()
        Log.i("AkaDeskPhase1", "Probed HW decode codecs: $probed")
        assertTrue("Expected HEVC hardware decoder on device", VideoCodec.VIDEO_CODEC_HEVC in probed)
        assertTrue("Expected H.264 hardware decoder on device", VideoCodec.VIDEO_CODEC_H264 in probed)

        val activity = instrumentation.startActivitySync(
            android.content.Intent(instrumentation.targetContext, top.akadesk.app.MainActivity::class.java)
                .addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
        )

        val hevc = runSessionCase(
            instrumentation = instrumentation,
            activity = activity,
            hostAddress = hostAddress,
            hostPort = hostPort,
            hostId = hostId,
            pairCode = pairCode,
            pairToken = null,
            controllerId = "200000101",
            requestedCodec = VideoCodec.VIDEO_CODEC_UNSPECIFIED,
            hwDecodeFilter = listOf(VideoCodec.VIDEO_CODEC_HEVC, VideoCodec.VIDEO_CODEC_H264),
        )
        instrumentation.sendStatus(2, Bundle().apply {
            putString("hevcDecoder", hevc.stats.decoderName)
            putLong("hevcFirstFrameMs", hevc.firstFrameMs)
            putLong("hevcFrames", hevc.stats.framesDecoded)
            putLong("hevcKeyframes", hevc.stats.keyframesReceived)
            putString("hevcSize", "${hevc.stats.width}x${hevc.stats.height}")
            putLong("hevcPackets", hevc.stats.packetsReceived)
            putLong("hevcLost", hevc.stats.packetsLost)
            putLong("hevcBytes", hevc.stats.bytesReceived)
            putString("hevcJitterMs", hevc.stats.jitterMs.toString())
            putString("hevcDecodeMs", hevc.stats.lastDecodeMs?.toString() ?: "null")
            putLong("hevcDecodeAttempts", hevc.stats.decodeAttempts)
            putLong("hevcMissingPsDrops", hevc.stats.missingPsDrops)
            putBoolean("hevcReusedPairToken", !hevc.pairToken.isNullOrBlank())
        })
        assertEquals(
            "HEVC stats=$hevc",
            VideoCodec.VIDEO_CODEC_HEVC,
            hevc.stats.activeCodec,
        )
        assertTrue("Expected HEVC HW decoder, got ${hevc.stats.decoderName}", hevc.stats.decoderName.contains("hevc", ignoreCase = true))
        assertTrue("Expected >= 5 decoded HEVC frames, got ${hevc.stats.framesDecoded}", hevc.stats.framesDecoded >= 5)

        val h264 = runSessionCase(
            instrumentation = instrumentation,
            activity = activity,
            hostAddress = hostAddress,
            hostPort = hostPort,
            hostId = hostId,
            pairCode = pairCode,
            pairToken = hevc.pairToken,
            controllerId = "200000101",
            requestedCodec = VideoCodec.VIDEO_CODEC_UNSPECIFIED,
            hwDecodeFilter = listOf(VideoCodec.VIDEO_CODEC_H264),
        )
        instrumentation.sendStatus(2, Bundle().apply {
            putString("h264Decoder", h264.stats.decoderName)
            putLong("h264FirstFrameMs", h264.firstFrameMs)
            putLong("h264Frames", h264.stats.framesDecoded)
            putLong("h264Keyframes", h264.stats.keyframesReceived)
            putString("h264Size", "${h264.stats.width}x${h264.stats.height}")
            putLong("h264Packets", h264.stats.packetsReceived)
            putLong("h264Lost", h264.stats.packetsLost)
            putLong("h264Bytes", h264.stats.bytesReceived)
            putString("h264JitterMs", h264.stats.jitterMs.toString())
            putString("h264DecodeMs", h264.stats.lastDecodeMs?.toString() ?: "null")
            putLong("h264DecodeAttempts", h264.stats.decodeAttempts)
            putLong("h264MissingPsDrops", h264.stats.missingPsDrops)
        })
        assertEquals(VideoCodec.VIDEO_CODEC_H264, h264.stats.activeCodec)
        assertTrue("Expected H.264 HW decoder, got ${h264.stats.decoderName}", h264.stats.decoderName.contains("avc", ignoreCase = true) || h264.stats.decoderName.contains("h264", ignoreCase = true))
        assertTrue("Expected >= 5 decoded H.264 frames, got ${h264.stats.framesDecoded}", h264.stats.framesDecoded >= 5)
    }

    private fun runSessionCase(
        instrumentation: android.app.Instrumentation,
        activity: android.app.Activity,
        hostAddress: String,
        hostPort: Int,
        hostId: String,
        pairCode: String,
        pairToken: String?,
        controllerId: String,
        requestedCodec: VideoCodec,
        hwDecodeFilter: List<VideoCodec>,
    ): SessionReport {
        val firstFrame = CountDownLatch(1)
        val stopped = CountDownLatch(1)
        val error = AtomicReference<String?>(null)
        val sessionIdRef = AtomicReference<String?>(null)
        val pairTokenRef = AtomicReference<String?>(pairToken)
        val media = AtomicReference<AndroidWebRtcSession?>(null)
        val surfaceViewRef = AtomicReference<SurfaceView?>(null)
        val firstFrameMs = AtomicLong(-1L)
        val host = ControlledHostSummary(
            "phase1-fixture", hostId, "Phase1 test", "windows", "fixture", "test",
            hostAddress, hostPort, false, true, 0L,
        )
        lateinit var control: HostControlSession
        fun fail(message: String) {
            Log.e("AkaDeskPhase1", "FAIL ($hwDecodeFilter): $message")
            error.compareAndSet(null, message)
            firstFrame.countDown()
        }
        val trace = java.util.Collections.synchronizedList(mutableListOf<String>())
        fun note(msg: String) {
            Log.i("AkaDeskPhase1", msg)
            if (trace.size < 40) trace.add(msg)
        }
        val startedMs = System.currentTimeMillis()
        control = HostControlSession(host, controllerId, pairToken, object : HostControlSession.Listener {
            override fun onAuthenticated(host: ControlledHostSummary) { note("auth_ok") }
            override fun onPairingRequired(host: ControlledHostSummary, message: String, errorCode: String) {
                note("pair_req:$errorCode")
                control.requestPairing("Phase1 RouteA test")
            }
            override fun onPairingChallenge(host: ControlledHostSummary, challengeId: String, challengeType: PairingChallengeType) {
                note("pair_challenge")
                control.confirmPairing(pairCode)
            }
            override fun onPairingSucceeded(host: ControlledHostSummary, pairToken: String) {
                pairTokenRef.set(pairToken)
                note("pair_ok")
            }
            override fun onDeviceSnapshotLoaded(host: ControlledHostSummary) {
                note("snapshot_ok")
                control.requestRemoteSession(requestedCodec, hwDecodeFilter)
            }
            override fun onSessionAccepted(host: ControlledHostSummary, sessionId: String, stateLabel: String) {
                note("session_accepted:$stateLabel")
                sessionIdRef.set(sessionId)
            }
            override fun onSessionChanged(host: ControlledHostSummary, sessionId: String, stateLabel: String, summary: String) {
                note("session:$summary")
            }
            override fun onWebRtcOffer(host: ControlledHostSummary, offer: WebRtcOffer) {
                note("offer_rx")
                instrumentation.runOnMainSync {
                    val sv = SurfaceView(activity)
                    activity.addContentView(
                        sv,
                        FrameLayout.LayoutParams(
                            ViewGroup.LayoutParams.MATCH_PARENT,
                            ViewGroup.LayoutParams.MATCH_PARENT,
                        ),
                    )
                    surfaceViewRef.set(sv)
                    val rtc = AndroidWebRtcSession(instrumentation.targetContext, offer.sessionId, object : AndroidWebRtcSession.Callbacks {
                        override fun onStateChanged(sessionId: String, detail: String) { note("rtc:$detail") }
                        override fun onLocalAnswer(sessionId: String, sdp: String) {
                            note("answer_tx")
                            control.sendWebRtcAnswer(sessionId, sdp)
                        }
                        override fun onLocalIceCandidate(sessionId: String, candidate: String, sdpMid: String, sdpMlineIndex: Int) {
                            control.sendIceCandidate(sessionId, candidate, sdpMid, sdpMlineIndex)
                        }
                        override fun onRemoteVideoTrack(sessionId: String) { note("video_dc_open") }
                        override fun onRemoteAudioTrack(sessionId: String) { note("audio_rx") }
                        override fun onRemoteVideoFirstFrame(sessionId: String, width: Int, height: Int) {
                            firstFrameMs.compareAndSet(-1L, System.currentTimeMillis() - startedMs)
                            note("first_frame:${width}x$height")
                            firstFrame.countDown()
                        }
                        override fun onRemoteVideoStalled(sessionId: String, stalledForMs: Long, frameCount: Int) { note("stalled:$stalledForMs") }
                        override fun onRemoteVideoFlowResumed(sessionId: String, width: Int, height: Int, frameCount: Int) { note("resumed:$frameCount") }
                        override fun onFailure(sessionId: String, message: String) = fail(message)
                    })
                    rtc.bindRenderer(sv)
                    media.set(rtc)
                    rtc.applyRemoteOffer(offer)
                }
            }
            override fun onRemoteIceCandidate(host: ControlledHostSummary, candidate: IceCandidate) {
                media.get()?.addRemoteIceCandidate(candidate)
            }
            override fun onHostVideoStream(host: ControlledHostSummary, event: HostVideoStreamEvent) = Unit
            override fun onHostTransportStatus(host: ControlledHostSummary, event: HostTransportStatusEvent) = Unit
            override fun onSessionClosed(host: ControlledHostSummary, sessionId: String, reason: String) {
                note("closed:$reason")
                stopped.countDown()
            }
            override fun onFailure(host: ControlledHostSummary, message: String) = fail(message)
        })

        try {
            control.connect()
            val gotFirstFrame = firstFrame.await(25, TimeUnit.SECONDS)
            if (!gotFirstFrame) {
                fail("Timed out waiting for first frame ($hwDecodeFilter): err=${error.get()} stats=${media.get()?.nativeVideoStats()} trace=$trace")
            }
            assertNull("Session error ($hwDecodeFilter): ${error.get()} trace=$trace", error.get())
            Thread.sleep(4_000)
            val stats = requireNotNull(media.get()).nativeVideoStats()
            sessionIdRef.get()?.let(control::requestStopSession)
            assertTrue("Timed out waiting for host stop ($hwDecodeFilter)", stopped.await(6, TimeUnit.SECONDS))
            return SessionReport(stats, firstFrameMs.get(), pairTokenRef.get())
        } finally {
            sessionIdRef.get()?.let(control::requestStopSession)
            instrumentation.runOnMainSync {
                surfaceViewRef.get()?.let { sv ->
                    media.get()?.releaseRenderer(sv)
                    (sv.parent as? ViewGroup)?.removeView(sv)
                }
                media.get()?.close()
            }
            control.close()
        }
    }
}
