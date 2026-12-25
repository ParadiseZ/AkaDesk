use crate::approval::{
    PendingRemoteRequestSnapshot as RuntimePendingRemoteRequestSnapshot, PendingRemoteRequestStore,
    SharedPendingRemoteRequestStore,
};
use crate::control::{
    default_capability_flags, default_host_identity, ControlPlaneState, DEFAULT_CONTROL_PORT,
};
use crate::diagnostics::{DiagnosticBuffer, SharedDiagnosticBuffer};
use crate::events::{SharedStateSignal, StateSignal};
use crate::generated::v1::DevicePresence;
use crate::generated::v1::SessionState;
use crate::pairing::{load_runtime_base_dir, HostIdentity, PairingStore, SharedPairingStore};
use crate::session::{SessionRegistry, SharedSessionRegistry};
use crate::settings::HostSettingsStore;
use crate::signaling::{SharedSignalingState, SignalingState};
use crate::transport::{SharedTransportStatusState, TransportStatusState};
use crate::video::{SharedVideoStreamState, VideoStreamState};
use host_ipc::types::{
    CapabilitySnapshot, CapabilitySnapshotChanged, DiagnosticsChanged, DiagnosticsResponse,
    HostIdentitySnapshot, HostOverviewChanged, HostOverviewResponse, HostOverviewSnapshot,
    HostSettingsSnapshot, InputCapabilitySnapshot,
    PendingRemoteRequestSnapshot as IpcPendingRemoteRequestSnapshot,
    RefreshTemporaryVerificationCodeResponse, RespondPendingRemoteRequestResponse,
    RuntimeStatusChanged, RuntimeStatusResponse, RuntimeStatusSnapshot, UpdateHostSettingsResponse,
    VideoStreamSnapshot as IpcVideoStreamSnapshot,
};
use std::io;
use std::sync::{Arc, Mutex};

#[derive(Debug)]
pub struct RuntimeService {
    host_identity: HostIdentity,
    sessions: SharedSessionRegistry,
    control_state: ControlPlaneState,
    settings: Arc<Mutex<HostSettingsStore>>,
    pending_remote_requests: SharedPendingRemoteRequestStore,
    video_streams: SharedVideoStreamState,
    diagnostics: SharedDiagnosticBuffer,
    state_signal: SharedStateSignal,
    controller: Arc<crate::controller::ControllerSessionManager>,
}

impl RuntimeService {
    pub fn new() -> io::Result<Self> {
        let base_dir = load_runtime_base_dir();
        Self::new_in(&base_dir)
    }

    pub fn new_in(base_dir: &std::path::Path) -> io::Result<Self> {
        let host_identity = HostIdentity::load_or_create(base_dir)?;
        let state_signal: SharedStateSignal = Arc::new(StateSignal::default());
        let audio_streams = Arc::new(Mutex::new(crate::audio::AudioStreamState::new(base_dir)));
        let had_display_journal = base_dir.join("display_restore.json").exists();
        let had_audio_journal = base_dir.join("audio_restore.json").exists();
        let mut display_state = crate::display::DisplayState::new(base_dir);
        let display_restore_error = display_state.recover().err();
        let display = Arc::new(Mutex::new(display_state));
        #[cfg(windows)]
        let audio_restore_error = crate::audio::recover_audio_output(base_dir).err();
        let mut settings_store = HostSettingsStore::load(&base_dir)?;
        settings_store.set_signal(Arc::clone(&state_signal));
        let settings = Arc::new(Mutex::new(settings_store));
        let mut diagnostics_buffer = DiagnosticBuffer::default();
        diagnostics_buffer.set_signal(Arc::clone(&state_signal));
        #[cfg(windows)]
        if let Some(error) = audio_restore_error {
            let _ = error;
            diagnostics_buffer.health(None, "audio-restore", false, "AUDIO_OUTPUT_RESTORE_FAILED");
        } else if had_audio_journal {
            diagnostics_buffer.record("info", "AUDIO_OUTPUT_RESTORE_SUCCEEDED", None);
        }
        let diagnostics: SharedDiagnosticBuffer = Arc::new(Mutex::new(diagnostics_buffer));
        if let Some(error) = display_restore_error {
            diagnostics.lock().unwrap().health(
                None,
                "display-restore",
                false,
                "DISPLAY_RESTORE_FAILED",
            );
            let _ = error;
        } else if had_display_journal {
            diagnostics
                .lock()
                .unwrap()
                .record("info", "DISPLAY_RESTORE_SUCCEEDED", None);
        }
        let pairing_store: SharedPairingStore =
            Arc::new(Mutex::new(PairingStore::load(&base_dir)?));
        let mut session_registry = SessionRegistry::default();
        session_registry.set_signal(Arc::clone(&state_signal));
        session_registry.set_diagnostics(Arc::clone(&diagnostics));
        let sessions: SharedSessionRegistry = Arc::new(Mutex::new(session_registry));
        let mut pending_request_store = PendingRemoteRequestStore::default();
        pending_request_store.set_signal(Arc::clone(&state_signal));
        let pending_remote_requests: SharedPendingRemoteRequestStore =
            Arc::new(Mutex::new(pending_request_store));
        let video_streams: SharedVideoStreamState =
            Arc::new(Mutex::new(VideoStreamState::default()));
        let signaling: SharedSignalingState = Arc::new(Mutex::new(SignalingState::default()));
        let transport_status: SharedTransportStatusState =
            Arc::new(Mutex::new(TransportStatusState::default()));
        video_streams
            .lock()
            .unwrap()
            .set_diagnostics(Arc::clone(&diagnostics));
        transport_status
            .lock()
            .unwrap()
            .set_diagnostics(Arc::clone(&diagnostics));
        let device_identity = default_host_identity(
            host_identity.device_id.clone(),
            host_identity.display_name.clone(),
            host_identity.hostname.clone(),
            host_identity.app_version.clone(),
        );
        let control_state = ControlPlaneState {
            diagnostics: Arc::clone(&diagnostics),
            host_identity: device_identity.clone(),
            advertised_presence: DevicePresence {
                identity: Some(device_identity),
                lan_address: String::new(),
                control_port: std::env::var("AKADESK_CONTROL_PORT")
                    .ok()
                    .map(|p| p.parse::<u16>())
                    .transpose()
                    .map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidInput, "Invalid AKADESK_CONTROL_PORT")
                    })?
                    .unwrap_or(DEFAULT_CONTROL_PORT) as u32,
                paired: false,
                reachable: true,
                last_seen_ms: crate::pairing::now_ms(),
            },
            capability_flags: default_capability_flags(),
            pairing_store,
            sessions: Arc::clone(&sessions),
            settings: Arc::clone(&settings),
            pending_remote_requests: Arc::clone(&pending_remote_requests),
            video_streams: Arc::clone(&video_streams),
            signaling: Arc::clone(&signaling),
            transport_status: Arc::clone(&transport_status),
            pairing_attempts: Arc::new(Mutex::new(crate::auth::PairingAttemptLimiter::default())),
            audio_streams,
            input: Arc::new(Mutex::new(crate::input::InputState::default())),
            display,
        };
        if let Ok(mut buffer) = diagnostics.lock() {
            buffer.push(
                "info",
                "HOST_RUNTIME_READY",
                format!(
                    "Host runtime ready on control port {}.",
                    control_state.advertised_presence.control_port
                ),
            );
        }
        let controller = Arc::new(crate::controller::ControllerSessionManager::new(
            base_dir,
            host_identity.device_id.clone(),
            host_identity.display_name.clone(),
            Arc::clone(&diagnostics),
            Arc::clone(&state_signal),
        ));
        Ok(Self {
            host_identity,
            sessions,
            control_state,
            settings,
            pending_remote_requests,
            video_streams,
            diagnostics,
            state_signal,
            controller,
        })
    }

    pub fn state_events(&self) -> &SharedStateSignal {
        &self.state_signal
    }

    pub fn stop_session(
        &self,
        session_id: &str,
    ) -> io::Result<host_ipc::types::StopSessionResponse> {
        let stopped = self
            .sessions
            .lock()
            .map_err(lock_err)?
            .mark_disconnected(session_id)
            .is_some();
        if stopped {
            self.reap_finished_session()?;
        }
        Ok(host_ipc::types::StopSessionResponse {
            session_id: session_id.to_owned(),
            stopped,
            error: None,
        })
    }

    pub fn reap_finished_session(&self) -> io::Result<()> {
        crate::control::reap_finished_session(&self.control_state)
    }

    pub fn sessions(&self) -> &SharedSessionRegistry {
        &self.sessions
    }

    pub fn control_state(&self) -> &ControlPlaneState {
        &self.control_state
    }

    pub fn video_streams(&self) -> &SharedVideoStreamState {
        &self.video_streams
    }

    pub fn controller(&self) -> &Arc<crate::controller::ControllerSessionManager> {
        &self.controller
    }

    pub fn discover_devices(&self, timeout_ms: u32) -> host_ipc::types::DiscoverDevicesResponse {
        let timeout = std::time::Duration::from_millis(timeout_ms.clamp(200, 5_000) as u64);
        match crate::discovery::browse_presence(timeout, &self.host_identity.device_id) {
            Ok(list) => host_ipc::types::DiscoverDevicesResponse {
                devices: list
                    .into_iter()
                    .filter_map(|p| {
                        let id = p.identity?;
                        let platform = match id.platform {
                            x if x == crate::generated::v1::PlatformKind::Windows as i32 => {
                                "windows"
                            }
                            x if x == crate::generated::v1::PlatformKind::Android as i32 => {
                                "android"
                            }
                            x if x == crate::generated::v1::PlatformKind::Linux as i32 => "linux",
                            x if x == crate::generated::v1::PlatformKind::Macos as i32 => "macos",
                            _ => "unknown",
                        }
                        .to_string();
                        Some(host_ipc::types::DiscoveredDeviceSnapshot {
                            device_id: id.device_id,
                            display_name: id.display_name,
                            hostname: id.hostname,
                            platform,
                            lan_address: p.lan_address,
                            control_port: p.control_port,
                            paired: p.paired,
                            last_seen_ms: p.last_seen_ms,
                        })
                    })
                    .collect(),
                error: None,
            },
            Err(err) => host_ipc::types::DiscoverDevicesResponse {
                devices: Vec::new(),
                error: Some(host_ipc::types::ErrorInfo {
                    code: "DISCOVERY_FAILED".to_string(),
                    message: err.to_string(),
                    retryable: true,
                    detail: String::new(),
                }),
            },
        }
    }

    pub fn start_controller_session(
        &self,
        request: host_ipc::types::StartControllerSessionRequest,
    ) -> host_ipc::types::StartControllerSessionResponse {
        match self.controller.start_session(request) {
            Ok(session) => host_ipc::types::StartControllerSessionResponse {
                session_id: session.session_id.clone(),
                accepted: true,
                session: Some(session),
                error: None,
            },
            Err(err) => host_ipc::types::StartControllerSessionResponse {
                session_id: String::new(),
                accepted: false,
                session: None,
                error: Some(host_ipc::types::ErrorInfo {
                    code: "CONTROLLER_START_FAILED".to_string(),
                    message: err,
                    retryable: false,
                    detail: String::new(),
                }),
            },
        }
    }

    pub fn stop_controller_session(
        &self,
        session_id: &str,
    ) -> host_ipc::types::StopControllerSessionResponse {
        let stopped = self.controller.stop_session(session_id);
        host_ipc::types::StopControllerSessionResponse {
            session_id: session_id.to_string(),
            stopped,
            error: None,
        }
    }

    pub fn controller_session_response(&self) -> host_ipc::types::ControllerSessionResponse {
        host_ipc::types::ControllerSessionResponse {
            session: self.controller.snapshot(),
            error: None,
        }
    }

    pub fn ipc_controller_session_changed(&self) -> host_ipc::types::ControllerSessionChanged {
        self.controller.changed_event()
    }

    pub fn runtime_status_response(&self) -> RuntimeStatusResponse {
        RuntimeStatusResponse {
            status: self.ipc_runtime_status_changed().status,
            error: None,
        }
    }

    pub fn capability_snapshot_response(&self) -> host_ipc::types::CapabilitySnapshotResponse {
        host_ipc::types::CapabilitySnapshotResponse {
            snapshot: self.ipc_capability_snapshot_changed().snapshot,
            error: None,
        }
    }

    pub fn ipc_runtime_status_changed(&self) -> RuntimeStatusChanged {
        RuntimeStatusChanged {
            status: Some(self.runtime_status_snapshot()),
        }
    }

    pub fn ipc_capability_snapshot_changed(&self) -> CapabilitySnapshotChanged {
        CapabilitySnapshotChanged {
            snapshot: Some(CapabilitySnapshot {
                supports_audio: self.control_state.capability_flags.supports_audio,
                supports_input: self.control_state.capability_flags.supports_input,
                supports_display_control: self
                    .control_state
                    .capability_flags
                    .supports_display_control,
                input: Some(InputCapabilitySnapshot {
                    supports_pointer: cfg!(windows),
                    supports_scroll: cfg!(windows),
                    supports_keyboard: cfg!(windows),
                }),
                updated_at_ms: self.runtime_status_snapshot().updated_at_ms,
            }),
        }
    }

    pub fn host_overview_response(&self) -> HostOverviewResponse {
        HostOverviewResponse {
            overview: self.host_overview_snapshot(),
            error: None,
        }
    }

    pub fn ipc_host_overview_changed(&self) -> HostOverviewChanged {
        HostOverviewChanged {
            overview: self.host_overview_snapshot(),
        }
    }

    pub fn update_host_settings(
        &self,
        settings: HostSettingsSnapshot,
    ) -> io::Result<UpdateHostSettingsResponse> {
        let updated_settings = self.settings.lock().map_err(lock_err)?.update(settings)?;
        if !updated_settings.allow_remote_assistance {
            let session_id = self
                .sessions
                .lock()
                .map_err(lock_err)?
                .active_session_id()
                .map(|id| id.0.clone());
            if let Some(session_id) = session_id {
                self.stop_session(&session_id)?;
            }
        }
        if let Ok(mut buffer) = self.diagnostics.lock() {
            buffer.push(
                "info",
                "HOST_SETTINGS_UPDATED",
                format!(
                    "Remote assistance updated: allow_remote_assistance={}, verification_mode={}",
                    updated_settings.allow_remote_assistance, updated_settings.verification_mode
                ),
            );
        }
        Ok(UpdateHostSettingsResponse {
            overview: self.host_overview_snapshot(),
            error: None,
        })
    }

    pub fn refresh_temporary_verification_code(
        &self,
    ) -> io::Result<RefreshTemporaryVerificationCodeResponse> {
        let _updated_settings = self
            .settings
            .lock()
            .map_err(lock_err)?
            .refresh_temporary_code()?;
        if let Ok(mut buffer) = self.diagnostics.lock() {
            buffer.push(
                "info",
                "HOST_TEMP_CODE_REFRESHED",
                "Temporary verification code refreshed.",
            );
        }
        Ok(RefreshTemporaryVerificationCodeResponse {
            overview: self.host_overview_snapshot(),
            error: None,
        })
    }

    pub fn respond_pending_remote_request(
        &self,
        request_id: &str,
        allow: bool,
    ) -> io::Result<RespondPendingRemoteRequestResponse> {
        let handled = self
            .pending_remote_requests
            .lock()
            .map_err(lock_err)?
            .respond(request_id, allow);
        if !handled {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "该远控请求已结束，请确认当前请求",
            ));
        }
        if let Ok(mut buffer) = self.diagnostics.lock() {
            if handled {
                buffer.push(
                    if allow { "info" } else { "warning" },
                    if allow {
                        "REMOTE_ASSIST_REQUEST_ALLOWED"
                    } else {
                        "REMOTE_ASSIST_REQUEST_REJECTED"
                    },
                    if allow {
                        "Desktop shell allowed the pending remote assistance request."
                    } else {
                        "Desktop shell rejected the pending remote assistance request."
                    },
                );
            }
        }
        Ok(RespondPendingRemoteRequestResponse {
            overview: self.host_overview_snapshot(),
            error: None,
        })
    }

    pub fn diagnostics_response(&self) -> DiagnosticsResponse {
        DiagnosticsResponse {
            entries: self.diagnostic_entries(),
            error: None,
            snapshot: self.diagnostics.lock().ok().map(|b| b.snapshot()),
        }
    }

    pub fn ipc_diagnostics_changed(&self) -> DiagnosticsChanged {
        DiagnosticsChanged {
            entries: self.diagnostic_entries(),
            snapshot: self.diagnostics.lock().ok().map(|b| b.snapshot()),
        }
    }

    fn host_overview_snapshot(&self) -> Option<HostOverviewSnapshot> {
        let pending_remote_request = self
            .pending_remote_requests
            .lock()
            .ok()
            .and_then(|mut store| {
                store.clear_expired();
                store.snapshot()
            })
            .map(IpcPendingRemoteRequestSnapshot::from);
        let settings = self.settings.lock().ok().map(|store| store.snapshot());
        let video_stream = self
            .video_streams
            .lock()
            .ok()
            .map(|streams| streams.snapshot())
            .map(IpcVideoStreamSnapshot::from);
        let paired_controller_count = self
            .control_state
            .pairing_store
            .lock()
            .ok()
            .map(|store| store.count() as u32)
            .unwrap_or_default();
        let active_controller_id = self.sessions.lock().ok().and_then(|sessions| {
            sessions
                .active
                .as_ref()
                .filter(|session| session.closed_at_ms == 0)
                .map(|session| session.controller_device_id.clone())
        });
        let active_controller_display_name = active_controller_id.map(|id| {
            self.control_state
                .pairing_store
                .lock()
                .ok()
                .and_then(|store| store.controller_display_name(&id))
                .unwrap_or(id)
        });
        Some(HostOverviewSnapshot {
            identity: Some(HostIdentitySnapshot {
                device_id: self.host_identity.device_id.clone(),
                display_name: self.host_identity.display_name.clone(),
                hostname: self.host_identity.hostname.clone(),
                app_version: self.host_identity.app_version.clone(),
                platform: self.host_identity.platform.clone(),
            }),
            settings,
            paired_controller_count,
            control_port: self.control_state.advertised_presence.control_port as u32,
            active_controller_display_name,
            updated_at_ms: crate::pairing::now_ms(),
            pending_remote_request,
            video_stream,
        })
    }

    fn diagnostic_entries(&self) -> Vec<host_ipc::types::DiagnosticEntry> {
        self.diagnostics
            .lock()
            .map(|buffer| buffer.entries())
            .unwrap_or_default()
    }
}

impl RuntimeService {
    fn runtime_status_snapshot(&self) -> RuntimeStatusSnapshot {
        let now = crate::pairing::now_ms();
        let degraded = self
            .diagnostics
            .lock()
            .map(|d| d.snapshot().degraded)
            .unwrap_or(true);
        let Ok(sessions) = self.sessions.lock() else {
            return RuntimeStatusSnapshot {
                state_label: "DEGRADED".to_string(),
                active_session_id: None,
                updated_at_ms: now,
                active_started_at_ms: 0,
            };
        };
        let Some(session) = sessions.active.as_ref() else {
            return RuntimeStatusSnapshot {
                state_label: if degraded { "DEGRADED" } else { "READY" }.to_string(),
                active_session_id: None,
                updated_at_ms: now,
                active_started_at_ms: 0,
            };
        };
        let label = if degraded {
            "DEGRADED"
        } else if session.closed_at_ms > 0 {
            "READY"
        } else {
            runtime_state_label_for_session_state(session.state)
        };
        RuntimeStatusSnapshot {
            state_label: label.to_string(),
            active_session_id: (session.closed_at_ms == 0).then(|| session.session_id.0.clone()),
            updated_at_ms: session.updated_at_ms,
            active_started_at_ms: session.created_at_ms,
        }
    }
}

impl Default for RuntimeService {
    fn default() -> Self {
        Self::new().expect("failed to initialize runtime service")
    }
}

fn lock_err<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::new(io::ErrorKind::Other, "runtime state lock poisoned")
}

fn runtime_state_label_for_session_state(state: i32) -> &'static str {
    match state {
        x if x == SessionState::Negotiating as i32
            || x == SessionState::Preparing as i32
            || x == SessionState::Connecting as i32 =>
        {
            "SESSION_PREPARING"
        }
        x if x == SessionState::Streaming as i32 => "STREAMING",
        x if x == SessionState::Disconnecting as i32 => "STOPPING",
        x if x == SessionState::Failed as i32 => "ERROR",
        _ => "READY",
    }
}

impl From<RuntimePendingRemoteRequestSnapshot> for IpcPendingRemoteRequestSnapshot {
    fn from(value: RuntimePendingRemoteRequestSnapshot) -> Self {
        Self {
            request_id: value.request_id,
            controller_device_id: value.controller_device_id,
            controller_display_name: value.controller_display_name,
            connection_method: value.connection_method,
            requested_at_ms: value.requested_at_ms,
            expires_at_ms: value.expires_at_ms,
        }
    }
}

impl From<crate::video::VideoStreamSnapshot> for IpcVideoStreamSnapshot {
    fn from(value: crate::video::VideoStreamSnapshot) -> Self {
        Self {
            session_id: value.session_id,
            packet_count: value.packet_count,
            keyframe_count: value.keyframe_count,
            latest_packet_len: value.latest_packet_len as u64,
            latest_frame_source_label: value.latest_frame_source_label,
            latest_error: value.latest_error,
            updated_at_ms: value.updated_at_ms,
        }
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    #[test]
    fn runtime_status_and_ipc_summary_follow_actual_transport_transitions() {
        let path = std::env::temp_dir().join(format!(
            "akadesk-m8-{}",
            crate::pairing::generate_pair_token()
        ));
        let service = RuntimeService::new_in(&path).unwrap();
        let id = service
            .sessions
            .lock()
            .unwrap()
            .activate_preparing(
                "".into(),
                "owner".into(),
                "host".into(),
                "".into(),
                Default::default(),
            )
            .unwrap()
            .session_id;
        service.sessions.lock().unwrap().mark_streaming(&id);
        let mut transport = service.control_state.transport_status.lock().unwrap();
        transport.begin_session(id.clone());
        transport.record_peer_connection_state(&id, "Connected".into());
        transport.record_peer_connection_state(&id, "Disconnected".into());
        assert_eq!(
            service
                .runtime_status_response()
                .status
                .unwrap()
                .state_label,
            "DEGRADED"
        );
        assert!(service.diagnostics_response().snapshot.unwrap().degraded);
        transport.record_peer_connection_state(&id, "Connected".into());
        drop(transport);
        assert_eq!(
            service
                .runtime_status_response()
                .status
                .unwrap()
                .state_label,
            "STREAMING"
        );
        service.stop_session(&id).unwrap();
        let summary = service.diagnostics_response().snapshot.unwrap();
        assert_eq!(
            summary.last_session_closed_event.unwrap().code,
            "SESSION_CLOSED"
        );
        assert!(!summary.degraded);
        assert!(service
            .runtime_status_response()
            .status
            .unwrap()
            .active_session_id
            .is_none());
        drop(service);
        std::fs::remove_dir_all(path).unwrap();
    }
}
