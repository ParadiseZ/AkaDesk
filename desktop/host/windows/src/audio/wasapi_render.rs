use opus::{Channels, Decoder};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

pub struct StreamingOpusDecoder {
    decoder: Decoder,
    scratch: Vec<f32>,
}

impl StreamingOpusDecoder {
    pub fn new() -> Result<Self, String> {
        let decoder = Decoder::new(48_000, Channels::Stereo)
            .map_err(|e| format!("Failed to initialize Opus decoder: {e}"))?;
        // Up to 120 ms stereo at 48 kHz = 5760 frames * 2 channels.
        Ok(Self {
            decoder,
            scratch: vec![0.0f32; 5760 * 2],
        })
    }

    pub fn decode_packet(&mut self, payload: &[u8]) -> Result<Vec<f32>, String> {
        let frames = self
            .decoder
            .decode_float(payload, &mut self.scratch, false)
            .map_err(|e| format!("Opus decode failed: {e}"))?;
        Ok(self.scratch[..frames * 2].to_vec())
    }

    pub fn decode_plc(&mut self) -> Result<Vec<f32>, String> {
        let frames = self
            .decoder
            .decode_float(&[], &mut self.scratch[..1920], false)
            .map_err(|e| format!("Opus PLC decode failed: {e}"))?;
        Ok(self.scratch[..frames * 2].to_vec())
    }
}

struct ComApartment {
    uninit: bool,
}
impl ComApartment {
    fn mta() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { uninit: true })
        } else if hr.0 == 0x80010106_u32 as i32 {
            Ok(Self { uninit: false })
        } else {
            Err(format!("WASAPI renderer CoInitializeEx failed: {hr:?}"))
        }
    }
}
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// Shared-mode WASAPI renderer for decoded 48 kHz stereo float32 PCM frames.
pub struct WasapiAudioRenderer {
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    muted: Arc<AtomicBool>,
    _com: ComApartment,
}

impl WasapiAudioRenderer {
    pub fn open(muted: Arc<AtomicBool>) -> Result<Self, String> {
        let com = ComApartment::mta()?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| format!("IMMDeviceEnumerator failed: {e}"))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("GetDefaultAudioEndpoint(eRender) failed: {e}"))?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("Activate IAudioClient failed: {e}"))?;
            let format = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: 2,
                nSamplesPerSec: 48_000,
                nAvgBytesPerSec: 48_000 * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            // 100 ms ring buffer balances low latency against minor network jitter.
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    1_000_000,
                    0,
                    &format,
                    None,
                )
                .map_err(|e| format!("IAudioClient::Initialize(render) failed: {e}"))?;
            let buffer_frames = client
                .GetBufferSize()
                .map_err(|e| format!("GetBufferSize failed: {e}"))?;
            let render: IAudioRenderClient = client
                .GetService()
                .map_err(|e| format!("GetService IAudioRenderClient failed: {e}"))?;
            client
                .Start()
                .map_err(|e| format!("IAudioClient::Start(render) failed: {e}"))?;
            Ok(Self {
                client,
                render,
                buffer_frames,
                muted,
                _com: com,
            })
        }
    }

    pub fn write_stereo_f32(&self, interleaved: &[f32]) -> Result<(), String> {
        let total_frames = interleaved.len() / 2;
        if total_frames == 0 {
            return Ok(());
        }
        let muted = self.muted.load(Ordering::Relaxed);
        let mut offset = 0usize;
        while offset < total_frames {
            let padding = unsafe { self.client.GetCurrentPadding() }
                .map_err(|e| format!("GetCurrentPadding failed: {e}"))?;
            let available = self.buffer_frames.saturating_sub(padding) as usize;
            if available == 0 {
                // Drop oldest tail gently if audio backlog fills the 100 ms buffer.
                std::thread::sleep(std::time::Duration::from_millis(5));
                break;
            }
            let chunk = (total_frames - offset).min(available);
            unsafe {
                let ptr = self
                    .render
                    .GetBuffer(chunk as u32)
                    .map_err(|e| format!("IAudioRenderClient::GetBuffer failed: {e}"))?;
                if muted {
                    std::ptr::write_bytes(ptr, 0, chunk * 8);
                    self.render
                        .ReleaseBuffer(chunk as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
                        .map_err(|e| format!("ReleaseBuffer(silent) failed: {e}"))?;
                } else {
                    std::ptr::copy_nonoverlapping(
                        interleaved[offset * 2..(offset + chunk) * 2].as_ptr(),
                        ptr as *mut f32,
                        chunk * 2,
                    );
                    self.render
                        .ReleaseBuffer(chunk as u32, 0)
                        .map_err(|e| format!("ReleaseBuffer failed: {e}"))?;
                }
            }
            offset += chunk;
        }
        Ok(())
    }
}

impl Drop for WasapiAudioRenderer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::opus::StreamingOpusEncoder;

    #[test]
    fn opus_decoder_roundtrips_and_handles_plc() {
        let mut enc = StreamingOpusEncoder::new(64).unwrap();
        let mut dec = StreamingOpusDecoder::new().unwrap();
        let samples: Vec<f32> = (0..960)
            .flat_map(|i| {
                let s = (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.25;
                [s, s]
            })
            .collect();
        let encoded = enc.encode(&samples).unwrap();
        let pcm = dec.decode_packet(&encoded).unwrap();
        assert_eq!(pcm.len(), 1920);
        assert!(pcm.iter().any(|v| v.abs() > 0.05));
        let plc = dec.decode_plc().unwrap();
        assert_eq!(plc.len(), 1920);
    }
}
