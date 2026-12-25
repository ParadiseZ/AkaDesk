package top.akadesk.app.controller

import akadesk.v1.VideoCodec

data class ControlledHostSummary(
    val serviceName: String,
    val deviceId: String,
    val displayName: String,
    val platform: String,
    val hostname: String,
    val appVersion: String,
    val hostAddress: String,
    val controlPort: Int,
    val pairedAdvertised: Boolean,
    val reachable: Boolean,
    val lastSeenMs: Long,
    val authState: HostAuthState = HostAuthState.Unknown,
)

data class ControllerPairRecord(
    val deviceId: String,
    val displayName: String,
    val hostAddress: String,
    val platform: String,
    val savedAtMs: Long,
)

data class ActiveRemoteSession(
    val host: ControlledHostSummary,
    val sessionId: String? = null,
    val stateLabel: String = "NEGOTIATING",
    val summary: String = "正在协商远控会话...",
    val startedAtMs: Long = System.currentTimeMillis(),
)

data class ControllerDisconnectNotice(
    val title: String,
    val message: String,
    val detail: String,
)

data class RemoteVideoPathDiagnosis(
    val title: String,
    val detail: String,
    val level: RemoteVideoDiagnosisLevel,
)

enum class RemoteVideoDiagnosisLevel {
    Info,
    Warning,
    Critical,
}

enum class HostAuthState {
    Unknown,
    PairingRequired,
    PairingPending,
    Authenticated,
    Failed,
}

enum class ControllerConnectMode(
    val title: String,
    val description: String,
) {
    TrustedRemembered(
        title = "记住后免密连接",
        description = "本机已保存配对凭证，直接发起远控。",
    ),
    VerificationCode(
        title = "输入验证码连接",
        description = "输入设备验证码后发起远控，适合首次配对和凭证失效后重连。",
    ),
    AwaitRemoteApproval(
        title = "等待对方允许",
        description = "发起远控请求并等待被控端桌面本地明确允许。",
    ),
}

enum class ControllerVideoCodecPreset(
    val storageKey: String,
    val title: String,
    val detail: String,
    val wireCodec: VideoCodec?,
    val runtimeReady: Boolean,
) {
    Auto(
        storageKey = "auto",
        title = "自动（HEVC 优先）",
        detail = "优先硬件 HEVC，不支持时自动回退硬件 H.264。",
        wireCodec = VideoCodec.VIDEO_CODEC_UNSPECIFIED,
        runtimeReady = true,
    ),
    Hevc(
        storageKey = "hevc",
        title = "H.265 / HEVC（硬解）",
        detail = "路线 A 原生 MediaCodec 硬解，不支持时回退硬件 H.264。",
        wireCodec = VideoCodec.VIDEO_CODEC_HEVC,
        runtimeReady = true,
    ),
    H264(
        storageKey = "h264",
        title = "H.264（硬解）",
        detail = "路线 A 原生 MediaCodec H.264 硬解。",
        wireCodec = VideoCodec.VIDEO_CODEC_H264,
        runtimeReady = true,
    ),
    ;

    companion object {
        fun fromStorageKey(storageKey: String?): ControllerVideoCodecPreset {
            return entries.firstOrNull { it.storageKey == storageKey } ?: Auto
        }
    }
}
