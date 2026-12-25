use opus::{Application, Bitrate, Channels, Encoder};

pub struct StreamingOpusEncoder {
    encoder: Encoder,
    output: Vec<u8>,
}

impl StreamingOpusEncoder {
    pub fn new(bitrate_kbps: u32) -> Result<Self, String> {
        let mut encoder = Encoder::new(48_000, Channels::Stereo, Application::Audio)
            .map_err(|e| format!("Failed to initialize Opus encoder: {e}"))?;
        let bps = (bitrate_kbps.clamp(32, 128) as i32) * 1000;
        encoder
            .set_bitrate(Bitrate::Bits(bps))
            .map_err(|e| format!("Failed to set Opus bitrate: {e}"))?;
        encoder
            .set_inband_fec(true)
            .map_err(|e| format!("Failed to enable Opus in-band FEC: {e}"))?;
        Ok(Self {
            encoder,
            output: vec![0u8; 4000],
        })
    }

    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<u8>, String> {
        if samples.len() != 1920 {
            return Err("Opus needs exactly 960 stereo frames".into());
        }
        let len = self
            .encoder
            .encode_float(samples, &mut self.output)
            .map_err(|e| format!("Opus encode failed: {e}"))?;
        Ok(self.output[..len].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus::Decoder;

    #[test]
    fn opus_packet_decodes_back_to_non_silent_stereo_audio() {
        let mut encoder = StreamingOpusEncoder::new(64).unwrap();
        let samples: Vec<f32> = (0..960)
            .flat_map(|i| {
                let value = (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.3;
                [value, value]
            })
            .collect();
        let bytes = encoder.encode(&samples).unwrap();
        assert!(!bytes.is_empty());

        let mut decoder = Decoder::new(48_000, Channels::Stereo).unwrap();
        let mut decoded = vec![0.0f32; 1920];
        let frames = decoder.decode_float(&bytes, &mut decoded, false).unwrap();
        assert_eq!(frames, 960);
        assert!(decoded.iter().any(|value| value.abs() > 0.05));
    }
}
