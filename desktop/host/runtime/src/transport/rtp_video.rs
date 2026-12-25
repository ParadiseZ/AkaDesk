//! Route A custom video framing over an unreliable, unordered DataChannel (`akadesk.video.v1`).
//! Uses RFC 3550 RTP headers with RFC 7798 (HEVC) and RFC 6184 (H.264) single-NAL and FU modes,
//! plus out-of-order jitter buffering, PLI keyframe requests, and AIMD BWE feedback.

use crate::generated::v1::VideoCodec;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const VIDEO_CHANNEL_LABEL: &str = "video";
pub const VIDEO_CHANNEL_PROTOCOL: &str = "akadesk.video.v1";

pub const MSG_VIDEO_RTP: u8 = 0x01;
pub const MSG_KEYFRAME_REQUEST: u8 = 0x02;
pub const MSG_RECEIVER_FEEDBACK: u8 = 0x03;

pub const CODEC_ID_H264: u8 = 1;
pub const CODEC_ID_HEVC: u8 = 2;

pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_FRAME_START: u8 = 0x02;

pub const PT_H264: u8 = 96;
pub const PT_HEVC: u8 = 98;

pub const RTP_HEADER_LEN: usize = 12;
pub const FRAME_PREFIX_LEN: usize = 3; // [msg_type, codec_id, flags]
pub const RECEIVER_FEEDBACK_LEN: usize = 13;
pub const DEFAULT_MAX_RTP_PAYLOAD: usize = 1150;

const MAX_REORDER_FRAMES: usize = 6;
const BASE_REORDER_WAIT_MS: u64 = 25;
const MAX_REORDER_WAIT_MS: u64 = 80;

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
        let base_flags = if is_keyframe { FLAG_KEYFRAME } else { 0 };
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
            let flags = if idx == 0 {
                base_flags | FLAG_FRAME_START
            } else {
                base_flags
            };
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiverFeedback {
    pub received_bps: u32,
    pub loss_permille: u16,
    pub jitter_ms: u16,
    pub target_bitrate_kbps: u32,
}

impl ReceiverFeedback {
    pub fn encode(&self) -> [u8; RECEIVER_FEEDBACK_LEN] {
        let mut out = [0u8; RECEIVER_FEEDBACK_LEN];
        out[0] = MSG_RECEIVER_FEEDBACK;
        out[1..5].copy_from_slice(&self.received_bps.to_be_bytes());
        out[5..7].copy_from_slice(&self.loss_permille.to_be_bytes());
        out[7..9].copy_from_slice(&self.jitter_ms.to_be_bytes());
        out[9..13].copy_from_slice(&self.target_bitrate_kbps.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < RECEIVER_FEEDBACK_LEN || bytes[0] != MSG_RECEIVER_FEEDBACK {
            return None;
        }
        Some(Self {
            received_bps: u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]),
            loss_permille: u16::from_be_bytes([bytes[5], bytes[6]]),
            jitter_ms: u16::from_be_bytes([bytes[7], bytes[8]]),
            target_bitrate_kbps: u32::from_be_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]),
        })
    }
}

/// Sender-side AIMD bandwidth estimator for Route A weak-network adaptation.
pub struct BweController {
    min_kbps: u32,
    max_kbps: u32,
    current_kbps: f32,
    last_applied_kbps: u32,
    last_update_at: Instant,
}

impl BweController {
    pub fn new(configured_kbps: u32) -> Self {
        let max_kbps = configured_kbps.clamp(400, 50_000);
        let min_kbps = (max_kbps / 5).clamp(400, 1_500).min(max_kbps);
        Self {
            min_kbps,
            max_kbps,
            current_kbps: max_kbps as f32,
            last_applied_kbps: max_kbps,
            last_update_at: Instant::now() - Duration::from_secs(1),
        }
    }

    pub fn reset_max(&mut self, configured_kbps: u32) {
        let max_kbps = configured_kbps.clamp(400, 50_000);
        self.max_kbps = max_kbps;
        self.min_kbps = (max_kbps / 5).clamp(400, 1_500).min(max_kbps);
        self.current_kbps = max_kbps as f32;
        self.last_applied_kbps = max_kbps;
        self.last_update_at = Instant::now();
    }

    pub fn current_kbps(&self) -> u32 {
        self.last_applied_kbps
    }

    pub fn on_feedback(&mut self, feedback: ReceiverFeedback, buffered_bytes: usize) -> Option<u32> {
        self.update(
            feedback.loss_permille,
            feedback.jitter_ms,
            buffered_bytes,
            feedback.target_bitrate_kbps,
            Instant::now(),
        )
    }

    pub fn on_buffer_pressure(&mut self, buffered_bytes: usize) -> Option<u32> {
        if buffered_bytes <= 192 * 1024 {
            return None;
        }
        self.update(0, 0, buffered_bytes, 0, Instant::now())
    }

    fn update(
        &mut self,
        loss_permille: u16,
        jitter_ms: u16,
        buffered_bytes: usize,
        receiver_cap_kbps: u32,
        now: Instant,
    ) -> Option<u32> {
        let min_f = self.min_kbps as f32;
        let max_f = if receiver_cap_kbps > 0 {
            (receiver_cap_kbps.min(self.max_kbps)).max(self.min_kbps) as f32
        } else {
            self.max_kbps as f32
        };

        if loss_permille >= 50 || buffered_bytes > 384 * 1024 {
            self.current_kbps = (self.current_kbps * 0.75).max(min_f);
        } else if loss_permille >= 20 || jitter_ms >= 35 || buffered_bytes > 192 * 1024 {
            self.current_kbps = (self.current_kbps * 0.90).max(min_f);
        } else if loss_permille < 5 && jitter_ms < 20 && buffered_bytes < 96 * 1024 {
            let step = (max_f * 0.08).max(150.0);
            self.current_kbps = (self.current_kbps + step).min(max_f);
        } else {
            self.current_kbps = self.current_kbps.clamp(min_f, max_f);
        }

        let candidate = self.current_kbps.round() as u32;
        let delta = candidate.abs_diff(self.last_applied_kbps);
        let threshold = (self.last_applied_kbps / 10).max(100);
        let hit_bound = (candidate == self.min_kbps || candidate == max_f.round() as u32)
            && candidate != self.last_applied_kbps;
        let cooldown_ok = now.duration_since(self.last_update_at) >= Duration::from_millis(500);
        if cooldown_ok && (delta >= threshold || hit_bound) {
            self.last_applied_kbps = candidate;
            self.last_update_at = now;
            return Some(candidate);
        }
        None
    }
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

struct FrameBucket {
    codec: VideoCodec,
    timestamp: u32,
    is_keyframe: bool,
    first_seq: Option<u16>,
    end_seq: Option<u16>,
    packets: BTreeMap<u16, Vec<u8>>,
    first_seen: Instant,
}

impl FrameBucket {
    fn is_complete(&self) -> bool {
        let (Some(start), Some(end)) = (self.first_seq, self.end_seq) else {
            return false;
        };
        let expected = end.wrapping_sub(start).wrapping_add(1) as usize;
        expected > 0 && self.packets.len() == expected
    }

    fn ordered_payloads(&self) -> Option<Vec<&[u8]>> {
        let start = self.first_seq?;
        let end = self.end_seq?;
        let count = end.wrapping_sub(start).wrapping_add(1) as usize;
        let mut out = Vec::with_capacity(count);
        for offset in 0..count {
            let seq = start.wrapping_add(offset as u16);
            out.push(self.packets.get(&seq)?.as_slice());
        }
        Some(out)
    }
}

/// Out-of-order resilient RFC 7798 / RFC 6184 depacketizer with bounded jitter buffering.
pub struct RtpVideoDepacketizer {
    buckets: Vec<FrameBucket>,
    waiting_for_keyframe: bool,
    jitter_ms: f64,
    pub needs_keyframe_request: bool,
}

impl Default for RtpVideoDepacketizer {
    fn default() -> Self {
        Self {
            buckets: Vec::new(),
            waiting_for_keyframe: false,
            jitter_ms: 0.0,
            needs_keyframe_request: false,
        }
    }
}

impl RtpVideoDepacketizer {
    pub fn target_reorder_wait(&self) -> Duration {
        let ms = (BASE_REORDER_WAIT_MS as f64 + 2.0 * self.jitter_ms)
            .clamp(BASE_REORDER_WAIT_MS as f64, MAX_REORDER_WAIT_MS as f64);
        Duration::from_millis(ms as u64)
    }

    pub fn push_message(&mut self, msg: &[u8]) -> Option<ReassembledAccessUnit> {
        self.push_message_at(msg, Instant::now())
    }

    pub fn push_message_at(&mut self, msg: &[u8], now: Instant) -> Option<ReassembledAccessUnit> {
        if msg.len() < FRAME_PREFIX_LEN + RTP_HEADER_LEN || msg[0] != MSG_VIDEO_RTP {
            return None;
        }
        let codec = wire_id_to_codec(msg[1])?;
        let flags = msg[2];
        let is_keyframe = (flags & FLAG_KEYFRAME) != 0;
        let is_frame_start = (flags & FLAG_FRAME_START) != 0;
        let rtp = &msg[FRAME_PREFIX_LEN..];
        let marker = (rtp[1] & 0x80) != 0;
        let seq = u16::from_be_bytes([rtp[2], rtp[3]]);
        let timestamp = u32::from_be_bytes([rtp[4], rtp[5], rtp[6], rtp[7]]);
        let payload = &rtp[RTP_HEADER_LEN..];

        let bucket = match self
            .buckets
            .iter_mut()
            .find(|b| b.timestamp == timestamp && b.codec == codec)
        {
            Some(existing) => existing,
            None => {
                self.buckets.push(FrameBucket {
                    codec,
                    timestamp,
                    is_keyframe,
                    first_seq: None,
                    end_seq: None,
                    packets: BTreeMap::new(),
                    first_seen: now,
                });
                self.buckets.last_mut().unwrap()
            }
        };
        bucket.is_keyframe |= is_keyframe;
        if is_frame_start {
            bucket.first_seq = Some(seq);
        }
        if marker {
            bucket.end_seq = Some(seq);
        }
        bucket.packets.entry(seq).or_insert_with(|| payload.to_vec());

        // Prefer emitting the newest complete keyframe immediately if older frames are stalled.
        if let Some(kf_idx) = self
            .buckets
            .iter()
            .rposition(|b| b.is_keyframe && b.is_complete())
        {
            let bucket = self.buckets.remove(kf_idx);
            self.buckets
                .retain(|b| b.timestamp.wrapping_sub(bucket.timestamp) < (1u32 << 31) && b.timestamp != bucket.timestamp);
            self.waiting_for_keyframe = false;
            return assemble_bucket(&bucket);
        }

        // Expire stale incomplete buckets that exceeded jitter wait or queue capacity.
        let wait = self.target_reorder_wait();
        let before = self.buckets.len();
        self.buckets.retain(|b| {
            b.is_complete() || now.duration_since(b.first_seen) <= wait
        });
        while self.buckets.len() > MAX_REORDER_FRAMES {
            self.buckets.remove(0);
        }
        if self.buckets.len() < before {
            self.waiting_for_keyframe = true;
            self.needs_keyframe_request = true;
        }

        if self.waiting_for_keyframe {
            return None;
        }

        // Emit the oldest complete frame in order.
        if let Some(idx) = self.buckets.iter().position(|b| b.is_complete()) {
            let bucket = self.buckets.remove(idx);
            return assemble_bucket(&bucket);
        }
        None
    }
}

fn assemble_bucket(bucket: &FrameBucket) -> Option<ReassembledAccessUnit> {
    let payloads = bucket.ordered_payloads()?;
    let mut assembly = Vec::new();
    let mut fu_buffer = Vec::new();
    for payload in payloads {
        let ok = match bucket.codec {
            VideoCodec::H264 => append_h264_payload(&mut assembly, &mut fu_buffer, payload),
            VideoCodec::Hevc => append_hevc_payload(&mut assembly, &mut fu_buffer, payload),
            _ => false,
        };
        if !ok {
            return None;
        }
    }
    if assembly.is_empty() {
        return None;
    }
    Some(ReassembledAccessUnit {
        codec: bucket.codec,
        is_keyframe: bucket.is_keyframe,
        timestamp: bucket.timestamp,
        annexb: assembly,
    })
}

fn append_h264_payload(assembly: &mut Vec<u8>, fu_buffer: &mut Vec<u8>, payload: &[u8]) -> bool {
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
            fu_buffer.clear();
            fu_buffer.push(orig_hdr);
        } else if fu_buffer.is_empty() {
            return false;
        }
        fu_buffer.extend_from_slice(&payload[2..]);
        if end {
            assembly.extend_from_slice(&[0, 0, 0, 1]);
            assembly.extend_from_slice(fu_buffer);
            fu_buffer.clear();
        }
        true
    } else {
        assembly.extend_from_slice(&[0, 0, 0, 1]);
        assembly.extend_from_slice(payload);
        true
    }
}

fn append_hevc_payload(assembly: &mut Vec<u8>, fu_buffer: &mut Vec<u8>, payload: &[u8]) -> bool {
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
            fu_buffer.clear();
            fu_buffer.push((payload[0] & 0x81) | (orig_type << 1));
            fu_buffer.push(payload[1]);
        } else if fu_buffer.is_empty() {
            return false;
        }
        fu_buffer.extend_from_slice(&payload[3..]);
        if end {
            assembly.extend_from_slice(&[0, 0, 0, 1]);
            assembly.extend_from_slice(fu_buffer);
            fu_buffer.clear();
        }
        true
    } else {
        assembly.extend_from_slice(&[0, 0, 0, 1]);
        assembly.extend_from_slice(payload);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hevc_roundtrips_out_of_order_vps_sps_pps_and_fragmented_idr() {
        let mut au = Vec::new();
        au.extend_from_slice(&[0, 0, 0, 1, 0x40, 0x01, 0x0C, 0x01]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x42, 0x01, 0x01, 0x01, 0x60]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x44, 0x01, 0xC1, 0x72]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x26, 0x01]);
        au.extend((0..3000).map(|i| (i % 251) as u8));

        let mut pkt = RtpVideoPacketizer::with_max_payload(500);
        let mut msgs = pkt
            .packetize_access_unit(VideoCodec::Hevc, &au, 1_000, true)
            .unwrap();
        assert!(msgs.len() > 6);
        // Simulate Wi-Fi reordering: swap pairs without dropping any packet.
        msgs.swap(0, 2);
        msgs.swap(4, 6);

        let mut depkt = RtpVideoDepacketizer::default();
        let mut out = None;
        for msg in msgs {
            if let Some(u) = depkt.push_message(&msg) {
                out = Some(u);
            }
        }
        let unit = out.expect("expected out-of-order HEVC access unit to reassemble cleanly");
        assert!(!depkt.needs_keyframe_request);
        assert_eq!(unit.codec, VideoCodec::Hevc);
        assert!(unit.is_keyframe);
        assert_eq!(unit.annexb, au);
    }

    #[test]
    fn expired_incomplete_frame_requests_keyframe_and_recovers_on_next_idr() {
        let mut au = Vec::new();
        au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x1F]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x65]);
        au.extend((0..2500).map(|i| (i % 199) as u8));

        let mut pkt = RtpVideoPacketizer::with_max_payload(400);
        let mut depkt = RtpVideoDepacketizer::default();
        let t0 = Instant::now();

        let mut delta = vec![0, 0, 0, 1, 0x41];
        delta.extend((0..1200).map(|i| (i % 100) as u8));
        let msgs = pkt
            .packetize_access_unit(VideoCodec::H264, &delta, 100, false)
            .unwrap();
        assert!(depkt.push_message_at(&msgs[0], t0).is_none());
        assert!(depkt.push_message_at(&msgs[2], t0 + Duration::from_millis(5)).is_none());
        assert!(!depkt.needs_keyframe_request); // Still within reorder window.

        // Advance past jitter wait with next frame -> triggers expiration + PLI.
        let delta2 = pkt
            .packetize_access_unit(VideoCodec::H264, &delta, 133, false)
            .unwrap();
        assert!(depkt
            .push_message_at(&delta2[0], t0 + Duration::from_millis(120))
            .is_none());
        assert!(depkt.needs_keyframe_request);

        let idr = pkt
            .packetize_access_unit(VideoCodec::H264, &au, 166, true)
            .unwrap();
        let mut recovered = None;
        for m in &idr {
            recovered = depkt.push_message_at(m, t0 + Duration::from_millis(130));
        }
        assert_eq!(recovered.unwrap().annexb, au);
    }

    #[test]
    fn receiver_feedback_roundtrips_and_bwe_adapts_via_aimd() {
        let fb = ReceiverFeedback {
            received_bps: 4_200_000,
            loss_permille: 65,
            jitter_ms: 42,
            target_bitrate_kbps: 0,
        };
        assert_eq!(ReceiverFeedback::decode(&fb.encode()), Some(fb));

        let mut bwe = BweController::new(8_000);
        let t0 = Instant::now();
        let reduced = bwe.update(65, 25, 0, 0, t0 + Duration::from_secs(1)).unwrap();
        assert_eq!(reduced, 6_000); // 25% multiplicative decrease on >=5% loss
        let recovered = bwe.update(0, 5, 0, 0, t0 + Duration::from_secs(2)).unwrap();
        assert!(recovered > reduced && recovered <= 8_000);
    }
}
