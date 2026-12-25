//! Route A custom video framing over an unreliable, unordered DataChannel (`akadesk.video.v1`).
//! Uses RFC 3550 RTP headers with RFC 7798 (HEVC) and RFC 6184 (H.264) single-NAL and FU modes.

use crate::generated::v1::VideoCodec;

pub const VIDEO_CHANNEL_LABEL: &str = "video";
pub const VIDEO_CHANNEL_PROTOCOL: &str = "akadesk.video.v1";

pub const MSG_VIDEO_RTP: u8 = 0x01;
pub const MSG_KEYFRAME_REQUEST: u8 = 0x02;

pub const CODEC_ID_H264: u8 = 1;
pub const CODEC_ID_HEVC: u8 = 2;

pub const FLAG_KEYFRAME: u8 = 0x01;

pub const PT_H264: u8 = 96;
pub const PT_HEVC: u8 = 98;

pub const RTP_HEADER_LEN: usize = 12;
pub const FRAME_PREFIX_LEN: usize = 3; // [msg_type, codec_id, flags]
pub const DEFAULT_MAX_RTP_PAYLOAD: usize = 1150;

pub fn codec_to_wire_id(codec: VideoCodec) -> Result<u8, String> {
    match codec {
        VideoCodec::H264 => Ok(CODEC_ID_H264),
        VideoCodec::Hevc => Ok(CODEC_ID_HEVC),
        other => Err(format!("Unsupported Route A video codec: {other:?}")),
    }
}

pub fn wire_id_to_codec(id: u8) -> Option<VideoCodec> {
    match id {
        CODEC_ID_H264 => Some(VideoCodec::H264),
        CODEC_ID_HEVC => Some(VideoCodec::Hevc),
        _ => None,
    }
}

pub struct RtpVideoPacketizer {
    sequence: u16,
    ssrc: u32,
    max_payload: usize,
}

impl Default for RtpVideoPacketizer {
    fn default() -> Self {
        Self {
            sequence: rand::random(),
            ssrc: rand::random(),
            max_payload: DEFAULT_MAX_RTP_PAYLOAD,
        }
    }
}

impl RtpVideoPacketizer {
    pub fn with_max_payload(max_payload: usize) -> Self {
        Self {
            max_payload: max_payload.max(32),
            ..Self::default()
        }
    }

    /// Packetize an Annex-B access unit into self-contained framed DataChannel messages.
    pub fn packetize_access_unit(
        &mut self,
        codec: VideoCodec,
        annexb: &[u8],
        captured_ms: i64,
        is_keyframe: bool,
    ) -> Result<Vec<Vec<u8>>, String> {
        let codec_id = codec_to_wire_id(codec)?;
        let pt = if codec == VideoCodec::Hevc {
            PT_HEVC
        } else {
            PT_H264
        };
        let timestamp = (captured_ms.max(0) as u64).wrapping_mul(90) as u32;
        let flags = if is_keyframe { FLAG_KEYFRAME } else { 0 };
        let nalus = split_annexb_nalus(annexb);
        if nalus.is_empty() {
            return Err("empty Annex-B access unit".to_string());
        }

        let mut payloads = Vec::new();
        for nal in nalus {
            match codec {
                VideoCodec::H264 => packetize_h264_nal(nal, self.max_payload, &mut payloads)?,
                VideoCodec::Hevc => packetize_hevc_nal(nal, self.max_payload, &mut payloads)?,
                _ => unreachable!(),
            }
        }
        if payloads.is_empty() {
            return Err("no RTP payloads produced from access unit".to_string());
        }

        let last_idx = payloads.len() - 1;
        let mut messages = Vec::with_capacity(payloads.len());
        for (idx, payload) in payloads.into_iter().enumerate() {
            let seq = self.sequence;
            self.sequence = self.sequence.wrapping_add(1);
            let marker = idx == last_idx;
            let mut msg = Vec::with_capacity(FRAME_PREFIX_LEN + RTP_HEADER_LEN + payload.len());
            msg.push(MSG_VIDEO_RTP);
            msg.push(codec_id);
            msg.push(flags);
            msg.push(0x80); // V=2, P=0, X=0, CC=0
            msg.push(if marker { pt | 0x80 } else { pt });
            msg.extend_from_slice(&seq.to_be_bytes());
            msg.extend_from_slice(&timestamp.to_be_bytes());
            msg.extend_from_slice(&self.ssrc.to_be_bytes());
            msg.extend_from_slice(&payload);
            messages.push(msg);
        }
        Ok(messages)
    }
}

pub fn encode_keyframe_request() -> [u8; 1] {
    [MSG_KEYFRAME_REQUEST]
}

pub fn is_keyframe_request(bytes: &[u8]) -> bool {
    bytes.first().copied() == Some(MSG_KEYFRAME_REQUEST)
}

fn packetize_h264_nal(nal: &[u8], max_payload: usize, out: &mut Vec<Vec<u8>>) -> Result<(), String> {
    if nal.is_empty() {
        return Ok(());
    }
    if nal.len() <= max_payload {
        out.push(nal.to_vec());
        return Ok(());
    }
    let nal_hdr = nal[0];
    let fu_indicator = (nal_hdr & 0xE0) | 28; // RFC 6184 FU-A
    let nal_type = nal_hdr & 0x1F;
    let body = &nal[1..];
    let chunk_size = max_payload.saturating_sub(2).max(1);
    let total_chunks = body.len().div_ceil(chunk_size);
    for (i, chunk) in body.chunks(chunk_size).enumerate() {
        let mut fu_header = nal_type;
        if i == 0 {
            fu_header |= 0x80; // S bit
        }
        if i + 1 == total_chunks {
            fu_header |= 0x40; // E bit
        }
        let mut payload = Vec::with_capacity(2 + chunk.len());
        payload.push(fu_indicator);
        payload.push(fu_header);
        payload.extend_from_slice(chunk);
        out.push(payload);
    }
    Ok(())
}

fn packetize_hevc_nal(nal: &[u8], max_payload: usize, out: &mut Vec<Vec<u8>>) -> Result<(), String> {
    if nal.len() < 2 {
        return Err("HEVC NAL unit shorter than 2-byte header".to_string());
    }
    if nal.len() <= max_payload {
        out.push(nal.to_vec());
        return Ok(());
    }
    // RFC 7798 Section 4.4.3 Fragmentation Unit (FU), PayloadHdr type = 49.
    let nal_hdr0 = nal[0];
    let nal_hdr1 = nal[1];
    let nal_type = (nal_hdr0 >> 1) & 0x3F;
    let fu_hdr0 = (nal_hdr0 & 0x81) | (49 << 1);
    let fu_hdr1 = nal_hdr1;
    let body = &nal[2..];
    let chunk_size = max_payload.saturating_sub(3).max(1);
    let total_chunks = body.len().div_ceil(chunk_size);
    for (i, chunk) in body.chunks(chunk_size).enumerate() {
        let mut fu_header = nal_type;
        if i == 0 {
            fu_header |= 0x80; // S bit
        }
        if i + 1 == total_chunks {
            fu_header |= 0x40; // E bit
        }
        let mut payload = Vec::with_capacity(3 + chunk.len());
        payload.push(fu_hdr0);
        payload.push(fu_hdr1);
        payload.push(fu_header);
        payload.extend_from_slice(chunk);
        out.push(payload);
    }
    Ok(())
}

pub fn split_annexb_nalus(bytes: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let mut i = 0usize;
    while let Some(start) = find_start_code(bytes, i) {
        let sc_len = if start + 4 <= bytes.len() && bytes[start..start + 4] == [0, 0, 0, 1] {
            4
        } else {
            3
        };
        let nal_start = start + sc_len;
        let next = find_start_code(bytes, nal_start).unwrap_or(bytes.len());
        if nal_start < next {
            nalus.push(&bytes[nal_start..next]);
        }
        i = next;
    }
    nalus
}

fn find_start_code(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 3 <= bytes.len() {
        if bytes[i] == 0 && bytes[i + 1] == 0 {
            if i + 4 <= bytes.len() && bytes[i + 2] == 0 && bytes[i + 3] == 1 {
                return Some(i);
            }
            if bytes[i + 2] == 1 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReassembledAccessUnit {
    pub codec: VideoCodec,
    pub is_keyframe: bool,
    pub timestamp: u32,
    pub annexb: Vec<u8>,
}

/// RFC 7798 / RFC 6184 depacketizer (used by unit tests now and Windows native controller in Phase 2).
#[derive(Default)]
pub struct RtpVideoDepacketizer {
    current_codec: Option<VideoCodec>,
    current_timestamp: Option<u32>,
    current_keyframe: bool,
    last_seq: Option<u16>,
    assembly: Vec<u8>,
    fu_buffer: Vec<u8>,
    waiting_for_keyframe: bool,
    damaged: bool,
    pub needs_keyframe_request: bool,
}

impl RtpVideoDepacketizer {
    pub fn push_message(&mut self, msg: &[u8]) -> Option<ReassembledAccessUnit> {
        if msg.len() < FRAME_PREFIX_LEN + RTP_HEADER_LEN || msg[0] != MSG_VIDEO_RTP {
            return None;
        }
        let codec = wire_id_to_codec(msg[1])?;
        let is_keyframe = (msg[2] & FLAG_KEYFRAME) != 0;
        let rtp = &msg[FRAME_PREFIX_LEN..];
        let marker = (rtp[1] & 0x80) != 0;
        let seq = u16::from_be_bytes([rtp[2], rtp[3]]);
        let timestamp = u32::from_be_bytes([rtp[4], rtp[5], rtp[6], rtp[7]]);
        let payload = &rtp[RTP_HEADER_LEN..];

        if let Some(prev_seq) = self.last_seq {
            if seq != prev_seq.wrapping_add(1) {
                self.damaged = true;
                self.waiting_for_keyframe = true;
                self.needs_keyframe_request = true;
                self.fu_buffer.clear();
            }
        }
        self.last_seq = Some(seq);

        if self.current_timestamp != Some(timestamp) || self.current_codec != Some(codec) {
            self.assembly.clear();
            self.fu_buffer.clear();
            self.current_codec = Some(codec);
            self.current_timestamp = Some(timestamp);
            self.current_keyframe = is_keyframe;
            self.damaged = false;
            if is_keyframe {
                self.waiting_for_keyframe = false;
            }
        } else {
            self.current_keyframe |= is_keyframe;
        }

        if self.damaged || self.waiting_for_keyframe {
            if marker {
                self.assembly.clear();
                self.fu_buffer.clear();
            }
            return None;
        }

        let ok = match codec {
            VideoCodec::H264 => self.append_h264_payload(payload),
            VideoCodec::Hevc => self.append_hevc_payload(payload),
            _ => false,
        };
        if !ok {
            self.damaged = true;
            self.waiting_for_keyframe = true;
            self.needs_keyframe_request = true;
            self.assembly.clear();
            self.fu_buffer.clear();
            return None;
        }

        if marker {
            let annexb = std::mem::take(&mut self.assembly);
            self.fu_buffer.clear();
            self.current_timestamp = None;
            if annexb.is_empty() {
                return None;
            }
            return Some(ReassembledAccessUnit {
                codec,
                is_keyframe: self.current_keyframe,
                timestamp,
                annexb,
            });
        }
        None
    }

    fn append_h264_payload(&mut self, payload: &[u8]) -> bool {
        let Some(&first) = payload.first() else {
            return false;
        };
        let nal_type = first & 0x1F;
        if nal_type == 28 {
            if payload.len() < 2 {
                return false;
            }
            let fu_hdr = payload[1];
            let start = (fu_hdr & 0x80) != 0;
            let end = (fu_hdr & 0x40) != 0;
            let orig_hdr = (first & 0xE0) | (fu_hdr & 0x1F);
            if start {
                self.fu_buffer.clear();
                self.fu_buffer.push(orig_hdr);
            } else if self.fu_buffer.is_empty() {
                return false;
            }
            self.fu_buffer.extend_from_slice(&payload[2..]);
            if end {
                self.assembly.extend_from_slice(&[0, 0, 0, 1]);
                self.assembly.extend_from_slice(&self.fu_buffer);
                self.fu_buffer.clear();
            }
            true
        } else {
            self.assembly.extend_from_slice(&[0, 0, 0, 1]);
            self.assembly.extend_from_slice(payload);
            true
        }
    }

    fn append_hevc_payload(&mut self, payload: &[u8]) -> bool {
        if payload.len() < 2 {
            return false;
        }
        let nal_type = (payload[0] >> 1) & 0x3F;
        if nal_type == 49 {
            if payload.len() < 3 {
                return false;
            }
            let fu_hdr = payload[2];
            let start = (fu_hdr & 0x80) != 0;
            let end = (fu_hdr & 0x40) != 0;
            let orig_type = fu_hdr & 0x3F;
            if start {
                self.fu_buffer.clear();
                self.fu_buffer.push((payload[0] & 0x81) | (orig_type << 1));
                self.fu_buffer.push(payload[1]);
            } else if self.fu_buffer.is_empty() {
                return false;
            }
            self.fu_buffer.extend_from_slice(&payload[3..]);
            if end {
                self.assembly.extend_from_slice(&[0, 0, 0, 1]);
                self.assembly.extend_from_slice(&self.fu_buffer);
                self.fu_buffer.clear();
            }
            true
        } else {
            self.assembly.extend_from_slice(&[0, 0, 0, 1]);
            self.assembly.extend_from_slice(payload);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hevc_roundtrips_vps_sps_pps_and_fragmented_idr_via_rfc7798() {
        let mut au = Vec::new();
        // VPS (32 << 1 = 0x40), SPS (33 << 1 = 0x42), PPS (34 << 1 = 0x44)
        au.extend_from_slice(&[0, 0, 0, 1, 0x40, 0x01, 0x0C, 0x01]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x42, 0x01, 0x01, 0x01, 0x60]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x44, 0x01, 0xC1, 0x72]);
        // Large IDR_W_RADL (19 << 1 = 0x26) spanning multiple FU packets
        au.extend_from_slice(&[0, 0, 0, 1, 0x26, 0x01]);
        au.extend((0..3000).map(|i| (i % 251) as u8));

        let mut pkt = RtpVideoPacketizer::with_max_payload(500);
        let msgs = pkt
            .packetize_access_unit(VideoCodec::Hevc, &au, 1_000, true)
            .unwrap();
        assert!(msgs.len() > 6);
        assert!(msgs.iter().all(|m| m.len() <= FRAME_PREFIX_LEN + RTP_HEADER_LEN + 500));

        let mut depkt = RtpVideoDepacketizer::default();
        let mut out = None;
        for msg in msgs {
            out = depkt.push_message(&msg);
        }
        let unit = out.expect("expected reassembled HEVC access unit");
        assert_eq!(unit.codec, VideoCodec::Hevc);
        assert!(unit.is_keyframe);
        assert_eq!(unit.timestamp, 90_000);
        assert_eq!(unit.annexb, au);
    }

    #[test]
    fn h264_roundtrips_and_packet_loss_requests_keyframe_until_next_idr() {
        let mut au = Vec::new();
        au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x1F]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x65]);
        au.extend((0..2500).map(|i| (i % 199) as u8));

        let mut pkt = RtpVideoPacketizer::with_max_payload(400);
        let msgs1 = pkt
            .packetize_access_unit(VideoCodec::H264, &au, 100, true)
            .unwrap();
        let mut depkt = RtpVideoDepacketizer::default();
        let mut out = None;
        for m in &msgs1 {
            out = depkt.push_message(m);
        }
        assert_eq!(out.unwrap().annexb, au);

        // Drop a middle packet of a delta frame -> depacketizer flags keyframe request and skips until next IDR.
        let mut delta = vec![0, 0, 0, 1, 0x41];
        delta.extend((0..1200).map(|i| (i % 100) as u8));
        let msgs2 = pkt
            .packetize_access_unit(VideoCodec::H264, &delta, 133, false)
            .unwrap();
        assert!(msgs2.len() >= 3);
        assert!(depkt.push_message(&msgs2[0]).is_none());
        assert!(depkt.push_message(&msgs2[2]).is_none());
        assert!(depkt.needs_keyframe_request);

        let msgs3 = pkt
            .packetize_access_unit(VideoCodec::H264, &au, 166, true)
            .unwrap();
        let mut recovered = None;
        for m in &msgs3 {
            recovered = depkt.push_message(m);
        }
        assert_eq!(recovered.unwrap().annexb, au);
    }

    #[test]
    fn rtp_timestamp_preserves_idle_gaps_and_wraparound() {
        let mut pkt = RtpVideoPacketizer::default();
        let nal = [0, 0, 0, 1, 0x40, 0x01, 0x02];
        let a = pkt.packetize_access_unit(VideoCodec::Hevc, &nal, 1000, true).unwrap();
        let b = pkt.packetize_access_unit(VideoCodec::Hevc, &nal, 2000, false).unwrap();
        let ts = |m: &[u8]| u32::from_be_bytes([m[7], m[8], m[9], m[10]]);
        assert_eq!(ts(&b[0]).wrapping_sub(ts(&a[0])), 90_000);
        let wrap = pkt
            .packetize_access_unit(VideoCodec::Hevc, &nal, u32::MAX as i64 / 90 + 1000, false)
            .unwrap();
        assert_eq!(ts(&wrap[0]), (((u32::MAX as u64 / 90) + 1000) * 90) as u32);
    }
}
