package top.akadesk.app.controller

import akadesk.v1.VideoCodec
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

internal data class NativeVideoStats(
    val activeCodec: VideoCodec = VideoCodec.VIDEO_CODEC_UNSPECIFIED,
    val decoderName: String = "—",
    val width: Int = 0,
    val height: Int = 0,
    val framesDecoded: Long = 0L,
    val lastDecodeMs: Double? = null,
    val packetsReceived: Long = 0L,
    val packetsLost: Long = 0L,
    val bytesReceived: Long = 0L,
    val keyframesReceived: Long = 0L,
    val jitterMs: Double = 0.0,
    val surfaceValid: Boolean = false,
    val decodeAttempts: Long = 0L,
    val missingPsDrops: Long = 0L,
)

/**
 * Probes real hardware decoders (never software) and decodes Annex-B HEVC/H.264 access units
 * directly onto an Android Surface via MediaCodec.
 */
internal class HardwareVideoDecoder(
    private val onFirstFrame: (width: Int, height: Int) -> Unit,
    private val onSizeChanged: (width: Int, height: Int) -> Unit,
    private val onFrameDecoded: (width: Int, height: Int) -> Unit,
    private val onRequestKeyframe: () -> Unit,
    private val onError: (String) -> Unit,
) {
    companion object {
        const val MIME_HEVC = MediaFormat.MIMETYPE_VIDEO_HEVC
        const val MIME_H264 = MediaFormat.MIMETYPE_VIDEO_AVC

        @Volatile
        private var cachedProbe: List<VideoCodec>? = null

        @Volatile
        private var cachedHevcDecoder: String? = null

        @Volatile
        private var cachedH264Decoder: String? = null

        fun probeHardwareDecodeCodecs(): List<VideoCodec> {
            cachedProbe?.let { return it }
            synchronized(this) {
                cachedProbe?.let { return it }
                val hevc = findHardwareDecoderNameUncached(MIME_HEVC)
                val h264 = findHardwareDecoderNameUncached(MIME_H264)
                cachedHevcDecoder = hevc
                cachedH264Decoder = h264
                val list = buildList {
                    if (hevc != null) add(VideoCodec.VIDEO_CODEC_HEVC)
                    if (h264 != null) add(VideoCodec.VIDEO_CODEC_H264)
                }
                cachedProbe = list
                return list
            }
        }

        fun hardwareDecoderName(codec: VideoCodec): String? {
            probeHardwareDecodeCodecs()
            return when (codec) {
                VideoCodec.VIDEO_CODEC_HEVC -> cachedHevcDecoder
                VideoCodec.VIDEO_CODEC_H264 -> cachedH264Decoder
                else -> null
            }
        }

        private fun findHardwareDecoderNameUncached(mime: String): String? {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            val candidates = list.codecInfos.filter { info ->
                !info.isEncoder &&
                    !info.name.contains(".secure", ignoreCase = true) &&
                    info.supportedTypes.any { it.equals(mime, ignoreCase = true) } &&
                    isHardwareCodec(info)
            }
            // Prefer vendor low-latency hardware decoders (e.g. c2.mtk.hevc.decoder.lowlatency).
            val chosen = candidates.firstOrNull {
                it.name.contains("lowlatency", ignoreCase = true) ||
                    it.name.contains("low-latency", ignoreCase = true)
            } ?: candidates.firstOrNull()
            Log.i("AkaDeskVideo", "HW decoder probe mime=$mime candidates=${candidates.map { it.name }} chosen=${chosen?.name}")
            return chosen?.name
        }

        private fun isHardwareCodec(info: MediaCodecInfo): Boolean {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                return info.isHardwareAccelerated && !info.isSoftwareOnly
            }
            val name = info.name.lowercase()
            return !name.startsWith("omx.google.") &&
                !name.startsWith("c2.android.") &&
                !name.startsWith("omx.ffmpeg.") &&
                !name.contains(".sw.") &&
                !name.contains(".software.")
        }
    }

    private val thread = HandlerThread("akadesk-hw-decode").apply { start() }
    private val handler = Handler(thread.looper)
    private val bufferInfo = MediaCodec.BufferInfo()

    @Volatile
    private var released = false

    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    @Volatile
    private var activeCodecType: VideoCodec = VideoCodec.VIDEO_CODEC_UNSPECIFIED
    @Volatile
    private var activeDecoderName: String = "—"
    @Volatile
    private var currentWidth = 960
    @Volatile
    private var currentHeight = 540
    private var firstFrameReported = false
    private var lastReportedWidth = 0
    private var lastReportedHeight = 0

    private var cachedVps: ByteArray? = null
    private var cachedSps: ByteArray? = null
    private var cachedPps: ByteArray? = null
    private var waitingForKeyframe = true

    private val framesDecoded = AtomicLong(0L)
    private val lastDecodeTimeUs = AtomicLong(-1L)
    private val pendingQueueCount = AtomicInteger(0)
    private val decodeAttempts = AtomicLong(0L)
    private val missingPsDrops = AtomicLong(0L)
    private var framesSubmitted = 0L
    private val drainPendingRunnable = Runnable {
        if (released) return@Runnable
        val active = codec ?: return@Runnable
        runCatching { drainOutputBuffers(active, waitUs = 2_000L) }
        if (!released && framesSubmitted > framesDecoded.get()) {
            schedulePendingDrain()
        }
    }

    private fun schedulePendingDrain() {
        handler.removeCallbacks(drainPendingRunnable)
        handler.postDelayed(drainPendingRunnable, 8L)
    }

    fun snapshotStats(counters: RtpReceiverCounters): NativeVideoStats {
        val decodeUs = lastDecodeTimeUs.get()
        return NativeVideoStats(
            activeCodec = activeCodecType,
            decoderName = activeDecoderName,
            width = currentWidth,
            height = currentHeight,
            framesDecoded = framesDecoded.get(),
            lastDecodeMs = if (decodeUs >= 0L) decodeUs / 1000.0 else null,
            packetsReceived = counters.packetsReceived,
            packetsLost = counters.packetsLost,
            bytesReceived = counters.bytesReceived,
            keyframesReceived = counters.keyframesReceived,
            jitterMs = counters.jitterMs,
            surfaceValid = surface?.isValid == true,
            decodeAttempts = decodeAttempts.get(),
            missingPsDrops = missingPsDrops.get(),
        )
    }

    fun attachSurface(newSurface: Surface) {
        if (released) return
        handler.post {
            if (released) return@post
            if (surface === newSurface) return@post
            releaseCodecLocked()
            surface = newSurface
            waitingForKeyframe = true
            firstFrameReported = false
            onRequestKeyframe()
        }
    }

    fun detachSurface(oldSurface: Surface) {
        if (released) return
        handler.post {
            if (surface === oldSurface) {
                releaseCodecLocked()
                surface = null
                waitingForKeyframe = true
            }
        }
    }

    fun enqueueAccessUnit(unit: ReassembledAccessUnit) {
        if (released) return
        if (pendingQueueCount.get() > 16 && !unit.isKeyframe) {
            // Drop stale delta frames rather than stalling behind decoder backpressure.
            waitingForKeyframe = true
            onRequestKeyframe()
            return
        }
        pendingQueueCount.incrementAndGet()
        handler.post {
            try {
                if (!released) {
                    decodeAccessUnitOnThread(unit)
                }
            } finally {
                pendingQueueCount.decrementAndGet()
            }
        }
    }

    fun close() {
        if (released) return
        released = true
        handler.post {
            releaseCodecLocked()
            surface = null
            thread.quitSafely()
        }
    }

    private fun decodeAccessUnitOnThread(unit: ReassembledAccessUnit) {
        decodeAttempts.incrementAndGet()
        val targetSurface = surface?.takeIf { it.isValid } ?: return

        if (activeCodecType != VideoCodec.VIDEO_CODEC_UNSPECIFIED && activeCodecType != unit.codec) {
            releaseCodecLocked()
            cachedVps = null
            cachedSps = null
            cachedPps = null
            waitingForKeyframe = true
        }

        extractParameterSets(unit.codec, unit.annexb)

        if (codec == null) {
            if (!unit.isKeyframe || !hasRequiredParameterSets(unit.codec)) {
                if (unit.isKeyframe) missingPsDrops.incrementAndGet()
                waitingForKeyframe = true
                onRequestKeyframe()
                return
            }
            if (!configureCodec(unit.codec, targetSurface)) {
                waitingForKeyframe = true
                return
            }
            waitingForKeyframe = false
        }

        if (waitingForKeyframe) {
            if (!unit.isKeyframe) {
                onRequestKeyframe()
                return
            }
            waitingForKeyframe = false
        }

        val active = codec ?: return
        val submitStartUs = SystemClock.elapsedRealtimeNanos() / 1000L
        try {
            val inputIndex = active.dequeueInputBuffer(15_000L)
            if (inputIndex >= 0) {
                val inputBuffer: ByteBuffer = active.getInputBuffer(inputIndex) ?: return
                inputBuffer.clear()
                val payloadBytes = stripAudNalus(unit.codec, unit.annexb)
                if (payloadBytes.size > inputBuffer.capacity()) {
                    onError("Video access unit exceeds MediaCodec input capacity (${payloadBytes.size})")
                    releaseCodecLocked()
                    waitingForKeyframe = true
                    onRequestKeyframe()
                    return
                }
                inputBuffer.put(payloadBytes)
                val flags = if (unit.isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                active.queueInputBuffer(inputIndex, 0, payloadBytes.size, submitStartUs, flags)
                framesSubmitted++
            } else {
                waitingForKeyframe = true
                onRequestKeyframe()
            }

            drainOutputBuffers(active, waitUs = if (!firstFrameReported) 15_000L else 2_000L)
            if (framesSubmitted > framesDecoded.get()) {
                schedulePendingDrain()
            }
        } catch (err: IllegalStateException) {
            Log.w("AkaDeskVideo", "MediaCodec IllegalStateException, resetting: ${err.message}")
            releaseCodecLocked()
            waitingForKeyframe = true
            onRequestKeyframe()
        } catch (err: Throwable) {
            Log.e("AkaDeskVideo", "MediaCodec decode error: ${err.message}", err)
            releaseCodecLocked()
            waitingForKeyframe = true
            onError("MediaCodec decode error: ${err.message ?: err::class.java.simpleName}")
        }
    }

    private fun configureCodec(targetCodec: VideoCodec, targetSurface: Surface): Boolean {
        val mime = when (targetCodec) {
            VideoCodec.VIDEO_CODEC_HEVC -> MIME_HEVC
            VideoCodec.VIDEO_CODEC_H264 -> MIME_H264
            else -> return false
        }
        val hwName = hardwareDecoderName(targetCodec)
        if (hwName == null) {
            onError("HW_DECODER_UNAVAILABLE: No hardware decoder for $mime")
            return false
        }
        return try {
            val format = MediaFormat.createVideoFormat(mime, currentWidth.coerceAtLeast(16), currentHeight.coerceAtLeast(16))
            format.setInteger(MediaFormat.KEY_PRIORITY, 0)
            format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 2 * 1024 * 1024)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            when (targetCodec) {
                VideoCodec.VIDEO_CODEC_HEVC -> {
                    val vps = cachedVps ?: return false
                    val sps = cachedSps ?: return false
                    val pps = cachedPps ?: return false
                    format.setByteBuffer("csd-0", ByteBuffer.wrap(concatAnnexB(vps, sps, pps)))
                }
                VideoCodec.VIDEO_CODEC_H264 -> {
                    val sps = cachedSps ?: return false
                    val pps = cachedPps ?: return false
                    format.setByteBuffer("csd-0", ByteBuffer.wrap(concatAnnexB(sps)))
                    format.setByteBuffer("csd-1", ByteBuffer.wrap(concatAnnexB(pps)))
                }
                else -> return false
            }

            val created = MediaCodec.createByCodecName(hwName)
            created.configure(format, targetSurface, null, 0)
            created.start()
            codec = created
            activeCodecType = targetCodec
            activeDecoderName = hwName
            Log.i("AkaDeskVideo", "Opened hardware decoder $hwName codec=$targetCodec")
            true
        } catch (err: Throwable) {
            onError("Failed to open hardware decoder $hwName: ${err.message ?: err::class.java.simpleName}")
            releaseCodecLocked()
            false
        }
    }

    private fun drainOutputBuffers(active: MediaCodec, waitUs: Long = 0L) {
        var firstPoll = true
        while (true) {
            val timeout = if (firstPoll) waitUs else 0L
            firstPoll = false
            val outputIndex = active.dequeueOutputBuffer(bufferInfo, timeout)
            when {
                outputIndex == MediaCodec.INFO_TRY_AGAIN_LATER -> return
                outputIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    val fmt = active.outputFormat
                    val w = fmt.getInteger(MediaFormat.KEY_WIDTH).coerceAtLeast(1)
                    val h = fmt.getInteger(MediaFormat.KEY_HEIGHT).coerceAtLeast(1)
                    currentWidth = w
                    currentHeight = h
                    if (lastReportedWidth != w || lastReportedHeight != h) {
                        lastReportedWidth = w
                        lastReportedHeight = h
                        onSizeChanged(w, h)
                    }
                }
                outputIndex >= 0 -> {
                    val nowUs = SystemClock.elapsedRealtimeNanos() / 1000L
                    val decodeUs = (nowUs - bufferInfo.presentationTimeUs).coerceAtLeast(0L)
                    lastDecodeTimeUs.set(decodeUs)
                    framesDecoded.incrementAndGet()
                    active.releaseOutputBuffer(outputIndex, true)
                    if (!firstFrameReported) {
                        firstFrameReported = true
                        onFirstFrame(currentWidth, currentHeight)
                    }
                    onFrameDecoded(currentWidth, currentHeight)
                }
                else -> return
            }
        }
    }

    private fun extractParameterSets(targetCodec: VideoCodec, annexb: ByteArray) {
        for (nal in RtpVideoDepacketizer.splitAnnexBNalus(annexb)) {
            if (nal.isEmpty()) continue
            when (targetCodec) {
                VideoCodec.VIDEO_CODEC_H264 -> when (nal[0].toInt() and 0x1F) {
                    7 -> cachedSps = nal
                    8 -> cachedPps = nal
                }
                VideoCodec.VIDEO_CODEC_HEVC -> when ((nal[0].toInt() shr 1) and 0x3F) {
                    32 -> cachedVps = nal
                    33 -> cachedSps = nal
                    34 -> cachedPps = nal
                }
                VideoCodec.VIDEO_CODEC_UNSPECIFIED,
                VideoCodec.VIDEO_CODEC_VP8,
                VideoCodec.VIDEO_CODEC_VP9,
                VideoCodec.VIDEO_CODEC_AV1,
                VideoCodec.UNRECOGNIZED -> Unit
            }
        }
    }

    private fun stripAudNalus(targetCodec: VideoCodec, annexb: ByteArray): ByteArray {
        val nalus = RtpVideoDepacketizer.splitAnnexBNalus(annexb)
        val filtered = nalus.filter { nal ->
            if (nal.isEmpty()) return@filter false
            when (targetCodec) {
                VideoCodec.VIDEO_CODEC_HEVC -> ((nal[0].toInt() shr 1) and 0x3F) != 35
                VideoCodec.VIDEO_CODEC_H264 -> (nal[0].toInt() and 0x1F) != 9
                else -> true
            }
        }
        return if (filtered.size == nalus.size) annexb else concatAnnexB(*filtered.toTypedArray())
    }

    private fun hasRequiredParameterSets(targetCodec: VideoCodec): Boolean = when (targetCodec) {
        VideoCodec.VIDEO_CODEC_HEVC -> cachedVps != null && cachedSps != null && cachedPps != null
        VideoCodec.VIDEO_CODEC_H264 -> cachedSps != null && cachedPps != null
        else -> false
    }

    private fun concatAnnexB(vararg nalus: ByteArray): ByteArray {
        val total = nalus.sumOf { it.size + 4 }
        val out = ByteArray(total)
        var pos = 0
        for (nal in nalus) {
            out[pos++] = 0
            out[pos++] = 0
            out[pos++] = 0
            out[pos++] = 1
            System.arraycopy(nal, 0, out, pos, nal.size)
            pos += nal.size
        }
        return out
    }

    private fun releaseCodecLocked() {
        handler.removeCallbacks(drainPendingRunnable)
        framesSubmitted = 0L
        val existing = codec ?: return
        Log.i("AkaDeskVideo", "Releasing hardware decoder $activeDecoderName ($activeCodecType)")
        codec = null
        activeCodecType = VideoCodec.VIDEO_CODEC_UNSPECIFIED
        activeDecoderName = "—"
        runCatching { existing.stop() }
        runCatching { existing.release() }
    }
}
