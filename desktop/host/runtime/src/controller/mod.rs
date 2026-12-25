use crate::diagnostics::SharedDiagnosticBuffer;
use crate::events::SharedStateSignal;
use crate::generated::v1::{
    input_event::Payload as InputPayload, AudioCodec, AudioPreference, ControlEnvelope,
    ControlHello, ControlHelloAck, ControlMessageKind, DeviceSnapshotResponse, GetDeviceSnapshot,
    HeartbeatPing, IceCandidate, InputEvent, KeyAction, KeyEvent, PairingChallenge,
    PairingConfirm, PairingRequest, PairingResult, PointerButton, PointerEvent,
    RelativePointerEvent, ReleaseInputEvent, ScrollEvent, SessionClosedEvent, SessionIntent,
    StartSessionAccepted, StartSessionRejected, StartSessionRequest, VideoCodec, VideoPreference,
    WebRtcAnswer, WebRtcOffer,
};
use crate::pairing::now_ms;
use crate::transport::rtp_video::{
    encode_keyframe_request, ReceiverFeedback, RtpVideoDepacketizer, VIDEO_CHANNEL_LABEL,
};
use bytes::Bytes;
use host_ipc::types::{
    ControllerSessionChanged, ControllerSessionSnapshot, StartControllerSessionRequest,
    StopSessionRequest,
};
use prost::Message as ProstMessage;
use std::collections::BTreeMap;
use std::io;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{client::connect, Message as WsMessage, WebSocket};
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_OPUS};
use webrtc::api::APIBuilder;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;

const DEFAULT_CONTROL_PORT: u32 = 46661;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const FEEDBACK_INTERVAL: Duration = Duration::from_millis(250);
const PLI_THROTTLE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct ControllerSessionOptions {
    pub open_window: bool,
    pub render_audio: bool,
}

impl Default for ControllerSessionOptions {
    fn default() -> Self {
        Self {
            open_window: true,
            render_audio: true,
        }
    }
}

#[derive(Debug, Default)]
struct ControllerPairingStore {
    path: PathBuf,
    tokens: BTreeMap<String, String>,
}

impl ControllerPairingStore {
    fn load(base_dir: &Path) -> Self {
        let path = base_dir.join("controller_pairings.json");
        let tokens = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<BTreeMap<String, String>>(&s).ok())
            .unwrap_or_default();
        Self { path, tokens }
    }

    fn get(&self, host_device_id: &str) -> Option<String> {
        self.tokens.get(host_device_id).cloned()
    }

    fn save(&mut self, host_device_id: String, token: String) {
        if host_device_id.is_empty() || token.is_empty() {
            return;
        }
        self.tokens.insert(host_device_id, token);
        if let Ok(json) = serde_json::to_vec_pretty(&self.tokens) {
            let _ = host_ipc::storage::atomic_write(&self.path, &json);
        }
    }
}

struct ActiveControllerHandle {
    session_id: String,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

#[derive(Debug)]
pub struct ControllerSessionManager {
    controller_device_id: String,
    controller_display_name: String,
    pairings: Arc<Mutex<ControllerPairingStore>>,
    diagnostics: SharedDiagnosticBuffer,
    state_signal: SharedStateSignal,
    active: Mutex<Option<ActiveControllerHandle>>,
    snapshot: Arc<Mutex<Option<ControllerSessionSnapshot>>>,
}

impl std::fmt::Debug for ActiveControllerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveControllerHandle")
            .field("session_id", &self.session_id)
            .finish()
    }
}

impl ControllerSessionManager {
    pub fn new(
        base_dir: &Path,
        controller_device_id: String,
        controller_display_name: String,
        diagnostics: SharedDiagnosticBuffer,
        state_signal: SharedStateSignal,
    ) -> Self {
        Self {
            controller_device_id,
            controller_display_name,
            pairings: Arc::new(Mutex::new(ControllerPairingStore::load(base_dir))),
            diagnostics,
            state_signal,
            active: Mutex::new(None),
            snapshot: Arc::new(Mutex::new(None)),
        }
    }

    pub fn snapshot(&self) -> Option<ControllerSessionSnapshot> {
        self.snapshot.lock().ok().and_then(|s| s.clone())
    }

    pub fn changed_event(&self) -> ControllerSessionChanged {
        ControllerSessionChanged {
            session: self.snapshot(),
        }
    }

    pub fn start_session(
        &self,
        request: StartControllerSessionRequest,
    ) -> Result<ControllerSessionSnapshot, String> {
        self.start_session_with_options(request, ControllerSessionOptions::default())
    }

    pub fn start_session_with_options(
        &self,
        request: StartControllerSessionRequest,
        options: ControllerSessionOptions,
    ) -> Result<ControllerSessionSnapshot, String> {
        self.reap_finished();
        let host_address = request.host_address.trim().to_string();
        if host_address.is_empty() {
            return Err("请输入目标电脑地址或从局域网列表选择".to_string());
        }
        let control_port = if request.control_port == 0 {
            DEFAULT_CONTROL_PORT
        } else {
            request.control_port
        };
        let requested_codec = parse_requested_codec(&request.requested_codec)?;
        let hw_decode_filter = resolve_hardware_decode_filter(requested_codec)?;

        let mut active_guard = self
            .active
            .lock()
            .map_err(|_| "Controller state lock poisoned".to_string())?;
        if active_guard.is_some() {
            return Err("已有正在进行的远控窗口，请先断开".to_string());
        }

        let session_id = format!("ctrl-{}", crate::pairing::generate_pair_token());
        let now = now_ms();
        let initial = ControllerSessionSnapshot {
            session_id: session_id.clone(),
            state_label: "CONNECTING".to_string(),
            host_device_id: request.host_device_id.clone(),
            peer_name: if request.host_device_id.is_empty() {
                host_address.clone()
            } else {
                request.host_device_id.clone()
            },
            host_address: host_address.clone(),
            control_port,
            codec_label: String::new(),
            decoder_name: String::new(),
            width: 0,
            height: 0,
            fps: 0,
            frames_decoded: 0,
            packets_received: 0,
            packets_lost: 0,
            jitter_ms: 0.0,
            bitrate_kbps: 2_500,
            muted: false,
            relative_mouse: false,
            latest_error: String::new(),
            started_at_ms: now,
            updated_at_ms: now,
        };
        if let Ok(mut snap) = self.snapshot.lock() {
            *snap = Some(initial.clone());
        }
        if let Ok(mut d) = self.diagnostics.lock() {
            d.record("info", "CONTROLLER_SESSION_STARTED", Some(&session_id));
        }
        self.state_signal.notify();

        let stop = Arc::new(AtomicBool::new(false));
        let ctx = WorkerCtx {
            session_id: session_id.clone(),
            host_address,
            control_port,
            host_device_id: request.host_device_id,
            access_code: request.access_code,
            requested_codec,
            hw_decode_filter,
            controller_device_id: self.controller_device_id.clone(),
            controller_display_name: self.controller_display_name.clone(),
            pairings: Arc::clone(&self.pairings),
            diagnostics: Arc::clone(&self.diagnostics),
            state_signal: Arc::clone(&self.state_signal),
            snapshot: Arc::clone(&self.snapshot),
            stop: Arc::clone(&stop),
            options,
        };
        let worker = thread::Builder::new()
            .name(format!("akadesk-ctrl-{session_id}"))
            .spawn(move || {
                run_controller_worker(ctx);
            })
            .map_err(|e| format!("Failed to spawn controller worker: {e}"))?;
        *active_guard = Some(ActiveControllerHandle {
            session_id,
            stop,
            worker: Some(worker),
        });
        Ok(initial)
    }

    pub fn stop_session(&self, session_id: &str) -> bool {
        let handle = match self.active.lock() {
            Ok(mut guard) => {
                let matches = guard.as_ref().is_some_and(|h| {
                    session_id.is_empty() || h.session_id == session_id
                });
                if matches {
                    guard.take()
                } else {
                    None
                }
            }
            Err(_) => None,
        };
        if let Some(mut handle) = handle {
            handle.stop.store(true, Ordering::Release);
            if let Some(worker) = handle.worker.take() {
                let _ = worker.join();
            }
            return true;
        }
        false
    }

    pub fn reap_finished(&self) {
        let finished = match self.active.lock() {
            Ok(mut guard) => {
                if guard
                    .as_ref()
                    .and_then(|h| h.worker.as_ref())
                    .is_some_and(|w| w.is_finished())
                {
                    guard.take()
                } else {
                    None
                }
            }
            Err(_) => None,
        };
        if let Some(mut handle) = finished {
            if let Some(worker) = handle.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

impl Drop for ControllerSessionManager {
    fn drop(&mut self) {
        self.stop_session("");
    }
}

fn parse_requested_codec(raw: &str) -> Result<VideoCodec, String> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "" | "AUTO" | "HEVC" | "H265" => Ok(VideoCodec::Unspecified),
        "H264" | "AVC" | "H.264" => Ok(VideoCodec::H264),
        other => Err(format!("不支持的视频编码偏好: {other}")),
    }
}

#[cfg(windows)]
fn resolve_hardware_decode_filter(requested: VideoCodec) -> Result<Vec<i32>, String> {
    let inv = host_windows::decode::mf::probe_hardware_decoders();
    let mut out = Vec::new();
    if requested != VideoCodec::H264 && inv.hevc.available {
        out.push(VideoCodec::Hevc as i32);
    }
    if inv.h264.available {
        out.push(VideoCodec::H264 as i32);
    }
    if out.is_empty() {
        return Err(format!(
            "HW_DECODER_UNAVAILABLE: 本机无可用的 HEVC/H.264 D3D11 硬件解码器 (hevc={}, h264={})",
            inv.hevc.error, inv.h264.error
        ));
    }
    Ok(out)
}

#[cfg(not(windows))]
fn resolve_hardware_decode_filter(_requested: VideoCodec) -> Result<Vec<i32>, String> {
    Err("HW_DECODER_UNAVAILABLE: 原生硬解主控仅在 Windows 可用".to_string())
}

struct WorkerCtx {
    session_id: String,
    host_address: String,
    control_port: u32,
    host_device_id: String,
    access_code: String,
    requested_codec: VideoCodec,
    hw_decode_filter: Vec<i32>,
    controller_device_id: String,
    controller_display_name: String,
    pairings: Arc<Mutex<ControllerPairingStore>>,
    diagnostics: SharedDiagnosticBuffer,
    state_signal: SharedStateSignal,
    snapshot: Arc<Mutex<Option<ControllerSessionSnapshot>>>,
    stop: Arc<AtomicBool>,
    options: ControllerSessionOptions,
}

impl WorkerCtx {
    fn update_snapshot(&self, f: impl FnOnce(&mut ControllerSessionSnapshot)) {
        if let Ok(mut guard) = self.snapshot.lock() {
            if let Some(snap) = guard.as_mut() {
                if snap.session_id == self.session_id {
                    f(snap);
                    snap.updated_at_ms = now_ms();
                }
            }
        }
        self.state_signal.notify();
    }
}

fn run_controller_worker(ctx: WorkerCtx) {
    let result = run_controller_inner(&ctx);
    match result {
        Ok(()) => {
            ctx.update_snapshot(|s| {
                s.state_label = "CLOSED".to_string();
            });
            if let Ok(mut d) = ctx.diagnostics.lock() {
                d.record("info", "CONTROLLER_SESSION_CLOSED", Some(&ctx.session_id));
            }
        }
        Err(err) => {
            ctx.update_snapshot(|s| {
                s.state_label = "FAILED".to_string();
                s.latest_error = err.clone();
            });
            if let Ok(mut d) = ctx.diagnostics.lock() {
                d.push("error", "CONTROLLER_SESSION_FAILED", err);
            }
        }
    }
}

fn run_controller_inner(ctx: &WorkerCtx) -> Result<(), String> {
    let url = format!("ws://{}:{}", ctx.host_address, ctx.control_port);
    let (mut ws, _) = connect(&url).map_err(|e| format!("无法连接目标电脑 {url}: {e}"))?;
    if let MaybeTlsStream::Plain(stream) = ws.get_mut() {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    }
    let mut seq = 0u64;
    let mut next_req = || {
        seq += 1;
        format!("c-{seq}")
    };

    let cached_token = if !ctx.host_device_id.is_empty() {
        ctx.pairings.lock().ok().and_then(|p| p.get(&ctx.host_device_id))
    } else {
        None
    };
    send_control(
        &mut ws,
        &next_req(),
        ControlMessageKind::Request,
        "ControlHello",
        ControlHello {
            request_id: next_req(),
            controller_device_id: ctx.controller_device_id.clone(),
            pair_token: cached_token.unwrap_or_default(),
            version: None,
            supported_features: vec!["route-a-video".to_string()],
        },
    )?;

    let mut host_device_id = ctx.host_device_id.clone();
    let mut host_display_name = host_device_id.clone();
    let mut supports_input = true;
    let mut supports_audio = true;
    let mut remote_session_id = String::new();

    // Handshake: auth / pair -> snapshot -> StartSessionRequest.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut snapshot_sent = false;
    let mut start_sent = false;
    let mut accepted_session = false;
    let mut initial_offer: Option<WebRtcOffer> = None;
    let mut pending_remote_candidates: Vec<IceCandidate> = Vec::new();
    let mut last_ping = Instant::now();

    while !ctx.stop.load(Ordering::Acquire) && (!accepted_session || initial_offer.is_none()) {
        if Instant::now() > deadline {
            return Err("连接握手超时".to_string());
        }
        if last_ping.elapsed() >= HEARTBEAT_INTERVAL {
            let _ = send_control(
                &mut ws,
                &next_req(),
                ControlMessageKind::Request,
                "HeartbeatPing",
                HeartbeatPing {
                    request_id: next_req(),
                    timestamp_ms: now_ms(),
                },
            );
            last_ping = Instant::now();
        }
        let Some(env) = read_control_nonblocking(&mut ws)? else {
            continue;
        };
        match env.r#type.as_str() {
            "ControlHelloAck" => {
                let ack = ControlHelloAck::decode(&env.payload[..]).map_err(decode_err)?;
                if let Some(id) = ack.identity {
                    if !id.device_id.is_empty() {
                        host_device_id = id.device_id;
                    }
                    if !id.display_name.is_empty() {
                        host_display_name = id.display_name;
                    }
                    ctx.update_snapshot(|s| {
                        s.host_device_id = host_device_id.clone();
                        s.peer_name = host_display_name.clone();
                    });
                }
                if ack.accepted {
                    send_control(
                        &mut ws,
                        &next_req(),
                        ControlMessageKind::Request,
                        "GetDeviceSnapshot",
                        GetDeviceSnapshot {
                            request_id: next_req(),
                        },
                    )?;
                    snapshot_sent = true;
                } else {
                    if ctx.access_code.trim().is_empty() {
                        return Err("目标电脑需要验证码才能连接".to_string());
                    }
                    ctx.update_snapshot(|s| s.state_label = "PAIRING".to_string());
                    send_control(
                        &mut ws,
                        &next_req(),
                        ControlMessageKind::Request,
                        "PairingRequest",
                        PairingRequest {
                            request_id: next_req(),
                            controller_device_id: ctx.controller_device_id.clone(),
                            controller_display_name: ctx.controller_display_name.clone(),
                            version: None,
                        },
                    )?;
                }
            }
            "PairingChallenge" => {
                let challenge = PairingChallenge::decode(&env.payload[..]).map_err(decode_err)?;
                send_control(
                    &mut ws,
                    &next_req(),
                    ControlMessageKind::Request,
                    "PairingConfirm",
                    PairingConfirm {
                        request_id: next_req(),
                        challenge_id: challenge.challenge_id,
                        verification_code: ctx.access_code.trim().to_string(),
                    },
                )?;
            }
            "PairingResult" => {
                let result = PairingResult::decode(&env.payload[..]).map_err(decode_err)?;
                if !result.accepted {
                    let msg = result
                        .error
                        .map(|e| e.message)
                        .unwrap_or_else(|| "配对验证被拒绝".to_string());
                    return Err(msg);
                }
                if let Ok(mut store) = ctx.pairings.lock() {
                    store.save(host_device_id.clone(), result.pair_token);
                }
                if !snapshot_sent {
                    send_control(
                        &mut ws,
                        &next_req(),
                        ControlMessageKind::Request,
                        "GetDeviceSnapshot",
                        GetDeviceSnapshot {
                            request_id: next_req(),
                        },
                    )?;
                    snapshot_sent = true;
                }
            }
            "DeviceSnapshotResponse" => {
                let resp = DeviceSnapshotResponse::decode(&env.payload[..]).map_err(decode_err)?;
                if let Some(snap) = resp.snapshot {
                    if let Some(id) = snap.identity {
                        host_device_id = id.device_id;
                        host_display_name = id.display_name;
                    }
                    if let Some(flags) = snap.capability_flags {
                        supports_input = flags.supports_input;
                        supports_audio = flags.supports_audio;
                    }
                    ctx.update_snapshot(|s| {
                        s.host_device_id = host_device_id.clone();
                        s.peer_name = host_display_name.clone();
                    });
                }
                if !start_sent {
                    start_sent = true;
                    remote_session_id = format!("session-{}", crate::pairing::generate_pair_token());
                    ctx.update_snapshot(|s| s.state_label = "NEGOTIATING".to_string());
                    send_control(
                        &mut ws,
                        &next_req(),
                        ControlMessageKind::Request,
                        "StartSessionRequest",
                        StartSessionRequest {
                            intent: Some(SessionIntent {
                                session_id: remote_session_id.clone(),
                                controller_device_id: ctx.controller_device_id.clone(),
                                controlled_device_id: host_device_id.clone(),
                                target_display_id: String::new(),
                                enable_input: supports_input,
                                video: Some(VideoPreference {
                                    codec: ctx.requested_codec as i32,
                                    width: 1280,
                                    height: 720,
                                    fps: 30,
                                    bitrate_kbps: 4_000,
                                    supported_hardware_decode_codecs: ctx.hw_decode_filter.clone(),
                                }),
                                audio: supports_audio.then_some(AudioPreference {
                                    codec: AudioCodec::Opus as i32,
                                    sample_rate: 48_000,
                                    channels: 2,
                                    bitrate_kbps: 64,
                                    mute_controlled_local_playback: false,
                                }),
                            }),
                        },
                    )?;
                }
            }
            "StartSessionAccepted" => {
                let accepted = StartSessionAccepted::decode(&env.payload[..]).map_err(decode_err)?;
                if !accepted.session_id.is_empty() {
                    remote_session_id = accepted.session_id;
                }
                accepted_session = true;
            }
            "StartSessionRejected" => {
                let rejected = StartSessionRejected::decode(&env.payload[..]).map_err(decode_err)?;
                let msg = rejected
                    .error
                    .map(|e| format!("{}: {}", e.code, e.message))
                    .unwrap_or_else(|| "目标电脑拒绝了远控请求".to_string());
                return Err(msg);
            }
            "WebRtcOffer" => {
                let offer = WebRtcOffer::decode(&env.payload[..]).map_err(decode_err)?;
                initial_offer = Some(offer);
            }
            "IceCandidate" => {
                if let Ok(cand) = IceCandidate::decode(&env.payload[..]) {
                    pending_remote_candidates.push(cand);
                }
            }
            "SessionClosedEvent" => {
                return Err("目标电脑已提前结束会话".to_string());
            }
            _ => {}
        }
    }

    if ctx.stop.load(Ordering::Acquire) {
        send_stop(&mut ws, &next_req(), &remote_session_id);
        return Ok(());
    }
    let offer = initial_offer.ok_or_else(|| "未收到 WebRTC Offer".to_string())?;

    // Set up Tokio runtime + WebRTC client PeerConnection.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to build controller Tokio runtime: {e}"))?;

    let mut media_engine = MediaEngine::default();
    media_engine
        .register_codec(
            webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecParameters {
                capability: webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    clock_rate: 48_000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                    rtcp_feedback: vec![],
                },
                payload_type: 111,
                ..Default::default()
            },
            webrtc::rtp_transceiver::rtp_codec::RTPCodecType::Audio,
        )
        .map_err(|e| format!("Failed to register Opus codec: {e}"))?;

    let api = APIBuilder::new().with_media_engine(media_engine).build();
    let pc: Arc<RTCPeerConnection> = Arc::new(
        runtime
            .block_on(api.new_peer_connection(RTCConfiguration::default()))
            .map_err(|e| format!("Failed to create controller PeerConnection: {e}"))?,
    );

    let (local_cand_tx, local_cand_rx) = mpsc::channel::<IceCandidate>();
    let (video_pkt_tx, video_pkt_rx) = mpsc::sync_channel::<Vec<u8>>(2048);
    let (audio_pkt_tx, audio_pkt_rx) = mpsc::sync_channel::<Vec<u8>>(128);
    let (video_feedback_tx, video_feedback_rx) = mpsc::channel::<Vec<u8>>();
    let (input_send_tx, input_send_rx) = mpsc::channel::<Vec<u8>>();

    let muted = Arc::new(AtomicBool::new(false));
    let connected = Arc::new(AtomicBool::new(false));
    let peer_closed = Arc::new(AtomicBool::new(false));
    let input_seq = Arc::new(AtomicU64::new(0));

    let video_dc: Arc<Mutex<Option<Arc<RTCDataChannel>>>> = Arc::new(Mutex::new(None));
    let input_dc: Arc<Mutex<Option<Arc<RTCDataChannel>>>> = Arc::new(Mutex::new(None));

    // Local ICE candidates -> WebSocket control channel.
    {
        let tx = local_cand_tx;
        let sid = remote_session_id.clone();
        pc.on_ice_candidate(Box::new(move |candidate: Option<RTCIceCandidate>| {
            let tx = tx.clone();
            let sid = sid.clone();
            Box::pin(async move {
                if let Some(c) = candidate {
                    if let Ok(json) = c.to_json() {
                        let _ = tx.send(IceCandidate {
                            session_id: sid,
                            candidate: json.candidate,
                            sdp_mid: json.sdp_mid.unwrap_or_default(),
                            sdp_mline_index: json.sdp_mline_index.unwrap_or_default() as u32,
                        });
                    }
                }
            })
        }));
    }

    {
        let connected = Arc::clone(&connected);
        let peer_closed = Arc::clone(&peer_closed);
        pc.on_peer_connection_state_change(Box::new(move |state| {
            match state {
                RTCPeerConnectionState::Connected => connected.store(true, Ordering::Release),
                RTCPeerConnectionState::Failed
                | RTCPeerConnectionState::Disconnected
                | RTCPeerConnectionState::Closed => peer_closed.store(true, Ordering::Release),
                _ => {}
            }
            Box::pin(async {})
        }));
    }

    // Incoming DataChannels ("video", "input").
    {
        let video_dc = Arc::clone(&video_dc);
        let input_dc = Arc::clone(&input_dc);
        let video_pkt_tx = video_pkt_tx.clone();
        let video_feedback_tx_open = video_feedback_tx.clone();
        pc.on_data_channel(Box::new(move |dc: Arc<RTCDataChannel>| {
            let label = dc.label().to_string();
            if label == VIDEO_CHANNEL_LABEL {
                if let Ok(mut slot) = video_dc.lock() {
                    *slot = Some(Arc::clone(&dc));
                }
                let fb_tx = video_feedback_tx_open.clone();
                dc.on_open(Box::new(move || {
                    let _ = fb_tx.send(encode_keyframe_request().to_vec());
                    Box::pin(async {})
                }));
                let tx = video_pkt_tx.clone();
                dc.on_message(Box::new(move |msg| {
                    if !msg.is_string {
                        let _ = tx.try_send(msg.data.to_vec());
                    }
                    Box::pin(async {})
                }));
            } else if label == "input" {
                if let Ok(mut slot) = input_dc.lock() {
                    *slot = Some(Arc::clone(&dc));
                }
            }
            Box::pin(async {})
        }));
    }

    // Incoming Opus audio track.
    {
        let audio_tx = audio_pkt_tx.clone();
        let stop_audio = Arc::clone(&ctx.stop);
        pc.on_track(Box::new(move |track, _receiver, _transceiver| {
            let audio_tx = audio_tx.clone();
            let stop_audio = Arc::clone(&stop_audio);
            Box::pin(async move {
                while !stop_audio.load(Ordering::Acquire) {
                    match track.read_rtp().await {
                        Ok((rtp, _attrs)) => {
                            if !rtp.payload.is_empty() {
                                let _ = audio_tx.try_send(rtp.payload.to_vec());
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
        }));
    }

    // Start dedicated audio decode + WASAPI render worker.
    let audio_stop = Arc::clone(&ctx.stop);
    let audio_muted = Arc::clone(&muted);
    let render_audio = ctx.options.render_audio;
    let audio_thread = thread::Builder::new()
        .name("akadesk-ctrl-audio".to_string())
        .spawn(move || {
            run_audio_worker(audio_pkt_rx, audio_muted, audio_stop, render_audio);
        })
        .ok();

    // Start dedicated GPU decode + native Win32/D3D11 SwapChain window worker.
    let (win_event_tx, win_event_rx) = mpsc::channel::<WindowControlEvent>();
    let media_stop = Arc::clone(&ctx.stop);
    let media_feedback_tx = video_feedback_tx.clone();
    let media_snapshot = Arc::clone(&ctx.snapshot);
    let media_signal = Arc::clone(&ctx.state_signal);
    let media_diagnostics = Arc::clone(&ctx.diagnostics);
    let media_session_id = ctx.session_id.clone();
    let media_peer_name = host_display_name.clone();
    let media_muted = Arc::clone(&muted);
    let media_options = ctx.options.clone();
    let media_thread = thread::Builder::new()
        .name("akadesk-ctrl-video".to_string())
        .spawn(move || {
            run_video_worker(
                video_pkt_rx,
                media_feedback_tx,
                win_event_tx,
                media_snapshot,
                media_signal,
                media_diagnostics,
                media_session_id,
                media_peer_name,
                media_muted,
                media_stop,
                media_options,
            );
        })
        .map_err(|e| format!("Failed to spawn controller video worker: {e}"))?;

    // Apply remote offer & create answer.
    let remote_desc = RTCSessionDescription::offer(offer.sdp)
        .map_err(|e| format!("Invalid WebRTC offer SDP: {e}"))?;
    runtime
        .block_on(pc.set_remote_description(remote_desc))
        .map_err(|e| format!("set_remote_description failed: {e}"))?;
    for cand in pending_remote_candidates {
        let _ = runtime.block_on(pc.add_ice_candidate(RTCIceCandidateInit {
            candidate: cand.candidate,
            sdp_mid: (!cand.sdp_mid.is_empty()).then_some(cand.sdp_mid),
            sdp_mline_index: Some(cand.sdp_mline_index as u16),
            username_fragment: None,
        }));
    }
    let answer = runtime
        .block_on(pc.create_answer(None))
        .map_err(|e| format!("create_answer failed: {e}"))?;
    let answer_sdp = answer.sdp.clone();
    runtime
        .block_on(pc.set_local_description(answer))
        .map_err(|e| format!("set_local_description failed: {e}"))?;
    send_control(
        &mut ws,
        &next_req(),
        ControlMessageKind::Response,
        "WebRtcAnswer",
        WebRtcAnswer {
            session_id: remote_session_id.clone(),
            sdp: answer_sdp,
        },
    )?;

    // Pump video feedback & input DataChannel sends on Tokio tasks.
    let rt_handle = runtime.handle().clone();
    let video_dc_send = Arc::clone(&video_dc);
    let stop_fb = Arc::clone(&ctx.stop);
    let fb_task = thread::spawn(move || {
        while !stop_fb.load(Ordering::Acquire) {
            match video_feedback_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(bytes) => {
                    let dc = video_dc_send.lock().ok().and_then(|g| g.clone());
                    if let Some(dc) = dc {
                        let _ = rt_handle.block_on(dc.send(&Bytes::from(bytes)));
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let rt_handle_in = runtime.handle().clone();
    let input_dc_send = Arc::clone(&input_dc);
    let stop_in = Arc::clone(&ctx.stop);
    let input_task = thread::spawn(move || {
        while !stop_in.load(Ordering::Acquire) {
            match input_send_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(bytes) => {
                    let dc = input_dc_send.lock().ok().and_then(|g| g.clone());
                    if let Some(dc) = dc {
                        let _ = rt_handle_in.block_on(dc.send(&Bytes::from(bytes)));
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    ctx.update_snapshot(|s| {
        s.state_label = "PREPARING".to_string();
    });

    while !ctx.stop.load(Ordering::Acquire) && !peer_closed.load(Ordering::Acquire) {
        while let Ok(cand) = local_cand_rx.try_recv() {
            let _ = send_control(
                &mut ws,
                &next_req(),
                ControlMessageKind::Event,
                "IceCandidate",
                cand,
            );
        }
        while let Ok(ev) = win_event_rx.try_recv() {
            match ev {
                WindowControlEvent::CloseRequested => {
                    ctx.stop.store(true, Ordering::Release);
                }
                WindowControlEvent::ToggleMute => {
                    let next = !muted.load(Ordering::Acquire);
                    muted.store(next, Ordering::Release);
                    ctx.update_snapshot(|s| s.muted = next);
                }
                WindowControlEvent::ToggleRelativeMouse(enabled) => {
                    ctx.update_snapshot(|s| s.relative_mouse = enabled);
                }
                WindowControlEvent::RequestKeyframe => {
                    let _ = video_feedback_tx.send(encode_keyframe_request().to_vec());
                }
                WindowControlEvent::Input(payload) => {
                    let seq_num = input_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    let stamped = stamp_input_seq(payload, seq_num);
                    let encoded = InputEvent {
                        session_id: remote_session_id.clone(),
                        payload: Some(stamped),
                    }
                    .encode_to_vec();
                    let _ = input_send_tx.send(encoded);
                }
            }
        }
        if last_ping.elapsed() >= HEARTBEAT_INTERVAL {
            let _ = send_control(
                &mut ws,
                &next_req(),
                ControlMessageKind::Request,
                "HeartbeatPing",
                HeartbeatPing {
                    request_id: next_req(),
                    timestamp_ms: now_ms(),
                },
            );
            last_ping = Instant::now();
        }
        match read_control_nonblocking(&mut ws) {
            Ok(Some(env)) => match env.r#type.as_str() {
                "IceCandidate" => {
                    if let Ok(cand) = IceCandidate::decode(&env.payload[..]) {
                        let _ = runtime.block_on(pc.add_ice_candidate(RTCIceCandidateInit {
                            candidate: cand.candidate,
                            sdp_mid: (!cand.sdp_mid.is_empty()).then_some(cand.sdp_mid),
                            sdp_mline_index: Some(cand.sdp_mline_index as u16),
                            username_fragment: None,
                        }));
                    }
                }
                "SessionClosedEvent" => {
                    let _ = SessionClosedEvent::decode(&env.payload[..]);
                    ctx.stop.store(true, Ordering::Release);
                    break;
                }
                _ => {}
            },
            Ok(None) => {}
            Err(_) => {
                ctx.stop.store(true, Ordering::Release);
                break;
            }
        }
    }

    ctx.stop.store(true, Ordering::Release);
    send_stop(&mut ws, &next_req(), &remote_session_id);
    let _ = ws.close(None);
    let _ = runtime.block_on(pc.close());
    drop(video_pkt_tx);
    drop(audio_pkt_tx);
    drop(input_send_tx);
    let _ = media_thread.join();
    if let Some(t) = audio_thread {
        let _ = t.join();
    }
    let _ = fb_task.join();
    let _ = input_task.join();
    Ok(())
}

enum WindowControlEvent {
    Input(InputPayload),
    ToggleMute,
    ToggleRelativeMouse(bool),
    RequestKeyframe,
    CloseRequested,
}

fn stamp_input_seq(mut payload: InputPayload, seq: u64) -> InputPayload {
    match &mut payload {
        InputPayload::Pointer(p) => p.seq = seq,
        InputPayload::RelativePointer(p) => p.seq = seq,
        InputPayload::Scroll(p) => p.seq = seq,
        InputPayload::Key(p) => p.seq = seq,
        InputPayload::Release(p) => p.seq = seq,
        InputPayload::Text(p) => p.seq = seq,
        InputPayload::Touch(p) => p.seq = seq,
    }
    payload
}

#[cfg(windows)]
fn run_audio_worker(
    pkt_rx: mpsc::Receiver<Vec<u8>>,
    muted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    render_audio: bool,
) {
    let Ok(mut decoder) = host_windows::audio::StreamingOpusDecoder::new() else {
        return;
    };
    let renderer = if render_audio {
        host_windows::audio::WasapiAudioRenderer::open(muted).ok()
    } else {
        None
    };
    while !stop.load(Ordering::Acquire) {
        match pkt_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(payload) => {
                if let Ok(pcm) = decoder.decode_packet(&payload) {
                    if let Some(ref out) = renderer {
                        let _ = out.write_stereo_f32(&pcm);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(not(windows))]
fn run_audio_worker(
    _pkt_rx: mpsc::Receiver<Vec<u8>>,
    _muted: Arc<AtomicBool>,
    _stop: Arc<AtomicBool>,
    _render_audio: bool,
) {
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_video_worker(
    pkt_rx: mpsc::Receiver<Vec<u8>>,
    feedback_tx: mpsc::Sender<Vec<u8>>,
    win_event_tx: mpsc::Sender<WindowControlEvent>,
    snapshot: Arc<Mutex<Option<ControllerSessionSnapshot>>>,
    state_signal: SharedStateSignal,
    diagnostics: SharedDiagnosticBuffer,
    session_id: String,
    peer_name: String,
    muted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    options: ControllerSessionOptions,
) {
    use host_contracts::common::VideoCodec as ContractCodec;
    use host_windows::cap::dxgi::GpuDeviceContext;
    use host_windows::decode::mf::MfHardwareDecoder;
    use host_windows::encode::mf::ComApartment;
    use host_windows::render::d3d11_window::{NativeD3D11Window, NativeWindowEvent};

    let Ok(_com) = ComApartment::mta() else {
        return;
    };
    let Ok(gpu) = GpuDeviceContext::for_hardware_adapter() else {
        return;
    };
    let mut window_and_rx = if options.open_window {
        match NativeD3D11Window::open(
            gpu.clone(),
            &format!("AkaDesk · {peer_name} · 连接中"),
            1280,
            720,
        ) {
            Ok(pair) => Some(pair),
            Err(err) => {
                if let Ok(mut d) = diagnostics.lock() {
                    d.push("error", "CONTROLLER_WINDOW_FAILED", err);
                }
                stop.store(true, Ordering::Release);
                return;
            }
        }
    } else {
        None
    };

    let mut depacketizer = RtpVideoDepacketizer::default();
    let mut decoder: Option<MfHardwareDecoder> = None;
    let mut first_frame_logged = false;
    let mut last_pli = Instant::now() - PLI_THROTTLE;
    let mut last_feedback = Instant::now();
    let mut last_stats_emit = Instant::now();
    let mut packets_received = 0u64;
    let mut packets_lost = 0u64;
    let mut last_seq: Option<u16> = None;
    let mut window_bytes = 0u64;
    let mut window_packets = 0u64;
    let mut window_lost = 0u64;
    let mut frames_decoded = 0u64;
    let mut frames_in_sec = 0u32;
    let mut fps = 0u32;
    let mut fps_tick = Instant::now();
    let mut active_codec_label = String::new();
    let mut active_decoder_name = String::new();
    let mut active_w = 0u32;
    let mut active_h = 0u32;
    let mut active_bitrate_kbps = 0u32;

    while !stop.load(Ordering::Acquire) {
        // Pump native window input events without blocking video decode.
        if let Some((ref window, ref ev_rx)) = window_and_rx {
            if window.is_closed() {
                let _ = win_event_tx.send(WindowControlEvent::CloseRequested);
                break;
            }
            while let Ok(ev) = ev_rx.try_recv() {
                match ev {
                    NativeWindowEvent::Pointer {
                        normalized_x,
                        normalized_y,
                        button,
                        pressed,
                    } => {
                        let _ = win_event_tx.send(WindowControlEvent::Input(
                            InputPayload::Pointer(PointerEvent {
                                seq: 0,
                                normalized_x,
                                normalized_y,
                                button: button_to_proto(button),
                                pressed,
                                timestamp_ms: now_ms(),
                            }),
                        ));
                    }
                    NativeWindowEvent::RelativePointer {
                        delta_x,
                        delta_y,
                        button,
                        pressed,
                    } => {
                        let _ = win_event_tx.send(WindowControlEvent::Input(
                            InputPayload::RelativePointer(RelativePointerEvent {
                                seq: 0,
                                delta_x,
                                delta_y,
                                timestamp_ms: now_ms(),
                                button: button_to_proto(button),
                                pressed,
                            }),
                        ));
                    }
                    NativeWindowEvent::Scroll { delta_x, delta_y } => {
                        let _ = win_event_tx.send(WindowControlEvent::Input(
                            InputPayload::Scroll(ScrollEvent {
                                seq: 0,
                                delta_x,
                                delta_y,
                                timestamp_ms: now_ms(),
                            }),
                        ));
                    }
                    NativeWindowEvent::Key {
                        vk_code,
                        down,
                        alt,
                        ctrl,
                        shift,
                        meta,
                    } => {
                        let _ = win_event_tx.send(WindowControlEvent::Input(InputPayload::Key(
                            KeyEvent {
                                seq: 0,
                                key_code: vk_code,
                                action: if down {
                                    KeyAction::Down as i32
                                } else {
                                    KeyAction::Up as i32
                                },
                                alt,
                                ctrl,
                                shift,
                                meta,
                                timestamp_ms: now_ms(),
                            },
                        )));
                    }
                    NativeWindowEvent::ReleaseAll => {
                        let _ = win_event_tx.send(WindowControlEvent::Input(
                            InputPayload::Release(ReleaseInputEvent {
                                seq: 0,
                                timestamp_ms: now_ms(),
                            }),
                        ));
                    }
                    NativeWindowEvent::ToggleMute => {
                        let _ = win_event_tx.send(WindowControlEvent::ToggleMute);
                    }
                    NativeWindowEvent::ToggleRelativeMouse(enabled) => {
                        let _ = win_event_tx.send(WindowControlEvent::ToggleRelativeMouse(enabled));
                    }
                    NativeWindowEvent::RequestKeyframe => {
                        let _ = win_event_tx.send(WindowControlEvent::RequestKeyframe);
                    }
                    NativeWindowEvent::CloseRequested => {
                        let _ = win_event_tx.send(WindowControlEvent::CloseRequested);
                        stop.store(true, Ordering::Release);
                    }
                }
            }
        }

        let maybe_msg = match pkt_rx.recv_timeout(Duration::from_millis(16)) {
            Ok(msg) => Some(msg),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if let Some(msg) = maybe_msg {
            if msg.len() >= 15 && msg[0] == 0x01 {
                let seq = u16::from_be_bytes([msg[5], msg[6]]);
                if let Some(prev) = last_seq {
                    let delta = seq.wrapping_sub(prev);
                    if delta > 1 && delta < 3000 {
                        let lost = (delta - 1) as u64;
                        packets_lost += lost;
                        window_lost += lost;
                    }
                }
                if last_seq.is_none_or(|p| seq.wrapping_sub(p) < 32768) {
                    last_seq = Some(seq);
                }
                packets_received += 1;
                window_packets += 1;
                window_bytes += msg.len() as u64;
            }

            if let Some(au) = depacketizer.push_message(&msg) {
                let contract_codec = match au.codec {
                    VideoCodec::Hevc => ContractCodec::Hevc,
                    VideoCodec::H264 => ContractCodec::H264,
                    _ => continue,
                };
                if decoder.as_ref().is_none_or(|d| d.codec() != contract_codec) {
                    match MfHardwareDecoder::new_on_device(&gpu, contract_codec) {
                        Ok(dec) => {
                            active_decoder_name = dec.decoder_name().to_string();
                            active_codec_label = if contract_codec == ContractCodec::Hevc {
                                "HEVC".to_string()
                            } else {
                                "H.264".to_string()
                            };
                            decoder = Some(dec);
                            // Ask for a clean IDR in case packets queued while opening the HW decoder.
                            if !au.is_keyframe {
                                let _ = feedback_tx.send(encode_keyframe_request().to_vec());
                                last_pli = Instant::now();
                            }
                        }
                        Err(err) => {
                            if let Ok(mut d) = diagnostics.lock() {
                                d.push("error", "CONTROLLER_DECODER_FAILED", err);
                            }
                            stop.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
                if let Some(dec) = decoder.as_mut() {
                    let pts_100ns = (au.timestamp as i64) * 1000 / 9;
                    match dec.decode_access_unit(&au.annexb, pts_100ns) {
                        Ok(frames) => {
                            for frame in frames {
                                active_w = frame.width;
                                active_h = frame.height;
                                frames_decoded += 1;
                                frames_in_sec += 1;
                                if let Some((ref mut window, _)) = window_and_rx {
                                    let _ = window.present_nv12_frame(&frame);
                                }
                                if !first_frame_logged {
                                    first_frame_logged = true;
                                    if let Ok(mut d) = diagnostics.lock() {
                                        d.record(
                                            "info",
                                            "CONTROLLER_SESSION_STREAMING",
                                            Some(&session_id),
                                        );
                                    }
                                    if let Ok(mut guard) = snapshot.lock() {
                                        if let Some(snap) = guard.as_mut() {
                                            if snap.session_id == session_id {
                                                snap.state_label = "STREAMING".to_string();
                                                snap.codec_label = active_codec_label.clone();
                                                snap.decoder_name = active_decoder_name.clone();
                                                snap.width = active_w;
                                                snap.height = active_h;
                                                snap.updated_at_ms = now_ms();
                                            }
                                        }
                                    }
                                    state_signal.notify();
                                }
                            }
                        }
                        Err(_) => {
                            if last_pli.elapsed() >= PLI_THROTTLE {
                                let _ = feedback_tx.send(encode_keyframe_request().to_vec());
                                last_pli = Instant::now();
                            }
                        }
                    }
                }
            }
        }

        if depacketizer.needs_keyframe_request && last_pli.elapsed() >= PLI_THROTTLE {
            depacketizer.needs_keyframe_request = false;
            let _ = feedback_tx.send(encode_keyframe_request().to_vec());
            last_pli = Instant::now();
        }

        if last_feedback.elapsed() >= FEEDBACK_INTERVAL {
            let secs = last_feedback.elapsed().as_secs_f64().max(0.05);
            let received_bps = ((window_bytes * 8) as f64 / secs) as u32;
            active_bitrate_kbps = received_bps / 1000;
            let total = window_packets + window_lost;
            let loss_permille = if total > 0 {
                ((window_lost * 1000) / total).min(1000) as u16
            } else {
                0
            };
            let fb = ReceiverFeedback {
                received_bps,
                loss_permille,
                jitter_ms: 0,
                target_bitrate_kbps: 0,
            };
            let _ = feedback_tx.send(fb.encode().to_vec());
            window_bytes = 0;
            window_packets = 0;
            window_lost = 0;
            last_feedback = Instant::now();
        }

        if fps_tick.elapsed() >= Duration::from_secs(1) {
            fps = frames_in_sec;
            frames_in_sec = 0;
            fps_tick = Instant::now();
        }

        if last_stats_emit.elapsed() >= Duration::from_millis(500) {
            let loss_pct = if packets_received + packets_lost > 0 {
                (packets_lost as f64 * 100.0) / ((packets_received + packets_lost) as f64)
            } else {
                0.0
            };
            if let Some((ref window, _)) = window_and_rx {
                let mute_tag = if muted.load(Ordering::Relaxed) {
                    " · 静音"
                } else {
                    ""
                };
                window.set_title(&format!(
                    "AkaDesk · {peer_name} · {active_codec_label} ({active_decoder_name}) · {active_w}x{active_h} · {fps}fps · 丢包 {loss_pct:.1}%{mute_tag}"
                ));
            }
            if let Ok(mut guard) = snapshot.lock() {
                if let Some(snap) = guard.as_mut() {
                    if snap.session_id == session_id {
                        snap.codec_label = active_codec_label.clone();
                        snap.decoder_name = active_decoder_name.clone();
                        snap.width = active_w;
                        snap.height = active_h;
                        snap.fps = fps;
                        snap.frames_decoded = frames_decoded;
                        snap.packets_received = packets_received;
                        snap.packets_lost = packets_lost;
                        snap.bitrate_kbps = active_bitrate_kbps;
                        snap.updated_at_ms = now_ms();
                    }
                }
            }
            state_signal.notify();
            last_stats_emit = Instant::now();
        }
    }

    if let Some((mut window, _)) = window_and_rx {
        window.close();
    }
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
fn run_video_worker(
    _pkt_rx: mpsc::Receiver<Vec<u8>>,
    _feedback_tx: mpsc::Sender<Vec<u8>>,
    _win_event_tx: mpsc::Sender<WindowControlEvent>,
    _snapshot: Arc<Mutex<Option<ControllerSessionSnapshot>>>,
    _state_signal: SharedStateSignal,
    _diagnostics: SharedDiagnosticBuffer,
    _session_id: String,
    _peer_name: String,
    _muted: Arc<AtomicBool>,
    _stop: Arc<AtomicBool>,
    _options: ControllerSessionOptions,
) {
}

fn button_to_proto(button: u8) -> i32 {
    match button {
        1 => PointerButton::Left as i32,
        2 => PointerButton::Right as i32,
        3 => PointerButton::Middle as i32,
        _ => PointerButton::Unspecified as i32,
    }
}

fn send_control<T: ProstMessage>(
    ws: &mut WebSocket<MaybeTlsStream<TcpStream>>,
    request_id: &str,
    kind: ControlMessageKind,
    msg_type: &str,
    payload: T,
) -> Result<(), String> {
    let env = ControlEnvelope {
        request_id: request_id.to_string(),
        kind: kind as i32,
        r#type: msg_type.to_string(),
        payload: payload.encode_to_vec(),
        timestamp_ms: now_ms(),
    };
    ws.send(WsMessage::Binary(env.encode_to_vec()))
        .map_err(|e| format!("Control send {msg_type} failed: {e}"))
}

fn send_stop(
    ws: &mut WebSocket<MaybeTlsStream<TcpStream>>,
    request_id: &str,
    remote_session_id: &str,
) {
    if remote_session_id.is_empty() {
        return;
    }
    let _ = send_control(
        ws,
        request_id,
        ControlMessageKind::Request,
        "StopSessionRequest",
        StopSessionRequest {
            session_id: remote_session_id.to_string(),
        },
    );
}

fn read_control_nonblocking(
    ws: &mut WebSocket<MaybeTlsStream<TcpStream>>,
) -> Result<Option<ControlEnvelope>, String> {
    match ws.read() {
        Ok(WsMessage::Binary(bytes)) => {
            let env = ControlEnvelope::decode(&bytes[..]).map_err(decode_err)?;
            Ok(Some(env))
        }
        Ok(WsMessage::Close(_)) => Err("目标电脑关闭了控制连接".to_string()),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(err))
            if matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(format!("Control read failed: {err}")),
    }
}

fn decode_err(err: prost::DecodeError) -> String {
    format!("Control protobuf decode failed: {err}")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::control::spawn_control_server;
    use crate::service::RuntimeService;

    #[test]
    fn windows_to_windows_loopback_streams_and_hardware_decodes_hevc_or_h264() {
        let host_dir = std::env::temp_dir().join(format!(
            "akadesk-p2-host-{}",
            crate::pairing::generate_pair_token()
        ));
        let ctrl_dir = std::env::temp_dir().join(format!(
            "akadesk-p2-ctrl-{}",
            crate::pairing::generate_pair_token()
        ));
        let host_service = RuntimeService::new_in(&host_dir).unwrap();
        let port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let mut host_state = host_service.control_state().clone();
        host_state.advertised_presence.control_port = port as u32;
        let _server = spawn_control_server(host_state.clone()).unwrap();
        let port = port as u32;
        let pair_code = host_state
            .settings
            .lock()
            .unwrap()
            .snapshot()
            .temporary_verification_code;
        let host_id = host_state.host_identity.device_id.clone();

        let ctrl_service = RuntimeService::new_in(&ctrl_dir).unwrap();
        let started = ctrl_service
            .controller()
            .start_session_with_options(
                StartControllerSessionRequest {
                    host_address: "127.0.0.1".to_string(),
                    control_port: port,
                    host_device_id: host_id,
                    access_code: pair_code,
                    requested_codec: String::new(),
                },
                ControllerSessionOptions {
                    open_window: false,
                    render_audio: false,
                },
            )
            .unwrap();
        assert!(!started.session_id.is_empty());

        let deadline = Instant::now() + Duration::from_secs(20);
        let mut final_snap = None;
        while Instant::now() < deadline {
            if let Some(snap) = ctrl_service.controller().snapshot() {
                if snap.frames_decoded >= 5 {
                    final_snap = Some(snap);
                    break;
                }
                if snap.state_label == "FAILED" {
                    panic!("Controller loopback failed: {:?}", snap);
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        let snap = final_snap.unwrap_or_else(|| {
            panic!(
                "Timed out waiting for decoded frames: {:?}",
                ctrl_service.controller().snapshot()
            )
        });
        eprintln!(
            "Loopback PC->PC result: codec={} decoder={} size={}x{} decoded={} rx={} lost={}",
            snap.codec_label,
            snap.decoder_name,
            snap.width,
            snap.height,
            snap.frames_decoded,
            snap.packets_received,
            snap.packets_lost
        );
        assert!(snap.codec_label == "HEVC" || snap.codec_label == "H.264");
        assert!(snap.frames_decoded >= 5);
        assert!(ctrl_service.controller().stop_session(&snap.session_id));
        let _ = host_service.reap_finished_session();
        let _ = std::fs::remove_dir_all(&host_dir);
        let _ = std::fs::remove_dir_all(&ctrl_dir);
    }
}
