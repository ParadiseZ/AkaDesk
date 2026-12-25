use crate::state::{
    AppState, DiscoveredDeviceView, HostSettingsInput, RemoteConnectRequest, ShellActionReceipt,
    ShellSettings, ShellSnapshot, StartControllerInput,
};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};

#[tauri::command]
pub fn bootstrap_shell(state: State<Arc<AppState>>) -> Result<ShellSnapshot, String> {
    state.bootstrap_snapshot().map_err(|err| {
        state.log_command_error("BOOTSTRAP_SHELL_FAILED", &err);
        "电脑服务暂不可用，请稍候重试".into()
    })
}

#[tauri::command]
pub fn refresh_shell(state: State<Arc<AppState>>) -> Result<ShellSnapshot, String> {
    state.bootstrap_snapshot().map_err(|err| {
        state.log_command_error("REFRESH_SHELL_FAILED", &err);
        "电脑服务暂不可用，请稍候重试".into()
    })
}

#[tauri::command]
pub fn save_shell_settings(
    app: AppHandle,
    state: State<Arc<AppState>>,
    settings: ShellSettings,
) -> Result<ShellSnapshot, String> {
    snapshot_command(
        &app,
        state,
        "SAVE_SHELL_SETTINGS_FAILED",
        move |app_state| app_state.save_shell_settings(settings),
    )
}

#[tauri::command]
pub fn update_host_settings(
    app: AppHandle,
    state: State<Arc<AppState>>,
    settings: HostSettingsInput,
) -> Result<ShellSnapshot, String> {
    snapshot_command(
        &app,
        state,
        "UPDATE_HOST_SETTINGS_FAILED",
        move |app_state| app_state.update_host_settings(settings),
    )
}

#[tauri::command]
pub fn refresh_temporary_verification_code(
    app: AppHandle,
    state: State<Arc<AppState>>,
) -> Result<ShellSnapshot, String> {
    snapshot_command(
        &app,
        state,
        "REFRESH_TEMPORARY_VERIFICATION_CODE_FAILED",
        |app_state| app_state.refresh_temporary_verification_code(),
    )
}

#[tauri::command]
pub fn queue_remote_connect(
    state: State<Arc<AppState>>,
    request: RemoteConnectRequest,
) -> Result<ShellActionReceipt, String> {
    state.queue_remote_connect(request).map_err(|err| {
        state.log_command_error("QUEUE_REMOTE_CONNECT_FAILED", &err);
        err
    })
}

#[tauri::command]
pub fn preview_incoming_request(
    app: AppHandle,
    state: State<Arc<AppState>>,
) -> Result<ShellSnapshot, String> {
    snapshot_command(
        &app,
        state,
        "PREVIEW_INCOMING_REQUEST_FAILED",
        |app_state| app_state.preview_incoming_request(),
    )
}

#[tauri::command]
pub fn respond_incoming_request(
    app: AppHandle,
    state: State<Arc<AppState>>,
    request_id: String,
    allow: bool,
) -> Result<ShellSnapshot, String> {
    snapshot_command(
        &app,
        state,
        "RESPOND_INCOMING_REQUEST_FAILED",
        move |app_state| app_state.respond_incoming_request(&request_id, allow),
    )
}

#[tauri::command]
pub fn disconnect_session(
    app: AppHandle,
    state: State<Arc<AppState>>,
) -> Result<ShellSnapshot, String> {
    snapshot_command(&app, state, "DISCONNECT_SESSION_FAILED", |app_state| {
        app_state.disconnect_session()
    })
}

#[tauri::command]
pub fn discover_devices(
    state: State<Arc<AppState>>,
    timeout_ms: Option<u32>,
) -> Result<Vec<DiscoveredDeviceView>, String> {
    state.discover_devices(timeout_ms.unwrap_or(1_200))
}

#[tauri::command]
pub fn start_controller_session(
    app: AppHandle,
    state: State<Arc<AppState>>,
    request: StartControllerInput,
) -> Result<ShellSnapshot, String> {
    snapshot_command(
        &app,
        state,
        "CONTROLLER_START_FAILED",
        move |app_state| app_state.start_controller_session(request),
    )
}

#[tauri::command]
pub fn stop_controller_session(
    app: AppHandle,
    state: State<Arc<AppState>>,
    session_id: String,
) -> Result<ShellSnapshot, String> {
    snapshot_command(
        &app,
        state,
        "CONTROLLER_STOP_FAILED",
        move |app_state| app_state.stop_controller_session(&session_id),
    )
}

fn emit_snapshot(app: &AppHandle, snapshot: &ShellSnapshot) {
    let _ = app.emit("shell://state", snapshot);
}

#[tauri::command]
pub fn export_diagnostics(state: State<Arc<AppState>>) -> Result<String, String> {
    state.export_diagnostics().map_err(|error| {
        state.log_command_error("DIAGNOSTIC_EXPORT_FAILED", &error);
        error
    })
}

fn snapshot_command<F>(
    app: &AppHandle,
    state: State<Arc<AppState>>,
    error_code: &str,
    action: F,
) -> Result<ShellSnapshot, String>
where
    F: FnOnce(&AppState) -> Result<ShellSnapshot, String>,
{
    match action(state.inner().as_ref()) {
        Ok(snapshot) => {
            emit_snapshot(app, &snapshot);
            Ok(snapshot)
        }
        Err(err) => {
            state.log_command_error(error_code, &err);
            Err(host_ipc::diagnostics::presentation(error_code).0.into())
        }
    }
}
