package top.akadesk.app.controller

import akadesk.v1.VideoCodec
import java.nio.ByteBuffer
import java.util.TreeMap

internal data class ReassembledAccessUnit(
    val codec: VideoCodec,
    val isKeyframe: Boolean,
    val timestamp: Long,
    val annexb: ByteArray,
)

internal data class RtpReceiverCounters(
    val packetsReceived: Long,
    val packetsLost: Long,
    val bytesReceived: Long,
    val keyframesReceived: Long,
    val jitterMs: Double,
)

internal data class ReceiverFeedback(
    val receivedBps: Long,
    val lossPermille: Int,
    val jitterMs: Int,
    val targetBitrateKbps: Int = 0,
) {
    fun encode(): ByteArray {
        val out = ByteArray(13)
        out[0] = RtpVideoDepacketizer.MSG_RECEIVER_FEEDBACK
        val bps = receivedBps.coerceIn(0L, 0xFFFF_FFFFL)
        out[1] = ((bps shr 24) and 0xFFL).toByte()
        out[2] = ((bps shr 16) and 0xFFL).toByte()
        out[3] = ((bps shr 8) and 0xFFL).toByte()
        out[4] = (bps and 0xFFL).toByte()
        val loss = lossPermille.coerceIn(0, 1000)
        out[5] = ((loss shr 8) and 0xFF).toByte()
        out[6] = (loss and 0xFF).toByte()
        val jitter = jitterMs.coerceIn(0, 0xFFFF)
        out[7] = ((jitter shr 8) and 0xFF).toByte()
        out[8] = (jitter and 0xFF).toByte()
        val cap = targetBitrateKbps.coerceAtLeast(0)
        out[9] = ((cap shr 24) and 0xFF).toByte()
        out[10] = ((cap shr 16) and 0xFF).toByte()
        out[11] = ((cap shr 8) and 0xFF).toByte()
        out[12] = (cap and 0xFF).toByte()
        return out
    }
}

/**
 * Route A custom video depacketizer for `akadesk.video.v1` DataChannel messages.
 * Supports RFC 7798 (HEVC) & RFC 6184 (H.264), adaptive out-of-order jitter buffering,
 * throttled PLI keyframe requests, and periodic AIMD receiver feedback (`0x03`).
 */
internal class RtpVideoDepacketizer(
    private val nowMs: () -> Long = System::currentTimeMillis,
    private val keyframeRequestMinIntervalMs: Long = 200L,
    private val feedbackIntervalMs: Long = 250L,
    private val onKeyframeRequest: () -> Unit = {},
    private val onReceiverFeedback: (ReceiverFeedback) -> Unit = {},
) {
    companion object {
        const val VIDEO_CHANNEL_LABEL = "video"
        const val VIDEO_CHANNEL_PROTOCOL = "akadesk.video.v1"

        const val MSG_VIDEO_RTP: Byte = 0x01
        const val MSG_KEYFRAME_REQUEST: Byte = 0x02
        const val MSG_RECEIVER_FEEDBACK: Byte = 0x03

        const val CODEC_ID_H264: Int = 1
        const val CODEC_ID_HEVC: Int = 2

        const val FLAG_KEYFRAME: Int = 0x01
        const val FLAG_FRAME_START: Int = 0x02

        const val FRAME_PREFIX_LEN = 3
        const val RTP_HEADER_LEN = 12

        private const val MAX_REORDER_FRAMES = 6
        private const val BASE_REORDER_WAIT_MS = 25.0
        private const val MAX_REORDER_WAIT_MS = 80.0

        fun encodeKeyframeRequest(): ByteArray = byteArrayOf(MSG_KEYFRAME_REQUEST)

        fun wireIdToCodec(id: Int): VideoCodec? = when (id) {
            CODEC_ID_H264 -> VideoCodec.VIDEO_CODEC_H264
            CODEC_ID_HEVC -> VideoCodec.VIDEO_CODEC_HEVC
            else -> null
        }

        fun splitAnnexBNalus(bytes: ByteArray): List<ByteArray> {
            val out = mutableListOf<ByteArray>()
            var i = 0
            while (true) {
                val start = findStartCode(bytes, i) ?: break
                val scLen = if (start + 4 <= bytes.size && bytes[start + 2].toInt() == 0 && bytes[start + 3].toInt() == 1) 4 else 3
                val nalStart = start + scLen
                val next = findStartCode(bytes, nalStart) ?: bytes.size
                if (nalStart < next) {
                    out.add(bytes.copyOfRange(nalStart, next))
                }
                i = next
            }
            return out
        }

        private fun findStartCode(bytes: ByteArray, from: Int): Int? {
            var i = from
            while (i + 3 <= bytes.size) {
                if (bytes[i].toInt() == 0 && bytes[i + 1].toInt() == 0) {
                    if (i + 4 <= bytes.size && bytes[i + 2].toInt() == 0 && bytes[i + 3].toInt() == 1) {
                        return i
                    }
                    if (bytes[i + 2].toInt() == 1) {
                        return i
                    }
                }
                i++
            }
            return null
        }

        private fun seqDiff(a: Int, b: Int): Int {
            var d = (a - b) and 0xFFFF
            if (d >= 0x8000) d -= 0x10000
            return d
        }
    }

    private class FrameBucket(
        val codec: VideoCodec,
        val timestamp: Long,
        var isKeyframe: Boolean,
        val firstSeenMs: Long,
    ) {
        var firstSeq: Int? = null
        var endSeq: Int? = null
        val packets = HashMap<Int, ByteArray>()

        fun isComplete(): Boolean {
            val start = firstSeq ?: return false
            val end = endSeq ?: return false
            val expected = ((end - start) and 0xFFFF) + 1
            return expected > 0 && packets.size == expected
        }

        fun orderedPayloads(): List<ByteArray>? {
            val start = firstSeq ?: return null
            val end = endSeq ?: return null
            val count = ((end - start) and 0xFFFF) + 1
            val out = ArrayList<ByteArray>(count)
            for (offset in 0 until count) {
                val seq = (start + offset) and 0xFFFF
                out.add(packets[seq] ?: return null)
            }
            return out
        }

        fun estimatedLostCount(): Int {
            val start = firstSeq
            val end = endSeq
            return if (start != null && end != null) {
                ((((end - start) and 0xFFFF) + 1) - packets.size).coerceAtLeast(1)
            } else {
                1
            }
        }
    }

    private val buckets = ArrayList<FrameBucket>()
    private var waitingForKeyframe = false
    private var lastKeyframeRequestMs = 0L

    // RFC 3550 interarrival jitter estimator (in ms).
    private var lastTransitMs: Double? = null
    private var smoothedJitterMs = 0.0

    // Periodic feedback window counters.
    private var windowStartedMs = 0L
    private var windowBytes = 0L
    private var windowPackets = 0L
    private var windowLost = 0L

    @Volatile
    private var packetsReceived = 0L

    @Volatile
    private var packetsLost = 0L

    @Volatile
    private var bytesReceived = 0L

    @Volatile
    private var keyframesReceived = 0L

    fun snapshotCounters(): RtpReceiverCounters = RtpReceiverCounters(
        packetsReceived = packetsReceived,
        packetsLost = packetsLost,
        bytesReceived = bytesReceived,
        keyframesReceived = keyframesReceived,
        jitterMs = smoothedJitterMs,
    )

    fun targetReorderWaitMs(): Long {
        return (BASE_REORDER_WAIT_MS + 2.0 * smoothedJitterMs)
            .coerceIn(BASE_REORDER_WAIT_MS, MAX_REORDER_WAIT_MS)
            .toLong()
    }

    fun reset() {
        buckets.clear()
        waitingForKeyframe = true
        lastTransitMs = null
        smoothedJitterMs = 0.0
        windowStartedMs = 0L
        windowBytes = 0L
        windowPackets = 0L
        windowLost = 0L
    }

    fun pushBuffer(buffer: ByteBuffer): ReassembledAccessUnit? {
        val bytes = ByteArray(buffer.remaining())
        buffer.get(bytes)
        return pushMessage(bytes)
    }

    fun pushMessage(msg: ByteArray): ReassembledAccessUnit? {
        if (msg.size < FRAME_PREFIX_LEN + RTP_HEADER_LEN || msg[0] != MSG_VIDEO_RTP) {
            return null
        }
        val codec = wireIdToCodec(msg[1].toInt() and 0xFF) ?: return null
        val flags = msg[2].toInt() and 0xFF
        val isKeyframe = (flags and FLAG_KEYFRAME) != 0
        val isFrameStart = (flags and FLAG_FRAME_START) != 0

        val marker = ((msg[FRAME_PREFIX_LEN + 1].toInt() and 0xFF) and 0x80) != 0
        val seq = ((msg[FRAME_PREFIX_LEN + 2].toInt() and 0xFF) shl 8) or
            (msg[FRAME_PREFIX_LEN + 3].toInt() and 0xFF)
        val timestamp = ((msg[FRAME_PREFIX_LEN + 4].toLong() and 0xFFL) shl 24) or
            ((msg[FRAME_PREFIX_LEN + 5].toLong() and 0xFFL) shl 16) or
            ((msg[FRAME_PREFIX_LEN + 6].toLong() and 0xFFL) shl 8) or
            (msg[FRAME_PREFIX_LEN + 7].toLong() and 0xFFL)
        val payloadOffset = FRAME_PREFIX_LEN + RTP_HEADER_LEN
        val payload = msg.copyOfRange(payloadOffset, msg.size)

        val now = nowMs()
        if (windowStartedMs == 0L) windowStartedMs = now
        packetsReceived++
        bytesReceived += msg.size.toLong()
        windowBytes += msg.size.toLong()
        windowPackets++

        // Update RFC 3550 interarrival jitter estimator (90 kHz RTP clock -> ms).
        val transitMs = now.toDouble() - (timestamp.toDouble() / 90.0)
        val prevTransit = lastTransitMs
        if (prevTransit != null) {
            val d = kotlin.math.abs(transitMs - prevTransit)
            // Ignore huge idle/wrap jumps so keepalive gaps don't inflate jitter.
            if (d < 500.0) {
                smoothedJitterMs += (d - smoothedJitterMs) / 16.0
            }
        }
        lastTransitMs = transitMs

        var bucket = buckets.firstOrNull { it.timestamp == timestamp && it.codec == codec }
        if (bucket == null) {
            bucket = FrameBucket(codec, timestamp, isKeyframe, now)
            buckets.add(bucket)
        }
        bucket.isKeyframe = bucket.isKeyframe || isKeyframe
        if (isFrameStart) bucket.firstSeq = seq
        if (marker) bucket.endSeq = seq
        bucket.packets.putIfAbsent(seq, payload)

        // Emit newest complete keyframe immediately if older incomplete frames are lagging.
        val kfIndex = buckets.indexOfLast { it.isKeyframe && it.isComplete() }
        if (kfIndex >= 0) {
            val kfBucket = buckets.removeAt(kfIndex)
            val stale = buckets.filter {
                val delta = (it.timestamp - kfBucket.timestamp) and 0xFFFF_FFFFL
                delta == 0L || delta >= 0x8000_0000L
            }
            if (stale.isNotEmpty()) {
                val lost = stale.sumOf { if (it.isComplete()) 0 else it.estimatedLostCount() }.toLong()
                if (lost > 0) {
                    packetsLost += lost
                    windowLost += lost
                }
                buckets.removeAll(stale.toSet())
            }
            waitingForKeyframe = false
            maybeEmitFeedback(now, force = false)
            return assembleBucket(kfBucket)?.also { keyframesReceived++ }
        }

        // Expire incomplete frames past the adaptive reorder window or queue cap.
        val waitMs = targetReorderWaitMs()
        val kfWaitMs = waitMs.coerceAtLeast(120L)
        var expiredAny = false
        var expiredLost = 0L
        val iterator = buckets.iterator()
        while (iterator.hasNext()) {
            val b = iterator.next()
            val limit = if (b.isKeyframe) kfWaitMs else waitMs
            if (!b.isComplete() && now - b.firstSeenMs > limit) {
                expiredLost += b.estimatedLostCount().toLong()
                iterator.remove()
                expiredAny = true
            }
        }
        while (buckets.size > MAX_REORDER_FRAMES) {
            val dropped = buckets.removeAt(0)
            if (!dropped.isComplete()) {
                expiredLost += dropped.estimatedLostCount().toLong()
                expiredAny = true
            }
        }
        if (expiredAny) {
            packetsLost += expiredLost
            windowLost += expiredLost
            waitingForKeyframe = true
            requestKeyframeThrottled(now)
            maybeEmitFeedback(now, force = true)
        } else {
            maybeEmitFeedback(now, force = false)
        }

        if (waitingForKeyframe) return null

        val readyIndex = buckets.indexOfFirst { it.isComplete() }
        if (readyIndex >= 0) {
            val ready = buckets.removeAt(readyIndex)
            return assembleBucket(ready)
        }
        return null
    }

    private fun assembleBucket(bucket: FrameBucket): ReassembledAccessUnit? {
        val payloads = bucket.orderedPayloads() ?: return null
        val assembly = ByteArrayBuilder()
        val fuBuffer = ByteArrayBuilder()
        for (payload in payloads) {
            val ok = when (bucket.codec) {
                VideoCodec.VIDEO_CODEC_H264 -> appendH264(assembly, fuBuffer, payload)
                VideoCodec.VIDEO_CODEC_HEVC -> appendHevc(assembly, fuBuffer, payload)
                else -> false
            }
            if (!ok) {
                waitingForKeyframe = true
                requestKeyframeThrottled(nowMs())
                return null
            }
        }
        val annexb = assembly.toByteArrayAndClear()
        if (annexb.isEmpty()) return null
        return ReassembledAccessUnit(
            codec = bucket.codec,
            isKeyframe = bucket.isKeyframe,
            timestamp = bucket.timestamp,
            annexb = annexb,
        )
    }

    private fun appendH264(assembly: ByteArrayBuilder, fuBuffer: ByteArrayBuilder, payload: ByteArray): Boolean {
        if (payload.isEmpty()) return false
        val first = payload[0].toInt() and 0xFF
        val nalType = first and 0x1F
        return if (nalType == 28) {
            if (payload.size < 2) return false
            val fuHdr = payload[1].toInt() and 0xFF
            val start = (fuHdr and 0x80) != 0
            val end = (fuHdr and 0x40) != 0
            val origHdr = (first and 0xE0) or (fuHdr and 0x1F)
            if (start) {
                fuBuffer.clear()
                fuBuffer.appendByte(origHdr)
            } else if (fuBuffer.isEmpty()) {
                return false
            }
            fuBuffer.appendRange(payload, 2, payload.size - 2)
            if (end) {
                assembly.appendStartCode()
                assembly.appendBuilder(fuBuffer)
                fuBuffer.clear()
            }
            true
        } else {
            assembly.appendStartCode()
            assembly.appendRange(payload, 0, payload.size)
            true
        }
    }

    private fun appendHevc(assembly: ByteArrayBuilder, fuBuffer: ByteArrayBuilder, payload: ByteArray): Boolean {
        if (payload.size < 2) return false
        val hdr0 = payload[0].toInt() and 0xFF
        val hdr1 = payload[1].toInt() and 0xFF
        val nalType = (hdr0 shr 1) and 0x3F
        return if (nalType == 49) {
            if (payload.size < 3) return false
            val fuHdr = payload[2].toInt() and 0xFF
            val start = (fuHdr and 0x80) != 0
            val end = (fuHdr and 0x40) != 0
            val origType = fuHdr and 0x3F
            if (start) {
                fuBuffer.clear()
                fuBuffer.appendByte((hdr0 and 0x81) or (origType shl 1))
                fuBuffer.appendByte(hdr1)
            } else if (fuBuffer.isEmpty()) {
                return false
            }
            fuBuffer.appendRange(payload, 3, payload.size - 3)
            if (end) {
                assembly.appendStartCode()
                assembly.appendBuilder(fuBuffer)
                fuBuffer.clear()
            }
            true
        } else {
            assembly.appendStartCode()
            assembly.appendRange(payload, 0, payload.size)
            true
        }
    }

    private fun requestKeyframeThrottled(now: Long) {
        if (lastKeyframeRequestMs == 0L || now - lastKeyframeRequestMs >= keyframeRequestMinIntervalMs) {
            lastKeyframeRequestMs = now
            onKeyframeRequest()
        }
    }

    private fun maybeEmitFeedback(now: Long, force: Boolean) {
        val elapsedMs = now - windowStartedMs
        if (!force && elapsedMs < feedbackIntervalMs) return
        if (elapsedMs <= 0L) return
        val total = windowPackets + windowLost
        val lossPermille = if (total > 0L) ((windowLost * 1000L) / total).toInt().coerceIn(0, 1000) else 0
        val receivedBps = (windowBytes * 8_000L) / elapsedMs
        onReceiverFeedback(
            ReceiverFeedback(
                receivedBps = receivedBps,
                lossPermille = lossPermille,
                jitterMs = smoothedJitterMs.toInt().coerceAtLeast(0),
            )
        )
        windowStartedMs = now
        windowBytes = 0L
        windowPackets = 0L
        windowLost = 0L
    }

    private class ByteArrayBuilder(initialCapacity: Int = 64 * 1024) {
        private var buf = ByteArray(initialCapacity)
        private var size = 0

        fun isEmpty(): Boolean = size == 0
        fun clear() { size = 0 }

        fun ensure(extra: Int) {
            val required = size + extra
            if (required <= buf.size) return
            var next = buf.size.coerceAtLeast(1024)
            while (next < required) next *= 2
            buf = buf.copyOf(next)
        }

        fun appendByte(b: Int) { ensure(1); buf[size++] = b.toByte() }
        fun appendStartCode() {
            ensure(4)
            buf[size++] = 0; buf[size++] = 0; buf[size++] = 0; buf[size++] = 1
        }
        fun appendRange(src: ByteArray, offset: Int, len: Int) {
            if (len <= 0) return
            ensure(len)
            System.arraycopy(src, offset, buf, size, len)
            size += len
        }
        fun appendBuilder(other: ByteArrayBuilder) { appendRange(other.buf, 0, other.size) }
        fun toByteArrayAndClear(): ByteArray {
            val out = buf.copyOf(size)
            size = 0
            return out
        }
    }
}
