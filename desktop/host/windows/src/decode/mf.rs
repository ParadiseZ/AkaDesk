use crate::cap::dxgi::GpuDeviceContext;
use crate::encode::mf::{ComApartment, MfStartupGuard};
use host_contracts::common::VideoCodec;
use std::sync::OnceLock;
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFActivate, IMFDXGIBuffer, IMFMediaBuffer, IMFMediaType, IMFSample, IMFShutdown,
    IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFTEnumEx, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, CODECAPI_AVLowLatencyMode, MFT_CATEGORY_VIDEO_DECODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_FIELDOFUSE, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

const MF_SA_MINIMUM_OUTPUT_SAMPLES: u32 = 0;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardwareDecoderProbeEntry {
    pub available: bool,
    pub decoder_name: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardwareDecoderInventory {
    pub adapter_name: String,
    pub hevc: HardwareDecoderProbeEntry,
    pub h264: HardwareDecoderProbeEntry,
}

impl HardwareDecoderInventory {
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

    pub fn any_available(&self) -> bool {
        self.hevc.available || self.h264.available
    }
}

pub struct DecodedGpuFrame {
    pub codec: VideoCodec,
    pub texture: ID3D11Texture2D,
    pub subresource_index: u32,
    pub width: u32,
    pub height: u32,
    pub coded_width: u32,
    pub coded_height: u32,
    pub pts_100ns: i64,
}

pub fn probe_hardware_decoders() -> &'static HardwareDecoderInventory {
    static INVENTORY: OnceLock<HardwareDecoderInventory> = OnceLock::new();
    INVENTORY.get_or_init(run_hardware_decoder_probe)
}

fn run_hardware_decoder_probe() -> HardwareDecoderInventory {
    let _com = match ComApartment::mta() {
        Ok(com) => com,
        Err(err) => {
            return HardwareDecoderInventory {
                adapter_name: String::new(),
                hevc: probe_err(&err),
                h264: probe_err(&err),
            };
        }
    };
    if let Err(err) = MfStartupGuard::ensure() {
        return HardwareDecoderInventory {
            adapter_name: String::new(),
            hevc: probe_err(&err),
            h264: probe_err(&err),
        };
    }
    let gpu = match GpuDeviceContext::for_hardware_adapter() {
        Ok(gpu) => gpu,
        Err(err) => {
            return HardwareDecoderInventory {
                adapter_name: String::new(),
                hevc: probe_err(&err),
                h264: probe_err(&err),
            };
        }
    };

    let hevc = probe_single_decoder(&gpu, VideoCodec::Hevc);
    let h264 = probe_single_decoder(&gpu, VideoCodec::H264);
    HardwareDecoderInventory {
        adapter_name: gpu.adapter_name,
        hevc,
        h264,
    }
}

fn probe_err(err: &str) -> HardwareDecoderProbeEntry {
    HardwareDecoderProbeEntry {
        available: false,
        decoder_name: String::new(),
        error: err.to_string(),
    }
}

fn probe_single_decoder(gpu: &GpuDeviceContext, codec: VideoCodec) -> HardwareDecoderProbeEntry {
    match MfHardwareDecoder::new_on_device(gpu, codec) {
        Ok(decoder) => HardwareDecoderProbeEntry {
            available: true,
            decoder_name: decoder.decoder_name().to_string(),
            error: String::new(),
        },
        Err(err) => probe_err(&err),
    }
}

pub struct MfHardwareDecoder {
    codec: VideoCodec,
    decoder_name: String,
    transform: IMFTransform,
    provides_samples: bool,
    output_buffer_size: u32,
    display_width: u32,
    display_height: u32,
    coded_width: u32,
    coded_height: u32,
}

impl MfHardwareDecoder {
    pub fn new_on_device(gpu: &GpuDeviceContext, codec: VideoCodec) -> Result<Self, String> {
        MfStartupGuard::ensure()?;
        let input_subtype = match codec {
            VideoCodec::Hevc => MFVideoFormat_HEVC,
            VideoCodec::H264 => MFVideoFormat_H264,
            other => {
                return Err(format!(
                    "Only hardware HEVC and H.264 decoding are supported; got {other:?}"
                ));
            }
        };

        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: input_subtype,
        };
        let output_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };

        // First try dedicated vendor hardware MFTs; then D3D11-aware sync/async/local/Store MFTs
        // (Microsoft H.264 Video Decoder MFT & Store HEVC Video Extension decode via D3D11VA/DXVA).
        let flag_sets: &[(windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG, Option<&MFT_REGISTER_TYPE_INFO>, bool)] = &[
            (
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&output_info),
                false,
            ),
            (
                MFT_ENUM_FLAG_ASYNCMFT
                    | MFT_ENUM_FLAG_SYNCMFT
                    | MFT_ENUM_FLAG_LOCALMFT
                    | MFT_ENUM_FLAG_FIELDOFUSE
                    | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&output_info),
                true,
            ),
            (
                MFT_ENUM_FLAG_HARDWARE
                    | MFT_ENUM_FLAG_ASYNCMFT
                    | MFT_ENUM_FLAG_SYNCMFT
                    | MFT_ENUM_FLAG_LOCALMFT
                    | MFT_ENUM_FLAG_FIELDOFUSE
                    | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                true,
            ),
        ];
        let mut errors = Vec::new();
        for (pass_idx, (flags, out_filter, require_d3d11_aware)) in flag_sets.iter().enumerate() {
            let mut raw_activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            let enum_res = unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_DECODER,
                    *flags,
                    Some(&input_info),
                    out_filter.map(|p| p as *const _),
                    &mut raw_activates,
                    &mut count,
                )
            };
            if let Err(err) = enum_res {
                errors.push(format!("MFTEnumEx pass {pass_idx}: {err}"));
                continue;
            }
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
                continue;
            }
            for idx in 0..count as usize {
                let Some(activate) = (unsafe { (*raw_activates.add(idx)).as_ref() }) else {
                    continue;
                };
                let name = read_friendly_name(activate)
                    .unwrap_or_else(|| format!("MF {:?} Decoder #{idx}", codec));
                match try_open_decoder(
                    activate,
                    &name,
                    gpu,
                    codec,
                    input_subtype,
                    *require_d3d11_aware,
                ) {
                    Ok(decoder) => return Ok(decoder),
                    Err(err) => errors.push(format!("{name}: {err}")),
                }
            }
        }

        Err(format!(
            "No D3D11 hardware {:?} decoder available: {}",
            codec,
            if errors.is_empty() {
                "no matching MFT installed".to_string()
            } else {
                errors.join(" | ")
            }
        ))
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    pub fn decoder_name(&self) -> &str {
        &self.decoder_name
    }

    pub fn decode_access_unit(
        &mut self,
        annexb: &[u8],
        pts_100ns: i64,
    ) -> Result<Vec<DecodedGpuFrame>, String> {
        let filtered = strip_aud_nalus(self.codec, annexb);
        if filtered.is_empty() {
            return Ok(Vec::new());
        }
        let sample = create_compressed_sample(&filtered, pts_100ns)?;
        let mut frames = Vec::new();
        let mut submitted = false;
        for _ in 0..4 {
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => {
                    submitted = true;
                    break;
                }
                Err(err) if err.code() == MF_E_NOTACCEPTING => {
                    self.drain_outputs(&mut frames)?;
                }
                Err(err) => return Err(format!("Decoder ProcessInput failed: {err}")),
            }
        }
        if !submitted {
            return Err("Decoder kept returning MF_E_NOTACCEPTING".to_string());
        }
        self.drain_outputs(&mut frames)?;
        Ok(frames)
    }

    pub fn flush(&mut self) -> Result<Vec<DecodedGpuFrame>, String> {
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0) };
        let mut frames = Vec::new();
        self.drain_outputs(&mut frames)?;
        Ok(frames)
    }

    fn drain_outputs(&mut self, out: &mut Vec<DecodedGpuFrame>) -> Result<(), String> {
        for _ in 0..16 {
            let sample = if self.provides_samples {
                None
            } else {
                let buf = unsafe { MFCreateMemoryBuffer(self.output_buffer_size.max(256 * 1024)) }
                    .map_err(|e| format!("MFCreateMemoryBuffer(out): {e}"))?;
                let sample =
                    unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample(out): {e}"))?;
                unsafe { sample.AddBuffer(&buf) }.map_err(|e| format!("AddBuffer(out): {e}"))?;
                Some(sample)
            };
            let mut output_buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let res = unsafe { self.transform.ProcessOutput(0, &mut output_buffers, &mut status) };
            let produced = unsafe { std::mem::ManuallyDrop::take(&mut output_buffers[0].pSample) };
            let _events = unsafe { std::mem::ManuallyDrop::take(&mut output_buffers[0].pEvents) };
            match res {
                Ok(()) => {
                    if let Some(sample) = produced {
                        if let Some(frame) = self.extract_gpu_frame(&sample)? {
                            out.push(frame);
                        }
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.renegotiate_nv12_output()?;
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    break;
                }
                Err(err) => return Err(format!("Decoder ProcessOutput failed: {err}")),
            }
        }
        Ok(())
    }

    fn renegotiate_nv12_output(&mut self) -> Result<(), String> {
        select_nv12_output_type(&self.transform)?;
        let out_info = unsafe { self.transform.GetOutputStreamInfo(0) }
            .map_err(|e| format!("GetOutputStreamInfo after stream change: {e}"))?;
        self.provides_samples =
            (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
        self.output_buffer_size = out_info.cbSize.max(self.output_buffer_size);
        let (cw, ch, dw, dh) = read_output_dimensions(&self.transform);
        if cw > 0 && ch > 0 {
            self.coded_width = cw;
            self.coded_height = ch;
            self.display_width = dw.max(1);
            self.display_height = dh.max(1);
        }
        Ok(())
    }

    fn extract_gpu_frame(&self, sample: &IMFSample) -> Result<Option<DecodedGpuFrame>, String> {
        let buffer: IMFMediaBuffer = unsafe { sample.GetBufferByIndex(0) }
            .map_err(|e| format!("Decoded sample GetBufferByIndex(0): {e}"))?;
        let dxgi_buf = buffer.cast::<IMFDXGIBuffer>().map_err(|_| {
            "Hardware decoder returned non-DXGI CPU buffer; refusing software fallback".to_string()
        })?;
        let mut raw_tex: *mut std::ffi::c_void = std::ptr::null_mut();
        unsafe { dxgi_buf.GetResource(&ID3D11Texture2D::IID, &mut raw_tex) }
            .map_err(|e| format!("IMFDXGIBuffer::GetResource failed: {e}"))?;
        if raw_tex.is_null() {
            return Err("IMFDXGIBuffer::GetResource returned null texture".to_string());
        }
        let texture = unsafe { ID3D11Texture2D::from_raw(raw_tex) };
        let subresource_index = unsafe { dxgi_buf.GetSubresourceIndex() }
            .map_err(|e| format!("IMFDXGIBuffer::GetSubresourceIndex failed: {e}"))?;
        let pts_100ns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
        let mut tex_desc = Default::default();
        unsafe { texture.GetDesc(&mut tex_desc) };
        let cw = if self.coded_width > 0 {
            self.coded_width
        } else {
            tex_desc.Width
        };
        let ch = if self.coded_height > 0 {
            self.coded_height
        } else {
            tex_desc.Height
        };
        let dw = if self.display_width > 0 {
            self.display_width.min(tex_desc.Width)
        } else {
            tex_desc.Width
        };
        let dh = if self.display_height > 0 {
            self.display_height.min(tex_desc.Height)
        } else {
            tex_desc.Height
        };
        Ok(Some(DecodedGpuFrame {
            codec: self.codec,
            texture,
            subresource_index,
            width: dw,
            height: dh,
            coded_width: cw,
            coded_height: ch,
            pts_100ns,
        }))
    }
}

impl Drop for MfHardwareDecoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

fn try_open_decoder(
    activate: &IMFActivate,
    decoder_name: &str,
    gpu: &GpuDeviceContext,
    codec: VideoCodec,
    input_subtype: GUID,
    require_d3d11_aware: bool,
) -> Result<MfHardwareDecoder, String> {
    let transform: IMFTransform = unsafe { activate.ActivateObject() }
        .map_err(|e| format!("ActivateObject failed: {e}"))?;

    let attrs = unsafe { transform.GetAttributes() }.ok();
    let is_async = attrs
        .as_ref()
        .and_then(|a| unsafe { a.GetUINT32(&MF_TRANSFORM_ASYNC) }.ok())
        .unwrap_or(0)
        != 0;
    if is_async {
        if let Some(a) = &attrs {
            unsafe { a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }
                .map_err(|e| format!("MF_TRANSFORM_ASYNC_UNLOCK failed: {e}"))?;
        }
    }
    if require_d3d11_aware {
        let d3d11_aware = attrs
            .as_ref()
            .and_then(|a| unsafe { a.GetUINT32(&MF_SA_D3D11_AWARE) }.ok())
            .unwrap_or(0)
            != 0;
        if !d3d11_aware {
            return Err("decoder is not D3D11-aware (would decode on CPU)".to_string());
        }
    }

    if let Some(a) = &attrs {
        let _ = unsafe { a.SetUINT32(&MF_LOW_LATENCY, 1) };
        let _ = unsafe { a.SetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLES_GUID, MF_SA_MINIMUM_OUTPUT_SAMPLES) };
    }
    if let Ok(api) = transform.cast::<ICodecAPI>() {
        unsafe {
            let low_latency = VARIANT::from(true);
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &low_latency);
        }
    }

    let manager_raw = gpu.dxgi_manager.as_raw() as usize;
    unsafe { transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager_raw) }
        .map_err(|e| format!("MFT_MESSAGE_SET_D3D_MANAGER failed: {e}"))?;

    let in_type = build_input_media_type(input_subtype)?;
    unsafe { transform.SetInputType(0, &in_type, 0) }
        .map_err(|e| format!("SetInputType failed: {e}"))?;

    select_nv12_output_type(&transform)?;

    let out_info = unsafe { transform.GetOutputStreamInfo(0) }
        .map_err(|e| format!("GetOutputStreamInfo failed: {e}"))?;
    let provides_samples = (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
    let output_buffer_size = out_info.cbSize.max(1920 * 1080 * 3 / 2);

    unsafe {
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|e| format!("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING failed: {e}"))?;
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|e| format!("MFT_MESSAGE_NOTIFY_START_OF_STREAM failed: {e}"))?;
    }

    let (cw, ch, dw, dh) = read_output_dimensions(&transform);
    Ok(MfHardwareDecoder {
        codec,
        decoder_name: decoder_name.to_string(),
        transform,
        provides_samples,
        output_buffer_size,
        display_width: dw,
        display_height: dh,
        coded_width: cw,
        coded_height: ch,
    })
}

const MF_SA_MINIMUM_OUTPUT_SAMPLES_GUID: GUID = GUID::from_u128(0x28561731_8c62_4a31_96a9_4b7f82c12f38);

fn build_input_media_type(subtype: GUID) -> Result<IMFMediaType, String> {
    let media_type =
        unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType failed: {e}"))?;
    unsafe {
        media_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("SetGUID major type: {e}"))?;
        media_type
            .SetGUID(&MF_MT_SUBTYPE, &subtype)
            .map_err(|e| format!("SetGUID input subtype: {e}"))?;
        media_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| format!("SetUINT32 interlace: {e}"))?;
        // Store HEVC Video Extension requires initial frame size/rate/PAR before offering NV12;
        // real coded dimensions are renegotiated automatically on MF_E_TRANSFORM_STREAM_CHANGE.
        media_type
            .SetUINT64(&MF_MT_FRAME_SIZE, (1280u64 << 32) | 720u64)
            .map_err(|e| format!("SetUINT64 frame size: {e}"))?;
        media_type
            .SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1u64)
            .map_err(|e| format!("SetUINT64 frame rate: {e}"))?;
        media_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1u64)
            .map_err(|e| format!("SetUINT64 pixel aspect: {e}"))?;
    }
    Ok(media_type)
}

fn select_nv12_output_type(transform: &IMFTransform) -> Result<(), String> {
    let mut last_err = String::new();
    for idx in 0..32u32 {
        let candidate = match unsafe { transform.GetOutputAvailableType(0, idx) } {
            Ok(mt) => mt,
            Err(err) => {
                last_err = format!("{err}");
                break;
            }
        };
        let subtype = unsafe { candidate.GetGUID(&MF_MT_SUBTYPE) }.ok();
        if subtype == Some(MFVideoFormat_NV12) {
            unsafe { transform.SetOutputType(0, &candidate, 0) }
                .map_err(|e| format!("SetOutputType NV12 failed: {e}"))?;
            return Ok(());
        }
    }
    Err(format!("No NV12 output media type offered by decoder ({last_err})"))
}

fn read_output_dimensions(transform: &IMFTransform) -> (u32, u32, u32, u32) {
    let Ok(mt) = (unsafe { transform.GetOutputCurrentType(0) }) else {
        return (0, 0, 0, 0);
    };
    let packed = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(0);
    let coded_w = (packed >> 32) as u32;
    let coded_h = (packed & 0xFFFF_FFFF) as u32;
    let mut disp_w = coded_w;
    let mut disp_h = coded_h;
    let mut blob = [0u8; std::mem::size_of::<MFVideoArea>()];
    if unsafe { mt.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, None) }.is_ok() {
        let area = unsafe { std::ptr::read_unaligned(blob.as_ptr() as *const MFVideoArea) };
        if area.Area.cx > 0 && area.Area.cy > 0 {
            disp_w = area.Area.cx as u32;
            disp_h = area.Area.cy as u32;
        }
    }
    (coded_w, coded_h, disp_w, disp_h)
}

fn create_compressed_sample(bytes: &[u8], pts_100ns: i64) -> Result<IMFSample, String> {
    let buf = unsafe { MFCreateMemoryBuffer(bytes.len() as u32) }
        .map_err(|e| format!("MFCreateMemoryBuffer(in): {e}"))?;
    unsafe {
        let mut ptr = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None)
            .map_err(|e| format!("Lock input buffer: {e}"))?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        buf.Unlock().map_err(|e| format!("Unlock input buffer: {e}"))?;
        buf.SetCurrentLength(bytes.len() as u32)
            .map_err(|e| format!("SetCurrentLength: {e}"))?;
    }
    let sample = unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample(in): {e}"))?;
    unsafe {
        sample.AddBuffer(&buf).map_err(|e| format!("AddBuffer(in): {e}"))?;
        sample
            .SetSampleTime(pts_100ns)
            .map_err(|e| format!("SetSampleTime: {e}"))?;
    }
    Ok(sample)
}

fn read_friendly_name(activate: &IMFActivate) -> Option<String> {
    let mut ptr = PWSTR::null();
    let mut len = 0u32;
    unsafe {
        activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut ptr, &mut len)
            .ok()?;
        let slice = std::slice::from_raw_parts(ptr.0, len as usize);
        let text = String::from_utf16_lossy(slice);
        CoTaskMemFree(Some(ptr.0 as *const _));
        Some(text)
    }
}

pub fn strip_aud_nalus(codec: VideoCodec, annexb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(annexb.len());
    let mut i = 0usize;
    while let Some(start) = find_start_code(annexb, i) {
        let sc_len = if start + 4 <= annexb.len() && annexb[start..start + 4] == [0, 0, 0, 1] {
            4
        } else {
            3
        };
        let nal_start = start + sc_len;
        let next = find_start_code(annexb, nal_start).unwrap_or(annexb.len());
        if nal_start < next {
            let nal = &annexb[nal_start..next];
            let is_aud = match codec {
                VideoCodec::Hevc => ((nal[0] >> 1) & 0x3F) == 35,
                VideoCodec::H264 => (nal[0] & 0x1F) == 9,
                _ => false,
            };
            if !is_aud {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nal);
            }
        }
        i = next;
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cap::dxgi::{create_bgra_test_texture, D3D11VideoConverter};
    use crate::encode::mf::{probe_hardware_encoders, HardwareEncoderRequest, MfHardwareEncoder};

    #[test]
    fn hardware_decoder_roundtrips_encoded_frames_on_gpu() {
        let _com = ComApartment::mta().unwrap();
        let gpu = GpuDeviceContext::for_hardware_adapter().unwrap();
        let encoders = probe_hardware_encoders();
        let decoders = probe_hardware_decoders();
        eprintln!(
            "HW probe adapter={} enc=(hevc={} [{}], h264={} [{}]) dec=(hevc={} [{}] err={}, h264={} [{}] err={})",
            decoders.adapter_name,
            encoders.hevc.available,
            encoders.hevc.encoder_name,
            encoders.h264.available,
            encoders.h264.encoder_name,
            decoders.hevc.available,
            decoders.hevc.decoder_name,
            decoders.hevc.error,
            decoders.h264.available,
            decoders.h264.decoder_name,
            decoders.h264.error,
        );
        assert!(
            decoders.any_available(),
            "Expected at least one D3D11 hardware decoder on this Windows machine"
        );

        let bgra = create_bgra_test_texture(&gpu, 256, 256).unwrap();
        let mut converter = D3D11VideoConverter::new(gpu.clone(), 256, 256, 256, 256, 30).unwrap();
        let nv12 = converter.convert_bgra_to_nv12(&bgra, 256, 256).unwrap();

        let mut tested = 0;
        for codec in [VideoCodec::Hevc, VideoCodec::H264] {
            if !encoders.supports(codec) || !decoders.supports(codec) {
                continue;
            }
            let mut encoder = MfHardwareEncoder::new_on_device(
                &gpu,
                &HardwareEncoderRequest {
                    codec,
                    width: 256,
                    height: 256,
                    fps: 30,
                    bitrate_kbps: 1_500,
                },
            )
            .unwrap();
            let mut decoder = MfHardwareDecoder::new_on_device(&gpu, codec).unwrap();
            let mut decoded_count = 0usize;
            for idx in 0..10i64 {
                if let Some(packet) = encoder
                    .encode_nv12_texture(&nv12, idx * 333_333, idx == 0)
                    .unwrap()
                {
                    let frames = decoder
                        .decode_access_unit(&packet.bytes, packet.pts_100ns)
                        .unwrap();
                    for frame in frames {
                        assert_eq!(frame.width, 256);
                        assert_eq!(frame.height, 256);
                        decoded_count += 1;
                    }
                }
            }
            for frame in decoder.flush().unwrap() {
                assert_eq!(frame.width, 256);
                assert_eq!(frame.height, 256);
                decoded_count += 1;
            }
            eprintln!("GPU roundtrip {codec:?} via {} decoded {decoded_count} frames", decoder.decoder_name());
            assert!(
                decoded_count >= 1,
                "Expected >=1 GPU-decoded frame for {codec:?}"
            );
            tested += 1;
        }
        assert!(tested >= 1, "Expected at least one enc+dec hardware codec round-trip");
    }
}
