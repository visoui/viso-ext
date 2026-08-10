//! Windows: Windows Graphics Capture. A capture item is made for the
//! monitor or window, a free-threaded frame pool hands each frame's
//! texture over on a worker thread, and it is copied into a staging
//! texture there and read in place. Displays and windows are listed through
//! the monitor and window enumerations.

use std::sync::{Arc, Mutex};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Interface};

use crate::{
    Capture, CaptureOptions, CaptureSource, Frame, OnFrame, PermissionState, Reply, Running,
    ServiceError, ServiceResult, SourceKind,
};

fn failed(e: windows::core::Error) -> ServiceError {
    ServiceError::Failed(e.message())
}

pub(crate) fn sources() -> Reply<Vec<CaptureSource>> {
    let mut out = Vec::new();
    unsafe extern "system" fn monitor(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the list `sources` passes, alive for the call.
        let out = unsafe { &mut *(data.0 as *mut Vec<CaptureSource>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: a monitor the enumeration hands over, into a sized struct.
        if unsafe { GetMonitorInfoW(m, &mut info.monitorInfo) }.as_bool() {
            let r = info.monitorInfo.rcMonitor;
            let end = info.szDevice.iter().position(|&c| c == 0).unwrap_or(32);
            out.push(CaptureSource {
                id: format!("monitor:{}", m.0 as isize),
                name: String::from_utf16_lossy(&info.szDevice[..end]),
                kind: SourceKind::Display,
                width: (r.right - r.left).max(0) as u32,
                height: (r.bottom - r.top).max(0) as u32,
            });
        }
        true.into()
    }
    unsafe extern "system" fn window(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the list `sources` passes; the window is the
        // enumeration's.
        unsafe {
            let out = &mut *(data.0 as *mut Vec<CaptureSource>);
            let tool = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            let len = GetWindowTextLengthW(hwnd);
            if !IsWindowVisible(hwnd).as_bool() || tool || len == 0 {
                return true.into();
            }
            let mut title = vec![0u16; len as usize + 1];
            let n = GetWindowTextW(hwnd, &mut title);
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            out.push(CaptureSource {
                id: format!("window:{}", hwnd.0 as isize),
                name: String::from_utf16_lossy(&title[..n.max(0) as usize]),
                kind: SourceKind::Window,
                width: (r.right - r.left).max(0) as u32,
                height: (r.bottom - r.top).max(0) as u32,
            });
        }
        true.into()
    }
    let data = LPARAM(&mut out as *mut Vec<CaptureSource> as isize);
    // SAFETY: the callbacks reach the list only during the calls.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(monitor), data);
        let _ = EnumWindows(Some(window), data);
    }
    Reply::ready(Ok(out))
}

/// The worker's side: the device it reads with and the callback.
struct Reader {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    on_frame: Option<OnFrame>,
    options: CaptureOptions,
    scratch: Vec<u8>,
    last_ns: u64,
    /// The size the pool's frames are made at.
    pool_size: (i32, i32),
}

// SAFETY: the device and context are reached only under the reader's
// mutex, one thread at a time; D3D11 objects may move between threads.
unsafe impl Send for Reader {}

impl Reader {
    fn read(&mut self, texture: &ID3D11Texture2D) -> windows::core::Result<()> {
        let now = crate::now_ns();
        let interval = 1_000_000_000 / u64::from(self.options.frame_rate.max(1));
        if self.last_ns != 0 && now.saturating_sub(self.last_ns) < interval * 9 / 10 {
            return Ok(());
        }
        self.last_ns = now;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: D3D11 calls on the reader's own device and textures,
        // the mapped rows read only while mapped.
        unsafe {
            texture.GetDesc(&mut desc);
            let fits =
                matches!(&self.staging, Some((_, w, h)) if (*w, *h) == (desc.Width, desc.Height));
            if !fits {
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    MipLevels: 1,
                    ArraySize: 1,
                    ..desc
                };
                let mut staging = None;
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
                let staging = staging.ok_or_else(windows::core::Error::empty)?;
                self.staging = Some((staging, desc.Width, desc.Height));
            }
            let Some((staging, w, h)) = &self.staging else {
                return Ok(());
            };
            self.context.CopyResource(staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let stride = mapped.RowPitch as usize;
            let pixels =
                std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * *h as usize);
            if let Some(on_frame) = self.on_frame.as_mut() {
                crate::hand(
                    &Frame {
                        width: *w,
                        height: *h,
                        stride,
                        pixels,
                        time_ns: now,
                    },
                    &self.options,
                    &mut self.scratch,
                    on_frame,
                );
            }
            self.context.Unmap(staging, 0);
        }
        Ok(())
    }
}

struct Session {
    reader: Arc<Mutex<Reader>>,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
}

impl Running for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        // Taken under the lock frames are read under, so none comes after.
        self.reader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_frame = None;
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn item(source: &CaptureSource) -> ServiceResult<GraphicsCaptureItem> {
    let missing = || ServiceError::Failed("the source is gone".into());
    let (kind, id) = source.id.split_once(':').ok_or_else(missing)?;
    let id: isize = id.parse().map_err(|_| missing())?;
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(failed)?;
    // SAFETY: the handle is the one `sources` listed; a stale one fails.
    unsafe {
        match kind {
            "monitor" => interop.CreateForMonitor(HMONITOR(id as *mut _)),
            "window" => interop.CreateForWindow(HWND(id as *mut _)),
            _ => return Err(missing()),
        }
    }
    .map_err(failed)
}

pub(crate) fn start(
    source: &CaptureSource,
    options: CaptureOptions,
    on_frame: OnFrame,
) -> ServiceResult<Capture> {
    let item = item(source)?;
    let mut device = None;
    let mut context = None;
    // SAFETY: a hardware device made for this capture, BGRA capable as
    // capture needs.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(failed)?;
    let (Some(device), Some(context)) = (device, context) else {
        return Err(ServiceError::Unsupported);
    };
    let dxgi: IDXGIDevice = device.cast().map_err(failed)?;
    // SAFETY: the DXGI face of the device just made.
    let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .and_then(|d| d.cast())
        .map_err(failed)?;
    let size = item.Size().map_err(failed)?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        size,
    )
    .map_err(failed)?;
    let session = pool.CreateCaptureSession(&item).map_err(failed)?;
    let _ = session.SetIsCursorCaptureEnabled(options.cursor);
    let reader = Arc::new(Mutex::new(Reader {
        device,
        context,
        staging: None,
        on_frame: Some(on_frame),
        options,
        scratch: Vec::new(),
        last_ns: 0,
        pool_size: (size.Width, size.Height),
    }));
    let r = Arc::clone(&reader);
    pool.FrameArrived(&TypedEventHandler::new(
        move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
            let Ok(pool) = pool.ok() else { return Ok(()) };
            let frame = pool.TryGetNextFrame()?;
            let content = frame.ContentSize()?;
            let surface = frame.Surface()?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
            // SAFETY: the frame's own surface, as a D3D11 texture.
            let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
            let mut reader = r.lock().unwrap_or_else(|e| e.into_inner());
            if reader.on_frame.is_some() {
                let _ = reader.read(&texture);
            }
            let resized = reader.pool_size != (content.Width, content.Height);
            reader.pool_size = (content.Width, content.Height);
            let device = reader.device.clone();
            drop(reader);
            if resized {
                let dxgi: IDXGIDevice = device.cast()?;
                // SAFETY: the reader's device, to resize the pool to the
                // source's new size.
                let winrt: IDirect3DDevice =
                    unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
                pool.Recreate(
                    &winrt,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    content,
                )?;
            }
            frame.Close()
        },
    ))
    .map_err(failed)?;
    session.StartCapture().map_err(failed)?;
    Ok(Capture::new(Session {
        reader,
        session,
        pool,
    }))
}

pub(crate) fn permission() -> PermissionState {
    PermissionState::Granted
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    Reply::ready(Ok(PermissionState::Granted))
}
