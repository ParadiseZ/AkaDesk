use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Resource,
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_TEX2D_VPIV, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL,
    DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

const MICROSOFT_VENDOR_ID: u32 = 0x1414;

#[derive(Debug)]
pub enum DxgiCaptureOutcome {
    Frame {
        texture: ID3D11Texture2D,
        width: u32,
        height: u32,
    },
    Unchanged,
}

#[derive(Debug)]
pub enum DxgiCaptureError {
    AccessLost(String),
    Failed(String),
}

impl std::fmt::Display for DxgiCaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccessLost(msg) | Self::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

#[derive(Clone)]
pub struct GpuDeviceContext {
    pub adapter: IDXGIAdapter1,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub dxgi_manager: IMFDXGIDeviceManager,
    pub adapter_luid: i64,
    pub adapter_name: String,
    pub reset_token: u32,
}

impl GpuDeviceContext {
    pub fn for_hardware_adapter() -> Result<Self, String> {
        let factory: IDXGIFactory1 =
            unsafe { CreateDXGIFactory1() }.map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;

        // Prefer the hardware adapter owning the primary desktop output, then any hardware adapter.
        let mut fallback_adapter: Option<IDXGIAdapter1> = None;
        let mut idx = 0u32;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
            idx += 1;
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            let is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
                || desc.VendorId == MICROSOFT_VENDOR_ID;
            if is_software {
                continue;
            }
            if find_primary_output(&adapter).is_some() {
                return Self::from_adapter(adapter);
            }
            if fallback_adapter.is_none() {
                fallback_adapter = Some(adapter);
            }
        }

        let adapter = fallback_adapter
            .ok_or_else(|| "No hardware DXGI adapter available on this machine".to_string())?;
        Self::from_adapter(adapter)
    }

    pub fn from_adapter(adapter: IDXGIAdapter1) -> Result<Self, String> {
        let desc =
            unsafe { adapter.GetDesc1() }.map_err(|e| format!("IDXGIAdapter1::GetDesc1: {e}"))?;
        let name_len = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let adapter_name = String::from_utf16_lossy(&desc.Description[..name_len]);
        let adapter_luid =
            ((desc.AdapterLuid.HighPart as i64) << 32) | (desc.AdapterLuid.LowPart as u32 as i64);

        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;

        let flags_with_video = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let create_result = unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags_with_video,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if create_result.is_err() {
            unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(D3D11_CREATE_DEVICE_BGRA_SUPPORT.0),
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            }
            .map_err(|e| format!("D3D11CreateDevice failed on {adapter_name}: {e}"))?;
        }

        let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())?;
        let context =
            context.ok_or_else(|| "D3D11CreateDevice returned null context".to_string())?;

        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = unsafe { mt.SetMultithreadProtected(true) };
        }

        let mut reset_token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut manager) }
            .map_err(|e| format!("MFCreateDXGIDeviceManager failed: {e}"))?;
        let dxgi_manager =
            manager.ok_or_else(|| "MFCreateDXGIDeviceManager returned null manager".to_string())?;
        unsafe { dxgi_manager.ResetDevice(&device, reset_token) }
            .map_err(|e| format!("IMFDXGIDeviceManager::ResetDevice failed: {e}"))?;

        Ok(Self {
            adapter,
            device,
            context,
            dxgi_manager,
            adapter_luid,
            adapter_name,
            reset_token,
        })
    }
}

pub struct DxgiDuplicator {
    gpu: GpuDeviceContext,
    duplication: IDXGIOutputDuplication,
    pub width: u32,
    pub height: u32,
    cached_bgra: Option<ID3D11Texture2D>,
    cursor: crate::cap::cursor::D3D11CursorCompositor,
    cursor_shape_buf: Vec<u8>,
    _dpi_guard: DpiAwarenessGuard,
}

struct DpiAwarenessGuard(DPI_AWARENESS_CONTEXT);

impl DpiAwarenessGuard {
    fn per_monitor_v2() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for DpiAwarenessGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

impl DxgiDuplicator {
    pub fn open_primary(gpu: GpuDeviceContext) -> Result<Self, String> {
        let dpi_guard = DpiAwarenessGuard::per_monitor_v2();
        let output1 = find_primary_output(&gpu.adapter).ok_or_else(|| {
            format!(
                "No primary desktop output found on adapter {}",
                gpu.adapter_name
            )
        })?;
        let desc = unsafe { output1.GetDesc() }
            .map_err(|e| format!("IDXGIOutput1::GetDesc failed: {e}"))?;
        let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).max(0) as u32;
        let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).max(0) as u32;
        if width == 0 || height == 0 {
            return Err("Primary display reported zero desktop dimensions".to_string());
        }

        let duplication = unsafe { output1.DuplicateOutput(&gpu.device) }
            .map_err(|e| format!("IDXGIOutput1::DuplicateOutput failed: {e}"))?;
        let cursor = crate::cap::cursor::D3D11CursorCompositor::new(gpu.clone())?;

        Ok(Self {
            gpu,
            duplication,
            width,
            height,
            cached_bgra: None,
            cursor,
            cursor_shape_buf: Vec::new(),
            _dpi_guard: dpi_guard,
        })
    }

    pub fn last_frame(&mut self) -> Option<ID3D11Texture2D> {
        let desktop = self.cached_bgra.clone()?;
        self.cursor
            .composite(&desktop, self.width, self.height)
            .ok()
            .or(Some(desktop))
    }

    pub fn acquire_next_frame(&mut self, timeout_ms: u32) -> Result<DxgiCaptureOutcome, DxgiCaptureError> {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let result = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
        };
        if let Err(err) = result {
            let code = err.code();
            if code == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(DxgiCaptureOutcome::Unchanged);
            }
            if code == DXGI_ERROR_ACCESS_LOST
                || code == DXGI_ERROR_INVALID_CALL
                || code == DXGI_ERROR_SESSION_DISCONNECTED
            {
                return Err(DxgiCaptureError::AccessLost(format!(
                    "DXGI desktop duplication lost access: {err}"
                )));
            }
            return Err(DxgiCaptureError::Failed(format!(
                "DXGI AcquireNextFrame failed: {err}"
            )));
        }

        // Always release the DXGI frame before returning.
        struct FrameRelease<'a>(&'a IDXGIOutputDuplication);
        impl Drop for FrameRelease<'_> {
            fn drop(&mut self) {
                let _ = unsafe { self.0.ReleaseFrame() };
            }
        }
        let _release = FrameRelease(&self.duplication);

        // Update hardware mouse pointer state whenever DXGI reports a mouse update.
        let mut cursor_updated = false;
        if frame_info.LastMouseUpdateTime != 0 {
            let visible = frame_info.PointerPosition.Visible.as_bool();
            let pos = frame_info.PointerPosition.Position;
            self.cursor.update_position(visible, pos.x, pos.y);
            if frame_info.PointerShapeBufferSize > 0 {
                let needed = frame_info.PointerShapeBufferSize as usize;
                if self.cursor_shape_buf.len() < needed {
                    self.cursor_shape_buf.resize(needed, 0);
                }
                let mut required = 0u32;
                let mut shape_info =
                    windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                let shape_res = unsafe {
                    self.duplication.GetFramePointerShape(
                        frame_info.PointerShapeBufferSize,
                        self.cursor_shape_buf.as_mut_ptr() as *mut _,
                        &mut required,
                        &mut shape_info,
                    )
                };
                if shape_res.is_ok() {
                    if let Ok(decoded) = crate::cap::cursor::decode_cursor_shape(
                        &shape_info,
                        &self.cursor_shape_buf[..required as usize],
                    ) {
                        let _ = self.cursor.update_shape(decoded);
                    }
                }
            }
            cursor_updated = self.cursor.cursor_changed_since_last_composite();
        }

        let desktop_updated =
            frame_info.LastPresentTime != 0 || frame_info.TotalMetadataBufferSize != 0;

        if !desktop_updated {
            if cursor_updated {
                if let Some(cached) = self.cached_bgra.clone() {
                    let composited = self
                        .cursor
                        .composite(&cached, self.width, self.height)
                        .map_err(DxgiCaptureError::Failed)?;
                    return Ok(DxgiCaptureOutcome::Frame {
                        texture: composited,
                        width: self.width,
                        height: self.height,
                    });
                }
            }
            return Ok(DxgiCaptureOutcome::Unchanged);
        }

        let Some(dxgi_resource) = resource else {
            return Ok(DxgiCaptureOutcome::Unchanged);
        };
        let src_texture: ID3D11Texture2D = dxgi_resource
            .cast()
            .map_err(|e| DxgiCaptureError::Failed(format!("cast IDXGIResource to ID3D11Texture2D: {e}")))?;

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_texture.GetDesc(&mut src_desc) };
        let width = src_desc.Width;
        let height = src_desc.Height;

        let needs_alloc = match &self.cached_bgra {
            Some(existing) => {
                let mut existing_desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { existing.GetDesc(&mut existing_desc) };
                existing_desc.Width != width
                    || existing_desc.Height != height
                    || existing_desc.Format != src_desc.Format
            }
            None => true,
        };
        if needs_alloc {
            let copy_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: src_desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut dst = None;
            unsafe {
                self.gpu
                    .device
                    .CreateTexture2D(&copy_desc, None, Some(&mut dst))
            }
            .map_err(|e| DxgiCaptureError::Failed(format!("CreateTexture2D BGRA cache: {e}")))?;
            self.cached_bgra = dst;
            self.width = width;
            self.height = height;
        }

        let cached = self.cached_bgra.as_ref().unwrap().clone();
        let dst_res: ID3D11Resource = cached.cast().unwrap();
        let src_res: ID3D11Resource = src_texture.cast().unwrap();
        unsafe {
            self.gpu.context.CopyResource(&dst_res, &src_res);
        }

        let output_texture = self
            .cursor
            .composite(&cached, width, height)
            .map_err(DxgiCaptureError::Failed)?;

        Ok(DxgiCaptureOutcome::Frame {
            texture: output_texture,
            width,
            height,
        })
    }
}

/// GPU-only BGRA -> NV12 converter and scaler backed by D3D11 Video Processor.
pub struct D3D11VideoConverter {
    gpu: GpuDeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input_size: (u32, u32),
    output_size: (u32, u32),
    fps: u32,
    output_ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    ring_index: usize,
}

impl D3D11VideoConverter {
    pub fn new(
        gpu: GpuDeviceContext,
        src_width: u32,
        src_height: u32,
        dst_width: u32,
        dst_height: u32,
        fps: u32,
    ) -> Result<Self, String> {
        let video_device: ID3D11VideoDevice = gpu
            .device
            .cast()
            .map_err(|e| format!("ID3D11VideoDevice unavailable on {}: {e}", gpu.adapter_name))?;
        let video_context: ID3D11VideoContext = gpu
            .context
            .cast()
            .map_err(|e| format!("ID3D11VideoContext unavailable: {e}"))?;

        let (enumerator, processor) =
            create_processor(&video_device, src_width, src_height, dst_width, dst_height, fps)?;
        let output_ring =
            create_nv12_ring(&gpu.device, &video_device, &enumerator, dst_width, dst_height, 4)?;

        Ok(Self {
            gpu,
            video_device,
            video_context,
            enumerator,
            processor,
            input_size: (src_width, src_height),
            output_size: (dst_width, dst_height),
            fps,
            output_ring,
            ring_index: 0,
        })
    }

    pub fn convert_bgra_to_nv12(
        &mut self,
        src_texture: &ID3D11Texture2D,
        src_width: u32,
        src_height: u32,
    ) -> Result<ID3D11Texture2D, String> {
        if (src_width, src_height) != self.input_size {
            let (enumerator, processor) = create_processor(
                &self.video_device,
                src_width,
                src_height,
                self.output_size.0,
                self.output_size.1,
                self.fps,
            )?;
            let output_ring = create_nv12_ring(
                &self.gpu.device,
                &self.video_device,
                &enumerator,
                self.output_size.0,
                self.output_size.1,
                4,
            )?;
            self.enumerator = enumerator;
            self.processor = processor;
            self.output_ring = output_ring;
            self.input_size = (src_width, src_height);
            self.ring_index = 0;
        }

        let input_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                src_texture,
                &self.enumerator,
                &input_view_desc,
                Some(&mut input_view),
            )
        }
        .map_err(|e| format!("CreateVideoProcessorInputView failed: {e}"))?;
        let input_view =
            input_view.ok_or_else(|| "CreateVideoProcessorInputView returned null".to_string())?;

        let (nv12_tex, output_view) = self.output_ring[self.ring_index].clone();
        self.ring_index = (self.ring_index + 1) % self.output_ring.len();

        let src_rect = RECT {
            left: 0,
            top: 0,
            right: src_width as i32,
            bottom: src_height as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: self.output_size.0 as i32,
            bottom: self.output_size.1 as i32,
        };

        // Full-range RGB input -> limited-range BT.709 NV12 output for standard HW decoders.
        let mut in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
        in_cs._bitfield = (0u32) // Usage: playback
            | (0u32 << 1)        // RGB_Range: 0 = full (0-255)
            | (1u32 << 2)        // YCbCr_Matrix: 1 = BT.709
            | (0u32 << 3)        // YCbCr_xvYCC: 0
            | (2u32 << 4);       // Nominal_Range: 2 = 0-255

        let mut out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
        out_cs._bitfield = (0u32) // Usage: playback
            | (0u32 << 1)         // RGB_Range: 0
            | (1u32 << 2)         // YCbCr_Matrix: 1 = BT.709
            | (0u32 << 3)         // YCbCr_xvYCC: 0
            | (1u32 << 4);        // Nominal_Range: 1 = 16-235

        unsafe {
            self.video_context
                .VideoProcessorSetStreamColorSpace(&self.processor, 0, &in_cs);
            self.video_context
                .VideoProcessorSetOutputColorSpace(&self.processor, &out_cs);
            self.video_context.VideoProcessorSetStreamSourceRect(
                &self.processor,
                0,
                true,
                Some(&src_rect),
            );
            self.video_context.VideoProcessorSetStreamDestRect(
                &self.processor,
                0,
                true,
                Some(&dst_rect),
            );
            self.video_context.VideoProcessorSetOutputTargetRect(
                &self.processor,
                true,
                Some(&dst_rect),
            );
            self.video_context
                .VideoProcessorSetStreamFrameFormat(
                    &self.processor,
                    0,
                    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                );

            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(input_view)),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: std::mem::ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            let blt_result = self.video_context.VideoProcessorBlt(
                &self.processor,
                &output_view,
                0,
                std::slice::from_ref(&stream),
            );
            // Drop the ManuallyDrop COM reference cleanly.
            let mut stream = stream;
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurfaceRight);
            blt_result.map_err(|e| format!("VideoProcessorBlt failed: {e}"))?;
            self.gpu.context.Flush();
        }

        Ok(nv12_tex)
    }
}

pub fn create_bgra_test_texture(
    gpu: &GpuDeviceContext,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, String> {
    let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let off = (y * width as usize + x) * 4;
            pixels[off] = (x % 255) as u8;
            pixels[off + 1] = (y % 255) as u8;
            pixels[off + 2] = ((x + y) % 255) as u8;
            pixels[off + 3] = 255;
        }
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr() as *const _,
        SysMemPitch: width * 4,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    unsafe { gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }
        .map_err(|e| format!("CreateTexture2D test pattern failed: {e}"))?;
    tex.ok_or_else(|| "CreateTexture2D returned null texture".to_string())
}

fn create_processor(
    video_device: &ID3D11VideoDevice,
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
    fps: u32,
) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor), String> {
    let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: DXGI_RATIONAL {
            Numerator: fps.max(1),
            Denominator: 1,
        },
        InputWidth: src_width,
        InputHeight: src_height,
        OutputFrameRate: DXGI_RATIONAL {
            Numerator: fps.max(1),
            Denominator: 1,
        },
        OutputWidth: dst_width,
        OutputHeight: dst_height,
        Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    };
    let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }
        .map_err(|e| format!("CreateVideoProcessorEnumerator failed: {e}"))?;
    let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
        .map_err(|e| format!("CreateVideoProcessor failed: {e}"))?;
    Ok((enumerator, processor))
}

fn create_nv12_ring(
    device: &ID3D11Device,
    video_device: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
    width: u32,
    height: u32,
    count: usize,
) -> Result<Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>, String> {
    let mut ring = Vec::with_capacity(count);
    for _ in 0..count {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(|e| format!("CreateTexture2D NV12 failed: {e}"))?;
        let tex = tex.ok_or_else(|| "CreateTexture2D NV12 returned null".to_string())?;

        let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut view: Option<ID3D11VideoProcessorOutputView> = None;
        unsafe {
            video_device.CreateVideoProcessorOutputView(
                &tex,
                enumerator,
                &view_desc,
                Some(&mut view),
            )
        }
        .map_err(|e| format!("CreateVideoProcessorOutputView NV12 failed: {e}"))?;
        let view = view.ok_or_else(|| "CreateVideoProcessorOutputView returned null".to_string())?;
        ring.push((tex, view));
    }
    Ok(ring)
}

fn find_primary_output(adapter: &IDXGIAdapter1) -> Option<IDXGIOutput1> {
    let mut output_idx = 0u32;
    let mut first_attached: Option<IDXGIOutput1> = None;
    while let Ok(output) = unsafe { adapter.EnumOutputs(output_idx) } {
        output_idx += 1;
        let Ok(output1) = output.cast::<IDXGIOutput1>() else {
            continue;
        };
        let Ok(desc) = (unsafe { output1.GetDesc() }) else {
            continue;
        };
        if !desc.AttachedToDesktop.as_bool() {
            continue;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(desc.Monitor, &mut info) }.as_bool()
            && (info.dwFlags & MONITORINFOF_PRIMARY) != 0
        {
            return Some(output1);
        }
        if first_attached.is_none() {
            first_attached = Some(output1);
        }
    }
    first_attached
}
