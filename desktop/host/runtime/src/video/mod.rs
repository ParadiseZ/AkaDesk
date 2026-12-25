use crate::generated::v1::{
    CodecImplementation, SessionIntent, SessionSnapshot, VideoCodec, VideoPreference,
    VideoSessionSpec,
};
use crate::pairing::now_ms;
use crate::session::SharedSessionRegistry;
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct VideoRuntimeSupport {
    pub adapter_name: String,
    pub has_hevc_hardware_encoder: bool,
    pub has_h264_hardware_encoder: bool,
    pub hevc_encoder_name: String,
    pub h264_encoder_name: String,
    pub hevc_probe_error: String,
    pub h264_probe_error: String,
}

impl VideoRuntimeSupport {
    pub fn any_hardware_encoder(&self) -> bool {
        self.has_hevc_hardware_encoder || self.has_h264_hardware_encoder
    }

    pub fn supports_hardware_encode(&self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::Hevc => self.has_hevc_hardware_encoder,
            VideoCodec::H264 => self.has_h264_hardware_encoder,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedVideoSession {
    pub spec: VideoSessionSpec,
    pub codec_candidates: Vec<VideoCodec>,
    pub encoder_name: String,
    pub frame_source_label: String,
}

#[derive(Debug)]
pub struct StreamingStartupResult {
    pub snapshot: SessionSnapshot,
    pub first_packet_len: usize,
    pub first_frame_source_label: String,
    pub codec: VideoCodec,
    pub encoder_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedVideoPacket {
    pub session_id: String,
    pub codec: VideoCodec,
    pub bytes: Vec<u8>,
    pub packet_len: usize,
    pub is_keyframe: bool,
    pub frame_source_label: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoStreamSnapshot {
    pub session_id: String,
    pub packet_count: u64,
    pub keyframe_count: u64,
    pub latest_packet_len: usize,
    pub latest_frame_source_label: String,
    pub latest_error: String,
    pub updated_at_ms: i64,
    pub codec_label: String,
    pub encoder_name: String,
}

#[derive(Debug, Default)]
pub struct VideoStreamState {
    diagnostics: Option<crate::diagnostics::SharedDiagnosticBuffer>,
    active_session_id: Option<String>,
    recent_packets: VecDeque<EncodedVideoPacket>,
    subscribers: Vec<PacketSubscriber>,
    keyframe_requested: bool,
    pending_bitrate_kbps: Option<u32>,
    configured_bitrate_kbps: u32,
    snapshot: VideoStreamSnapshot,
}

#[derive(Debug)]
struct PacketSubscriber {
    sender: SyncSender<EncodedVideoPacket>,
    waiting_for_keyframe: bool,
}

pub type SharedVideoStreamState = Arc<Mutex<VideoStreamState>>;

pub const HW_ENCODER_UNAVAILABLE: &str = "HW_ENCODER_UNAVAILABLE";

const DEFAULT_VIDEO_WIDTH: u32 = 960;
const DEFAULT_VIDEO_HEIGHT: u32 = 540;
const DEFAULT_VIDEO_FPS: u32 = 30;
const DEFAULT_VIDEO_BITRATE_KBPS: u32 = 2_500;
const RECENT_PACKET_LIMIT: usize = 90;
const MAX_CONSECUTIVE_RUNTIME_FRAME_ERRORS: usize = 30;
const IDLE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(1);

pub fn negotiate_hardware_codec_candidates(
    support: &VideoRuntimeSupport,
    preference: &VideoPreference,
) -> Result<Vec<VideoCodec>, String> {
    let requested = VideoCodec::try_from(preference.codec).unwrap_or(VideoCodec::Unspecified);
    let priority: &[VideoCodec] = match requested {
        VideoCodec::Unspecified | VideoCodec::Hevc => &[VideoCodec::Hevc, VideoCodec::H264],
        VideoCodec::H264 => &[VideoCodec::H264],
        other => {
            return Err(format!(
                "{HW_ENCODER_UNAVAILABLE}: Only hardware HEVC and H.264 are supported; got {other:?}"
            ));
        }
    };

    let controller_filter: Vec<VideoCodec> = preference
        .supported_hardware_decode_codecs
        .iter()
        .filter_map(|raw| VideoCodec::try_from(*raw).ok())
        .filter(|codec| matches!(codec, VideoCodec::Hevc | VideoCodec::H264))
        .collect();

    let candidates: Vec<VideoCodec> = priority
        .iter()
        .copied()
        .filter(|codec| support.supports_hardware_encode(*codec))
        .filter(|codec| controller_filter.is_empty() || controller_filter.contains(codec))
        .collect();

    if candidates.is_empty() {
        return Err(format!(
            "{HW_ENCODER_UNAVAILABLE}: No common hardware encoder/decoder found (host hevc={} [{}], h264={} [{}], controller_decode={controller_filter:?})",
            support.has_hevc_hardware_encoder,
            support.hevc_probe_error,
            support.has_h264_hardware_encoder,
            support.h264_probe_error,
        ));
    }
    Ok(candidates)
}

#[cfg(windows)]
pub fn detect_runtime_video_support() -> VideoRuntimeSupport {
    let inventory = host_windows::encode::mf::probe_hardware_encoders();
    VideoRuntimeSupport {
        adapter_name: inventory.adapter_name.clone(),
        has_hevc_hardware_encoder: inventory.hevc.available,
        has_h264_hardware_encoder: inventory.h264.available,
        hevc_encoder_name: inventory.hevc.encoder_name.clone(),
        h264_encoder_name: inventory.h264.encoder_name.clone(),
        hevc_probe_error: inventory.hevc.error.clone(),
        h264_probe_error: inventory.h264.error.clone(),
    }
}

#[derive(Debug, Clone, Default)]
pub struct VideoDecodeRuntimeSupport {
    pub adapter_name: String,
    pub has_hevc_hardware_decoder: bool,
    pub has_h264_hardware_decoder: bool,
    pub hevc_decoder_name: String,
    pub h264_decoder_name: String,
}

impl VideoDecodeRuntimeSupport {
    pub fn any_hardware_decoder(&self) -> bool {
        self.has_hevc_hardware_decoder || self.has_h264_hardware_decoder
    }
}

#[cfg(windows)]
pub fn detect_runtime_decode_support() -> VideoDecodeRuntimeSupport {
    let inventory = host_windows::decode::mf::probe_hardware_decoders();
    VideoDecodeRuntimeSupport {
        adapter_name: inventory.adapter_name.clone(),
        has_hevc_hardware_decoder: inventory.hevc.available,
        has_h264_hardware_decoder: inventory.h264.available,
        hevc_decoder_name: inventory.hevc.decoder_name.clone(),
        h264_decoder_name: inventory.h264.decoder_name.clone(),
    }
}

#[cfg(not(windows))]
pub fn detect_runtime_decode_support() -> VideoDecodeRuntimeSupport {
    VideoDecodeRuntimeSupport::default()
}

#[cfg(not(windows))]
pub fn detect_runtime_video_support() -> VideoRuntimeSupport {
    VideoRuntimeSupport::default()
}

pub fn prepare_video_session(intent: &SessionIntent) -> Result<PreparedVideoSession, String> {
    let video = intent.video.clone().unwrap_or_default();
    let support = detect_runtime_video_support();
    let codec_candidates = negotiate_hardware_codec_candidates(&support, &video)?;
    let selected_codec = codec_candidates[0];
    let encoder_name = match selected_codec {
        VideoCodec::Hevc => support.hevc_encoder_name.clone(),
        VideoCodec::H264 => support.h264_encoder_name.clone(),
        _ => String::new(),
    };

    let width = non_zero_or(video.width, DEFAULT_VIDEO_WIDTH);
    let height = non_zero_or(video.height, DEFAULT_VIDEO_HEIGHT);
    let fps = non_zero_or(video.fps, DEFAULT_VIDEO_FPS);
    let bitrate_kbps = non_zero_or(video.bitrate_kbps, DEFAULT_VIDEO_BITRATE_KBPS);
    if width < 16
        || height < 16
        || width > 3840
        || height > 2160
        || width % 2 != 0
        || height % 2 != 0
        || fps > 120
        || bitrate_kbps > 50_000
    {
        return Err(
            "Requested video dimensions, frame rate or bitrate are unsupported.".to_string(),
        );
    }

    Ok(PreparedVideoSession {
        spec: VideoSessionSpec {
            codec: selected_codec as i32,
            width,
            height,
            fps,
            bitrate_kbps,
            host_encoder: CodecImplementation::Hardware as i32,
            controller_decoder: CodecImplementation::Hardware as i32,
        },
        codec_candidates,
        encoder_name,
        frame_source_label: "dxgi-primary".to_string(),
    })
}

#[cfg(windows)]
pub fn spawn_video_streaming_loop(
    sessions: SharedSessionRegistry,
    video_streams: SharedVideoStreamState,
    session_id: String,
    spec: VideoSessionSpec,
    codec_candidates: Vec<VideoCodec>,
) -> Result<Receiver<Result<StreamingStartupResult, String>>, String> {
    use host_contracts::common::VideoCodec as ContractCodec;
    use host_windows::cap::dxgi::{
        D3D11VideoConverter, DxgiCaptureError, DxgiCaptureOutcome, DxgiDuplicator, GpuDeviceContext,
    };
    use host_windows::encode::mf::{
        ComApartment, HardwareEncoderRequest, MfHardwareEncoder,
    };

    let (startup_tx, startup_rx) = mpsc::sync_channel(1);
    if let Ok(mut stream_state) = video_streams.lock() {
        stream_state.begin_session(session_id.clone());
    }

    let initial_spec = spec;
    let candidates: Vec<ContractCodec> = codec_candidates
        .into_iter()
        .filter_map(proto_to_contract_codec)
        .collect();

    thread::Builder::new()
        .name("akadesk-video-gpu".to_string())
        .spawn(move || {
            let fail_startup = |err: String, startup_sent: bool| {
                if let Ok(mut registry) = sessions.lock() {
                    let _ = registry.mark_failed(&session_id);
                }
                if let Ok(mut stream_state) = video_streams.lock() {
                    stream_state.record_error(&session_id, err.clone());
                    stream_state.finish_session(&session_id);
                }
                if !startup_sent {
                    let _ = startup_tx.send(Err(err));
                }
            };

            let _com = match ComApartment::mta() {
                Ok(com) => com,
                Err(err) => {
                    fail_startup(err, false);
                    return;
                }
            };

            let gpu = match GpuDeviceContext::for_hardware_adapter() {
                Ok(gpu) => gpu,
                Err(err) => {
                    fail_startup(format!("{HW_ENCODER_UNAVAILABLE}: {err}"), false);
                    return;
                }
            };

            let mut duplicator = match DxgiDuplicator::open_primary(gpu.clone()) {
                Ok(dup) => dup,
                Err(err) => {
                    fail_startup(format!("DXGI desktop duplication failed: {err}"), false);
                    return;
                }
            };

            let mut active_spec = initial_spec;
            let mut active_width = non_zero_or(active_spec.width, DEFAULT_VIDEO_WIDTH);
            let mut active_height = non_zero_or(active_spec.height, DEFAULT_VIDEO_HEIGHT);
            let mut active_fps = non_zero_or(active_spec.fps, DEFAULT_VIDEO_FPS);
            let mut active_bitrate =
                non_zero_or(active_spec.bitrate_kbps, DEFAULT_VIDEO_BITRATE_KBPS);

            let open_encoder_with_fallback = |w: u32, h: u32, fps: u32, kbps: u32, order: &[ContractCodec]| {
                let mut errors = Vec::new();
                for &codec in order {
                    let req = HardwareEncoderRequest {
                        codec,
                        width: w,
                        height: h,
                        fps,
                        bitrate_kbps: kbps,
                    };
                    match MfHardwareEncoder::new_on_device(&gpu, &req) {
                        Ok(enc) => return Ok(enc),
                        Err(err) => errors.push(format!("{codec:?}: {err}")),
                    }
                }
                Err(format!(
                    "{HW_ENCODER_UNAVAILABLE}: failed to open hardware encoder ({})",
                    errors.join(" | ")
                ))
            };

            let mut encoder = match open_encoder_with_fallback(
                active_width,
                active_height,
                active_fps,
                active_bitrate,
                &candidates,
            ) {
                Ok(enc) => enc,
                Err(err) => {
                    fail_startup(err, false);
                    return;
                }
            };

            let mut converter = match D3D11VideoConverter::new(
                gpu.clone(),
                duplicator.width,
                duplicator.height,
                active_width,
                active_height,
                active_fps,
            ) {
                Ok(conv) => conv,
                Err(err) => {
                    fail_startup(format!("D3D11 Video Processor init failed: {err}"), false);
                    return;
                }
            };

            let update_session_codec = |codec: ContractCodec, enc_name: &str| {
                let proto_codec = contract_to_proto_codec(codec);
                if let Ok(mut registry) = sessions.lock() {
                    if let Some(active) = registry
                        .active
                        .as_mut()
                        .filter(|s| s.session_id.0 == session_id)
                    {
                        if let Some(video) = active.video.as_mut() {
                            video.codec = proto_codec as i32;
                            video.host_encoder = CodecImplementation::Hardware as i32;
                        }
                    }
                }
                if let Ok(mut stream_state) = video_streams.lock() {
                    stream_state.set_encoder_info(
                        &session_id,
                        codec_label(proto_codec),
                        enc_name.to_string(),
                    );
                }
            };
            update_session_codec(encoder.codec(), encoder.encoder_name());

            let mut frame_interval = Duration::from_micros(1_000_000 / active_fps.max(1) as u64);
            let mut startup_sent = false;
            let mut force_frame = true;
            let mut last_encoded_at: Option<Instant> = None;
            let mut consecutive_errors = 0usize;
            let origin = Instant::now();
            let origin_ms = now_ms();

            loop {
                let loop_started = Instant::now();
                let keep_running = sessions
                    .lock()
                    .map(|registry| registry.should_keep_running(&session_id))
                    .unwrap_or(false);
                if !keep_running {
                    if !startup_sent {
                        let _ = startup_tx.send(Err(
                            "video session stopped before the streaming loop produced its first frame."
                                .to_string(),
                        ));
                    }
                    break;
                }

                // Apply dynamic resolution/fps/bitrate reconfiguration on the GPU thread.
                let pending = sessions.lock().ok().and_then(|registry| {
                    registry
                        .active
                        .as_ref()
                        .filter(|s| s.session_id.0 == session_id)
                        .and_then(|s| s.requested_video.clone())
                });
                if let Some(mut next) = pending {
                    let nw = non_zero_or(next.width, active_width);
                    let nh = non_zero_or(next.height, active_height);
                    let nfps = non_zero_or(next.fps, active_fps);
                    let nkbps = non_zero_or(next.bitrate_kbps, active_bitrate);
                    let mut order = vec![encoder.codec()];
                    for &c in &candidates {
                        if !order.contains(&c) {
                            order.push(c);
                        }
                    }
                    match open_encoder_with_fallback(nw, nh, nfps, nkbps, &order) {
                        Ok(mut replacement) => match D3D11VideoConverter::new(
                            gpu.clone(),
                            duplicator.width,
                            duplicator.height,
                            nw,
                            nh,
                            nfps,
                        ) {
                            Ok(new_conv) => {
                                replacement.request_keyframe();
                                let new_codec = contract_to_proto_codec(replacement.codec());
                                next.codec = new_codec as i32;
                                next.host_encoder = CodecImplementation::Hardware as i32;
                                let enc_name = replacement.encoder_name().to_string();
                                encoder = replacement;
                                converter = new_conv;
                                active_width = nw;
                                active_height = nh;
                                active_fps = nfps;
                                active_bitrate = nkbps;
                                active_spec = next.clone();
                                frame_interval =
                                    Duration::from_micros(1_000_000 / active_fps.max(1) as u64);
                                force_frame = true;
                                if let Ok(mut stream_state) = video_streams.lock() {
                                    stream_state.set_encoder_info(
                                        &session_id,
                                        codec_label(new_codec),
                                        enc_name,
                                    );
                                }
                                if let Ok(mut registry) = sessions.lock() {
                                    if let Some(active) = registry
                                        .active
                                        .as_mut()
                                        .filter(|s| s.session_id.0 == session_id)
                                    {
                                        active.video = Some(active_spec.clone());
                                        active.requested_video = None;
                                        active.video_change_error.clear();
                                    }
                                }
                            }
                            Err(err) => {
                                if let Ok(mut registry) = sessions.lock() {
                                    if let Some(active) = registry
                                        .active
                                        .as_mut()
                                        .filter(|s| s.session_id.0 == session_id)
                                    {
                                        active.requested_video = None;
                                        active.video_change_error = err;
                                    }
                                }
                            }
                        },
                        Err(err) => {
                            if let Ok(mut registry) = sessions.lock() {
                                if let Some(active) = registry
                                    .active
                                    .as_mut()
                                    .filter(|s| s.session_id.0 == session_id)
                                {
                                    active.requested_video = None;
                                    active.video_change_error = err;
                                }
                            }
                        }
                    }
                }

                if let Ok(mut stream_state) = video_streams.lock() {
                    if let Some(target_kbps) = stream_state.take_bwe_bitrate_kbps(&session_id) {
                        if encoder.set_bitrate_kbps(target_kbps) {
                            active_bitrate = target_kbps;
                        }
                    }
                    if stream_state.take_keyframe_request(&session_id) {
                        encoder.request_keyframe();
                        force_frame = true;
                    }
                }

                let wait_ms = frame_interval.as_millis().clamp(1, 50) as u32;
                let source_texture = match duplicator.acquire_next_frame(wait_ms) {
                    Ok(DxgiCaptureOutcome::Frame {
                        texture,
                        width,
                        height,
                    }) => Some((texture, width, height)),
                    Ok(DxgiCaptureOutcome::Unchanged) => {
                        let keepalive_due = last_encoded_at
                            .map(|t| t.elapsed() >= IDLE_KEEPALIVE_INTERVAL)
                            .unwrap_or(true);
                        if force_frame || keepalive_due {
                            duplicator
                                .last_frame()
                                .map(|tex| (tex, duplicator.width, duplicator.height))
                        } else {
                            None
                        }
                    }
                    Err(DxgiCaptureError::AccessLost(msg)) => {
                        if let Ok(mut stream_state) = video_streams.lock() {
                            stream_state.record_error(&session_id, msg);
                        }
                        match DxgiDuplicator::open_primary(gpu.clone()) {
                            Ok(new_dup) => {
                                duplicator = new_dup;
                                encoder.request_keyframe();
                                force_frame = true;
                            }
                            Err(err) => {
                                consecutive_errors += 1;
                                if consecutive_errors >= MAX_CONSECUTIVE_RUNTIME_FRAME_ERRORS {
                                    fail_startup(err, startup_sent);
                                    break;
                                }
                            }
                        }
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    Err(DxgiCaptureError::Failed(err)) => {
                        consecutive_errors += 1;
                        if let Ok(mut stream_state) = video_streams.lock() {
                            stream_state.record_error(&session_id, err.clone());
                        }
                        if !startup_sent || consecutive_errors >= MAX_CONSECUTIVE_RUNTIME_FRAME_ERRORS
                        {
                            fail_startup(err, startup_sent);
                            break;
                        }
                        thread::sleep(frame_interval);
                        continue;
                    }
                };

                let Some((bgra_tex, src_w, src_h)) = source_texture else {
                    thread::sleep(frame_interval.saturating_sub(loop_started.elapsed()));
                    continue;
                };

                let elapsed = origin.elapsed();
                let captured_ms = origin_ms + elapsed.as_millis() as i64;
                let pts_100ns = (elapsed.as_nanos() / 100) as i64;

                let nv12_tex = match converter.convert_bgra_to_nv12(&bgra_tex, src_w, src_h) {
                    Ok(tex) => tex,
                    Err(err) => {
                        consecutive_errors += 1;
                        if let Ok(mut stream_state) = video_streams.lock() {
                            stream_state.record_error(&session_id, err.clone());
                        }
                        if !startup_sent || consecutive_errors >= MAX_CONSECUTIVE_RUNTIME_FRAME_ERRORS
                        {
                            fail_startup(err, startup_sent);
                            break;
                        }
                        continue;
                    }
                };

                match encoder.encode_nv12_texture(&nv12_tex, pts_100ns, force_frame) {
                    Ok(None) => {
                        // Async MFT is still priming its pipeline; keep feeding frames without error.
                        last_encoded_at = Some(Instant::now());
                        force_frame = false;
                    }
                    Ok(Some(encoded)) => {
                        consecutive_errors = 0;
                        force_frame = false;
                        last_encoded_at = Some(Instant::now());
                        let proto_codec = contract_to_proto_codec(encoded.codec);
                        if let Ok(mut stream_state) = video_streams.lock() {
                            stream_state.push_packet(EncodedVideoPacket {
                                session_id: session_id.clone(),
                                codec: proto_codec,
                                bytes: encoded.bytes,
                                packet_len: encoded.packet_len,
                                is_keyframe: encoded.is_keyframe,
                                frame_source_label: "dxgi-primary".to_string(),
                                created_at_ms: captured_ms,
                            });
                        }
                        if !startup_sent {
                            let snapshot = sessions
                                .lock()
                                .ok()
                                .and_then(|registry| {
                                    registry.active_snapshot_for_controller(
                                        &registry.active.as_ref()?.controller_device_id,
                                    )
                                })
                                .filter(|snapshot| snapshot.session_id == session_id);
                            match snapshot {
                                Some(snapshot) => {
                                    let _ = startup_tx.send(Ok(StreamingStartupResult {
                                        snapshot,
                                        first_packet_len: encoded.packet_len,
                                        first_frame_source_label: "dxgi-primary".to_string(),
                                        codec: proto_codec,
                                        encoder_name: encoder.encoder_name().to_string(),
                                    }));
                                    startup_sent = true;
                                }
                                None => {
                                    let _ = startup_tx.send(Err(
                                        "video session disappeared before streaming state could be recorded."
                                            .to_string(),
                                    ));
                                    break;
                                }
                            }
                        } else if let Ok(mut registry) = sessions.lock() {
                            if !registry.touch_active(&session_id) {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    Err(err) => {
                        // If HEVC fails at runtime during startup, automatically fall back to H.264 HW.
                        if !startup_sent
                            && encoder.codec() == ContractCodec::Hevc
                            && candidates.contains(&ContractCodec::H264)
                        {
                            if let Ok(h264_enc) = open_encoder_with_fallback(
                                active_width,
                                active_height,
                                active_fps,
                                active_bitrate,
                                &[ContractCodec::H264],
                            ) {
                                encoder = h264_enc;
                                update_session_codec(encoder.codec(), encoder.encoder_name());
                                force_frame = true;
                                continue;
                            }
                        }
                        consecutive_errors += 1;
                        if let Ok(mut stream_state) = video_streams.lock() {
                            stream_state.record_error(
                                &session_id,
                                format!(
                                    "hardware encode failed ({}/{}): {}",
                                    consecutive_errors, MAX_CONSECUTIVE_RUNTIME_FRAME_ERRORS, err
                                ),
                            );
                        }
                        if !startup_sent
                            || consecutive_errors >= MAX_CONSECUTIVE_RUNTIME_FRAME_ERRORS
                        {
                            fail_startup(err, startup_sent);
                            break;
                        }
                        encoder.request_keyframe();
                        force_frame = true;
                    }
                }

                thread::sleep(frame_interval.saturating_sub(loop_started.elapsed()));
            }
            if let Ok(mut stream_state) = video_streams.lock() {
                stream_state.finish_session(&session_id);
            }
        })
        .map_err(|e| format!("failed to spawn video streaming thread: {e}"))?;

    Ok(startup_rx)
}

#[cfg(not(windows))]
pub fn spawn_video_streaming_loop(
    _: SharedSessionRegistry,
    _: SharedVideoStreamState,
    _: String,
    _: VideoSessionSpec,
    _: Vec<VideoCodec>,
) -> Result<Receiver<Result<StreamingStartupResult, String>>, String> {
    Err("Video streaming loop is only wired for the Windows host runtime.".to_string())
}

pub fn codec_label(codec: VideoCodec) -> String {
    match codec {
        VideoCodec::Hevc => "HEVC".to_string(),
        VideoCodec::H264 => "H.264".to_string(),
        _ => "UNKNOWN".to_string(),
    }
}

fn proto_to_contract_codec(codec: VideoCodec) -> Option<host_contracts::common::VideoCodec> {
    match codec {
        VideoCodec::Hevc => Some(host_contracts::common::VideoCodec::Hevc),
        VideoCodec::H264 => Some(host_contracts::common::VideoCodec::H264),
        _ => None,
    }
}

fn contract_to_proto_codec(codec: host_contracts::common::VideoCodec) -> VideoCodec {
    match codec {
        host_contracts::common::VideoCodec::Hevc => VideoCodec::Hevc,
        host_contracts::common::VideoCodec::H264 => VideoCodec::H264,
        _ => VideoCodec::Unspecified,
    }
}

fn non_zero_or(value: u32, fallback: u32) -> u32 {
    if value == 0 {
        fallback
    } else {
        value
    }
}

impl VideoStreamState {
    pub fn set_diagnostics(&mut self, diagnostics: crate::diagnostics::SharedDiagnosticBuffer) {
        self.diagnostics = Some(diagnostics);
    }

    pub fn begin_session(&mut self, session_id: String) {
        if self.active_session_id.as_deref() == Some(session_id.as_str()) {
            self.snapshot.updated_at_ms = now_ms();
            return;
        }
        self.active_session_id = Some(session_id.clone());
        self.recent_packets.clear();
        self.subscribers.clear();
        self.keyframe_requested = false;
        self.pending_bitrate_kbps = None;
        self.configured_bitrate_kbps = 0;
        self.snapshot = VideoStreamSnapshot {
            session_id,
            updated_at_ms: now_ms(),
            ..VideoStreamSnapshot::default()
        };
    }

    pub fn set_configured_bitrate_kbps(&mut self, session_id: &str, bitrate_kbps: u32) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.configured_bitrate_kbps = bitrate_kbps;
    }

    pub fn set_bwe_bitrate_kbps(&mut self, session_id: &str, bitrate_kbps: u32) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.pending_bitrate_kbps = Some(bitrate_kbps);
    }

    pub fn take_bwe_bitrate_kbps(&mut self, session_id: &str) -> Option<u32> {
        if self.active_session_id.as_deref() != Some(session_id) {
            return None;
        }
        self.pending_bitrate_kbps.take()
    }

    pub fn set_encoder_info(&mut self, session_id: &str, codec_label: String, encoder_name: String) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.snapshot.codec_label = codec_label;
        self.snapshot.encoder_name = encoder_name;
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn push_packet(&mut self, packet: EncodedVideoPacket) {
        if self.active_session_id.as_deref() != Some(packet.session_id.as_str()) {
            return;
        }
        if self.recent_packets.len() >= RECENT_PACKET_LIMIT {
            self.recent_packets.pop_front();
        }
        self.snapshot.session_id = packet.session_id.clone();
        self.snapshot.packet_count += 1;
        if packet.is_keyframe {
            self.snapshot.keyframe_count += 1;
        }
        self.snapshot.latest_packet_len = packet.packet_len;
        self.snapshot.latest_frame_source_label = packet.frame_source_label.clone();
        self.snapshot.codec_label = codec_label(packet.codec);
        if !self.snapshot.latest_error.is_empty() {
            if let Some(diagnostics) = &self.diagnostics {
                if let Ok(mut d) = diagnostics.lock() {
                    d.health(
                        Some(&packet.session_id),
                        "video",
                        true,
                        "MEDIA_STREAM_RECOVERED",
                    );
                }
            }
        }
        self.snapshot.latest_error.clear();
        self.snapshot.updated_at_ms = packet.created_at_ms;
        self.recent_packets.push_back(packet.clone());
        let mut needs_keyframe = false;
        self.subscribers.retain_mut(|subscriber| {
            if subscriber.waiting_for_keyframe && !packet.is_keyframe {
                return true;
            }
            match subscriber.sender.try_send(packet.clone()) {
                Ok(()) => {
                    subscriber.waiting_for_keyframe = false;
                    true
                }
                Err(TrySendError::Full(_)) => {
                    subscriber.waiting_for_keyframe = true;
                    needs_keyframe = true;
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        self.keyframe_requested |= needs_keyframe;
    }

    pub fn request_keyframe(&mut self, session_id: &str) -> bool {
        if self.active_session_id.as_deref() != Some(session_id) {
            return false;
        }
        self.keyframe_requested = true;
        self.snapshot.updated_at_ms = now_ms();
        true
    }

    pub fn take_keyframe_request(&mut self, session_id: &str) -> bool {
        if self.active_session_id.as_deref() != Some(session_id) {
            return false;
        }
        let requested = self.keyframe_requested;
        self.keyframe_requested = false;
        requested
    }

    pub fn record_error(&mut self, session_id: &str, error: String) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        if !error.is_empty() && self.snapshot.latest_error != error {
            if let Some(diagnostics) = &self.diagnostics {
                if let Ok(mut d) = diagnostics.lock() {
                    d.health(Some(session_id), "video", false, "MEDIA_STREAM_FAILED");
                }
            }
        } else if error.is_empty() && !self.snapshot.latest_error.is_empty() {
            if let Some(diagnostics) = &self.diagnostics {
                if let Ok(mut d) = diagnostics.lock() {
                    d.health(Some(session_id), "video", true, "MEDIA_STREAM_RECOVERED");
                }
            }
        }
        self.snapshot.latest_error = error;
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn finish_session(&mut self, session_id: &str) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.active_session_id = None;
        self.keyframe_requested = false;
        self.subscribers.clear();
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn snapshot(&self) -> VideoStreamSnapshot {
        self.snapshot.clone()
    }

    pub fn recent_packets(&self) -> Vec<EncodedVideoPacket> {
        self.recent_packets.iter().cloned().collect()
    }

    pub fn latest_decodable_window_packets(&self) -> Vec<EncodedVideoPacket> {
        let packets = self.recent_packets.iter().cloned().collect::<Vec<_>>();
        let Some(latest_keyframe_index) = packets.iter().rposition(|packet| packet.is_keyframe)
        else {
            return packets;
        };
        packets.into_iter().skip(latest_keyframe_index).collect()
    }

    pub fn subscribe_packets(&mut self, session_id: &str) -> Option<Receiver<EncodedVideoPacket>> {
        if self.active_session_id.as_deref() != Some(session_id) {
            return None;
        }
        let (sender, receiver) = mpsc::sync_channel(RECENT_PACKET_LIMIT);
        for packet in self.latest_decodable_window_packets() {
            if sender.send(packet.clone()).is_err() {
                return None;
            }
        }
        self.subscribers.push(PacketSubscriber {
            sender,
            waiting_for_keyframe: false,
        });
        Some(receiver)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both_hw() -> VideoRuntimeSupport {
        VideoRuntimeSupport {
            adapter_name: "Test GPU".into(),
            has_hevc_hardware_encoder: true,
            has_h264_hardware_encoder: true,
            hevc_encoder_name: "HEVC HW".into(),
            h264_encoder_name: "H264 HW".into(),
            ..Default::default()
        }
    }

    #[test]
    fn negotiates_hevc_first_then_falls_back_to_h264_with_no_software_fallback() {
        let pref = VideoPreference::default();
        assert_eq!(
            negotiate_hardware_codec_candidates(&both_hw(), &pref).unwrap(),
            vec![VideoCodec::Hevc, VideoCodec::H264]
        );

        let h264_only_host = VideoRuntimeSupport {
            has_hevc_hardware_encoder: false,
            ..both_hw()
        };
        assert_eq!(
            negotiate_hardware_codec_candidates(&h264_only_host, &pref).unwrap(),
            vec![VideoCodec::H264]
        );

        let h264_only_ctrl = VideoPreference {
            supported_hardware_decode_codecs: vec![VideoCodec::H264 as i32],
            ..Default::default()
        };
        assert_eq!(
            negotiate_hardware_codec_candidates(&both_hw(), &h264_only_ctrl).unwrap(),
            vec![VideoCodec::H264]
        );

        let no_hw_host = VideoRuntimeSupport::default();
        let err = negotiate_hardware_codec_candidates(&no_hw_host, &pref).unwrap_err();
        assert!(err.starts_with(HW_ENCODER_UNAVAILABLE));

        let vp9_req = VideoPreference {
            codec: VideoCodec::Vp9 as i32,
            ..Default::default()
        };
        assert!(negotiate_hardware_codec_candidates(&both_hw(), &vp9_req)
            .unwrap_err()
            .starts_with(HW_ENCODER_UNAVAILABLE));
    }

    #[test]
    fn slow_receiver_has_bounded_queue_and_resumes_at_a_keyframe() {
        let mut state = VideoStreamState::default();
        state.begin_session("session".into());
        let receiver = state.subscribe_packets("session").unwrap();
        let packet = |keyframe| EncodedVideoPacket {
            session_id: "session".into(),
            codec: VideoCodec::Hevc,
            bytes: vec![1],
            packet_len: 1,
            is_keyframe: keyframe,
            frame_source_label: "test".into(),
            created_at_ms: 1,
        };
        for _ in 0..(RECENT_PACKET_LIMIT + 5) {
            state.push_packet(packet(false));
        }
        assert!(state.take_keyframe_request("session"));
        assert_eq!(receiver.try_iter().count(), RECENT_PACKET_LIMIT);
        state.push_packet(packet(false));
        assert!(receiver.try_recv().is_err());
        state.push_packet(packet(true));
        assert!(receiver.try_recv().unwrap().is_keyframe);
        state.push_packet(packet(false));
        assert!(!receiver.try_recv().unwrap().is_keyframe);
    }
}
