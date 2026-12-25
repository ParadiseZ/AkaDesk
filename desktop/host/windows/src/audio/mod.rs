#[cfg(windows)]
mod opus;
#[cfg(windows)]
mod wasapi;
#[cfg(windows)]
mod wasapi_render;

#[cfg(windows)]
pub use opus::StreamingOpusEncoder;
#[cfg(windows)]
pub use wasapi::{restore_output_setting, WindowsAudioBackend};
#[cfg(windows)]
pub use wasapi_render::{StreamingOpusDecoder, WasapiAudioRenderer};
