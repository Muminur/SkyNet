//! Windows.Graphics.Capture. Full screen (the default): one capture item for
//! the chosen monitor. Private mode (opt-in): one item per top-level window of
//! the bound app instance, composited on black; no window means no frame,
//! and a failed window capture means no frame, except for a window that
//! closed meanwhile, which is left out (never a fallback to the monitor).
//! D3D11 staging readback, then JPEG through WIC.
//!
//! Capture sessions stay open between frames, so Windows keeps its yellow
//! capture border around what is being shared for the whole run: the
//! system's own live indicator, next to the client's disclosure line.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use skynet_client_core::backend::{Capture, Frame};
use skynet_client_core::displays::{Monitor, MonitorIds};
use skynet_client_core::frame_gate::FrameGate;
use skynet_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use skynet_client_core::protocol::DisplayInfo;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HMODULE, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, MONITORINFOF_PRIMARY};
use windows::core::{BOOL, Interface};

use super::jpeg::Jpeg;
use super::probe;
use crate::frame::{self, Bgra, Layer};
use crate::monitors::{self as layout, PathName, RawMonitor};
use crate::winlist;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const FIRST_FRAME_WAIT: Duration = Duration::from_secs(2);

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("capture: {what}: {e}")
}

struct D3d {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
}

impl D3d {
    fn new() -> Result<D3d, String> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        // SAFETY: out pointers are valid for the call.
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
        .map_err(err("D3D11 device"))?;
        let device = device.ok_or("capture: no D3D11 device")?;
        let context = context.ok_or("capture: no D3D11 context")?;
        // The frame pools are free-threaded: Windows uses this device from its
        // capture thread while ours copies and maps on the immediate context.
        // The immediate context is not thread-safe on its own.
        let guard: ID3D11Multithread = context.cast().map_err(err("D3D11 multithread"))?;
        // SAFETY: a valid context; the call only sets a flag.
        let _ = unsafe { guard.SetMultithreadProtected(true) };
        let dxgi: IDXGIDevice = device.cast().map_err(err("DXGI device"))?;
        // SAFETY: a valid DXGI device.
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|i| i.cast())
            .map_err(err("WinRT device"))?;
        Ok(D3d { device, context, winrt })
    }

    /// The device is gone (a GPU reset, a driver update): nothing made on it works again.
    fn lost(&self) -> bool {
        // SAFETY: a plain query on a valid device.
        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    fn read(&self, texture: &ID3D11Texture2D, size: SizeInt32) -> Result<Bgra, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid out pointer; the staging texture is created, copied,
        // mapped and unmapped on this thread, and read only while mapped.
        unsafe {
            texture.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(err("staging texture"))?;
            let staging = staging.ok_or("capture: no staging texture")?;
            self.context.CopyResource(&staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(err("map"))?;
            let w = (size.Width.max(1) as u32).min(desc.Width);
            let h = (size.Height.max(1) as u32).min(desc.Height);
            let pitch = mapped.RowPitch as usize;
            let row = w as usize * 4;
            // D3D11 guarantees `pitch` bytes per row except the last, which
            // may end right after its pixels: never claim more than that.
            let img = if mapped.pData.is_null() || h == 0 || row == 0 || pitch < row {
                Err("capture: short texture readback".into())
            } else {
                let len = pitch * (h as usize - 1) + row;
                let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, len);
                Bgra::from_rows(w, h, pitch, bytes)
            };
            self.context.Unmap(&staging, 0);
            img
        }
    }
}

/// One open capture: an item (monitor or window), its frame pool and session,
/// and the last frame (Windows only sends a frame when something changed).
struct Stream {
    /// Held for its Closed event (the monitor or window went away).
    _item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    last: Option<Bgra>,
    /// The last frame's number, of all streams (`NEXT_FRAME`): unchanged
    /// while Windows sent nothing new, and never one another stream had.
    serial: u64,
    /// When it was last asked for a frame.
    read: Instant,
}

static NEXT_FRAME: AtomicU64 = AtomicU64::new(1);

impl Stream {
    fn open(d3d: &D3d, item: GraphicsCaptureItem) -> Result<Stream, String> {
        let size = item.Size().map_err(err("item size"))?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d.winrt, FORMAT, 2, size).map_err(err("frame pool"))?;
        let session = pool.CreateCaptureSession(&item).map_err(err("session"))?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        item.Closed(&TypedEventHandler::new(move |_, _| {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        }))
        .map_err(err("closed event"))?;
        session.StartCapture().map_err(err("start"))?;
        Ok(Stream {
            _item: item,
            closed,
            pool,
            session,
            size,
            last: None,
            serial: 0,
            read: Instant::now(),
        })
    }

    /// Whether what it says next can be believed ([`frame::stream_state`]).
    fn state(&self, d3d: &D3d, failed: bool) -> frame::Stream {
        frame::stream_state(d3d.lost(), self.closed.load(Ordering::SeqCst), failed, self.read.elapsed())
    }

    /// The newest frame: drain what Windows queued, keep the last, read it
    /// back. Waits for the first frame; later, an unchanged screen reuses the
    /// previous one. A stream that ended is an error, never "unchanged".
    fn latest(&mut self, d3d: &D3d) -> Result<&Bgra, String> {
        self.read = Instant::now();
        let deadline = Instant::now()
            + if self.last.is_none() {
                FIRST_FRAME_WAIT
            } else {
                Duration::ZERO
            };
        loop {
            let mut newest = None;
            let failed = loop {
                match self.pool.TryGetNextFrame() {
                    Ok(f) => {
                        if let Some(old) = newest.replace(f) {
                            let _ = old.Close();
                        }
                    }
                    Err(e) => break Some(e).filter(|e| frame::failure(e.code().0)),
                }
            };
            if self.state(d3d, failed.is_some()) != frame::Stream::Keep {
                return Err(match failed {
                    Some(e) => err("next frame")(e),
                    None => "capture: Windows ended the capture".into(),
                });
            }
            if let Some(f) = newest {
                let content = f.ContentSize().map_err(err("content size"))?;
                if !frame::has_pixels(content.Width, content.Height) {
                    // A minimized or mid-resize window sends an empty frame:
                    // skip it (Recreate would fail with E_INVALIDARG) and keep
                    // the last frame, as for an unchanged screen.
                    let _ = f.Close();
                } else {
                    let surface = f.Surface().map_err(err("surface"))?;
                    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(err("surface access"))?;
                    // SAFETY: the surface wraps a D3D11 texture on our device.
                    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(err("texture"))?;
                    let img = d3d.read(&texture, content);
                    let _ = f.Close();
                    if content.Width != self.size.Width || content.Height != self.size.Height {
                        // The window or monitor changed size: new buffers for the next frames.
                        self.pool
                            .Recreate(&d3d.winrt, FORMAT, 2, content)
                            .map_err(err("recreate"))?;
                        self.size = content;
                    }
                    self.last = Some(img?);
                    self.serial = NEXT_FRAME.fetch_add(1, Ordering::SeqCst);
                }
            }
            if self.last.is_some() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.last
            .as_ref()
            .ok_or_else(|| "capture: Windows.Graphics.Capture sent no frame".into())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();

    }
}

fn wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

unsafe extern "system" fn collect_monitor(m: HMONITOR, _: HDC, _: *mut RECT, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec<RawMonitor> passed below.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<RawMonitor>) };
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: valid monitor handle from the enumeration and a sized
    // MONITORINFOEXW (cbSize says so), which starts with a MONITORINFO.
    if unsafe { GetMonitorInfoW(m, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
        let (mut dx, mut dy) = (0u32, 0u32);
        // SAFETY: out pointers valid for the call.
        let dpi = match unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } {
            Ok(()) => dx,
            Err(_) => 0,
        };
        let r = info.monitorInfo.rcMonitor;
        out.push(RawMonitor {
            handle: m.0 as isize,
            device: wide(&info.szDevice),
            rect: [r.left, r.top, r.right, r.bottom],
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            dpi,
        });
    }
    BOOL(1)
}

/// Each active display path's GDI source name with its monitor's friendly
/// name and device path (QueryDisplayConfig). Empty when Windows says no:
/// the monitors then go by their GDI names.
fn path_names() -> Vec<PathName> {
    let (mut np, mut nm) = (0u32, 0u32);
    // SAFETY: sizes first, then buffers of those sizes; each device-info
    // request carries its own size in its header.
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
            != ERROR_SUCCESS
        {
            return Vec::new();
        }
        paths.truncate(np as usize);
        paths
            .iter()
            .filter_map(|p| {
                let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: p.sourceInfo.adapterId,
                        id: p.sourceInfo.id,
                    },
                    ..Default::default()
                };
                if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                    return None;
                }
                let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                        size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                        adapterId: p.targetInfo.adapterId,
                        id: p.targetInfo.id,
                    },
                    ..Default::default()
                };
                let named = DisplayConfigGetDeviceInfo(&mut target.header) == 0;
                Some(PathName {
                    device: wide(&source.viewGdiDeviceName),
                    friendly: if named { wide(&target.monitorFriendlyDeviceName) } else { String::new() },
                    path: if named { wide(&target.monitorDevicePath) } else { String::new() },
                })
            })
            .collect()
    }
}

/// Every monitor now, ids from `ids`, the primary first (display 1 at
/// startup), each with its HMONITOR as an integer.
fn enumerate(ids: &mut MonitorIds) -> Vec<(isize, Monitor)> {
    let mut found: Vec<RawMonitor> = Vec::new();
    // SAFETY: the callback only pushes into `found`, which outlives the call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut found as *mut _ as isize)) };
    layout::describe(&found, &path_names(), ids)
}

/// The monitors as Settings lists them (name, size, scale), the primary first.
pub fn monitors() -> Vec<Monitor> {
    enumerate(&mut MonitorIds::default()).into_iter().map(|(_, m)| m).collect()
}

/// The last full-screen frame sent out, for a monitor stream that has had
/// nothing new from Windows since (an unchanged screen is not encoded again).
struct Encoded {
    display: u32,
    serial: u64,
    region: [f64; 4],
    frame: Frame,
}

pub struct WinCapture {
    d3d: D3d,
    jpeg: Jpeg,
    /// Ids stay with their monitor while the process runs.
    ids: MonitorIds,
    monitors: Vec<(isize, Monitor)>,
    encoded: Option<Encoded>,
    /// Open streams: monitors keyed by -(display id), windows by HWND.
    streams: HashMap<isize, Stream>,
    /// Private mode: the bound app instance. None: full screen only.
    target: Option<TargetBinding>,
}

impl WinCapture {
    pub fn new(target: Option<TargetBinding>) -> Result<WinCapture, String> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("capture: Windows.Graphics.Capture is not supported here (Windows 10 1903 or later)".into());
        }
        let mut ids = MonitorIds::default();
        let monitors = enumerate(&mut ids);
        if monitors.is_empty() {
            return Err("capture: no monitor".into());
        }
        Ok(WinCapture {
            d3d: D3d::new()?,
            jpeg: Jpeg::new()?,
            ids,
            monitors,
            encoded: None,
            streams: HashMap::new(),
            target,
        })
    }

    fn interop() -> Result<IGraphicsCaptureItemInterop, String> {
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(err("interop"))
    }

    /// Re-enumerate monitors and drop streams whose layout moved (#748).
    /// The session calls this at the top of every capture cycle, so
    /// bounds, the display list and the frame crop can never disagree
    /// with live window/input coordinates. Cheap (EnumDisplayMonitors
    /// only); a failed enumeration keeps the last known layout.
    fn refresh_layout(&mut self) {
        let fresh = enumerate(&mut self.ids);
        if fresh.is_empty() {
            return;
        }
        for id in layout::stale_ids(&self.monitors, &fresh) {
            self.streams.remove(&-(id as isize));
        }
        self.monitors = fresh;
    }

    /// Before `key`'s stream is read: one that ended is dropped, so it is
    /// opened again, and a device that is gone is replaced, with every
    /// stream on it ([`frame::Stream`]). No last picture survives either.
    fn renew(&mut self, key: isize) -> Result<(), String> {
        let state = match self.streams.get(&key) {
            Some(s) => s.state(&self.d3d, false),
            None if self.d3d.lost() => frame::Stream::NewDevice,
            None => frame::Stream::Keep,
        };
        match state {
            frame::Stream::Keep => {}
            frame::Stream::Reopen => {
                self.streams.remove(&key);
            }
            frame::Stream::NewDevice => {
                self.streams.clear();
                self.encoded = None;
                self.d3d = D3d::new()?;
            }
        }
        Ok(())
    }

    /// The newest frame of `key`'s stream, opened with `item` when there is
    /// none (or it ended). A stream that fails is dropped with its picture,
    /// and tried once more from the start; then the capture fails.
    fn read_stream(&mut self, key: isize, item: impl Fn() -> Result<GraphicsCaptureItem, String>) -> Result<(), String> {
        let mut again = true;
        loop {
            self.renew(key)?;
            if !self.streams.contains_key(&key) {
                self.streams.insert(key, Stream::open(&self.d3d, item()?)?);
            }
            let stream = self.streams.get_mut(&key).ok_or("capture: no stream")?;
            let Err(e) = stream.latest(&self.d3d) else { return Ok(()) };
            self.streams.remove(&key);
            if !std::mem::replace(&mut again, false) {
                return Err(e);
            }
        }
    }

    fn monitor(&self, display: u32) -> Option<&(isize, Monitor)> {
        self.monitors.iter().find(|(_, m)| m.id == display)
    }

    /// Read the monitor's newest image into its stream (`monitor_image`);
    /// returns the monitor's rect and the stream's serial.
    fn monitor_stream(&mut self, display: u32) -> Result<([i32; 4], u64), String> {
        self.refresh_layout();
        let (handle, rect) = self
            .monitor(display)
            .map(|(h, m)| (*h, m.rect))
            .ok_or("capture: unknown display")?;
        let key = -(display as isize);
        self.read_stream(key, || {
            // SAFETY: a monitor handle from EnumDisplayMonitors, just now.
            unsafe { Self::interop()?.CreateForMonitor(HMONITOR(handle as *mut _)) }.map_err(err("monitor item"))
        })?;
        Ok((rect, self.streams.get(&key).map_or(0, |s| s.serial)))
    }

    fn monitor_image(&self, display: u32) -> Result<&Bgra, String> {
        self.streams
            .get(&-(display as isize))
            .and_then(|s| s.last.as_ref())
            .ok_or_else(|| "capture: Windows.Graphics.Capture sent no frame".into())
    }

    fn window_image(&mut self, hwnd: isize) -> Result<&Bgra, String> {
        self.read_stream(hwnd, || {
            // SAFETY: a top-level window handle of the bound target, checked by the caller.
            unsafe { Self::interop()?.CreateForWindow(probe::hwnd(hwnd)) }.map_err(err("window item"))
        })?;
        self.streams
            .get(&hwnd)
            .and_then(|s| s.last.as_ref())
            .ok_or_else(|| "capture: Windows.Graphics.Capture sent no frame".into())
    }

    fn encode(&self, img: Bgra, owner: Option<TargetBinding>) -> Result<Frame, String> {
        let img = frame::downscale(img, frame::MAX_WIDTH);
        let (w, h) = (img.width as usize, img.height as usize);
        Ok(Frame {
            jpeg: self.jpeg.encode(&img)?,
            width: img.width,
            height: img.height,
            owner,
            grid: Some(FrameGate::grid(&img.data, w, h, w * 4)),
        })
    }
}

/// The window is still on screen, asked again after its capture failed.
fn still_there(hwnd: isize) -> bool {
    winlist::still_there(&probe::raw_windows(), hwnd)
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

impl Capture for WinCapture {
    fn refresh(&mut self) {
        self.refresh_layout();
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        // Per-monitor DPI aware: points are physical pixels on Windows.
        self.monitors.iter().map(|(_, m)| m.info()).collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        // Layout is refreshed by the session (refresh()) before this read
        // each capture cycle; never the startup layout (#748).
        self.monitor(display).map(|(_, m)| m.bounds())
    }

    fn monitors(&self) -> Vec<Monitor> {
        self.monitors.iter().map(|(_, m)| m.clone()).collect()
    }

    fn pointer(&self) -> Option<(f64, f64)> {
        let mut p = POINT::default();
        // SAFETY: fills `p`; physical pixels (per-monitor DPI aware).
        unsafe { GetCursorPos(&mut p) }.ok()?;
        Some((p.x as f64, p.y as f64))
    }

    fn windows(&self) -> Vec<WindowInfo> {
        probe::windows().into_iter().map(|(_, w)| w).collect()
    }

    fn show_again(&mut self, target: TargetBinding) -> bool {
        super::restore_target(target)
    }

    fn page_covered(&self, target: TargetBinding) -> bool {
        winlist::page_covered(&probe::raw_windows(), target, &probe::memo_start_time())
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let Some(keep) = &plan.keep else {
            // Full screen: the monitor, cropped to the plan's region. While
            // Windows sends nothing new, the last frame is reused as it was.
            let (rect, serial) = self.monitor_stream(display)?;
            if let Some(e) = &self.encoded
                && (e.display, e.serial, e.region) == (display, serial, plan.region)
            {
                return Ok(e.frame.clone());
            }
            let img = frame::crop(self.monitor_image(display)?, [rect[0] as f64, rect[1] as f64], plan.region)?;
            let out = self.encode(img, None)?;
            self.encoded = Some(Encoded {
                display,
                serial,
                region: plan.region,
                frame: out.clone(),
            });
            return Ok(out);
        };
        // Private mode: only the bound instance's own windows, each from its
        // own capture item. Anything missing fails closed.
        let target = self.target.ok_or("capture: Private mode without a bound target")?;
        let windows = probe::windows();
        let order = winlist::paint_order(&windows, target);
        let mut wanted: Vec<(isize, [f64; 4], [f64; 4])> = Vec::new();
        for (hwnd, rect) in order {
            // The app the window belongs to (a Store app frame: the app, not the frame host).
            let (pid, _) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid || probe::start_time(pid) != Some(target.start_time) {
                if !still_there(hwnd) {
                    continue; // a menu or tooltip that closed since the list was read
                }
                return Err("capture: a window changed owner".into());
            }
            for k in keep {
                if let Some(part) = intersect(rect, *k) {
                    wanted.push((hwnd, rect, part));
                }
            }
        }
        if wanted.is_empty() {
            return Err("capture: no window of the target app on screen".into());
        }
        // Close streams of windows that are gone; the monitor streams stay.
        let live: Vec<isize> = wanted.iter().map(|(h, _, _)| *h).collect();
        self.streams.retain(|k, _| *k < 0 || live.contains(k));
        let mut images: Vec<(Bgra, [f64; 4], [f64; 4])> = Vec::new();
        for (hwnd, rect, part) in wanted {
            let img = match self.window_image(hwnd) {
                Ok(img) => img.clone(),
                // It closed meanwhile (a menu, a tooltip): the frame shows what
                // is left of the app. A window still there is never left out
                // without a word, and nothing else is captured in its place.
                Err(_) if !still_there(hwnd) => continue,
                Err(e) => return Err(e),
            };
            // Checked again after the read: a Store frame can be handed to
            // another app between the check above and the capture. Its pixels
            // are dropped, never composited.
            let (pid, _) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid || probe::start_time(pid) != Some(target.start_time) {
                self.streams.remove(&hwnd);
                continue;
            }
            images.push((img, rect, part));
        }
        if images.is_empty() {
            return Err("capture: no window of the target app on screen".into());
        }
        let layers: Vec<Layer> = images
            .iter()
            .map(|(image, rect, part)| Layer {
                image,
                origin: [rect[0], rect[1]],
                keep: *part,
            })
            .collect();
        let img = frame::composite(plan.region, &layers);
        self.encode(img, Some(target))
    }
}
