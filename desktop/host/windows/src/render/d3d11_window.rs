use crate::cap::dxgi::GpuDeviceContext;
use crate::decode::mf::DecodedGpuFrame;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_TEX2D_VPIV, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
    D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIFactory2, IDXGISwapChain1, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const CMD_DISCONNECT: usize = 1001;
const CMD_TOGGLE_MUTE: usize = 1002;
const CMD_TOGGLE_RELATIVE_MOUSE: usize = 1003;
const CMD_TOGGLE_FULLSCREEN: usize = 1004;
const CMD_REQUEST_KEYFRAME: usize = 1005;

const WM_USER_SET_TITLE: u32 = WM_APP + 1;
const WM_USER_CLOSE: u32 = WM_APP + 2;

const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
const MOUSE_MOVE_RELATIVE: u16 = 0x00;

#[derive(Debug, Clone, PartialEq)]
pub enum NativeWindowEvent {
    Pointer {
        normalized_x: f32,
        normalized_y: f32,
        button: u8,
        pressed: bool,
    },
    RelativePointer {
        delta_x: f32,
        delta_y: f32,
        button: u8,
        pressed: bool,
    },
    Scroll {
        delta_x: f32,
        delta_y: f32,
    },
    Key {
        vk_code: u32,
        down: bool,
        alt: bool,
        ctrl: bool,
        shift: bool,
        meta: bool,
    },
    ReleaseAll,
    ToggleMute,
    ToggleRelativeMouse(bool),
    RequestKeyframe,
    CloseRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl VideoRect {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }
    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

/// Computes an aspect-ratio-preserving destination rectangle inside a client viewport.
pub fn fit_video_rect(client_w: i32, client_h: i32, video_w: u32, video_h: u32) -> VideoRect {
    if client_w <= 0 || client_h <= 0 || video_w == 0 || video_h == 0 {
        return VideoRect {
            left: 0,
            top: 0,
            right: client_w.max(0),
            bottom: client_h.max(0),
        };
    }
    let cw = client_w as f64;
    let ch = client_h as f64;
    let vw = video_w as f64;
    let vh = video_h as f64;
    let scale = (cw / vw).min(ch / vh);
    let draw_w = (vw * scale).round().max(1.0) as i32;
    let draw_h = (vh * scale).round().max(1.0) as i32;
    let left = (client_w - draw_w) / 2;
    let top = (client_h - draw_h) / 2;
    VideoRect {
        left,
        top,
        right: left + draw_w,
        bottom: top + draw_h,
    }
}

/// Maps client pixel coordinates onto clamped `[0.0, 1.0]` normalized remote screen coordinates.
pub fn map_client_point_to_normalized(x: i32, y: i32, rect: VideoRect) -> Option<(f32, f32)> {
    let w = rect.width();
    let h = rect.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let nx = ((x - rect.left) as f32 / w as f32).clamp(0.0, 1.0);
    let ny = ((y - rect.top) as f32 / h as f32).clamp(0.0, 1.0);
    Some((nx, ny))
}

/// Scales raw mouse counts into fractions of the rendered video rect.
pub fn map_relative_delta(dx: i32, dy: i32, rect: VideoRect) -> (f32, f32) {
    let w = rect.width().max(1) as f32;
    let h = rect.height().max(1) as f32;
    (dx as f32 / w, dy as f32 / h)
}

#[derive(Default)]
struct SharedWindowMetrics {
    client_w: AtomicU32,
    client_h: AtomicU32,
    video_w: AtomicU32,
    video_h: AtomicU32,
    pending_resize: AtomicBool,
    focused: AtomicBool,
    relative_mouse: AtomicBool,
    fullscreen: AtomicBool,
    closed: AtomicBool,
}

impl SharedWindowMetrics {
    fn video_rect(&self) -> VideoRect {
        fit_video_rect(
            self.client_w.load(Ordering::Relaxed) as i32,
            self.client_h.load(Ordering::Relaxed) as i32,
            self.video_w.load(Ordering::Relaxed),
            self.video_h.load(Ordering::Relaxed),
        )
    }
}

struct WindowHookContext {
    hwnd: isize,
    tx: mpsc::Sender<NativeWindowEvent>,
    metrics: Arc<SharedWindowMetrics>,
    held_keys: Mutex<BTreeSet<u32>>,
    saved_placement: Mutex<Option<SavedPlacement>>,
    pending_title: Mutex<String>,
}

#[derive(Clone, Copy)]
struct SavedPlacement {
    style: i32,
    rect: RECT,
}

static ACTIVE_HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static ACTIVE_HOOK_CTX: Mutex<Option<Arc<WindowHookContext>>> = Mutex::new(None);

/// Independent Win32 + DXGI flip-model SwapChain window rendering decoded NV12 GPU frames
/// with zero CPU pixel copies and native mouse/keyboard/raw-input/hotkey capture.
pub struct NativeD3D11Window {
    hwnd_raw: isize,
    metrics: Arc<SharedWindowMetrics>,
    ctx: Arc<WindowHookContext>,
    thread: Option<thread::JoinHandle<()>>,
    gpu: GpuDeviceContext,
    swap_chain: IDXGISwapChain1,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    processor_enum: Option<ID3D11VideoProcessorEnumerator>,
    processor: Option<ID3D11VideoProcessor>,
    proc_in_size: (u32, u32),
    proc_out_size: (u32, u32),
    swap_size: (u32, u32),
}

unsafe impl Send for NativeD3D11Window {}

impl NativeD3D11Window {
    pub fn open(
        gpu: GpuDeviceContext,
        title: &str,
        width: u32,
        height: u32,
    ) -> Result<(Self, mpsc::Receiver<NativeWindowEvent>), String> {
        let (event_tx, event_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(isize, Arc<WindowHookContext>), String>>(1);
        let title_owned = title.to_string();
        let init_w = width.clamp(320, 1920) as i32;
        let init_h = height.clamp(240, 1080) as i32;

        let thread = thread::Builder::new()
            .name("akadesk-native-viewer".to_string())
            .spawn(move || {
                run_window_thread(title_owned, init_w, init_h, event_tx, ready_tx);
            })
            .map_err(|e| format!("Failed to spawn native viewer window thread: {e}"))?;

        let (hwnd_raw, ctx) = ready_rx
            .recv()
            .map_err(|_| "Native viewer window thread exited before creating HWND".to_string())??;
        let hwnd = HWND(hwnd_raw as *mut _);
        let metrics = Arc::clone(&ctx.metrics);
        let cw = metrics.client_w.load(Ordering::Acquire).max(1);
        let ch = metrics.client_h.load(Ordering::Acquire).max(1);

        let factory: IDXGIFactory2 = unsafe { gpu.adapter.GetParent() }
            .map_err(|e| format!("IDXGIAdapter1::GetParent(IDXGIFactory2) failed: {e}"))?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: cw,
            Height: ch,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        let swap_chain = unsafe { factory.CreateSwapChainForHwnd(&gpu.device, hwnd, &desc, None, None) }
            .map_err(|e| format!("CreateSwapChainForHwnd failed: {e}"))?;
        let video_device: ID3D11VideoDevice = gpu
            .device
            .cast()
            .map_err(|e| format!("D3D11 device missing ID3D11VideoDevice: {e}"))?;
        let video_context: ID3D11VideoContext = gpu
            .context
            .cast()
            .map_err(|e| format!("D3D11 context missing ID3D11VideoContext: {e}"))?;

        Ok((
            Self {
                hwnd_raw,
                metrics,
                ctx,
                thread: Some(thread),
                gpu,
                swap_chain,
                video_device,
                video_context,
                processor_enum: None,
                processor: None,
                proc_in_size: (0, 0),
                proc_out_size: (0, 0),
                swap_size: (cw, ch),
            },
            event_rx,
        ))
    }

    pub fn is_closed(&self) -> bool {
        self.metrics.closed.load(Ordering::Acquire)
    }

    pub fn set_title(&self, title: &str) {
        if self.is_closed() {
            return;
        }
        if let Ok(mut pending) = self.ctx.pending_title.lock() {
            *pending = title.to_string();
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd_raw as *mut _)),
                WM_USER_SET_TITLE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    /// Zero-copy NV12 `ID3D11Texture2D` -> SwapChain flip-model presentation via `ID3D11VideoProcessor`.
    pub fn present_nv12_frame(&mut self, frame: &DecodedGpuFrame) -> Result<(), String> {
        if self.is_closed() {
            return Ok(());
        }
        let cw = self.metrics.client_w.load(Ordering::Acquire).max(1);
        let ch = self.metrics.client_h.load(Ordering::Acquire).max(1);
        if self.metrics.pending_resize.swap(false, Ordering::AcqRel) || self.swap_size != (cw, ch) {
            unsafe {
                self.swap_chain
                    .ResizeBuffers(2, cw, ch, DXGI_FORMAT_B8G8R8A8_UNORM, windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0))
                    .map_err(|e| format!("SwapChain ResizeBuffers failed: {e}"))?;
            }
            self.swap_size = (cw, ch);
        }
        self.metrics.video_w.store(frame.width, Ordering::Release);
        self.metrics.video_h.store(frame.height, Ordering::Release);

        let in_size = (frame.coded_width.max(frame.width), frame.coded_height.max(frame.height));
        let out_size = self.swap_size;
        if self.processor.is_none() || self.proc_in_size != in_size || self.proc_out_size != out_size {
            self.rebuild_video_processor(in_size, out_size)?;
        }

        let backbuffer: ID3D11Texture2D = unsafe { self.swap_chain.GetBuffer(0) }
            .map_err(|e| format!("SwapChain GetBuffer(0) failed: {e}"))?;
        let proc_enum = self.processor_enum.as_ref().unwrap();
        let processor = self.processor.as_ref().unwrap();

        let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: frame.subresource_index,
                },
            },
        };
        let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
        unsafe {
            self.video_device
                .CreateVideoProcessorInputView(&frame.texture, proc_enum, &in_view_desc, Some(&mut in_view))
                .map_err(|e| format!("CreateVideoProcessorInputView(NV12) failed: {e}"))?;
        }
        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
        unsafe {
            self.video_device
                .CreateVideoProcessorOutputView(&backbuffer, proc_enum, &out_view_desc, Some(&mut out_view))
                .map_err(|e| format!("CreateVideoProcessorOutputView(BGRA) failed: {e}"))?;
        }

        let fit = fit_video_rect(out_size.0 as i32, out_size.1 as i32, frame.width, frame.height);
        let src_rect = RECT {
            left: 0,
            top: 0,
            right: frame.width as i32,
            bottom: frame.height as i32,
        };
        let dst_rect = RECT {
            left: fit.left,
            top: fit.top,
            right: fit.right,
            bottom: fit.bottom,
        };
        let target_rect = RECT {
            left: 0,
            top: 0,
            right: out_size.0 as i32,
            bottom: out_size.1 as i32,
        };
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                RGBA: D3D11_VIDEO_COLOR_RGBA {
                    R: 0.0,
                    G: 0.0,
                    B: 0.0,
                    A: 1.0,
                },
            },
        };
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: std::mem::ManuallyDrop::new(in_view),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: std::mem::ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };

        let blt_res = unsafe {
            self.video_context
                .VideoProcessorSetOutputTargetRect(processor, true, Some(&target_rect));
            self.video_context
                .VideoProcessorSetOutputBackgroundColor(processor, false, &black);
            self.video_context
                .VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&src_rect));
            self.video_context
                .VideoProcessorSetStreamDestRect(processor, 0, true, Some(&dst_rect));
            self.video_context
                .VideoProcessorBlt(
                    processor,
                    out_view.as_ref().unwrap(),
                    0,
                    std::slice::from_ref(&stream),
                )
        };
        unsafe {
            let _ = std::mem::ManuallyDrop::take(&mut stream.pInputSurface);
            let _ = std::mem::ManuallyDrop::take(&mut stream.pInputSurfaceRight);
        }
        blt_res.map_err(|e| format!("VideoProcessorBlt failed: {e}"))?;
        let hr = unsafe { self.swap_chain.Present(0, DXGI_PRESENT(0)) };
        if hr.is_err() {
            return Err(format!("SwapChain Present failed: {hr:?}"));
        }
        Ok(())
    }

    fn rebuild_video_processor(&mut self, in_size: (u32, u32), out_size: (u32, u32)) -> Result<(), String> {
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: in_size.0.max(16),
            InputHeight: in_size.1.max(16),
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: out_size.0.max(16),
            OutputHeight: out_size.1.max(16),
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let proc_enum = unsafe { self.video_device.CreateVideoProcessorEnumerator(&content_desc) }
            .map_err(|e| format!("CreateVideoProcessorEnumerator failed: {e}"))?;
        let processor = unsafe { self.video_device.CreateVideoProcessor(&proc_enum, 0) }
            .map_err(|e| format!("CreateVideoProcessor failed: {e}"))?;

        let mut in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
        in_cs._bitfield = 1 << 2; // BT.709 nominal YCbCr
        let mut out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
        out_cs._bitfield = 0; // Full-range RGB
        unsafe {
            self.video_context
                .VideoProcessorSetStreamColorSpace(&processor, 0, &in_cs);
            self.video_context
                .VideoProcessorSetOutputColorSpace(&processor, &out_cs);
        }
        self.processor_enum = Some(proc_enum);
        self.processor = Some(processor);
        self.proc_in_size = in_size;
        self.proc_out_size = out_size;
        Ok(())
    }

    pub fn close(&mut self) {
        self.metrics.closed.store(true, Ordering::Release);
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd_raw as *mut _)),
                WM_USER_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        // Keep gpu alive until swapchain drops first.
        let _ = &self.gpu;
    }
}

impl Drop for NativeD3D11Window {
    fn drop(&mut self) {
        self.close();
    }
}

fn run_window_thread(
    title: String,
    init_w: i32,
    init_h: i32,
    event_tx: mpsc::Sender<NativeWindowEvent>,
    ready_tx: mpsc::SyncSender<Result<(isize, Arc<WindowHookContext>), String>>,
) {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hmodule = match GetModuleHandleW(None) {
            Ok(h) => h,
            Err(err) => {
                let _ = ready_tx.send(Err(format!("GetModuleHandleW failed: {err}")));
                return;
            }
        };
        let hinstance = HINSTANCE(hmodule.0);
        let class_name = w!("AkaDeskNativeViewerWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            let err = windows::core::Error::from_win32();
            // ERROR_CLASS_ALREADY_EXISTS (1410) is benign across repeated sessions.
            if err.code().0 as u32 != 0x80070582 {
                let _ = ready_tx.send(Err(format!("RegisterClassExW failed: {err}")));
                return;
            }
        }

        let menu = CreateMenu().ok();
        if let Some(ref bar) = menu {
            if let Ok(sub) = CreatePopupMenu() {
                let _ = AppendMenuW(sub, MF_STRING, CMD_REQUEST_KEYFRAME, w!("请求关键帧\tCtrl+Alt+Shift+K"));
                let _ = AppendMenuW(sub, MF_STRING, CMD_TOGGLE_MUTE, w!("静音 / 取消静音\tCtrl+Alt+Shift+M"));
                let _ = AppendMenuW(sub, MF_STRING, CMD_TOGGLE_RELATIVE_MOUSE, w!("相对鼠标锁定\tCtrl+Alt+Shift+R"));
                let _ = AppendMenuW(sub, MF_STRING, CMD_TOGGLE_FULLSCREEN, w!("切换全屏\tCtrl+Alt+Shift+F"));
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(sub, MF_STRING, CMD_DISCONNECT, w!("断开连接\tCtrl+Alt+Shift+Q"));
                let _ = AppendMenuW(*bar, MF_POPUP, sub.0 as usize, w!("控制"));
            }
        }

        let wide_title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            PCWSTR(wide_title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            init_w,
            init_h,
            None,
            menu,
            Some(hinstance),
            None,
        ) {
            Ok(hwnd) => hwnd,
            Err(err) => {
                let _ = ready_tx.send(Err(format!("CreateWindowExW failed: {err}")));
                return;
            }
        };

        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let metrics = Arc::new(SharedWindowMetrics::default());
        metrics.client_w.store((rc.right - rc.left).max(1) as u32, Ordering::Release);
        metrics.client_h.store((rc.bottom - rc.top).max(1) as u32, Ordering::Release);
        metrics.video_w.store(init_w.max(1) as u32, Ordering::Release);
        metrics.video_h.store(init_h.max(1) as u32, Ordering::Release);

        let ctx = Arc::new(WindowHookContext {
            hwnd: hwnd.0 as isize,
            tx: event_tx,
            metrics,
            held_keys: Mutex::new(BTreeSet::new()),
            saved_placement: Mutex::new(None),
            pending_title: Mutex::new(title),
        });
        let raw_ptr = Arc::into_raw(Arc::clone(&ctx)) as isize;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr);

        if GetForegroundWindow() == hwnd {
            ctx.metrics.focused.store(true, Ordering::Release);
            install_keyboard_hook(&ctx);
        }

        let _ = ready_tx.send(Ok((hwnd.0 as isize, Arc::clone(&ctx))));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        uninstall_keyboard_hook();
        release_mouse_capture(hwnd, &ctx);
        ctx.metrics.closed.store(true, Ordering::Release);
        let stored = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if stored != 0 {
            drop(Arc::from_raw(stored as *const WindowHookContext));
        }
    }
}

unsafe fn window_ctx(hwnd: HWND) -> Option<Arc<WindowHookContext>> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr == 0 {
        return None;
    }
    let arc = Arc::from_raw(ptr as *const WindowHookContext);
    let cloned = Arc::clone(&arc);
    std::mem::forget(arc);
    Some(cloned)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let _ = ValidateRect(Some(hwnd), None);
            return LRESULT(0);
        }
        WM_SIZE => {
            if let Some(ctx) = window_ctx(hwnd) {
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                if w > 0 && h > 0 {
                    ctx.metrics.client_w.store(w, Ordering::Release);
                    ctx.metrics.client_h.store(h, Ordering::Release);
                    ctx.metrics.pending_resize.store(true, Ordering::Release);
                }
            }
            return LRESULT(0);
        }
        WM_USER_SET_TITLE => {
            if let Some(ctx) = window_ctx(hwnd) {
                if let Ok(title) = ctx.pending_title.lock() {
                    let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
                    let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
                }
            }
            return LRESULT(0);
        }
        WM_USER_CLOSE => {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        WM_SETFOCUS => {
            if let Some(ctx) = window_ctx(hwnd) {
                ctx.metrics.focused.store(true, Ordering::Release);
                install_keyboard_hook(&ctx);
                if ctx.metrics.relative_mouse.load(Ordering::Acquire) {
                    enable_relative_mouse(hwnd, &ctx);
                }
            }
            return LRESULT(0);
        }
        WM_KILLFOCUS => {
            if let Some(ctx) = window_ctx(hwnd) {
                ctx.metrics.focused.store(false, Ordering::Release);
                uninstall_keyboard_hook();
                release_mouse_capture(hwnd, &ctx);
                if let Ok(mut held) = ctx.held_keys.lock() {
                    held.clear();
                }
                let _ = ctx.tx.send(NativeWindowEvent::ReleaseAll);
            }
            return LRESULT(0);
        }
        WM_COMMAND => {
            if let Some(ctx) = window_ctx(hwnd) {
                let cmd = wparam.0 & 0xFFFF;
                handle_command(hwnd, &ctx, cmd);
            }
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            if let Some(ctx) = window_ctx(hwnd) {
                if !ctx.metrics.relative_mouse.load(Ordering::Acquire) {
                    let (x, y) = unpack_point(lparam);
                    if let Some((nx, ny)) = map_client_point_to_normalized(x, y, ctx.metrics.video_rect()) {
                        let _ = ctx.tx.send(NativeWindowEvent::Pointer {
                            normalized_x: nx,
                            normalized_y: ny,
                            button: 0,
                            pressed: false,
                        });
                    }
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
            if let Some(ctx) = window_ctx(hwnd) {
                let (button, pressed) = match msg {
                    WM_LBUTTONDOWN => (1, true),
                    WM_LBUTTONUP => (1, false),
                    WM_RBUTTONDOWN => (2, true),
                    WM_RBUTTONUP => (2, false),
                    WM_MBUTTONDOWN => (3, true),
                    _ => (3, false),
                };
                if ctx.metrics.relative_mouse.load(Ordering::Acquire) {
                    let _ = ctx.tx.send(NativeWindowEvent::RelativePointer {
                        delta_x: 0.0,
                        delta_y: 0.0,
                        button,
                        pressed,
                    });
                } else {
                    let (x, y) = unpack_point(lparam);
                    if let Some((nx, ny)) = map_client_point_to_normalized(x, y, ctx.metrics.video_rect()) {
                        let _ = ctx.tx.send(NativeWindowEvent::Pointer {
                            normalized_x: nx,
                            normalized_y: ny,
                            button,
                            pressed,
                        });
                    }
                }
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            if let Some(ctx) = window_ctx(hwnd) {
                let wheel = ((wparam.0 >> 16) as i16) as f32 / 120.0;
                let (dx, dy) = if msg == WM_MOUSEWHEEL {
                    (0.0, wheel)
                } else {
                    (wheel, 0.0)
                };
                let _ = ctx.tx.send(NativeWindowEvent::Scroll {
                    delta_x: dx,
                    delta_y: dy,
                });
            }
            return LRESULT(0);
        }
        WM_INPUT => {
            if let Some(ctx) = window_ctx(hwnd) {
                if ctx.metrics.relative_mouse.load(Ordering::Acquire) {
                    let mut size = 0u32;
                    let header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
                    let raw_handle = HRAWINPUT(lparam.0 as *mut _);
                    let _ = GetRawInputData(raw_handle, RID_INPUT, None, &mut size, header_size);
                    if size as usize >= header_size as usize && size <= 1024 {
                        let mut buf = vec![0u8; size as usize];
                        let copied = GetRawInputData(
                            raw_handle,
                            RID_INPUT,
                            Some(buf.as_mut_ptr() as *mut _),
                            &mut size,
                            header_size,
                        );
                        if copied != u32::MAX {
                            let raw = std::ptr::read_unaligned(buf.as_ptr() as *const RAWINPUT);
                            if raw.header.dwType == RIM_TYPEMOUSE.0 {
                                let mouse = raw.data.mouse;
                                if mouse.usFlags.0 == MOUSE_MOVE_RELATIVE
                                    && (mouse.lLastX != 0 || mouse.lLastY != 0)
                                {
                                    let (dx, dy) = map_relative_delta(
                                        mouse.lLastX,
                                        mouse.lLastY,
                                        ctx.metrics.video_rect(),
                                    );
                                    let _ = ctx.tx.send(NativeWindowEvent::RelativePointer {
                                        delta_x: dx,
                                        delta_y: dy,
                                        button: 0,
                                        pressed: false,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            if let Some(ctx) = window_ctx(hwnd) {
                let vk = wparam.0 as u32;
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let (alt, ctrl, shift, meta) = current_modifiers();
                if down && ctrl && alt && shift {
                    if let Some(cmd) = escape_chord_command(vk) {
                        handle_command(hwnd, &ctx, cmd);
                        return LRESULT(0);
                    }
                }
                if down {
                    if let Ok(mut held) = ctx.held_keys.lock() {
                        held.insert(vk);
                    }
                } else if let Ok(mut held) = ctx.held_keys.lock() {
                    held.remove(&vk);
                }
                let _ = ctx.tx.send(NativeWindowEvent::Key {
                    vk_code: vk,
                    down,
                    alt,
                    ctrl,
                    shift,
                    meta,
                });
                return LRESULT(0);
            }
        }
        WM_CLOSE => {
            if let Some(ctx) = window_ctx(hwnd) {
                ctx.metrics.closed.store(true, Ordering::Release);
                let _ = ctx.tx.send(NativeWindowEvent::CloseRequested);
            }
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        WM_DESTROY => {
            uninstall_keyboard_hook();
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn handle_command(hwnd: HWND, ctx: &Arc<WindowHookContext>, cmd: usize) {
    match cmd {
        CMD_DISCONNECT => {
            ctx.metrics.closed.store(true, Ordering::Release);
            let _ = ctx.tx.send(NativeWindowEvent::CloseRequested);
            let _ = DestroyWindow(hwnd);
        }
        CMD_TOGGLE_MUTE => {
            let _ = ctx.tx.send(NativeWindowEvent::ToggleMute);
        }
        CMD_TOGGLE_RELATIVE_MOUSE => {
            let next = !ctx.metrics.relative_mouse.load(Ordering::Acquire);
            ctx.metrics.relative_mouse.store(next, Ordering::Release);
            if next && ctx.metrics.focused.load(Ordering::Acquire) {
                enable_relative_mouse(hwnd, ctx);
            } else {
                release_mouse_capture(hwnd, ctx);
            }
            let _ = ctx.tx.send(NativeWindowEvent::ToggleRelativeMouse(next));
        }
        CMD_TOGGLE_FULLSCREEN => toggle_fullscreen(hwnd, ctx),
        CMD_REQUEST_KEYFRAME => {
            let _ = ctx.tx.send(NativeWindowEvent::RequestKeyframe);
        }
        _ => {}
    }
}

unsafe fn toggle_fullscreen(hwnd: HWND, ctx: &Arc<WindowHookContext>) {
    let entering = !ctx.metrics.fullscreen.load(Ordering::Acquire);
    if entering {
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        if let Ok(mut saved) = ctx.saved_placement.lock() {
            *saved = Some(SavedPlacement { style, rect });
        }
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        SetWindowLongW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as i32));
        let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, w, h, SWP_FRAMECHANGED | SWP_SHOWWINDOW);
        ctx.metrics.fullscreen.store(true, Ordering::Release);
    } else {
        if let Ok(mut saved) = ctx.saved_placement.lock() {
            if let Some(prev) = saved.take() {
                SetWindowLongW(hwnd, GWL_STYLE, prev.style);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    prev.rect.left,
                    prev.rect.top,
                    prev.rect.right - prev.rect.left,
                    prev.rect.bottom - prev.rect.top,
                    SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                );
            }
        }
        ctx.metrics.fullscreen.store(false, Ordering::Release);
    }
}

unsafe fn enable_relative_mouse(hwnd: HWND, _ctx: &Arc<WindowHookContext>) {
    let rid = RAWINPUTDEVICE {
        usUsagePage: HID_USAGE_PAGE_GENERIC,
        usUsage: HID_USAGE_GENERIC_MOUSE,
        dwFlags: windows::Win32::UI::Input::RAWINPUTDEVICE_FLAGS(0),
        hwndTarget: hwnd,
    };
    let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
    let mut rc = RECT::default();
    if GetClientRect(hwnd, &mut rc).is_ok() {
        let mut tl = POINT {
            x: rc.left,
            y: rc.top,
        };
        let mut br = POINT {
            x: rc.right,
            y: rc.bottom,
        };
        let _ = ClientToScreen(hwnd, &mut tl);
        let _ = ClientToScreen(hwnd, &mut br);
        let clip = RECT {
            left: tl.x,
            top: tl.y,
            right: br.x,
            bottom: br.y,
        };
        let _ = ClipCursor(Some(&clip));
    }
    let _ = ShowCursor(false);
}

unsafe fn release_mouse_capture(_hwnd: HWND, _ctx: &Arc<WindowHookContext>) {
    let rid = RAWINPUTDEVICE {
        usUsagePage: HID_USAGE_PAGE_GENERIC,
        usUsage: HID_USAGE_GENERIC_MOUSE,
        dwFlags: RIDEV_REMOVE,
        hwndTarget: HWND::default(),
    };
    let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
    let _ = ClipCursor(None);
    while ShowCursor(true) < 0 {}
}

unsafe fn install_keyboard_hook(ctx: &Arc<WindowHookContext>) {
    if ACTIVE_HOOK_HANDLE.load(Ordering::Acquire) != 0 {
        return;
    }
    if let Ok(mut guard) = ACTIVE_HOOK_CTX.lock() {
        *guard = Some(Arc::clone(ctx));
    }
    if let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), None, 0) {
        ACTIVE_HOOK_HANDLE.store(hook.0 as isize, Ordering::Release);
    }
}

unsafe fn uninstall_keyboard_hook() {
    let raw = ACTIVE_HOOK_HANDLE.swap(0, Ordering::AcqRel);
    if raw != 0 {
        let _ = UnhookWindowsHookEx(HHOOK(raw as *mut _));
    }
    if let Ok(mut guard) = ACTIVE_HOOK_CTX.lock() {
        guard.take();
    }
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let ctx_opt = ACTIVE_HOOK_CTX.lock().ok().and_then(|g| g.clone());
        if let Some(ctx) = ctx_opt {
            if ctx.metrics.focused.load(Ordering::Acquire) {
                let kb = *(lparam.0 as *const KBDLLHOOKSTRUCT);
                let vk = kb.vkCode;
                let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                let (alt, ctrl, shift, meta) = current_modifiers();
                // Always keep local emergency chords (Ctrl+Alt+Shift+Q/M/R/F/K) working.
                if down && ctrl && alt && shift {
                    if let Some(cmd) = escape_chord_command(vk) {
                        let _ = PostMessageW(
                            Some(HWND(ctx.hwnd as *mut _)),
                            WM_COMMAND,
                            WPARAM(cmd),
                            LPARAM(0),
                        );
                        return LRESULT(1);
                    }
                }
                // Intercept system keys (Win, Alt+Tab, Ctrl+Esc, Alt+Esc, Alt+F4) and forward remotely.
                let is_system_combo = matches!(vk, 0x5B | 0x5C)
                    || (alt && matches!(vk, 0x09 | 0x1B | 0x73))
                    || (ctrl && vk == 0x1B);
                if is_system_combo {
                    let _ = ctx.tx.send(NativeWindowEvent::Key {
                        vk_code: vk,
                        down,
                        alt,
                        ctrl,
                        shift,
                        meta,
                    });
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn escape_chord_command(vk: u32) -> Option<usize> {
    match vk {
        0x51 => Some(CMD_DISCONNECT),           // Q
        0x4D => Some(CMD_TOGGLE_MUTE),          // M
        0x52 => Some(CMD_TOGGLE_RELATIVE_MOUSE), // R
        0x46 => Some(CMD_TOGGLE_FULLSCREEN),    // F
        0x4B => Some(CMD_REQUEST_KEYFRAME),     // K
        _ => None,
    }
}

unsafe fn current_modifiers() -> (bool, bool, bool, bool) {
    let down = |vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| {
        (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0
    };
    let alt = down(VK_MENU) || down(VK_LMENU) || down(VK_RMENU);
    let ctrl = down(VK_CONTROL) || down(VK_LCONTROL) || down(VK_RCONTROL);
    let shift = down(VK_SHIFT) || down(VK_LSHIFT) || down(VK_RSHIFT);
    let meta = down(VK_LWIN) || down(VK_RWIN);
    (alt, ctrl, shift, meta)
}

fn unpack_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_fit_and_coordinate_mapping_preserve_aspect_ratio() {
        let rect = fit_video_rect(1280, 1024, 1920, 1080);
        assert_eq!(rect.left, 0);
        assert_eq!(rect.width(), 1280);
        assert_eq!(rect.height(), 720);
        assert_eq!(rect.top, 152);

        assert_eq!(map_client_point_to_normalized(0, 152, rect), Some((0.0, 0.0)));
        assert_eq!(map_client_point_to_normalized(1280, 872, rect), Some((1.0, 1.0)));
        assert_eq!(map_client_point_to_normalized(640, 512, rect), Some((0.5, 0.5)));
        // Points over letterbox bars clamp cleanly to remote edges.
        assert_eq!(map_client_point_to_normalized(640, 0, rect), Some((0.5, 0.0)));
        assert_eq!(map_relative_delta(128, -72, rect), (0.1, -0.1));
    }
}
