package top.akadesk.app.controller

import akadesk.v1.VideoCodec
import org.junit.Assert.*
import org.junit.Test

class RtpVideoTransportTest {
    private fun frame(
        codecId: Int,
        keyframe: Boolean,
        start: Boolean,
        marker: Boolean,
        seq: Int,
        ts: Long,
        payload: ByteArray,
    ): ByteArray {
        val out = ByteArray(3 + 12 + payload.size)
        out[0] = RtpVideoDepacketizer.MSG_VIDEO_RTP
        out[1] = codecId.toByte()
        var flags = 0
        if (keyframe) flags = flags or RtpVideoDepacketizer.FLAG_KEYFRAME
        if (start) flags = flags or RtpVideoDepacketizer.FLAG_FRAME_START
        out[2] = flags.toByte()
        out[3] = 0x80.toByte()
        val pt = if (codecId == RtpVideoDepacketizer.CODEC_ID_HEVC) 98 else 96
        out[4] = (if (marker) pt or 0x80 else pt).toByte()
        out[5] = ((seq shr 8) and 0xFF).toByte()
        out[6] = (seq and 0xFF).toByte()
        out[7] = ((ts shr 24) and 0xFF).toByte()
        out[8] = ((ts shr 16) and 0xFF).toByte()
        out[9] = ((ts shr 8) and 0xFF).toByte()
        out[10] = (ts and 0xFF).toByte()
        System.arraycopy(payload, 0, out, 15, payload.size)
        return out
    }

    @Test
    fun hevcReassemblesOutOfOrderVpsSpsPpsAndFragmentedIdrWithoutPli() {
        var keyframeRequests = 0
        val depkt = RtpVideoDepacketizer(onKeyframeRequest = { keyframeRequests++ })
        val vps = byteArrayOf(0x40, 0x01, 0x0C, 0x01)
        val sps = byteArrayOf(0x42, 0x01, 0x01, 0x60)
        val pps = byteArrayOf(0x44, 0x01, 0xC1.toByte(), 0x72)
        val fu0 = byteArrayOf(
            ((0x26 and 0x81) or (49 shl 1)).toByte(),
            0x01,
            (0x80 or 19).toByte(),
            0x11, 0x22,
        )
        val fu1 = byteArrayOf(
            ((0x26 and 0x81) or (49 shl 1)).toByte(),
            0x01,
            (0x40 or 19).toByte(),
            0x33, 0x44,
        )

        // Deliver packets intentionally out of order across the frame.
        assertNull(depkt.pushMessage(frame(2, true, false, false, 12, 90_000, pps)))
        assertNull(depkt.pushMessage(frame(2, true, true, false, 10, 90_000, vps)))
        assertNull(depkt.pushMessage(frame(2, true, false, true, 14, 90_000, fu1)))
        assertNull(depkt.pushMessage(frame(2, true, false, false, 11, 90_000, sps)))
        val au = depkt.pushMessage(frame(2, true, false, false, 13, 90_000, fu0))

        assertNotNull(au)
        assertEquals(VideoCodec.VIDEO_CODEC_HEVC, au!!.codec)
        assertTrue(au.isKeyframe)
        assertEquals(0, keyframeRequests)
        val nalus = RtpVideoDepacketizer.splitAnnexBNalus(au.annexb)
        assertEquals(4, nalus.size)
        assertArrayEquals(vps, nalus[0])
        assertArrayEquals(sps, nalus[1])
        assertArrayEquals(pps, nalus[2])
        assertArrayEquals(byteArrayOf(0x26, 0x01, 0x11, 0x22, 0x33, 0x44), nalus[3])
    }

    @Test
    fun expiredPacketLossTriggersPliFeedbackAndRecoversOnNextIdr() {
        var now = 1000L
        var keyframeRequests = 0
        val feedbacks = mutableListOf<ReceiverFeedback>()
        val depkt = RtpVideoDepacketizer(
            nowMs = { now },
            onKeyframeRequest = { keyframeRequests++ },
            onReceiverFeedback = { feedbacks += it },
        )
        val idr = byteArrayOf(0x65, 0x01, 0x02, 0x03)
        assertNotNull(depkt.pushMessage(frame(1, true, true, true, 1, 1000, idr)))

        // Incomplete delta frame missing middle seq 3.
        val p0 = byteArrayOf(0x41, 0x09, 0x08)
        assertNull(depkt.pushMessage(frame(1, false, true, false, 2, 4000, p0)))
        assertNull(depkt.pushMessage(frame(1, false, false, true, 4, 4000, p0)))
        assertEquals(0, keyframeRequests) // Still inside reorder window.

        // Advance past adaptive jitter wait with next frame -> triggers expiration, PLI, and feedback.
        now = 1100L
        assertNull(depkt.pushMessage(frame(1, false, true, true, 5, 7000, p0)))
        assertEquals(1, keyframeRequests)
        assertTrue(depkt.snapshotCounters().packetsLost >= 1L)
        assertTrue(feedbacks.isNotEmpty())
        assertEquals(13, feedbacks.last().encode().size)

        // Next complete keyframe recovers immediately.
        now = 1120L
        val recovered = depkt.pushMessage(frame(1, true, true, true, 6, 10_000, idr))
        assertNotNull(recovered)
        assertEquals(VideoCodec.VIDEO_CODEC_H264, recovered!!.codec)
    }
}
