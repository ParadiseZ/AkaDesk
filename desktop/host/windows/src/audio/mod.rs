#[cfg(windows)]
mod opus;
#[cfg(windows)]
mod wasapi;

#[cfg(windows)]
pub use opus::StreamingOpusEncoder;
#[cfg(windows)]
pub use wasapi::{restore_output_setting, WindowsAudioBackend};
