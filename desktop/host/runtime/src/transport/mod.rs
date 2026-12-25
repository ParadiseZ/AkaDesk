pub mod rtp_video;

use crate::audio::SharedAudioStreamState;
use crate::generated::v1::{IceCandidate, WebRtcOffer};
use crate::input::SharedInputState;
use crate::pairing::now_ms;
use crate::session::SharedSessionRegistry;
use crate::signaling::SharedSignalingState;
use crate::video::SharedVideoStreamState;
use prost::bytes::Bytes;
use prost::Message;
use rtp_video::{
    is_keyframe_request, BweController, ReceiverFeedback, RtpVideoPacketizer, VIDEO_CHANNEL_LABEL,
    VIDEO_CHANNEL_PROTOCOL,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};
use tokio::runtime::Builder as TokioRuntimeBuilder;
use tokio::sync::oneshot;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_OPUS};
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_init::RTCDataChannelInit;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType,
};
use webrtc::rtp_transceiver::rtp_transceiver_direction::RTCRtpTransceiverDirection;
use webrtc::rtp_transceiver::RTCRtpTransceiverInit;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

#[derive(Debug)]
pub struct TransportStartupResult {
    pub local_offer_sdp_len: usize,
    pub local_candidate_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransportStatusSnapshot {
    pub session_id: String,
    pub peer_connection_state: String,
    pub remote_answer_applied: bool,
    pub applied_remote_candidate_count: u32,
    pub sent_sample_count: u64,
    pub latest_sent_packet_len: usize,
    pub latest_error: String,
    pub updated_at_ms: i64,
}

const MAX_PENDING_PRE_ANSWER_PACKETS: usize = 90;
const MAX_DEFERRED_REMOTE_CANDIDATE_RETRIES: u8 = 8;
const MAX_VIDEO_BUFFERED_AMOUNT: usize = 512 * 1024;

#[derive(Debug, Default)]
pub struct TransportStatusState {
    active_session_id: Option<String>,
    snapshot: TransportStatusSnapshot,
    diagnostics: Option<crate::diagnostics::SharedDiagnosticBuffer>,
}

pub type SharedTransportStatusState = Arc<Mutex<TransportStatusState>>;

#[cfg(windows)]
pub fn spawn_webrtc_transport_loop(
    sessions: SharedSessionRegistry,
    video_streams: SharedVideoStreamState,
    signaling: SharedSignalingState,
    transport_status: SharedTransportStatusState,
    audio_streams: SharedAudioStreamState,
    input: SharedInputState,
    session_id: String,
) -> Result<Receiver<Result<TransportStartupResult, String>>, String> {
    if let Ok(mut status) = transport_status.lock() {
        status.begin_session(session_id.clone());
    }
    let packet_rx = {
        let mut stream_state = video_streams
            .lock()
            .map_err(|_| "video stream state lock poisoned".to_string())?;
        stream_state
            .subscribe_packets(&session_id)
            .ok_or_else(|| "video packet subscription unavailable for active session".to_string())?
    };
    let (startup_tx, startup_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let runtime = match TokioRuntimeBuilder::new_multi_thread()
            .enable_all()
            .thread_name("akadesk-webrtc-host")
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                let _ = startup_tx.send(Err(format!("failed to build tokio runtime: {err}")));
                return;
            }
        };

        let (has_audio, configured_bitrate_kbps) = sessions
            .lock()
            .ok()
            .and_then(|registry| {
                let s = registry
                    .active
                    .as_ref()
                    .filter(|s| s.session_id.0 == session_id)?;
                Some((
                    s.audio.is_some(),
                    s.video
                        .as_ref()
                        .map(|v| v.bitrate_kbps)
                        .filter(|&b| b > 0)
                        .unwrap_or(2_500),
                ))
            })
            .unwrap_or((false, 2_500));
        let bwe = Arc::new(Mutex::new(BweController::new(configured_bitrate_kbps)));
        let bwe_for_messages = Arc::clone(&bwe);
        let startup_result = runtime.block_on(async {
            // Route A: WebRTC handles ICE/DTLS + Opus audio + SCTP data channels.
            // Video frames (HEVC/H.264) flow over the unreliable, unordered `video` data channel.
            let mut media_engine = MediaEngine::default();
            if has_audio {
                media_engine
                    .register_codec(
                        RTCRtpCodecParameters {
                            capability: opus_capability(),
                            payload_type: 111,
                            ..Default::default()
                        },
                        RTPCodecType::Audio,
                    )
                    .map_err(|e| e.to_string())?;
            }
            let interceptor_registry =
                register_default_interceptors(Registry::new(), &mut media_engine)
                    .map_err(|err| format!("register_default_interceptors failed: {err}"))?;
            let api = APIBuilder::new()
                .with_media_engine(media_engine)
                .with_interceptor_registry(interceptor_registry)
                .build();
            let peer_connection = Arc::new(
                api.new_peer_connection(RTCConfiguration::default())
                    .await
                    .map_err(|err| format!("create_peer_connection failed: {err}"))?,
            );
            let media_send_ready = Arc::new(AtomicBool::new(false));
            let video_channel_open = Arc::new(AtomicBool::new(false));

            let (gather_done_tx, gather_done_rx) = oneshot::channel::<()>();
            let gather_done = Arc::new(Mutex::new(Some(gather_done_tx)));

            let signaling_for_candidates = Arc::clone(&signaling);
            let session_id_for_candidates = session_id.clone();
            let local_media_mid = Arc::new(Mutex::new(None::<String>));
            let local_media_mid_for_candidates = Arc::clone(&local_media_mid);
            peer_connection.on_ice_candidate(Box::new(move |candidate| {
                let signaling = Arc::clone(&signaling_for_candidates);
                let session_id = session_id_for_candidates.clone();
                let gather_done = Arc::clone(&gather_done);
                let local_media_mid = Arc::clone(&local_media_mid_for_candidates);
                Box::pin(async move {
                    if let Some(candidate) = candidate {
                        match candidate.to_json() {
                            Ok(mut init) => {
                                init.sdp_mid =
                                    local_media_mid.lock().ok().and_then(|mid| mid.clone());
                                init.sdp_mline_index = Some(0);
                                if let Ok(mut state) = signaling.lock() {
                                    let _ = state
                                        .push_local_candidate(proto_candidate(&session_id, &init));
                                }
                            }
                            Err(err) => {
                                eprintln!("failed to convert local ICE candidate to json: {err}");
                            }
                        }
                    } else if let Ok(mut done) = gather_done.lock() {
                        if let Some(tx) = done.take() {
                            let _ = tx.send(());
                        }
                    }
                })
            }));

            let sessions_for_state = Arc::clone(&sessions);
            let session_id_for_state = session_id.clone();
            let video_streams_for_state = Arc::clone(&video_streams);
            let transport_status_for_state = Arc::clone(&transport_status);
            let media_send_ready_for_state = Arc::clone(&media_send_ready);
            let input_for_state = Arc::clone(&input);
            peer_connection.on_peer_connection_state_change(Box::new(move |state| {
                let sessions = Arc::clone(&sessions_for_state);
                let session_id = session_id_for_state.clone();
                let video_streams = Arc::clone(&video_streams_for_state);
                let transport_status = Arc::clone(&transport_status_for_state);
                let media_send_ready = Arc::clone(&media_send_ready_for_state);
                let input = Arc::clone(&input_for_state);
                Box::pin(async move {
                    media_send_ready.store(
                        matches!(state, RTCPeerConnectionState::Connected),
                        Ordering::Relaxed,
                    );
                    if matches!(
                        state,
                        RTCPeerConnectionState::Disconnected
                            | RTCPeerConnectionState::Failed
                            | RTCPeerConnectionState::Closed
                    ) {
                        if let Ok(mut input) = input.lock() {
                            if let Err(error) = input.release_held(&session_id) {
                                eprintln!("release remote input failed: {error}");
                            }
                        }
                    }
                    if let Ok(mut status) = transport_status.lock() {
                        status.record_peer_connection_state(&session_id, format!("{state:?}"));
                    }
                    if matches!(
                        state,
                        RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
                    ) {
                        if let Ok(mut registry) = sessions.lock() {
                            let _ = registry.mark_failed(&session_id);
                        }
                        if let Ok(mut stream_state) = video_streams.lock() {
                            stream_state.record_error(
                                &session_id,
                                format!("webrtc peer connection moved to {state:?}"),
                            );
                        }
                        if let Ok(mut status) = transport_status.lock() {
                            status.record_error(
                                &session_id,
                                format!("webrtc peer connection moved to {state:?}"),
                            );
                        }
                    } else if matches!(state, RTCPeerConnectionState::Disconnected) {
                        if let Ok(mut status) = transport_status.lock() {
                            status.record_error(
                                &session_id,
                                "webrtc peer connection temporarily disconnected".to_string(),
                            );
                        }
                    }
                })
            }));

            let audio_track = if has_audio {
                let track = Arc::new(TrackLocalStaticSample::new(
                    opus_capability(),
                    "audio".into(),
                    "akadesk-host".into(),
                ));
                let transceiver = peer_connection
                    .add_transceiver_from_track(
                        Arc::clone(&track) as Arc<dyn TrackLocal + Send + Sync>,
                        Some(RTCRtpTransceiverInit {
                            direction: RTCRtpTransceiverDirection::Sendonly,
                            send_encodings: vec![],
                        }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let sender = transceiver.sender().await;
                tokio::spawn(async move { while sender.read_rtcp().await.is_ok() {} });
                Some(track)
            } else {
                None
            };

            let video_channel = peer_connection
                .create_data_channel(
                    VIDEO_CHANNEL_LABEL,
                    Some(RTCDataChannelInit {
                        ordered: Some(false),
                        // PR-SCTP unordered + 1 fast retransmit recovers isolated Wi-Fi packet loss
                        // on large keyframes without introducing head-of-line blocking.
                        max_retransmits: Some(1),
                        protocol: Some(VIDEO_CHANNEL_PROTOCOL.to_string()),
                        ..Default::default()
                    }),
                )
                .await
                .map_err(|e| format!("create video data channel failed: {e}"))?;
            {
                let open_flag = Arc::clone(&video_channel_open);
                let video_streams_open = Arc::clone(&video_streams);
                let id_open = session_id.clone();
                video_channel.on_open(Box::new(move || {
                    open_flag.store(true, Ordering::Release);
                    if let Ok(mut stream_state) = video_streams_open.lock() {
                        let _ = stream_state.request_keyframe(&id_open);
                    }
                    Box::pin(async {})
                }));
            }
            {
                let open_flag = Arc::clone(&video_channel_open);
                video_channel.on_close(Box::new(move || {
                    open_flag.store(false, Ordering::Release);
                    Box::pin(async {})
                }));
            }
            {
                let video_streams_msg = Arc::clone(&video_streams);
                let id_msg = session_id.clone();
                let dc_weak = Arc::downgrade(&video_channel);
                video_channel.on_message(Box::new(move |message| {
                    let video_streams = Arc::clone(&video_streams_msg);
                    let bwe = Arc::clone(&bwe_for_messages);
                    let id = id_msg.clone();
                    let dc_weak = dc_weak.clone();
                    Box::pin(async move {
                        if message.is_string {
                            return;
                        }
                        if is_keyframe_request(&message.data) {
                            if let Ok(mut stream_state) = video_streams.lock() {
                                let _ = stream_state.request_keyframe(&id);
                            }
                            return;
                        }
                        if let Some(feedback) = ReceiverFeedback::decode(&message.data) {
                            let buffered = match dc_weak.upgrade() {
                                Some(dc) => dc.buffered_amount().await,
                                None => 0,
                            };
                            let next_kbps = bwe
                                .lock()
                                .ok()
                                .and_then(|mut ctrl| ctrl.on_feedback(feedback, buffered));
                            if let Some(kbps) = next_kbps {
                                if let Ok(mut stream_state) = video_streams.lock() {
                                    stream_state.set_bwe_bitrate_kbps(&id, kbps);
                                }
                            }
                        }
                    })
                }));
            }

            let has_input = sessions.lock().ok().is_some_and(|registry| {
                registry
                    .active
                    .as_ref()
                    .is_some_and(|s| s.session_id.0 == session_id && s.input_enabled)
            });
            if has_input {
                let channel = peer_connection
                    .create_data_channel(
                        "input",
                        Some(RTCDataChannelInit {
                            ordered: Some(true),
                            protocol: Some("akadesk.input.v1".into()),
                            ..Default::default()
                        }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let weak_channel = Arc::downgrade(&channel);
                let input_for_messages = Arc::clone(&input);
                let sessions_for_messages = Arc::clone(&sessions);
                let bound_id = session_id.clone();
                channel.on_message(Box::new(move |message| {
                    let weak_channel = weak_channel.clone();
                    let input = Arc::clone(&input_for_messages);
                    let sessions = Arc::clone(&sessions_for_messages);
                    let id = bound_id.clone();
                    Box::pin(async move {
                        if message.is_string {
                            return;
                        }
                        let result = crate::input::process(&sessions, &input, &id, &message.data);
                        if let Some(channel) = weak_channel.upgrade() {
                            let _ = channel.send(&Bytes::from(result.encode_to_vec())).await;
                        }
                    })
                }));
                let input_for_close = Arc::clone(&input);
                let id_for_close = session_id.clone();
                channel.on_close(Box::new(move || {
                    let input = Arc::clone(&input_for_close);
                    let id = id_for_close.clone();
                    Box::pin(async move {
                        if let Ok(mut state) = input.lock() {
                            if let Err(error) = state.finish(&id) {
                                eprintln!("input channel cleanup failed: {error}");
                            }
                        }
                    })
                }));
            }
            let tools = Arc::new(Mutex::new(crate::tools::ToolSession::new(
                session_id.clone(),
                crate::tools::ToolSession::default_root(),
                has_input,
            )));
            tools.lock().unwrap().bind_input(Arc::clone(&input));
            let channel = peer_connection
                .create_data_channel(
                    "tools",
                    Some(RTCDataChannelInit {
                        ordered: Some(true),
                        protocol: Some("akadesk.tools.v1".into()),
                        ..Default::default()
                    }),
                )
                .await
                .map_err(|e| e.to_string())?;
            let weak = Arc::downgrade(&channel);
            let tools_for_messages = Arc::clone(&tools);
            let sessions_for_tools = Arc::clone(&sessions);
            channel.on_message(Box::new(move |message| {
                let weak = weak.clone();
                let tools = Arc::clone(&tools_for_messages);
                let sessions = Arc::clone(&sessions_for_tools);
                Box::pin(async move {
                    if !message.is_string || message.data.len() > 65_536 {
                        return;
                    }
                    let response = tokio::task::spawn_blocking(move || {
                        tools
                            .lock()
                            .ok()
                            .map(|mut tools| tools.process(&sessions, &message.data))
                    })
                    .await;
                    if let (Ok(Some(response)), Some(channel)) = (response, weak.upgrade()) {
                        if let Ok(text) = String::from_utf8(response) {
                            let _ = channel.send_text(text).await;
                        }
                    }
                })
            }));
            channel.on_close(Box::new(move || {
                let tools = Arc::clone(&tools);
                Box::pin(async move {
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Ok(mut tools) = tools.lock() {
                            tools.finish();
                        }
                    })
                    .await;
                })
            }));

            let offer = peer_connection
                .create_offer(None)
                .await
                .map_err(|err| format!("create_offer failed: {err}"))?;
            let mid = offer
                .sdp
                .lines()
                .find_map(|line| line.trim().strip_prefix("a=mid:").map(str::to_owned))
                .filter(|mid| !mid.is_empty())
                .ok_or_else(|| "local offer has no media MID".to_string())?;
            *local_media_mid
                .lock()
                .map_err(|_| "media MID lock poisoned")? = Some(mid);
            peer_connection
                .set_local_description(offer)
                .await
                .map_err(|err| format!("set_local_description failed: {err}"))?;

            let _ = tokio::time::timeout(Duration::from_millis(800), gather_done_rx).await;
            let local_description = peer_connection
                .local_description()
                .await
                .ok_or_else(|| "local_description missing after offer creation".to_string())?;
            if let Ok(mut state) = signaling.lock() {
                let _ = state.set_local_offer(WebRtcOffer {
                    session_id: session_id.clone(),
                    sdp: local_description.sdp.clone(),
                });
            }

            Ok::<_, String>((
                peer_connection,
                video_channel,
                video_channel_open,
                audio_track,
                media_send_ready,
                TransportStartupResult {
                    local_offer_sdp_len: local_description.sdp.len(),
                    local_candidate_count: signaling
                        .lock()
                        .map(|state| state.local_candidate_count(&session_id))
                        .unwrap_or(0),
                },
            ))
        });

        let (peer_connection, video_channel, video_channel_open, audio_track, media_send_ready) =
            match startup_result {
                Ok(result) => {
                    let (
                        peer_connection,
                        video_channel,
                        video_channel_open,
                        audio_track,
                        media_send_ready,
                        startup,
                    ) = result;
                    let _ = startup_tx.send(Ok(TransportStartupResult {
                        local_offer_sdp_len: startup.local_offer_sdp_len,
                        local_candidate_count: startup.local_candidate_count,
                    }));
                    (
                        peer_connection,
                        video_channel,
                        video_channel_open,
                        audio_track,
                        media_send_ready,
                    )
                }
                Err(err) => {
                    let _ = startup_tx.send(Err(err));
                    return;
                }
            };

        let audio_stop = Arc::new(AtomicBool::new(false));
        let audio_task = audio_track.map(|track| {
            let sessions = Arc::clone(&sessions);
            let streams = Arc::clone(&audio_streams);
            let ready = Arc::clone(&media_send_ready);
            let stop = Arc::clone(&audio_stop);
            let status = Arc::clone(&transport_status);
            let session_id = session_id.clone();
            runtime.spawn(async move {
                let mut timer = tokio::time::interval(Duration::from_millis(5));
                timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut previous: Option<u64> = None;
                while !stop.load(Ordering::Acquire) {
                    timer.tick().await;
                    let packet = streams
                        .lock()
                        .ok()
                        .and_then(|mut s| s.take_next_packet(&session_id));
                    if !ready.load(Ordering::Acquire) {
                        previous = None;
                        continue;
                    }
                    let Some(packet) = packet else {
                        continue;
                    };
                    let dropped = previous
                        .map_or(0, |p| packet.index.saturating_sub(p + 1))
                        .min(u16::MAX as u64) as u16;
                    previous = Some(packet.index);
                    let sent = tokio::time::timeout(
                        Duration::from_millis(500),
                        track.write_sample(&Sample {
                            data: Bytes::from(packet.bytes),
                            duration: Duration::from_millis(20),
                            timestamp: SystemTime::now(),
                            prev_dropped_packets: dropped,
                            ..Default::default()
                        }),
                    )
                    .await;
                    if !matches!(sent, Ok(Ok(()))) {
                        if let Ok(mut status) = status.lock() {
                            status
                                .record_error(&session_id, format!("Audio send failed: {sent:?}"));
                        }
                        if let Ok(mut registry) = sessions.lock() {
                            registry.mark_failed(&session_id);
                        }
                        break;
                    }
                }
            })
        });

        let mut remote_answer_applied = false;
        let mut processed_remote_candidate_count = 0usize;
        let mut applied_remote_candidate_count = 0usize;
        let mut packetizer = RtpVideoPacketizer::default();
        let mut pending_pre_answer_packets = VecDeque::new();
        let mut deferred_remote_candidates: VecDeque<(IceCandidate, u8)> = VecDeque::new();
        let mut media_stream_started = false;
        let negotiation_started = std::time::Instant::now();
        let mut last_connected = negotiation_started;
        let mut ever_connected = false;
        let mut keyframe_request_inflight = false;
        let mut keyframe_request_updated_at_ms = 0i64;
        let mut post_start_keyframe_sent = false;

        loop {
            let keep_running = sessions
                .lock()
                .map(|registry| registry.should_keep_running(&session_id))
                .unwrap_or(false);
            if !keep_running {
                break;
            }
            let media_send_ready_now =
                media_send_ready.load(Ordering::Relaxed) && video_channel_open.load(Ordering::Acquire);
            if media_send_ready.load(Ordering::Relaxed) {
                last_connected = std::time::Instant::now();
                ever_connected = true;
            } else if (!ever_connected && negotiation_started.elapsed() > Duration::from_secs(20))
                || (ever_connected && last_connected.elapsed() > Duration::from_secs(15))
            {
                if let Ok(mut status) = transport_status.lock() {
                    status.record_error(&session_id, "WebRTC connection timed out".to_string());
                }
                if let Ok(mut registry) = sessions.lock() {
                    registry.mark_failed(&session_id);
                }
                break;
            }
            if !media_send_ready_now {
                media_stream_started = false;
                keyframe_request_inflight = false;
                keyframe_request_updated_at_ms = 0;
                post_start_keyframe_sent = false;
            }

            if !remote_answer_applied {
                let remote_answer = signaling
                    .lock()
                    .ok()
                    .and_then(|state| state.remote_answer());
                if let Some(answer) = remote_answer {
                    let result = RTCSessionDescription::answer(answer.sdp)
                        .map_err(|err| err.to_string())
                        .and_then(|description| {
                            runtime
                                .block_on(peer_connection.set_remote_description(description))
                                .map_err(|err| err.to_string())
                        });
                    match result {
                        Ok(()) => {
                            if let Ok(mut status) = transport_status.lock() {
                                status.mark_remote_answer_applied(&session_id);
                            }
                            apply_remote_candidates(
                                &runtime,
                                &peer_connection,
                                &signaling,
                                &transport_status,
                                &session_id,
                                &mut processed_remote_candidate_count,
                                &mut applied_remote_candidate_count,
                                &mut deferred_remote_candidates,
                            );
                            remote_answer_applied = true;
                        }
                        Err(err) => {
                            if let Ok(mut stream_state) = video_streams.lock() {
                                stream_state.record_error(
                                    &session_id,
                                    format!("set_remote_description failed: {err}"),
                                );
                            }
                            if let Ok(mut status) = transport_status.lock() {
                                status.record_error(
                                    &session_id,
                                    format!("set_remote_description failed: {err}"),
                                );
                            }
                            if let Ok(mut registry) = sessions.lock() {
                                let _ = registry.mark_failed(&session_id);
                            }
                            break;
                        }
                    }
                }
            }

            if remote_answer_applied {
                apply_remote_candidates(
                    &runtime,
                    &peer_connection,
                    &signaling,
                    &transport_status,
                    &session_id,
                    &mut processed_remote_candidate_count,
                    &mut applied_remote_candidate_count,
                    &mut deferred_remote_candidates,
                );
                if media_send_ready_now
                    && !media_stream_started
                    && pending_packets_start_with_keyframe(&pending_pre_answer_packets)
                {
                    if let Err(err) = flush_pending_packets(
                        &runtime,
                        &video_channel,
                        &mut pending_pre_answer_packets,
                        &mut packetizer,
                        &transport_status,
                        &sessions,
                        &video_streams,
                        &bwe,
                        &session_id,
                    ) {
                        if let Ok(mut stream_state) = video_streams.lock() {
                            stream_state.record_error(&session_id, err.clone());
                        }
                        if let Ok(mut status) = transport_status.lock() {
                            status.record_error(&session_id, err.clone());
                        }
                        if let Ok(mut registry) = sessions.lock() {
                            let _ = registry.mark_failed(&session_id);
                        }
                        break;
                    }
                    media_stream_started = true;
                    keyframe_request_inflight = false;
                    keyframe_request_updated_at_ms = 0;
                    if !post_start_keyframe_sent {
                        if let Ok(mut stream_state) = video_streams.lock() {
                            if stream_state.request_keyframe(&session_id) {
                                post_start_keyframe_sent = true;
                            }
                        }
                    }
                } else if media_send_ready_now
                    && !media_stream_started
                    && should_request_startup_keyframe(
                        keyframe_request_inflight,
                        keyframe_request_updated_at_ms,
                    )
                {
                    if let Ok(mut stream_state) = video_streams.lock() {
                        if stream_state.request_keyframe(&session_id) {
                            keyframe_request_inflight = true;
                            keyframe_request_updated_at_ms = crate::pairing::now_ms();
                        }
                    }
                }
            }

            match packet_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(packet)
                    if remote_answer_applied && media_send_ready_now && media_stream_started =>
                {
                    if let Err(err) = write_video_packet(
                        &runtime,
                        &video_channel,
                        packet,
                        &mut packetizer,
                        &transport_status,
                        &video_streams,
                        &bwe,
                    ) {
                        if let Ok(mut stream_state) = video_streams.lock() {
                            stream_state
                                .record_error(&session_id, format!("video data channel send failed: {err}"));
                        }
                        if let Ok(mut status) = transport_status.lock() {
                            status.record_error(
                                &session_id,
                                format!("video data channel send failed: {err}"),
                            );
                        }
                        if let Ok(mut registry) = sessions.lock() {
                            let _ = registry.mark_failed(&session_id);
                        }
                        break;
                    }
                }
                Ok(packet) => {
                    retain_latest_decodable_window(&mut pending_pre_answer_packets, packet);
                    if remote_answer_applied
                        && media_send_ready.load(Ordering::Relaxed)
                        && video_channel_open.load(Ordering::Acquire)
                        && !media_stream_started
                        && pending_packets_start_with_keyframe(&pending_pre_answer_packets)
                    {
                        if let Err(err) = flush_pending_packets(
                            &runtime,
                            &video_channel,
                            &mut pending_pre_answer_packets,
                            &mut packetizer,
                            &transport_status,
                            &sessions,
                            &video_streams,
                            &bwe,
                            &session_id,
                        ) {
                            if let Ok(mut stream_state) = video_streams.lock() {
                                stream_state.record_error(&session_id, err.clone());
                            }
                            if let Ok(mut status) = transport_status.lock() {
                                status.record_error(&session_id, err.clone());
                            }
                            if let Ok(mut registry) = sessions.lock() {
                                let _ = registry.mark_failed(&session_id);
                            }
                            break;
                        }
                        media_stream_started = true;
                        keyframe_request_inflight = false;
                        keyframe_request_updated_at_ms = 0;
                        if !post_start_keyframe_sent {
                            if let Ok(mut stream_state) = video_streams.lock() {
                                if stream_state.request_keyframe(&session_id) {
                                    post_start_keyframe_sent = true;
                                }
                            }
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        if let Ok(mut registry) = sessions.lock() {
            if registry.should_keep_running(&session_id) {
                registry.mark_failed(&session_id);
            }
        }
        audio_stop.store(true, Ordering::Release);
        if let Some(task) = audio_task {
            let _ = runtime.block_on(task);
        }
        let _ = runtime.block_on(peer_connection.close());
        if let Ok(mut status) = transport_status.lock() {
            status.record_peer_connection_state(&session_id, "Closed".to_string());
        }
        if let Ok(mut state) = signaling.lock() {
            state.finish_session(&session_id);
        }
        if let Ok(mut status) = transport_status.lock() {
            status.finish_session(&session_id);
        }
    });
    Ok(startup_rx)
}

#[cfg(not(windows))]
pub fn spawn_webrtc_transport_loop(
    _: SharedSessionRegistry,
    _: SharedVideoStreamState,
    _: SharedSignalingState,
    _: SharedTransportStatusState,
    _: SharedAudioStreamState,
    _: SharedInputState,
    _: String,
) -> Result<Receiver<Result<TransportStartupResult, String>>, String> {
    Err("WebRTC transport loop is only wired for the Windows host runtime.".to_string())
}

fn opus_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: MIME_TYPE_OPUS.into(),
        clock_rate: 48_000,
        channels: 2,
        sdp_fmtp_line: "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1".into(),
        ..Default::default()
    }
}

fn retain_latest_decodable_window(
    pending_packets: &mut VecDeque<crate::video::EncodedVideoPacket>,
    packet: crate::video::EncodedVideoPacket,
) {
    if packet.is_keyframe {
        pending_packets.clear();
    }
    pending_packets.push_back(packet);
    while pending_packets.len() > MAX_PENDING_PRE_ANSWER_PACKETS {
        pending_packets.pop_front();
    }
}

fn pending_packets_start_with_keyframe(
    pending_packets: &VecDeque<crate::video::EncodedVideoPacket>,
) -> bool {
    pending_packets
        .front()
        .map(|packet| packet.is_keyframe)
        .unwrap_or(false)
}

fn should_request_startup_keyframe(
    keyframe_request_inflight: bool,
    keyframe_request_updated_at_ms: i64,
) -> bool {
    !keyframe_request_inflight
        || crate::pairing::now_ms().saturating_sub(keyframe_request_updated_at_ms) >= 500
}

fn flush_pending_packets(
    runtime: &tokio::runtime::Runtime,
    video_channel: &Arc<RTCDataChannel>,
    pending_packets: &mut VecDeque<crate::video::EncodedVideoPacket>,
    packetizer: &mut RtpVideoPacketizer,
    transport_status: &SharedTransportStatusState,
    sessions: &SharedSessionRegistry,
    video_streams: &SharedVideoStreamState,
    bwe: &Arc<Mutex<BweController>>,
    session_id: &str,
) -> Result<(), String> {
    while let Some(packet) = pending_packets.pop_front() {
        write_video_packet(
            runtime,
            video_channel,
            packet,
            packetizer,
            transport_status,
            video_streams,
            bwe,
        )
        .map_err(|err| format!("flush buffered video packet failed: {err}"))?;
    }
    if let Ok(mut registry) = sessions.lock() {
        let _ = registry.mark_streaming(session_id);
    }
    if let Ok(mut stream_state) = video_streams.lock() {
        stream_state.record_error(session_id, String::new());
    }
    Ok(())
}

fn apply_remote_candidates(
    runtime: &tokio::runtime::Runtime,
    peer_connection: &Arc<webrtc::peer_connection::RTCPeerConnection>,
    signaling: &SharedSignalingState,
    transport_status: &SharedTransportStatusState,
    session_id: &str,
    processed_remote_candidate_count: &mut usize,
    applied_remote_candidate_count: &mut usize,
    deferred_remote_candidates: &mut VecDeque<(IceCandidate, u8)>,
) {
    retry_deferred_remote_candidates(
        runtime,
        peer_connection,
        transport_status,
        session_id,
        applied_remote_candidate_count,
        deferred_remote_candidates,
    );

    let remote_candidates = signaling
        .lock()
        .map(|state| state.remote_candidates())
        .unwrap_or_default();
    for candidate in remote_candidates
        .iter()
        .skip(*processed_remote_candidate_count)
        .cloned()
    {
        *processed_remote_candidate_count += 1;
        let add_result = runtime.block_on(peer_connection.add_ice_candidate(RTCIceCandidateInit {
            candidate: candidate.candidate.clone(),
            sdp_mid: (!candidate.sdp_mid.is_empty()).then_some(candidate.sdp_mid.clone()),
            sdp_mline_index: Some(candidate.sdp_mline_index as u16),
            username_fragment: None,
        }));
        match add_result {
            Ok(()) => {
                *applied_remote_candidate_count += 1;
                if let Ok(mut status) = transport_status.lock() {
                    status.set_applied_remote_candidate_count(
                        session_id,
                        *applied_remote_candidate_count as u32,
                    );
                }
            }
            Err(err) => {
                if let Ok(mut status) = transport_status.lock() {
                    status.record_error(
                        session_id,
                        format!(
                            "deferring remote ICE candidate after add_ice_candidate failed: {err}"
                        ),
                    );
                }
                deferred_remote_candidates.push_back((candidate, 1));
            }
        }
    }
}

fn retry_deferred_remote_candidates(
    runtime: &tokio::runtime::Runtime,
    peer_connection: &Arc<webrtc::peer_connection::RTCPeerConnection>,
    transport_status: &SharedTransportStatusState,
    session_id: &str,
    applied_remote_candidate_count: &mut usize,
    deferred_remote_candidates: &mut VecDeque<(IceCandidate, u8)>,
) {
    let deferred_count = deferred_remote_candidates.len();
    for _ in 0..deferred_count {
        let Some((candidate, attempts)) = deferred_remote_candidates.pop_front() else {
            break;
        };
        let add_result = runtime.block_on(peer_connection.add_ice_candidate(RTCIceCandidateInit {
            candidate: candidate.candidate.clone(),
            sdp_mid: (!candidate.sdp_mid.is_empty()).then_some(candidate.sdp_mid.clone()),
            sdp_mline_index: Some(candidate.sdp_mline_index as u16),
            username_fragment: None,
        }));
        match add_result {
            Ok(()) => {
                *applied_remote_candidate_count += 1;
                if let Ok(mut status) = transport_status.lock() {
                    status.set_applied_remote_candidate_count(
                        session_id,
                        *applied_remote_candidate_count as u32,
                    );
                }
            }
            Err(err) => {
                if attempts < MAX_DEFERRED_REMOTE_CANDIDATE_RETRIES {
                    deferred_remote_candidates.push_back((candidate, attempts + 1));
                } else if let Ok(mut status) = transport_status.lock() {
                    status.record_error(
                        session_id,
                        format!(
                            "remote ICE candidate still failed after {} retries: {}",
                            attempts, err
                        ),
                    );
                }
            }
        }
    }
}

fn write_video_packet(
    runtime: &tokio::runtime::Runtime,
    video_channel: &Arc<RTCDataChannel>,
    packet: crate::video::EncodedVideoPacket,
    packetizer: &mut RtpVideoPacketizer,
    transport_status: &SharedTransportStatusState,
    video_streams: &SharedVideoStreamState,
    bwe: &Arc<Mutex<BweController>>,
) -> Result<(), String> {
    let buffered = runtime.block_on(video_channel.buffered_amount());
    if let Some(next_kbps) = bwe
        .lock()
        .ok()
        .and_then(|mut ctrl| ctrl.on_buffer_pressure(buffered))
    {
        if let Ok(mut stream_state) = video_streams.lock() {
            stream_state.set_bwe_bitrate_kbps(&packet.session_id, next_kbps);
        }
    }
    if buffered > MAX_VIDEO_BUFFERED_AMOUNT && !packet.is_keyframe {
        if let Ok(mut stream_state) = video_streams.lock() {
            let _ = stream_state.request_keyframe(&packet.session_id);
        }
        return Ok(());
    }
    let packet_len = packet.packet_len;
    let messages = packetizer.packetize_access_unit(
        packet.codec,
        &packet.bytes,
        packet.created_at_ms,
        packet.is_keyframe,
    )?;
    let should_pace = messages.len() > 12;
    runtime
        .block_on(async {
            for (idx, msg) in messages.into_iter().enumerate() {
                video_channel.send(&Bytes::from(msg)).await?;
                // Spread large frame bursts gently to prevent UDP/SO_RCVBUF microburst drops.
                if should_pace && (idx + 1) % 4 == 0 {
                    tokio::time::sleep(Duration::from_micros(750)).await;
                }
            }
            Ok::<(), webrtc::Error>(())
        })
        .map_err(|err| format!("DataChannel send failed: {err}"))?;
    if let Ok(mut status) = transport_status.lock() {
        status.record_sample_written(&packet.session_id, packet_len);
    }
    Ok(())
}

fn proto_candidate(session_id: &str, candidate: &RTCIceCandidateInit) -> IceCandidate {
    IceCandidate {
        session_id: session_id.to_string(),
        candidate: candidate.candidate.clone(),
        sdp_mid: candidate.sdp_mid.clone().unwrap_or_default(),
        sdp_mline_index: candidate.sdp_mline_index.unwrap_or_default() as u32,
    }
}

impl TransportStatusState {
    pub fn set_diagnostics(&mut self, diagnostics: crate::diagnostics::SharedDiagnosticBuffer) {
        self.diagnostics = Some(diagnostics);
    }
    pub fn begin_session(&mut self, session_id: String) {
        self.active_session_id = Some(session_id.clone());
        self.snapshot = TransportStatusSnapshot {
            session_id,
            peer_connection_state: "Starting".to_string(),
            updated_at_ms: now_ms(),
            ..TransportStatusSnapshot::default()
        };
    }

    pub fn record_peer_connection_state(&mut self, session_id: &str, state: String) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        if state.eq_ignore_ascii_case("Connected") {
            self.snapshot.latest_error.clear();
        }
        if self.snapshot.peer_connection_state != state {
            if let Some(diagnostics) = &self.diagnostics {
                if let Ok(mut d) = diagnostics.lock() {
                    if state == "Connected" {
                        d.health(
                            Some(session_id),
                            "transport",
                            true,
                            "MEDIA_CONNECTION_RECOVERED",
                        );
                    } else if state == "Disconnected" || state == "Failed" {
                        d.health(
                            Some(session_id),
                            "transport",
                            false,
                            "MEDIA_CONNECTION_INTERRUPTED",
                        );
                    }
                }
            }
        }
        self.snapshot.peer_connection_state = state;
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn mark_remote_answer_applied(&mut self, session_id: &str) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.snapshot.remote_answer_applied = true;
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn set_applied_remote_candidate_count(&mut self, session_id: &str, count: u32) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.snapshot.applied_remote_candidate_count = count;
        self.snapshot.latest_error.clear();
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn record_sample_written(&mut self, session_id: &str, packet_len: usize) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.snapshot.sent_sample_count += 1;
        self.snapshot.latest_sent_packet_len = packet_len;
        self.snapshot.latest_error.clear();
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn record_error(&mut self, session_id: &str, error: String) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.snapshot.latest_error = error;
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn finish_session(&mut self, session_id: &str) {
        if self.active_session_id.as_deref() != Some(session_id) {
            return;
        }
        self.active_session_id = None;
        self.snapshot.updated_at_ms = now_ms();
    }

    pub fn snapshot(&self) -> TransportStatusSnapshot {
        self.snapshot.clone()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn route_a_offer_bundles_sendonly_opus_and_sctp_without_video_mline() {
        let sessions = Arc::new(Mutex::new(crate::session::SessionRegistry::default()));
        let id = sessions
            .lock()
            .unwrap()
            .activate_preparing(
                String::new(),
                "phone".into(),
                "pc".into(),
                String::new(),
                crate::generated::v1::VideoSessionSpec::default(),
            )
            .unwrap()
            .session_id;
        sessions.lock().unwrap().set_audio(
            &id,
            crate::audio::audio_spec(&crate::generated::v1::AudioPreference::default()).unwrap(),
            false,
        );
        let video = Arc::new(Mutex::new(crate::video::VideoStreamState::default()));
        video.lock().unwrap().begin_session(id.clone());
        let signaling = Arc::new(Mutex::new(crate::signaling::SignalingState::default()));
        signaling.lock().unwrap().begin_session(id.clone());
        let status = Arc::new(Mutex::new(TransportStatusState::default()));
        spawn_webrtc_transport_loop(
            Arc::clone(&sessions),
            Arc::clone(&video),
            Arc::clone(&signaling),
            status,
            Arc::new(Mutex::new(crate::audio::AudioStreamState::default())),
            Arc::new(Mutex::new(crate::input::InputState::default())),
            id.clone(),
        )
        .unwrap()
        .recv_timeout(Duration::from_secs(4))
        .unwrap()
        .unwrap();
        let offer = signaling.lock().unwrap().local_offer(&id).unwrap().sdp;
        sessions.lock().unwrap().mark_disconnected(&id);
        assert!(!offer.contains("m=video "));
        assert!(offer.contains("m=audio "));
        assert!(offer.contains("opus/48000/2"));
        assert!(offer.contains("m=application "));
        let bundle = offer
            .lines()
            .find(|line| line.starts_with("a=group:BUNDLE "))
            .unwrap();
        assert_eq!(bundle.split_whitespace().count(), 3); // audio + SCTP (video/input/tools)
        for candidate in signaling.lock().unwrap().local_candidates_snapshot(&id) {
            assert!(!candidate.sdp_mid.is_empty());
            assert_eq!(candidate.sdp_mline_index, 0);
        }
    }
}
