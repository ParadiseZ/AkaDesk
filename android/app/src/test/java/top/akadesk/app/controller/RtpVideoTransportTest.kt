package top.akadesk.app.controller

import akadesk.v1.VideoCodec
import org.junit.Assert.*
import org.junit.Test

class RtpVideoTransportTest {
    private fun frame(codecId: Int, keyframe: Boolean, marker: Boolean, seq: Int, ts: Long, payload: ByteArray): ByteArray {
        val out = ByteArray(3 + 12 + payload.size)
        out[0] = RtpVideoDepacketizer.MSG_VIDEO_RTP
        out[1] = codecId.toByte()
        out[2] = (if (keyframe) RtpVideoDepacketizer.FLAG_KEYFRAME else 0).toByte()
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
    fun hevcReassemblesVpsSpsPpsAndFragmentedIdr() {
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

        assertNull(depkt.pushMessage(frame(2, true, false, 10, 90_000, vps)))
        assertNull(depkt.pushMessage(frame(2, true, false, 11, 90_000, sps)))
        assertNull(depkt.pushMessage(frame(2, true, false, 12, 90_000, pps)))
        assertNull(depkt.pushMessage(frame(2, true, false, 13, 90_000, fu0)))
        val au = depkt.pushMessage(frame(2, true, true, 14, 90_000, fu1))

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
    fun packetLossTriggersKeyframeRequestAndRecoversOnNextIdr() {
        var keyframeRequests = 0
        val depkt = RtpVideoDepacketizer(nowMs = { 1000L }, onKeyframeRequest = { keyframeRequests++ })
        val idr = byteArrayOf(0x65, 0x01, 0x02, 0x03)
        assertNotNull(depkt.pushMessage(frame(1, true, true, 1, 1000, idr)))

        // Skip seq 2 -> simulate packet drop on delta frame
        val delta = byteArrayOf(0x41, 0x09, 0x08)
        assertNull(depkt.pushMessage(frame(1, false, true, 3, 4000, delta)))
        assertEquals(1, keyframeRequests)
        assertEquals(1L, depkt.snapshotCounters().packetsLost)

        // Subsequent delta frame still dropped while waiting for keyframe
        assertNull(depkt.pushMessage(frame(1, false, true, 4, 7000, delta)))

        // Next keyframe recovers cleanly
        val recovered = depkt.pushMessage(frame(1, true, true, 5, 10_000, idr))
        assertNotNull(recovered)
        assertEquals(VideoCodec.VIDEO_CODEC_H264, recovered!!.codec)
    }
}
