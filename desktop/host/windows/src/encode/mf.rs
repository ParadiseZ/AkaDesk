use crate::cap::dxgi::{create_bgra_test_texture, D3D11VideoConverter, GpuDeviceContext};
use host_contracts::common::VideoCodec;
use std::sync::OnceLock;
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_LowDelayVBR,
    eAVEncH264VProfile_Base, eAVEncH264VProfile_Main, ICodecAPI, IMFActivate, IMFMediaBuffer,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFShutdown, IMFTransform,
    METransformHaveOutput, METransformNeedInput, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFStartup, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonQualityVsSpeed,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFSampleExtension_CleanPoint, MFSTARTUP_NOSOCKET,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_EVENT_FLAG_NO_WAIT,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

const HEVC_MAIN_PROFILE: u32 = 1; // eAVEncH265VProfile_Main_420_8
const PROBE_WIDTH: u32 = 256;
const PROBE_HEIGHT: u32 = 256;
const PROBE_FPS: u32 = 30;
const PROBE_BITRATE_KBPS: u32 = 1_000;
const ASYNC_POLL_ATTEMPTS: usize = 200;
const ASYNC_POLL_SLEEP_MS: u64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareEncoderRequest {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedHardwarePacket {
    pub codec: VideoCodec,
    pub bytes: Vec<u8>,
    pub packet_len: usize,
    pub is_keyframe: bool,
    pub pts_100ns: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardwareEncoderProbeEntry {
    pub available: bool,
    pub encoder_name: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardwareCodecInventory {
    pub adapter_name: String,
    pub hevc: HardwareEncoderProbeEntry,
    pub h264: HardwareEncoderProbeEntry,
}

impl HardwareCodecInventory {
    pub fn supports(&self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::Hevc => self.hevc.available,
            VideoCodec::H264 => self.h264.available,
            _ => false,
        }
    }

    pub fn preferred_codecs(&self) -> Vec<VideoCodec> {
        let mut out = Vec::new();
        if self.hevc.available {
            out.push(VideoCodec::Hevc);
        }
        if self.h264.available {
            out.push(VideoCodec::H264);
        }
        out
    }
}

pub struct MfStartupGuard;

impl MfStartupGuard {
    pub fn ensure() -> Result<(), String> {
        static INIT: OnceLock<Result<(), String>> = OnceLock::new();
        INIT.get_or_init(|| {
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
                .map_err(|e| format!("MFStartup failed: {e}"))
        })
        .clone()
    }
}

pub struct ComApartment {
    uninitialize: bool,
}

impl ComApartment {
    pub fn mta() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { uninitialize: true })
        } else if hr.0 == 0x80010106_u32 as i32 {
            // RPC_E_CHANGED_MODE: thread already initialized as STA; don't uninit on drop.
            Ok(Self {
                uninitialize: false,
            })
        } else {
            Err(format!("CoInitializeEx failed: {hr:?}"))
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninitialize {
            unsafe { CoUninitialize() };
        }
    }
}

/// Real cached hardware probe: actually initializes each MFT and encodes one 256x256 GPU frame.
pub fn probe_hardware_encoders() -> &'static HardwareCodecInventory {
    static INVENTORY: OnceLock<HardwareCodecInventory> = OnceLock::new();
    INVENTORY.get_or_init(|| {
        std::thread::spawn(run_real_hardware_probe)
            .join()
            .unwrap_or_else(|_| HardwareCodecInventory {
                adapter_name: String::new(),
                hevc: HardwareEncoderProbeEntry {
                    available: false,
                    encoder_name: String::new(),
                    error: "hardware probe thread panicked".to_string(),
                },
                h264: HardwareEncoderProbeEntry {
                    available: false,
                    encoder_name: String::new(),
                    error: "hardware probe thread panicked".to_string(),
                },
            })
    })
}

fn run_real_hardware_probe() -> HardwareCodecInventory {
    let Ok(_com) = ComApartment::mta() else {
        return HardwareCodecInventory {
            hevc: probe_err("COM initialization failed"),
            h264: probe_err("COM initialization failed"),
            ..Default::default()
        };
    };
    if let Err(err) = MfStartupGuard::ensure() {
        return HardwareCodecInventory {
            hevc: probe_err(&err),
            h264: probe_err(&err),
            ..Default::default()
        };
    }
    let gpu = match GpuDeviceContext::for_hardware_adapter() {
        Ok(gpu) => gpu,
        Err(err) => {
            return HardwareCodecInventory {
                hevc: probe_err(&err),
                h264: probe_err(&err),
                ..Default::default()
            };
        }
    };
    let adapter_name = gpu.adapter_name.clone();
    let hevc = probe_single_codec(&gpu, VideoCodec::Hevc);
    let h264 = probe_single_codec(&gpu, VideoCodec::H264);
    HardwareCodecInventory {
        adapter_name,
        hevc,
        h264,
    }
}

fn probe_err(msg: &str) -> HardwareEncoderProbeEntry {
    HardwareEncoderProbeEntry {
        available: false,
        encoder_name: String::new(),
        error: msg.to_string(),
    }
}

fn probe_single_codec(gpu: &GpuDeviceContext, codec: VideoCodec) -> HardwareEncoderProbeEntry {
    let req = HardwareEncoderRequest {
        codec,
        width: PROBE_WIDTH,
        height: PROBE_HEIGHT,
        fps: PROBE_FPS,
        bitrate_kbps: PROBE_BITRATE_KBPS,
    };
    let mut encoder = match MfHardwareEncoder::new_on_device(gpu, &req) {
        Ok(encoder) => encoder,
        Err(err) => return probe_err(&err),
    };
    let encoder_name = encoder.encoder_name().to_string();
    let bgra = match create_bgra_test_texture(gpu, PROBE_WIDTH, PROBE_HEIGHT) {
        Ok(tex) => tex,
        Err(err) => return probe_err(&err),
    };
    let mut converter = match D3D11VideoConverter::new(
        gpu.clone(),
        PROBE_WIDTH,
        PROBE_HEIGHT,
        PROBE_WIDTH,
        PROBE_HEIGHT,
        PROBE_FPS,
    ) {
        Ok(conv) => conv,
        Err(err) => return probe_err(&err),
    };
    let nv12 = match converter.convert_bgra_to_nv12(&bgra, PROBE_WIDTH, PROBE_HEIGHT) {
        Ok(tex) => tex,
        Err(err) => return probe_err(&err),
    };
    let frame_dur = 10_000_000i64 / (PROBE_FPS as i64);
    let mut last_err = "encoder produced no output during probe".to_string();
    for i in 0..8 {
        match encoder.encode_nv12_texture(&nv12, i * frame_dur, i == 0) {
            Ok(Some(packet)) if packet.packet_len > 0 => {
                return HardwareEncoderProbeEntry {
                    available: true,
                    encoder_name,
                    error: String::new(),
                };
            }
            Ok(_) => continue,
            Err(err) => {
                last_err = err;
                break;
            }
        }
    }
    probe_err(&last_err)
}

pub struct MfHardwareEncoder {
    request: HardwareEncoderRequest,
    encoder_name: String,
    transform: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    provides_samples: bool,
    output_buffer_size: u32,
    pending_input_events: usize,
    cached_parameter_sets: Vec<u8>,
    force_keyframe_next: bool,
    frame_duration_100ns: i64,
}

impl MfHardwareEncoder {
    pub fn new_on_device(
        gpu: &GpuDeviceContext,
        request: &HardwareEncoderRequest,
    ) -> Result<Self, String> {
        MfStartupGuard::ensure()?;
        let output_subtype = match request.codec {
            VideoCodec::Hevc => MFVideoFormat_HEVC,
            VideoCodec::H264 => MFVideoFormat_H264,
            other => {
                return Err(format!(
                    "Only hardware HEVC and H.264 are supported; got {other:?}"
                ));
            }
        };
        if request.width < 16
            || request.height < 16
            || request.width % 2 != 0
            || request.height % 2 != 0
            || request.fps == 0
        {
            return Err("Invalid hardware encoder dimensions or frame rate".to_string());
        }

        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: output_subtype,
        };

        let mut raw_activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input_info),
                Some(&output_info),
                &mut raw_activates,
                &mut count,
            )
        }
        .map_err(|e| format!("MFTEnumEx hardware encoder query failed: {e}"))?;

        struct ActivatesGuard(*mut Option<IMFActivate>, u32);
        impl Drop for ActivatesGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        for i in 0..self.1 as usize {
                            std::ptr::drop_in_place(self.0.add(i));
                        }
                        CoTaskMemFree(Some(self.0 as *const _));
                    }
                }
            }
        }
        let _guard = ActivatesGuard(raw_activates, count);

        if count == 0 || raw_activates.is_null() {
            return Err(format!(
                "No hardware {:?} Media Foundation encoder found",
                request.codec
            ));
        }

        let mut errors = Vec::new();
        for idx in 0..count as usize {
            let Some(activate) = (unsafe { (*raw_activates.add(idx)).as_ref() }) else {
                continue;
            };
            let friendly_name = read_friendly_name(activate)
                .unwrap_or_else(|| format!("MF {:?} HW #{idx}", request.codec));
            match try_open_activate(activate, &friendly_name, gpu, request, output_subtype) {
                Ok(encoder) => return Ok(encoder),
                Err(err) => {
                    errors.push(format!("{friendly_name}: {err}"));
                }
            }
        }

        Err(format!(
            "All hardware {:?} MFT encoders failed to open: {}",
            request.codec,
            errors.join(" | ")
        ))
    }

    pub fn encoder_name(&self) -> &str {
        &self.encoder_name
    }

    pub fn codec(&self) -> VideoCodec {
        self.request.codec
    }

    pub fn request(&self) -> &HardwareEncoderRequest {
        &self.request
    }

    pub fn request_keyframe(&mut self) {
        self.force_keyframe_next = true;
    }

    /// Dynamically adjust average encoder bitrate in place (used by Route A BWE).
    pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> bool {
        let clamped = bitrate_kbps.clamp(300, 50_000);
        if clamped == self.request.bitrate_kbps {
            return true;
        }
        let Some(api) = &self.codec_api else {
            return false;
        };
        let bps = clamped.saturating_mul(1_000);
        let value = VARIANT::from(bps);
        let ok = unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &value) }.is_ok();
        let max_bps = VARIANT::from(bps.saturating_mul(3) / 2);
        let _ = unsafe { api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &max_bps) };
        if ok {
            self.request.bitrate_kbps = clamped;
        }
        ok
    }

    pub fn encode_nv12_texture(
        &mut self,
        texture: &ID3D11Texture2D,
        pts_100ns: i64,
        force_keyframe: bool,
    ) -> Result<Option<EncodedHardwarePacket>, String> {
        let send_keyframe = force_keyframe || self.force_keyframe_next;
        if let Some(event_gen) = self.event_gen.clone() {
            self.encode_async(&event_gen, texture, pts_100ns, send_keyframe)
        } else {
            self.encode_sync(texture, pts_100ns, send_keyframe)
        }
    }

    fn build_input_sample(&self, texture: &ID3D11Texture2D, pts_100ns: i64) -> Result<IMFSample, String> {
        let buffer: IMFMediaBuffer = unsafe {
            MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)
        }
        .map_err(|e| format!("MFCreateDXGISurfaceBuffer failed: {e}"))?;
        let sample =
            unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample failed: {e}"))?;
        unsafe {
            sample
                .AddBuffer(&buffer)
                .map_err(|e| format!("IMFSample::AddBuffer failed: {e}"))?;
            sample
                .SetSampleTime(pts_100ns)
                .map_err(|e| format!("IMFSample::SetSampleTime failed: {e}"))?;
            sample
                .SetSampleDuration(self.frame_duration_100ns)
                .map_err(|e| format!("IMFSample::SetSampleDuration failed: {e}"))?;
        }
        Ok(sample)
    }

    fn apply_force_keyframe(&self) {
        if let Some(codec_api) = &self.codec_api {
            let value = VARIANT::from(1u32);
            let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &value) };
        }
    }

    fn encode_async(
        &mut self,
        event_gen: &IMFMediaEventGenerator,
        texture: &ID3D11Texture2D,
        pts_100ns: i64,
        force_keyframe: bool,
    ) -> Result<Option<EncodedHardwarePacket>, String> {
        let mut submitted = false;

        // Consume a cached METransformNeedInput token if we already have one waiting.
        if self.pending_input_events > 0 {
            self.pending_input_events -= 1;
            if force_keyframe {
                self.apply_force_keyframe();
                self.force_keyframe_next = false;
            }
            let sample = self.build_input_sample(texture, pts_100ns)?;
            unsafe { self.transform.ProcessInput(0, &sample, 0) }
                .map_err(|e| format!("Async ProcessInput failed: {e}"))?;
            submitted = true;
        }

        for _ in 0..ASYNC_POLL_ATTEMPTS {
            let event = match unsafe {
                event_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(MF_EVENT_FLAG_NO_WAIT.0))
            } {
                Ok(ev) => ev,
                Err(_) => {
                    std::thread::sleep(std::time::Duration::from_millis(ASYNC_POLL_SLEEP_MS));
                    continue;
                }
            };
            let event_type = unsafe { event.GetType() }
                .map_err(|e| format!("IMFMediaEvent::GetType failed: {e}"))?;
            if event_type == METransformNeedInput.0 as u32 {
                if !submitted {
                    if force_keyframe {
                        self.apply_force_keyframe();
                        self.force_keyframe_next = false;
                    }
                    let sample = self.build_input_sample(texture, pts_100ns)?;
                    unsafe { self.transform.ProcessInput(0, &sample, 0) }
                        .map_err(|e| format!("Async ProcessInput failed: {e}"))?;
                    submitted = true;
                } else {
                    self.pending_input_events += 1;
                }
            } else if event_type == METransformHaveOutput.0 as u32 {
                if let Some(pkt) = self.read_output_sample(pts_100ns)? {
                    return Ok(Some(pkt));
                }
            }
        }

        if submitted {
            // Encoder accepted the frame and is still warming up its pipeline (no error).
            Ok(None)
        } else {
            Ok(None)
        }
    }

    fn encode_sync(
        &mut self,
        texture: &ID3D11Texture2D,
        pts_100ns: i64,
        force_keyframe: bool,
    ) -> Result<Option<EncodedHardwarePacket>, String> {
        if force_keyframe {
            self.apply_force_keyframe();
            self.force_keyframe_next = false;
        }
        let sample = self.build_input_sample(texture, pts_100ns)?;
        unsafe { self.transform.ProcessInput(0, &sample, 0) }
            .map_err(|e| format!("Sync ProcessInput failed: {e}"))?;
        self.read_output_sample(pts_100ns)
    }

    fn read_output_sample(
        &mut self,
        fallback_pts_100ns: i64,
    ) -> Result<Option<EncodedHardwarePacket>, String> {
        let provided_sample = if self.provides_samples {
            None
        } else {
            let sample =
                unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample out failed: {e}"))?;
            let buffer = unsafe { MFCreateMemoryBuffer(self.output_buffer_size) }
                .map_err(|e| format!("MFCreateMemoryBuffer out failed: {e}"))?;
            unsafe {
                sample
                    .AddBuffer(&buffer)
                    .map_err(|e| format!("out sample AddBuffer failed: {e}"))?;
            }
            Some(sample)
        };

        let mut output_buffer = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(provided_sample),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        };
        let mut status = 0u32;
        let result = unsafe {
            self.transform
                .ProcessOutput(0, std::slice::from_mut(&mut output_buffer), &mut status)
        };

        let out_sample = unsafe { std::mem::ManuallyDrop::take(&mut output_buffer.pSample) };
        let _out_events = unsafe { std::mem::ManuallyDrop::take(&mut output_buffer.pEvents) };

        if let Err(err) = result {
            if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(None);
            }
            return Err(format!("ProcessOutput failed: {err}"));
        }

        let Some(sample) = out_sample else {
            return Ok(None);
        };
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| format!("ConvertToContiguousBuffer failed: {e}"))?;

        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut cur_len = 0u32;
        unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }
            .map_err(|e| format!("IMFMediaBuffer::Lock failed: {e}"))?;
        let raw_bytes = if !ptr.is_null() && cur_len > 0 {
            unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec()
        } else {
            Vec::new()
        };
        let _ = unsafe { buffer.Unlock() };

        if raw_bytes.is_empty() {
            return Ok(None);
        }

        let clean_point = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }.unwrap_or(0) != 0;
        let pts_100ns = unsafe { sample.GetSampleTime() }.unwrap_or(fallback_pts_100ns);
        let is_keyframe = clean_point || contains_idr_nal(self.request.codec, &raw_bytes);

        let extracted_params = extract_parameter_sets(self.request.codec, &raw_bytes);
        if !extracted_params.is_empty() {
            self.cached_parameter_sets = extracted_params;
        }
        let bytes = if is_keyframe
            && !self.cached_parameter_sets.is_empty()
            && !has_parameter_sets(self.request.codec, &raw_bytes)
        {
            let mut prefixed = Vec::with_capacity(self.cached_parameter_sets.len() + raw_bytes.len());
            prefixed.extend_from_slice(&self.cached_parameter_sets);
            prefixed.extend_from_slice(&raw_bytes);
            prefixed
        } else {
            raw_bytes
        };

        Ok(Some(EncodedHardwarePacket {
            codec: self.request.codec,
            packet_len: bytes.len(),
            bytes,
            is_keyframe,
            pts_100ns,
        }))
    }
}

impl Drop for MfHardwareEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

fn try_open_activate(
    activate: &IMFActivate,
    encoder_name: &str,
    gpu: &GpuDeviceContext,
    request: &HardwareEncoderRequest,
    output_subtype: GUID,
) -> Result<MfHardwareEncoder, String> {
    let transform: IMFTransform = unsafe { activate.ActivateObject() }
        .map_err(|e| format!("ActivateObject failed: {e}"))?;

    let is_async = unsafe {
        transform
            .GetAttributes()
            .ok()
            .and_then(|attrs| attrs.GetUINT32(&MF_TRANSFORM_ASYNC).ok())
            .unwrap_or(0)
            != 0
    };
    if is_async {
        let attrs = unsafe { transform.GetAttributes() }
            .map_err(|e| format!("GetAttributes failed on async MFT: {e}"))?;
        unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }
            .map_err(|e| format!("MF_TRANSFORM_ASYNC_UNLOCK failed: {e}"))?;
    }

    // Bind our D3D11 device manager for zero-copy GPU surface encoding.
    let manager_raw = gpu.dxgi_manager.as_raw() as usize;
    unsafe {
        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager_raw)
    }
    .map_err(|e| format!("MFT_MESSAGE_SET_D3D_MANAGER failed: {e}"))?;

    let codec_api = transform.cast::<ICodecAPI>().ok();
    if let Some(api) = &codec_api {
        configure_low_latency(api, request);
    }

    // Media Foundation requires setting output media type before input media type.
    let profiles: &[Option<u32>] = match request.codec {
        VideoCodec::Hevc => &[Some(HEVC_MAIN_PROFILE), None],
        VideoCodec::H264 => &[
            Some(eAVEncH264VProfile_Main.0 as u32),
            Some(eAVEncH264VProfile_Base.0 as u32),
            None,
        ],
        _ => &[None],
    };
    let mut output_set = false;
    let mut last_out_err = String::new();
    for profile in profiles {
        let out_type = build_output_media_type(output_subtype, request, *profile)?;
        match unsafe { transform.SetOutputType(0, &out_type, 0) } {
            Ok(()) => {
                output_set = true;
                break;
            }
            Err(e) => last_out_err = format!("{e}"),
        }
    }
    if !output_set {
        return Err(format!("SetOutputType failed: {last_out_err}"));
    }

    let in_type = build_input_media_type(request)?;
    unsafe { transform.SetInputType(0, &in_type, 0) }
        .map_err(|e| format!("SetInputType NV12 failed: {e}"))?;

    let output_info = unsafe { transform.GetOutputStreamInfo(0) }
        .map_err(|e| format!("GetOutputStreamInfo failed: {e}"))?;
    let provides_samples = (output_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
    let min_buf = request
        .width
        .saturating_mul(request.height)
        .saturating_mul(2)
        .max(256 * 1024);
    let output_buffer_size = output_info.cbSize.max(min_buf);

    let event_gen = if is_async {
        Some(
            transform
                .cast::<IMFMediaEventGenerator>()
                .map_err(|e| format!("async MFT missing IMFMediaEventGenerator: {e}"))?,
        )
    } else {
        None
    };

    unsafe {
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|e| format!("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING failed: {e}"))?;
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|e| format!("MFT_MESSAGE_NOTIFY_START_OF_STREAM failed: {e}"))?;
    }

    let frame_duration_100ns = 10_000_000i64 / (request.fps.max(1) as i64);
    Ok(MfHardwareEncoder {
        request: request.clone(),
        encoder_name: encoder_name.to_string(),
        transform,
        event_gen,
        codec_api,
        provides_samples,
        output_buffer_size,
        pending_input_events: 0,
        cached_parameter_sets: Vec::new(),
        force_keyframe_next: true,
        frame_duration_100ns,
    })
}

fn configure_low_latency(api: &ICodecAPI, request: &HardwareEncoderRequest) {
    unsafe {
        let low_latency = VARIANT::from(true);
        let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &low_latency);

        let cbr = VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32);
        if api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &cbr).is_err() {
            let ldvbr = VARIANT::from(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32);
            let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &ldvbr);
        }

        let bps = request.bitrate_kbps.saturating_mul(1_000);
        let bitrate = VARIANT::from(bps);
        let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &bitrate);

        // Constrain VBV spikes so IDR keyframes don't burst 200+ KB on low-bitrate Wi-Fi links.
        let max_bitrate = VARIANT::from(bps.saturating_mul(3) / 2);
        let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &max_bitrate);

        let vbv_buf = VARIANT::from((bps / 2).max(64_000));
        let _ = api.SetValue(&CODECAPI_AVEncCommonBufferSize, &vbv_buf);

        let b_frames = VARIANT::from(0u32);
        let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &b_frames);

        // Long GOP: IDR frames are emitted on demand via CODECAPI_AVEncVideoForceKeyFrame.
        let gop = VARIANT::from(request.fps.saturating_mul(4).max(30));
        let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &gop);

        let qvs = VARIANT::from(0u32);
        let _ = api.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &qvs);
    }
}

fn build_output_media_type(
    subtype: GUID,
    request: &HardwareEncoderRequest,
    profile: Option<u32>,
) -> Result<IMFMediaType, String> {
    let media_type =
        unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType failed: {e}"))?;
    unsafe {
        media_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("SetGUID major type: {e}"))?;
        media_type
            .SetGUID(&MF_MT_SUBTYPE, &subtype)
            .map_err(|e| format!("SetGUID output subtype: {e}"))?;
        media_type
            .SetUINT32(&MF_MT_AVG_BITRATE, request.bitrate_kbps.saturating_mul(1_000))
            .map_err(|e| format!("SetUINT32 avg bitrate: {e}"))?;
        media_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| format!("SetUINT32 interlace: {e}"))?;
        media_type
            .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(request.width, request.height))
            .map_err(|e| format!("SetUINT64 frame size: {e}"))?;
        media_type
            .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(request.fps, 1))
            .map_err(|e| format!("SetUINT64 frame rate: {e}"))?;
        media_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
            .map_err(|e| format!("SetUINT64 PAR: {e}"))?;
        if let Some(p) = profile {
            let _ = media_type.SetUINT32(&MF_MT_MPEG2_PROFILE, p);
        }
    }
    Ok(media_type)
}

fn build_input_media_type(request: &HardwareEncoderRequest) -> Result<IMFMediaType, String> {
    let media_type =
        unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType in failed: {e}"))?;
    unsafe {
        media_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("SetGUID major type in: {e}"))?;
        media_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|e| format!("SetGUID NV12: {e}"))?;
        media_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| format!("SetUINT32 interlace in: {e}"))?;
        media_type
            .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(request.width, request.height))
            .map_err(|e| format!("SetUINT64 frame size in: {e}"))?;
        media_type
            .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(request.fps, 1))
            .map_err(|e| format!("SetUINT64 frame rate in: {e}"))?;
        media_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
            .map_err(|e| format!("SetUINT64 PAR in: {e}"))?;
    }
    Ok(media_type)
}

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn read_friendly_name(activate: &IMFActivate) -> Option<String> {
    let mut ptr = PWSTR::null();
    let mut len = 0u32;
    unsafe {
        activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut ptr, &mut len)
            .ok()?;
    }
    let result = unsafe { ptr.to_string().ok() };
    unsafe { CoTaskMemFree(Some(ptr.0 as *const _)) };
    result
}

pub fn split_annexb_nalus(bytes: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let mut i = 0usize;
    while let Some(start) = find_start_code(bytes, i) {
        let sc_len = if start + 4 <= bytes.len() && bytes[start..start + 4] == [0, 0, 0, 1] {
            4
        } else {
            3
        };
        let nal_start = start + sc_len;
        let next = find_start_code(bytes, nal_start).unwrap_or(bytes.len());
        if nal_start < next {
            nalus.push(&bytes[nal_start..next]);
        }
        i = next;
    }
    nalus
}

fn find_start_code(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 3 <= bytes.len() {
        if bytes[i] == 0 && bytes[i + 1] == 0 {
            if i + 4 <= bytes.len() && bytes[i + 2] == 0 && bytes[i + 3] == 1 {
                return Some(i);
            }
            if bytes[i + 2] == 1 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn contains_idr_nal(codec: VideoCodec, bytes: &[u8]) -> bool {
    for nal in split_annexb_nalus(bytes) {
        let Some(&hdr) = nal.first() else {
            continue;
        };
        match codec {
            VideoCodec::H264 if (hdr & 0x1F) == 5 => return true,
            VideoCodec::Hevc if matches!((hdr >> 1) & 0x3F, 19..=21) => return true,
            _ => {}
        }
    }
    false
}

fn extract_parameter_sets(codec: VideoCodec, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in split_annexb_nalus(bytes) {
        let Some(&hdr) = nal.first() else {
            continue;
        };
        let is_ps = match codec {
            VideoCodec::H264 => matches!(hdr & 0x1F, 7 | 8),
            VideoCodec::Hevc => matches!((hdr >> 1) & 0x3F, 32..=34),
            _ => false,
        };
        if is_ps {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
    }
    out
}

fn has_parameter_sets(codec: VideoCodec, bytes: &[u8]) -> bool {
    let mut has_vps = false;
    let mut has_sps = false;
    let mut has_pps = false;
    for nal in split_annexb_nalus(bytes) {
        let Some(&hdr) = nal.first() else {
            continue;
        };
        match codec {
            VideoCodec::H264 => match hdr & 0x1F {
                7 => has_sps = true,
                8 => has_pps = true,
                _ => {}
            },
            VideoCodec::Hevc => match (hdr >> 1) & 0x3F {
                32 => has_vps = true,
                33 => has_sps = true,
                34 => has_pps = true,
                _ => {}
            },
            _ => {}
        }
    }
    match codec {
        VideoCodec::H264 => has_sps && has_pps,
        VideoCodec::Hevc => has_vps && has_sps && has_pps,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_hardware_probe_and_gpu_encode_succeed_for_available_codecs() {
        let inventory = probe_hardware_encoders();
        eprintln!("HW probe inventory: {inventory:?}");
        assert!(
            inventory.hevc.available || inventory.h264.available,
            "expected at least one hardware encoder (HEVC or H.264): {inventory:?}"
        );

        let _com = ComApartment::mta().unwrap();
        let gpu = GpuDeviceContext::for_hardware_adapter().unwrap();
        let bgra = create_bgra_test_texture(&gpu, 1280, 720).unwrap();
        let mut converter = D3D11VideoConverter::new(gpu.clone(), 1280, 720, 960, 540, 30).unwrap();
        let nv12 = converter.convert_bgra_to_nv12(&bgra, 1280, 720).unwrap();

        for codec in inventory.preferred_codecs() {
            let mut encoder = MfHardwareEncoder::new_on_device(
                &gpu,
                &HardwareEncoderRequest {
                    codec,
                    width: 960,
                    height: 540,
                    fps: 30,
                    bitrate_kbps: 2_500,
                },
            )
            .unwrap();
            let mut keyframe = None;
            let mut keyframes = 0usize;
            let mut total_frames = 0usize;
            for i in 0..15 {
                if let Some(pkt) = encoder
                    .encode_nv12_texture(&nv12, i * 333_333, i == 0)
                    .unwrap()
                {
                    let nals: Vec<u8> = split_annexb_nalus(&pkt.bytes)
                        .into_iter()
                        .filter_map(|n| n.first().copied())
                        .map(|h| match codec {
                            VideoCodec::Hevc => (h >> 1) & 0x3F,
                            _ => h & 0x1F,
                        })
                        .collect();
                    eprintln!(
                        "  [{codec:?}] frame#{total_frames} (in={i}): key={} len={} nals={nals:?}",
                        pkt.is_keyframe, pkt.packet_len
                    );
                    if pkt.is_keyframe {
                        keyframes += 1;
                    }
                    total_frames += 1;
                    if keyframe.is_none() {
                        keyframe = Some(pkt);
                    }
                }
            }
            let pkt = keyframe.expect("expected encoded keyframe from hardware MFT");
            assert!(pkt.is_keyframe, "{codec:?} first packet should be keyframe");
            assert!(
                has_parameter_sets(codec, &pkt.bytes),
                "{codec:?} keyframe should contain parameter sets"
            );
            assert!(pkt.packet_len > 0);
            assert!(
                total_frames >= 5 && keyframes < total_frames,
                "{codec:?} expected non-keyframe P-frames after IDR, got {keyframes}/{total_frames} keyframes"
            );
        }
    }
}
