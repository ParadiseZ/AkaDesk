package top.akadesk.app.controller

import akadesk.v1.VideoCodec
import java.nio.ByteBuffer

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
)

/**
 * Route A custom video depacketizer for `akadesk.video.v1` DataChannel messages.
 * Mirrors `desktop/host/runtime/src/transport/rtp_video.rs` (RFC 7798 HEVC & RFC 6184 H.264).
 */
internal class RtpVideoDepacketizer(
    private val nowMs: () -> Long = System::currentTimeMillis,
    private val keyframeRequestMinIntervalMs: Long = 200L,
    private val onKeyframeRequest: () -> Unit = {},
) {
    companion object {
        const val VIDEO_CHANNEL_LABEL = "video"
        const val VIDEO_CHANNEL_PROTOCOL = "akadesk.video.v1"

        const val MSG_VIDEO_RTP: Byte = 0x01
        const val MSG_KEYFRAME_REQUEST: Byte = 0x02

        const val CODEC_ID_H264: Int = 1
        const val CODEC_ID_HEVC: Int = 2

        const val FLAG_KEYFRAME: Int = 0x01

        const val FRAME_PREFIX_LEN = 3
        const val RTP_HEADER_LEN = 12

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
    }

    private var currentCodec: VideoCodec? = null
    private var currentTimestamp: Long = -1L
    private var currentKeyframe = false
    private var lastSeq: Int = -1
    private val assembly = ByteArrayBuilder()
    private val fuBuffer = ByteArrayBuilder()
    private var waitingForKeyframe = false
    private var damaged = false
    private var lastKeyframeRequestMs = 0L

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
    )

    fun reset() {
        currentCodec = null
        currentTimestamp = -1L
        currentKeyframe = false
        lastSeq = -1
        assembly.clear()
        fuBuffer.clear()
        waitingForKeyframe = true
        damaged = false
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
        val isKeyframe = ((msg[2].toInt() and 0xFF) and FLAG_KEYFRAME) != 0

        val marker = ((msg[FRAME_PREFIX_LEN + 1].toInt() and 0xFF) and 0x80) != 0
        val seq = ((msg[FRAME_PREFIX_LEN + 2].toInt() and 0xFF) shl 8) or
            (msg[FRAME_PREFIX_LEN + 3].toInt() and 0xFF)
        val timestamp = ((msg[FRAME_PREFIX_LEN + 4].toLong() and 0xFFL) shl 24) or
            ((msg[FRAME_PREFIX_LEN + 5].toLong() and 0xFFL) shl 16) or
            ((msg[FRAME_PREFIX_LEN + 6].toLong() and 0xFFL) shl 8) or
            (msg[FRAME_PREFIX_LEN + 7].toLong() and 0xFFL)
        val payloadOffset = FRAME_PREFIX_LEN + RTP_HEADER_LEN
        val payloadLen = msg.size - payloadOffset

        packetsReceived++
        bytesReceived += msg.size.toLong()

        if (lastSeq >= 0) {
            val expected = (lastSeq + 1) and 0xFFFF
            if (seq != expected) {
                val gap = (seq - expected) and 0xFFFF
                if (gap in 1..32767) {
                    packetsLost += gap.toLong()
                }
                damaged = true
                waitingForKeyframe = true
                fuBuffer.clear()
                requestKeyframeThrottled()
            }
        }
        lastSeq = seq

        if (currentTimestamp != timestamp || currentCodec != codec) {
            assembly.clear()
            fuBuffer.clear()
            currentCodec = codec
            currentTimestamp = timestamp
            currentKeyframe = isKeyframe
            damaged = false
            if (isKeyframe) {
                waitingForKeyframe = false
            }
        } else {
            currentKeyframe = currentKeyframe || isKeyframe
        }

        if (damaged || waitingForKeyframe) {
            if (marker) {
                assembly.clear()
                fuBuffer.clear()
            }
            return null
        }

        val ok = when (codec) {
            VideoCodec.VIDEO_CODEC_H264 -> appendH264(msg, payloadOffset, payloadLen)
            VideoCodec.VIDEO_CODEC_HEVC -> appendHevc(msg, payloadOffset, payloadLen)
            else -> false
        }
        if (!ok) {
            damaged = true
            waitingForKeyframe = true
            assembly.clear()
            fuBuffer.clear()
            requestKeyframeThrottled()
            return null
        }

        if (marker) {
            val annexb = assembly.toByteArrayAndClear()
            fuBuffer.clear()
            currentTimestamp = -1L
            if (annexb.isEmpty()) return null
            if (currentKeyframe) keyframesReceived++
            return ReassembledAccessUnit(
                codec = codec,
                isKeyframe = currentKeyframe,
                timestamp = timestamp,
                annexb = annexb,
            )
        }
        return null
    }

    private fun appendH264(msg: ByteArray, offset: Int, len: Int): Boolean {
        if (len < 1) return false
        val first = msg[offset].toInt() and 0xFF
        val nalType = first and 0x1F
        return if (nalType == 28) {
            // RFC 6184 FU-A
            if (len < 2) return false
            val fuHdr = msg[offset + 1].toInt() and 0xFF
            val start = (fuHdr and 0x80) != 0
            val end = (fuHdr and 0x40) != 0
            val origHdr = (first and 0xE0) or (fuHdr and 0x1F)
            if (start) {
                fuBuffer.clear()
                fuBuffer.appendByte(origHdr)
            } else if (fuBuffer.isEmpty()) {
                return false
            }
            fuBuffer.appendRange(msg, offset + 2, len - 2)
            if (end) {
                assembly.appendStartCode()
                assembly.appendBuilder(fuBuffer)
                fuBuffer.clear()
            }
            true
        } else {
            assembly.appendStartCode()
            assembly.appendRange(msg, offset, len)
            true
        }
    }

    private fun appendHevc(msg: ByteArray, offset: Int, len: Int): Boolean {
        if (len < 2) return false
        val hdr0 = msg[offset].toInt() and 0xFF
        val hdr1 = msg[offset + 1].toInt() and 0xFF
        val nalType = (hdr0 shr 1) and 0x3F
        return if (nalType == 49) {
            // RFC 7798 Fragmentation Unit (FU)
            if (len < 3) return false
            val fuHdr = msg[offset + 2].toInt() and 0xFF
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
            fuBuffer.appendRange(msg, offset + 3, len - 3)
            if (end) {
                assembly.appendStartCode()
                assembly.appendBuilder(fuBuffer)
                fuBuffer.clear()
            }
            true
        } else {
            assembly.appendStartCode()
            assembly.appendRange(msg, offset, len)
            true
        }
    }

    private fun requestKeyframeThrottled() {
        val now = nowMs()
        if (lastKeyframeRequestMs == 0L || now - lastKeyframeRequestMs >= keyframeRequestMinIntervalMs) {
            lastKeyframeRequestMs = now
            onKeyframeRequest()
        }
    }

    private class ByteArrayBuilder(initialCapacity: Int = 64 * 1024) {
        private var buf = ByteArray(initialCapacity)
        private var size = 0

        fun isEmpty(): Boolean = size == 0

        fun clear() {
            size = 0
        }

        fun ensure(extra: Int) {
            val required = size + extra
            if (required <= buf.size) return
            var next = buf.size.coerceAtLeast(1024)
            while (next < required) next *= 2
            buf = buf.copyOf(next)
        }

        fun appendByte(b: Int) {
            ensure(1)
            buf[size++] = b.toByte()
        }

        fun appendStartCode() {
            ensure(4)
            buf[size++] = 0
            buf[size++] = 0
            buf[size++] = 0
            buf[size++] = 1
        }

        fun appendRange(src: ByteArray, offset: Int, len: Int) {
            if (len <= 0) return
            ensure(len)
            System.arraycopy(src, offset, buf, size, len)
            size += len
        }

        fun appendBuilder(other: ByteArrayBuilder) {
            appendRange(other.buf, 0, other.size)
        }

        fun toByteArrayAndClear(): ByteArray {
            val out = buf.copyOf(size)
            size = 0
            return out
        }
    }
}
