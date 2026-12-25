pub mod audio;
pub mod cap;
pub mod decode;
pub mod display;
pub mod encode;
pub mod input;
pub mod render;
#[cfg(windows)]
pub mod tools;

#[derive(Debug, Default)]
pub struct WindowsPlatformPorts;
