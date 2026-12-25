export interface RuntimeStatusView {
  stateLabel: string;
  activeSessionId: string | null;
  updatedAtMs: number;
}

export interface CapabilityView {
  supportsAudio: boolean;
  supportsInput: boolean;
  supportsDisplayControl: boolean;
  supportsPointer: boolean;
  supportsScroll: boolean;
  supportsKeyboard: boolean;
  updatedAtMs: number;
}

export interface HostIdentityView {
  deviceId: string;
  displayName: string;
  hostname: string;
  appVersion: string;
  platform: string;
}

export type VerificationMode = "TEMPORARY_CODE" | "CUSTOM_CODE" | "BOTH_CODES";
export type ConnectionMethod = "ACCESS_CODE" | "TRUST_ONLY" | "ACCESS_CODE_AND_CONSENT";

export interface HostSettingsView {
  allowRemoteAssistance: boolean;
  verificationMode: VerificationMode;
  connectionMethod: ConnectionMethod;
  notifyOnIncomingRequest: boolean;
  autoAcceptTrustedController: boolean;
  temporaryVerificationCode: string;
  customVerificationCode: string;
  refreshTemporaryCodeAfterControlledEnd: boolean;
  updatedAtMs: number;
}

export interface HostOverviewView {
  identity: HostIdentityView;
  settings: HostSettingsView;
  pairedControllerCount: number;
  controlPort: number;
  activeControllerDisplayName: string | null;
  updatedAtMs: number;
}

export interface ShellSettings {
  launchOnStartup: boolean;
  minimizeToTray: boolean;
  notificationsEnabled: boolean;
  lastRoute: string;
  lastRemoteDeviceId: string;
  lastAccessCode: string;
}

export interface ShellMessage {
  source: string;
  level: string;
  code: string;
  message: string;
  createdAtMs: number;
  eventId: string;
  category: string;
  sessionId: string | null;
  repeatCount: number;
  lastSeenMs: number;
  suggestedAction: string;
  retryable: boolean;
}

export interface DiagnosticSnapshotView {
  lastError: ShellMessage | null;
  lastWarning: ShellMessage | null;
  lastDegradedEvent: ShellMessage | null;
  lastDisplayRestoreResult: ShellMessage | null;
  lastAudioRestoreResult: ShellMessage | null;
  lastSessionClosedEvent: ShellMessage | null;
  degraded: boolean;
  updatedAtMs: number;
}

export interface IncomingRequestPreview {
  requestId: string;
  controllerName: string;
  deviceLabel: string;
  expiresAtMs: number;
}

export interface ActiveSessionPresentation {
  sessionId: string;
  role: "controller" | "controlled_host" | string;
  peerName: string;
  peerSubtitle: string;
  startedAtMs: number;
}

export interface ControllerSessionView {
  sessionId: string;
  stateLabel: string;
  hostDeviceId: string;
  peerName: string;
  hostAddress: string;
  controlPort: number;
  codecLabel: string;
  decoderName: string;
  width: number;
  height: number;
  fps: number;
  framesDecoded: number;
  packetsReceived: number;
  packetsLost: number;
  jitterMs: number;
  bitrateKbps: number;
  muted: boolean;
  relativeMouse: boolean;
  latestError: string;
  startedAtMs: number;
  updatedAtMs: number;
}

export interface DiscoveredDeviceView {
  deviceId: string;
  displayName: string;
  hostname: string;
  platform: string;
  lanAddress: string;
  controlPort: number;
  paired: boolean;
  lastSeenMs: number;
}

export interface StartControllerInput {
  hostAddress: string;
  controlPort?: number;
  hostDeviceId?: string;
  accessCode: string;
  requestedCodec?: "" | "HEVC" | "H264";
}

export interface ShellSnapshot {
  ready: boolean;
  runtimeStatusLabel: string;
  desktopUiState: string;
  supportsInput: boolean;
  runtimeStatus: RuntimeStatusView;
  capability: CapabilityView;
  hostOverview: HostOverviewView;
  shellSettings: ShellSettings;
  messages: ShellMessage[];
  diagnostics: DiagnosticSnapshotView;
  incomingRequest: IncomingRequestPreview | null;
  activeSession: ActiveSessionPresentation | null;
  controllerSession: ControllerSessionView | null;
  updatedAtMs: number;
}

export interface HostSettingsInput {
  allowRemoteAssistance: boolean;
  verificationMode: VerificationMode;
  connectionMethod: ConnectionMethod;
  notifyOnIncomingRequest: boolean;
  autoAcceptTrustedController: boolean;
  temporaryVerificationCode: string;
  customVerificationCode: string;
  refreshTemporaryCodeAfterControlledEnd: boolean;
}

export interface RemoteConnectRequest {
  remoteDeviceId: string;
  accessCode: string;
}

export interface ShellActionReceipt {
  accepted: boolean;
  message: string;
  createdAtMs: number;
}
