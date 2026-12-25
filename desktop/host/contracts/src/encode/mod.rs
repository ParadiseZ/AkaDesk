use crate::common::{CodecImplementation, TimestampMs, VideoCodec};
use crate::error::HostResult;

#[derive(Debug, Clone, Default)]
pub struct VideoEncoderDescriptor {
    pub encoder_id: String,
    pub codec: VideoCodec,
    pub implementation: CodecImplementation,
    pub display_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct VideoEncoderCapabilitySnapshot {
    pub encoder_id: String,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    pub supports_reconfigure: bool,
}

#[derive(Debug, Clone, Default)]
pub struct VideoEncoderPrepareRequest {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone, Default)]
pub struct VideoEncoderPrepareResult {
    pub encoder_id: String,
    pub implementation: CodecImplementation,
}

#[derive(Debug, Clone, Default)]
pub struct VideoEncoderStartRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, Default)]
pub struct VideoEncoderReconfigureRequest {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone, Default)]
pub struct VideoEncoderHandle {
    pub handle_id: String,
    pub started_at_ms: TimestampMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HardwareVideoCodecSupport {
    pub hevc_encode: bool,
    pub h264_encode: bool,
    pub hevc_decode: bool,
    pub h264_decode: bool,
}

impl HardwareVideoCodecSupport {
    pub fn supports_hardware_encode(&self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::Hevc => self.hevc_encode,
            VideoCodec::H264 => self.h264_encode,
            _ => false,
        }
    }

    pub fn supports_hardware_decode(&self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::Hevc => self.hevc_decode,
            VideoCodec::H264 => self.h264_decode,
            _ => false,
        }
    }

    pub fn any_hardware_encode(&self) -> bool {
        self.hevc_encode || self.h264_encode
    }

    pub fn any_hardware_decode(&self) -> bool {
        self.hevc_decode || self.h264_decode
    }
}

#[derive(Debug, Clone, Default)]
pub struct EncodedVideoPacket {
    pub codec: VideoCodec,
    pub timestamp_ms: TimestampMs,
    pub is_keyframe: bool,
    pub bytes: Vec<u8>,
}

pub trait VideoEncoderQueryPort {
    async fn list_video_encoders(&self) -> HostResult<Vec<VideoEncoderDescriptor>>;
    async fn get_video_encoder_capabilities(
        &self,
        encoder_id: &str,
    ) -> HostResult<VideoEncoderCapabilitySnapshot>;
}

pub trait VideoEncodePort {
    async fn prepare_video_encoder(
        &self,
        request: VideoEncoderPrepareRequest,
    ) -> HostResult<VideoEncoderPrepareResult>;
    async fn start_video_encoder(
        &self,
        request: VideoEncoderStartRequest,
    ) -> HostResult<VideoEncoderHandle>;
    async fn reconfigure_video_encoder(
        &self,
        handle: &VideoEncoderHandle,
        request: VideoEncoderReconfigureRequest,
    ) -> HostResult<()>;
    async fn stop_video_encoder(&self, handle: &VideoEncoderHandle) -> HostResult<()>;
}

#[derive(Debug, Clone, Default)]
pub struct VideoDecoderDescriptor {
    pub decoder_id: String,
    pub codec: VideoCodec,
    pub implementation: CodecImplementation,
    pub display_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct DecodedVideoFrameMeta {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub timestamp_ms: TimestampMs,
}

pub trait VideoDecodePort {
    async fn list_video_decoders(&self) -> HostResult<Vec<VideoDecoderDescriptor>>;
    async fn prepare_video_decoder(&self, codec: VideoCodec) -> HostResult<VideoDecoderDescriptor>;
    async fn stop_video_decoder(&self) -> HostResult<()>;
}
