#[cfg(windows)]
pub mod mf;

#[derive(Debug, Default)]
pub struct WindowsEncodeBackendPlan {
    pub hevc_preferred: bool,
    pub h264_fallback: bool,
}
