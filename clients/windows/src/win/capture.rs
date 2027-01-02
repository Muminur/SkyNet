//! Windows.Graphics.Capture. Full screen (the default): one capture item for
//! the chosen monitor. Private mode (opt-in): one item per top-level window of
//! the bound app instance, composited on black; no window means no frame. A
//! window that closed meanwhile is left out, one that cannot be captured is
//! left black (never a fallback to the monitor), and with no window captured
//! at all there is no frame. A window Windows.Graphics.Capture does not take
//! (Windows 10 and Server 2022 refuse dialogs: windows with an owner) is
//! printed ([`print`]): also its own pixels alone. The picture of a
//! see-through window with an alpha of its own ([`own_alpha`]) is laid over
//! the app's windows below it as Windows lays it over them on the screen, so
//! where it has drawn nothing it covers nothing (Windows 11 sends such a
//! picture, with nothing in it at all, of a window that never painted).
//! D3D11 staging readback, then JPEG through WIC,
//! only for a frame that is sent (`Capture::look`, `Capture::encode`). While
//! nothing that decides its pixels changed ([`frame::Key`]), the finished
//! frame is used again; who owns each window is checked on every look.
//!
//! Capture sessions stay open between frames, so Windows keeps its yellow
//! capture border around what is being shared for the whole run: the
//! system's own live indicator, next to the client's disclosure line.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use skynet_client_core::backend::{Capture, Frame, Seen};
use skynet_client_core::displays::{Monitor, MonitorIds};
use skynet_client_core::frame_gate::FrameGate;
use skynet_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use skynet_client_core::protocol::DisplayInfo;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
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
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GdiFlush, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW,
    MonitorFromWindow, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetCursorPos, GetLayeredWindowAttributes, GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect, IsHungAppWindow,
    LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, LWA_COLORKEY, MONITORINFOF_PRIMARY, PW_RENDERFULLCONTENT, WS_EX_LAYERED,
};
use windows::core::{BOOL, Interface};

use super::jpeg::Jpeg;
use super::probe;
use crate::bounded::{Slots, bounded};
use crate::frame::{self, Bgra, Key, Layer, Newest, Part, Waited};
use crate::monitors::{self as layout, PathName, RawMonitor};
use crate::timings::Timings;
use crate::winlist;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// Between two looks into a stream that is waited for.
const POLL: Duration = Duration::from_millis(5);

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

    /// `staging`: the stream's own copy the CPU can read, kept between its
    /// pictures and made again when their size changes.
    fn read(
        &self,
        staging: &mut Option<Staging>,
        texture: &ID3D11Texture2D,
        size: SizeInt32,
    ) -> Result<Bgra, String> {
        let mut desc = texture_desc(texture);
        // SAFETY: the staging texture is created, copied, mapped and unmapped
        // on this thread, and read only while mapped.
        unsafe {
            if staging.as_ref().is_none_or(|s| s.size != (desc.Width, desc.Height)) {
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                let mut made: Option<ID3D11Texture2D> = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut made))
                    .map_err(err("staging texture"))?;
                *staging = made.map(|texture| Staging {
                    texture,
                    size: (desc.Width, desc.Height),
                });
            }
            let staging = &staging.as_ref().ok_or("capture: no staging texture")?.texture;
            self.context.CopyResource(staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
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
            self.context.Unmap(staging, 0);
            img
        }
    }
}

struct Staging {
    texture: ID3D11Texture2D,
    size: (u32, u32),
}

fn texture_desc(texture: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: a valid out pointer.
    unsafe { texture.GetDesc(&mut desc) };
    desc
}

/// A frame of the pool, given back to it when dropped.
struct Queued(Direct3D11CaptureFrame);

impl Drop for Queued {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

impl Queued {
    fn texture(&self) -> Result<ID3D11Texture2D, String> {
        let surface = self.0.Surface().map_err(err("surface"))?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(err("surface access"))?;
        // SAFETY: the surface wraps a D3D11 texture on our device.
        unsafe { access.GetInterface() }.map_err(err("texture"))
    }

    /// When Windows composed it, on the clock of `Instant` (both are the
    /// performance counter); never later than now.
    fn taken(&self) -> Instant {
        let now = Instant::now();
        let (mut count, mut per_s) = (0i64, 0i64);
        // SAFETY: valid out pointers.
        let clock = unsafe {
            QueryPerformanceCounter(&mut count).is_ok() && QueryPerformanceFrequency(&mut per_s).is_ok() && per_s > 0
        };
        let Some(at) = self.0.SystemRelativeTime().ok().filter(|_| clock) else {
            return now;
        };
        // In units of 100 ns, as a TimeSpan.
        let ticks = (count as i128 * 10_000_000 / per_s as i128) as i64;
        let age = u64::try_from(ticks.saturating_sub(at.Duration)).unwrap_or(0);
        now.checked_sub(Duration::from_nanos(age.saturating_mul(100))).unwrap_or(now)
    }
}

/// The newest picture Windows sent and nobody looked at yet. Windows drops
/// pictures while all buffers of a pool are full, and sends nothing more once
/// the screen stands still: what was read next would be an old picture, for
/// good. So the pool is emptied whenever something arrives.
#[derive(Default)]
struct Inbox {
    newest: Option<(Queued, SizeInt32)>,
    count: u32,
}

/// Buffers of a pool: the picture a look works on, the one in the [`Inbox`],
/// and one for Windows to draw the next into.
const BUFFERS: i32 = 3;

/// Off only in a test, which shows what is lost then.
static EMPTIED: AtomicBool = AtomicBool::new(true);

impl Inbox {
    /// Keeps the newest picture of the pool. The error of a pool that failed.
    fn drain(&mut self, pool: &Direct3D11CaptureFramePool) -> Option<windows::core::Error> {
        loop {
            match pool.TryGetNextFrame() {
                Ok(f) => {
                    self.count += 1;
                    let queued = Queued(f);
                    // A minimized or mid-resize window sends an empty frame:
                    // skip it (Recreate would fail with E_INVALIDARG) and keep
                    // the last frame, as for an unchanged screen.
                    if let Ok(size) = queued.0.ContentSize()
                        && frame::has_pixels(size.Width, size.Height)
                    {
                        self.newest = Some((queued, size));
                    }
                }
                Err(e) => return Some(e).filter(|e| frame::failure(e.code().0)),
            }
        }
    }
}

/// The newest picture of a stream during a look: still in the pool, or read
/// back already (its pool was made again).
struct Picture {
    queued: Option<Queued>,
    read: Option<Bgra>,
    size: SizeInt32,
    taken: Instant,
    whole: bool,
}

/// Why a look got nothing from a stream.
enum Miss {
    /// Windows sent no picture yet. The stream is good: one may still come.
    Nothing,
    /// It failed, ended, or shows a part of the window only: to be opened again.
    Broken(String),
}

impl From<String> for Miss {
    fn from(why: String) -> Miss {
        Miss::Broken(why)
    }
}

const NO_FRAME: &str = "capture: Windows.Graphics.Capture sent no frame";

/// How a look reads a stream.
#[derive(Clone, Copy)]
struct Ask {
    /// When the look began.
    began: Instant,
    /// The window has another size than at the look before.
    resized: bool,
    /// Its first picture is worth a wait.
    patient: bool,
    /// [`Waited::fresh`].
    fresh: Duration,
}

/// One open capture: an item (monitor or window), its frame pool and session,
/// and the last frame (Windows only sends a frame when something changed).
struct Stream {
    /// Held for its Closed event (the monitor or window went away).
    _item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    pool: Direct3D11CaptureFramePool,
    inbox: Arc<Mutex<Inbox>>,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    staging: Option<Staging>,
    last: Option<Bgra>,
    /// When that was taken.
    taken: Instant,
    /// Its newest picture was from before the last look began. Also when it
    /// has the pixels that were there: something newer may be on its way.
    old: bool,
    /// The window changed size then, and has drawn nothing at the new one.
    resized: Option<Instant>,
    /// Private mode: when the window was last known to be the target's.
    owned: Instant,
    /// The last frame's number, of all streams (`NEXT_FRAME`): unchanged
    /// while Windows sent nothing new, and never one another stream had.
    serial: u64,
    /// Private mode: whether the picture with this number is laid over what
    /// is below it ([`own_alpha`]), asked once for each picture. A window
    /// that never painted says how it looks a moment before its next picture
    /// comes, and the one at hand, with nothing in it, would turn into a
    /// solid black block meanwhile.
    laid_over: (u64, bool),
    opened: Instant,
    /// When it was last asked for a frame.
    read: Instant,
}

static NEXT_FRAME: AtomicU64 = AtomicU64::new(1);

impl Stream {
    fn open(d3d: &D3d, item: GraphicsCaptureItem) -> Result<Stream, String> {
        let size = item.Size().map_err(err("item size"))?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d.winrt, FORMAT, BUFFERS, size).map_err(err("frame pool"))?;
        let session = pool.CreateCaptureSession(&item).map_err(err("session"))?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        item.Closed(&TypedEventHandler::new(move |_, _| {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        }))
        .map_err(err("closed event"))?;
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let theirs = inbox.clone();
        pool.FrameArrived(&TypedEventHandler::new(
            move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _: windows::core::Ref<windows::core::IInspectable>| {
                if let Some(pool) = pool.as_ref()
                    && EMPTIED.load(Ordering::SeqCst)
                {
                    // A failure is met again by the next look.
                    theirs.lock().unwrap_or_else(|e| e.into_inner()).drain(pool);
                }
                Ok(())
            },
        ))
        .map_err(err("arrived event"))?;
        session.StartCapture().map_err(err("start"))?;
        Ok(Stream {
            _item: item,
            closed,
            pool,
            inbox,
            session,
            size,
            staging: None,
            last: None,
            taken: Instant::now(),
            old: false,
            resized: None,
            owned: Instant::now(),
            serial: 0,
            laid_over: (0, false),
            opened: Instant::now(),
            read: Instant::now(),
        })
    }

    /// Whether what it says next can be believed ([`frame::stream_state`]).
    fn state(&self, d3d: &D3d, failed: bool) -> frame::Stream {
        frame::stream_state(d3d.lost(), self.closed.load(Ordering::SeqCst), failed, self.read.elapsed())
    }

    /// The newest frame, into `last`: take it from the [`Inbox`], and wait a moment for a better one when it is from before the
    /// look or not whole ([`frame::enough`]). Waits longer for the first
    /// frame; later, an unchanged screen keeps the previous one at once. A
    /// stream that ended is an error, never "unchanged". `part_will_do`: take
    /// a part of a window that keeps growing rather than nothing.
    fn latest(&mut self, d3d: &D3d, ask: Ask, part_will_do: bool, times: &mut Timings) -> Result<(), Miss> {
        self.read = Instant::now();
        self.old = false;
        if ask.resized {
            self.resized = Some(ask.began);
        }
        let had = self.last.as_ref().map(|b| (b.width as i32, b.height as i32));
        let mut best: Option<Picture> = None;
        let mut found_old = false;
        loop {
            let (failed, newest) = {
                let mut inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
                let failed = inbox.drain(&self.pool);
                times.sent += std::mem::take(&mut inbox.count);
                (failed, inbox.newest.take())
            };
            if let Some((queued, size)) = newest {
                best = Some(Picture {
                    taken: queued.taken(),
                    queued: Some(queued),
                    read: None,
                    size,
                    whole: true, // looked at below
                });
            }
            if self.state(d3d, failed.is_some()) != frame::Stream::Keep {
                return Err(Miss::Broken(match failed {
                    Some(e) => err("next frame")(e),
                    None => "capture: Windows ended the capture".into(),
                }));
            }
            if let Some(p) = &mut best
                && let Some(queued) = &p.queued
            {
                let desc = texture_desc(&queued.texture()?);
                p.whole = p.size.Width as u32 <= desc.Width && p.size.Height as u32 <= desc.Height;
                if p.size != self.size {
                    // The window or monitor changed size: new buffers for the
                    // next frames. This one is read first, in case none comes.
                    p.read = Some(Self::read_back(d3d, &mut self.staging, queued, p.size, times)?);
                    p.queued = None;
                    self.pool
                        .Recreate(&d3d.winrt, FORMAT, BUFFERS, p.size)
                        .map_err(err("recreate"))?;
                    self.size = p.size;
                }
            }
            let newest = best.as_ref().map(|p| Newest {
                older: p.taken < ask.began,
                whole: p.whole,
                old_size: ask.resized && had == Some((p.size.Width, p.size.Height)),
            });
            if let Some(p) = best.as_ref().filter(|p| p.taken < ask.began && !found_old) {
                found_old = true;
                times.queued.add(ask.began - p.taken);
            }
            let waited = Waited {
                here: self.read.elapsed(),
                fresh: ask.fresh,
                open: self.opened.elapsed(),
            };
            if frame::enough(newest, self.last.is_some(), ask.resized, ask.patient, waited) {
                break;
            }
            std::thread::sleep(POLL);
        }
        let Some(p) = best else {
            return if self.last.is_some() { Ok(()) } else { Err(Miss::Nothing) };
        };
        if !p.whole && !part_will_do {
            return Err(Miss::Broken("capture: only a part of the window".into()));
        }
        if found_old && p.taken >= ask.began {
            times.replaced += 1;
        }
        let img = match (p.read, &p.queued) {
            (Some(img), _) => img,
            (None, Some(queued)) => Self::read_back(d3d, &mut self.staging, queued, p.size, times)?,
            (None, None) => return Err(Miss::Nothing),
        };
        if !ask.resized || had != Some((p.size.Width, p.size.Height)) {
            self.resized = None;
        }
        self.taken = p.taken;
        self.old = p.taken < ask.began;
        // Some Windows versions send pictures of a window that stands still:
        // the same pixels are the same picture.
        if self.last.as_ref() == Some(&img) {
            times.same += 1;
            return Ok(());
        }
        self.last = Some(img);
        self.serial = NEXT_FRAME.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn read_back(
        d3d: &D3d,
        staging: &mut Option<Staging>,
        queued: &Queued,
        size: SizeInt32,
        times: &mut Timings,
    ) -> Result<Bgra, String> {
        let began = Instant::now();
        let img = d3d.read(staging, &queued.texture()?, size);
        times.read.add(began.elapsed());
        img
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
/// name and device path (QueryDisplayConfig). None when Windows says no: the
/// monitors then keep the names they had, or go by their GDI names.
fn path_names() -> Option<Vec<PathName>> {
    let (mut np, mut nm) = (0u32, 0u32);
    // SAFETY: sizes first, then buffers of those sizes; each device-info
    // request carries its own size in its header.
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
            != ERROR_SUCCESS
        {
            return None;
        }
        paths.truncate(np as usize);
        let names = paths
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
            .collect();
        Some(names)
    }
}

/// Every monitor now, ids from `ids`, the primary first (display 1 at
/// startup), each with its HMONITOR as an integer.
fn enumerate(names: &mut layout::Names, ids: &mut MonitorIds) -> Vec<(isize, Monitor)> {
    let mut found: Vec<RawMonitor> = Vec::new();
    // SAFETY: the callback only pushes into `found`, which outlives the call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut found as *mut _ as isize)) };
    layout::describe(&found, names.of(&found, Instant::now(), path_names), ids)
}

/// The monitors as Settings lists them (name, size, scale), the primary first.
pub fn monitors() -> Vec<Monitor> {
    enumerate(&mut layout::Names::default(), &mut MonitorIds::default())
        .into_iter()
        .map(|(_, m)| m)
        .collect()
}

/// The frame of the last look, for as long as the next looks have the same
/// key. Its pixels are dropped once it is encoded.
struct Ready {
    key: Key,
    size: (u32, u32),
    grid: Vec<u8>,
    pixels: Option<Bgra>,
    jpeg: Option<Vec<u8>>,
}

pub struct WinCapture {
    d3d: D3d,
    jpeg: Jpeg,
    /// Ids stay with their monitor while the process runs.
    ids: MonitorIds,
    names: layout::Names,
    monitors: Vec<(isize, Monitor)>,
    /// Gone after a look that failed.
    ready: Option<Ready>,
    /// What the last frame was made of.
    shown: Vec<Part>,
    /// The app's windows that are left black.
    unseen: winlist::Unseen,
    notes: Vec<String>,
    times: Timings,
    /// Open streams: monitors keyed by -(display id), windows by HWND.
    streams: HashMap<isize, Stream>,
    /// Windows that have to be printed: their last picture and its number.
    printed: HashMap<isize, Printed>,
    /// Private mode: the bound app instance. None: full screen only.
    target: Option<TargetBinding>,
    /// Windows with a stream that were not the target's, or not on screen,
    /// when the session listed the windows: what their streams hold may be
    /// another app's (a Store frame can change hands), so they are closed.
    astray: RefCell<Vec<isize>>,
    /// The windows left out of this look that were there at the last one
    /// ([`frame::with_lost`]).
    lost: Vec<(usize, Part)>,
}

/// The last picture of a window that is printed, its number, and when its
/// capture was last tried the usual way.
struct Printed {
    img: Bgra,
    serial: u64,
    tried: Instant,
}

/// A window's stream that was not looked at for this long is opened again:
/// nobody knows whose the window was meanwhile.
const UNCHECKED: Duration = Duration::from_secs(1);

impl WinCapture {
    pub fn new(target: Option<TargetBinding>) -> Result<WinCapture, String> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("capture: Windows.Graphics.Capture is not supported here (Windows 10 1903 or later)".into());
        }
        let (mut names, mut ids) = (layout::Names::default(), MonitorIds::default());
        let monitors = enumerate(&mut names, &mut ids);
        if monitors.is_empty() {
            return Err("capture: no monitor".into());
        }
        Ok(WinCapture {
            d3d: D3d::new()?,
            jpeg: Jpeg::new()?,
            ids,
            names,
            monitors,
            ready: None,
            shown: Vec::new(),
            unseen: Default::default(),
            notes: Vec::new(),
            times: Timings::default(),
            streams: HashMap::new(),
            printed: HashMap::new(),
            target,
            astray: Default::default(),
            lost: Vec::new(),
        })
    }

    /// For tests of real windows: the pixels of the last look (None once it
    /// is encoded), and what was counted since the last line in the log.
    #[doc(hidden)]
    pub fn pixels(&self) -> Option<&Bgra> {
        self.ready.as_ref()?.pixels.as_ref()
    }

    #[doc(hidden)]
    pub fn times(&self) -> &Timings {
        &self.times
    }

    /// For tests: whether pools are emptied between the looks ([`Inbox`]).
    #[doc(hidden)]
    pub fn empty_pools(on: bool) {
        EMPTIED.store(on, Ordering::SeqCst);
    }

    /// For tests: the next look puts its frame together again.
    #[doc(hidden)]
    pub fn forget(&mut self) {
        self.ready = None;
    }

    fn interop() -> Result<IGraphicsCaptureItemInterop, String> {
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(err("interop"))
    }

    /// Re-enumerate monitors and drop streams whose layout moved (#748).
    /// The session calls this at the top of every capture cycle, so
    /// bounds, the display list and the frame crop can never disagree
    /// with live window/input coordinates. Cheap (EnumDisplayMonitors, and
    /// the names only when that changed); a failed enumeration keeps the last
    /// known layout.
    fn refresh_layout(&mut self) {
        let fresh = enumerate(&mut self.names, &mut self.ids);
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
                self.ready = None;
                self.d3d = D3d::new()?;
            }
        }
        Ok(())
    }

    /// `key`'s stream, opened with `item` when there is none (or it ended).
    fn open_stream(&mut self, key: isize, item: impl Fn() -> Result<GraphicsCaptureItem, String>) -> Result<(), String> {
        self.renew(key)?;
        if !self.streams.contains_key(&key) {
            self.streams.insert(key, Stream::open(&self.d3d, item()?)?);
        }
        Ok(())
    }

    /// The newest frame of `key`'s stream. A stream that fails is dropped
    /// with its picture, and tried once more from the start; then the capture
    /// fails. One that has sent nothing yet stays open.
    fn read_stream(
        &mut self,
        key: isize,
        item: impl Fn() -> Result<GraphicsCaptureItem, String>,
        ask: Ask,
    ) -> Result<(), String> {
        let mut again = true;
        loop {
            self.open_stream(key, &item)?;
            let stream = self.streams.get_mut(&key).ok_or("capture: no stream")?;
            match stream.latest(&self.d3d, ask, !again, &mut self.times) {
                Ok(()) => return Ok(()),
                Err(Miss::Nothing) => return Err(NO_FRAME.into()),
                Err(Miss::Broken(e)) => {
                    self.streams.remove(&key);
                    if !std::mem::replace(&mut again, false) {
                        return Err(e);
                    }
                }
            }
        }
    }

    fn monitor(&self, display: u32) -> Option<&(isize, Monitor)> {
        self.monitors.iter().find(|(_, m)| m.id == display)
    }

    /// The last picture of a stream, whose number is `serial`.
    fn picture(&self, key: isize, serial: u64) -> Result<&Bgra, String> {
        let printed = self.printed.get(&key).filter(|p| p.serial == serial).map(|p| &p.img);
        self.streams
            .get(&key)
            .filter(|s| s.serial == serial)
            .and_then(|s| s.last.as_ref())
            .or(printed)
            // Its device was replaced while the other windows were read.
            .ok_or_else(|| "capture: a picture is gone".into())
    }

    /// The whole screen: the monitor, cropped to the plan's region.
    fn whole_screen(&mut self, display: u32, plan: &CapturePlan, began: Instant) -> Result<Key, String> {
        self.refresh_layout();
        let (handle, rect, dpi) = self
            .monitor(display)
            .map(|(h, m)| (*h, m.rect, m.dpi))
            .ok_or("capture: unknown display")?;
        let key = -(display as isize);
        let item = || {
            // SAFETY: a monitor handle from EnumDisplayMonitors, just now.
            unsafe { Self::interop()?.CreateForMonitor(HMONITOR(handle as *mut _)) }.map_err(err("monitor item"))
        };
        let ask = Ask { began, resized: false, patient: true, fresh: frame::FRESH_WAIT };
        if let Err(e) = self.read_stream(key, item, ask) {
            self.streams.remove(&key);
            return Err(e);
        }
        Ok(Key {
            owner: None,
            display,
            monitor: rect,
            dpi,
            region: plan.region,
            parts: vec![Part {
                hwnd: key,
                rect: [
                    rect[0] as f64,
                    rect[1] as f64,
                    (rect[2] - rect[0]) as f64,
                    (rect[3] - rect[1]) as f64,
                ],
                keep: plan.region,
                serial: self.streams.get(&key).map_or(0, |s| s.serial),
                see_through: false,
            }],
        })
    }

    /// Private mode: only the bound instance's own windows, each from its own
    /// capture item, bottom first. A window that cannot be captured is left
    /// black; nothing is ever captured in its place.
    fn own_windows(
        &mut self,
        display: u32,
        plan: &CapturePlan,
        keep: &[[f64; 4]],
        began: Instant,
    ) -> Result<Key, String> {
        const NONE: &str = "capture: no window of the target app on screen";
        let target = self.target.ok_or("capture: Private mode without a bound target")?;
        let (monitor, dpi) = self
            .monitor(display)
            .map(|(_, m)| (m.rect, m.dpi))
            .ok_or("capture: unknown display")?;
        // The app the window belongs to (a Store app frame: the app, not the frame host).
        let owned = |hwnd: isize| {
            let (pid, _) = probe::owner_of(probe::hwnd(hwnd));
            pid == target.pid && probe::start_time(pid) == Some(target.start_time)
        };
        let astray = self.astray.take();
        self.streams.retain(|k, s| *k < 0 || (!astray.contains(k) && s.owned.elapsed() < UNCHECKED));
        let windows = probe::windows();
        let mut wanted: Vec<(isize, [f64; 4], Vec<[f64; 4]>)> = Vec::new();
        for (hwnd, rect) in winlist::paint_order(&windows, target) {
            if !owned(hwnd) {
                self.streams.remove(&hwnd);
                if !still_there(hwnd) {
                    continue; // a menu or tooltip that closed since the list was read
                }
                return Err("capture: a window changed owner".into());
            }
            let parts: Vec<[f64; 4]> = keep.iter().filter_map(|k| intersect(rect, *k)).collect();
            if !parts.is_empty() {
                wanted.push((hwnd, rect, parts));
            }
        }
        if wanted.is_empty() {
            self.streams.retain(|k, _| *k < 0);
            self.printed.clear();
            return Err(NONE.into());
        }
        // Close streams of windows that are gone; the monitor streams stay.
        let live: Vec<isize> = wanted.iter().map(|(h, _, _)| *h).collect();
        self.streams.retain(|k, _| *k < 0 || live.contains(k));
        self.unseen.keep(&live);
        self.printed.retain(|h, _| live.contains(h));
        let item = |hwnd: isize| {
            move || {
                // SAFETY: a top-level window of the bound target, checked just above.
                unsafe { Self::interop()?.CreateForWindow(probe::hwnd(hwnd)) }.map_err(err("window item"))
            }
        };
        // All are opened before the first is waited for, so one that shows
        // nothing takes no time from the others.
        let print_only = |p: &Printed| p.tried.elapsed() < PRINT_FOR;
        let printing: Vec<isize> = self.printed.iter().filter(|(_, p)| print_only(p)).map(|(h, _)| *h).collect();
        for hwnd in &live {
            if !printing.contains(hwnd) && (self.unseen.may_open(*hwnd, began) || self.streams.contains_key(hwnd)) {
                let _ = self.open_stream(*hwnd, item(*hwnd)); // told below, when it is read
            }
        }
        let mut parts: Vec<Part> = Vec::new();
        let mut fresh = frame::FRESH_WAIT_ALL;
        let mut print_time = PRINT_ALL;
        for (hwnd, rect, kept) in wanted {
            let asked = Instant::now();
            let printed = self.printed.contains_key(&hwnd);
            let may_open = self.unseen.may_open(hwnd, began);
            let read = if printing.contains(&hwnd) {
                Err("printed".into())
            } else if self.streams.contains_key(&hwnd) || may_open {
                let resized = |p: &Part| p.hwnd == hwnd && p.rect[2..] != rect[2..];
                let ask = Ask {
                    began,
                    resized: self.shown.iter().any(resized),
                    patient: !printed && !self.unseen.has(hwnd),
                    fresh,
                };
                self.read_stream(hwnd, item(hwnd), ask)
            } else {
                Err("tried a moment ago".into())
            };
            let serial = match read {
                Ok(()) => {
                    self.printed.remove(&hwnd);
                    Ok(self.streams.get(&hwnd).map_or(0, |s| s.serial))
                }
                // Not taken by Windows.Graphics.Capture at all, which says so
                // at once. One that could not be printed either is left alone
                // for a while, as one that cannot be captured ([`winlist::Unseen`]).
                Err(e) if !self.d3d.lost() && may_open && (printed || !self.streams.contains_key(&hwnd)) => {
                    let begun = Instant::now();
                    let again = printing.contains(&hwnd);
                    let made = self.print_again(hwnd, target.pid, rect, print_time.min(PRINT_DEADLINE), again);
                    print_time = print_time.saturating_sub(begun.elapsed());
                    made.map_err(|p| format!("{e}; {p}"))
                }
                Err(e) => Err(e),
            };
            fresh = fresh.saturating_sub(asked.elapsed().min(frame::FRESH_WAIT));
            let serial = match serial {
                Ok(serial) => {
                    if self.unseen.captured(hwnd) {
                        self.notes.push("a window that could not be captured is captured now".into());
                    }
                    serial
                }
                // It closed meanwhile (a menu, a tooltip): the frame shows what
                // is left of the app.
                Err(_) if !still_there(hwnd) => continue,
                // No window's fault: the next look tries again.
                Err(e) if self.d3d.lost() => return Err(e),
                // A see-through window without a picture covers nothing on
                // the screen as far as anyone can tell, and may be as large
                // as the app: what is below it is shown. Also when it had one
                // that was laid over the app, and lost it.
                Err(e) if frame::left_out(hwnd, see_through(hwnd), &self.shown) => {
                    if self.unseen.failed(hwnd, began) {
                        self.notes.push(format!(
                            "a see-through window of the app gives no picture and is left out ({} x {}): {e}",
                            rect[2], rect[3]
                        ));
                    }
                    // Its stream stays open: its first picture is taken as soon as there is one.
                    match self.streams.get_mut(&hwnd) {
                        Some(s) if owned(hwnd) => s.owned = Instant::now(),
                        _ => {
                            self.streams.remove(&hwnd);
                        }
                    }
                    // It was there at the last look: what shows in its place
                    // now is no change of the screen.
                    if self.shown.iter().any(|p| p.hwnd == hwnd) {
                        let gone = |keep| (parts.len(), Part { hwnd, rect, keep, serial: 0, see_through: true });
                        self.lost.extend(kept.into_iter().map(gone));
                    }
                    continue;
                }
                Err(e) => {
                    if self.unseen.failed(hwnd, began) {
                        self.notes.push(format!(
                            "a window of the app could not be captured and is left black ({} x {}): {e}",
                            rect[2], rect[3]
                        ));
                    }
                    0
                }
            };
            // Checked again after the read: a Store frame can be handed to
            // another app between the check above and the capture. Its pixels
            // are dropped, never composited.
            if !owned(hwnd) {
                self.streams.remove(&hwnd);
                self.printed.remove(&hwnd);
                continue;
            }
            if let Some(s) = self.streams.get_mut(&hwnd) {
                s.owned = Instant::now();
            }
            // Its picture says how much of it is there: laid over the windows
            // below, it covers that much, as on the screen. Windows 11 has a
            // picture of a see-through window that never painted, with nothing
            // in it. A print is solid, and so is black: no alpha says anything.
            let see_through = match self.streams.get_mut(&hwnd) {
                Some(s) if serial != 0 && s.serial == serial => {
                    if s.laid_over.0 != serial {
                        s.laid_over = (serial, own_alpha(hwnd));
                    }
                    s.laid_over.1
                }
                _ => false,
            };
            parts.extend(kept.into_iter().map(|keep| Part { hwnd, rect, keep, serial, see_through }));
        }
        if parts.is_empty() && !live.iter().any(|h| self.unseen.has(*h)) {
            return Err(NONE.into());
        }
        if parts.iter().all(|p| p.serial == 0) {
            return Err("capture: no window of the target app could be captured".into());
        }
        Ok(Key {
            owner: Some(target),
            display,
            monitor,
            dpi,
            region: plan.region,
            parts,
        })
    }

    /// Prints a window of the app `pid`: the number of its picture, which is
    /// the last one's when it looks the same. One that does not answer now
    /// has no picture any more, and starts over. `again`: the usual way was
    /// not tried this time.
    fn print_again(&mut self, hwnd: isize, pid: u32, rect: [f64; 4], wait: Duration, again: bool) -> Result<u64, String> {
        let last = self.printed.remove(&hwnd);
        let img = print_within(hwnd, pid, rect, wait)?;
        let tried = last.as_ref().filter(|_| again).map_or_else(Instant::now, |p| p.tried);
        let serial = match last {
            Some(p) if p.img == img => p.serial,
            _ => NEXT_FRAME.fetch_add(1, Ordering::SeqCst),
        };
        self.printed.insert(hwnd, Printed { img, serial, tried });
        Ok(serial)
    }

    /// The frame `key` stands for, not encoded yet.
    fn compose(&mut self, key: Key) -> Result<Ready, String> {
        let began = Instant::now();
        let img = if key.owner.is_none() {
            let p = key.parts.first().ok_or(NO_FRAME)?;
            frame::crop(self.picture(p.hwnd, p.serial)?, [p.rect[0], p.rect[1]], key.region)?
        } else {
            // A window that could not be captured covers what is below it, as
            // on the screen, with black.
            let black = |r: [f64; 4]| Bgra::black(r[2].ceil().max(1.0) as u32, r[3].ceil().max(1.0) as u32);
            let blacks: Vec<Option<Bgra>> =
                key.parts.iter().map(|p| (p.serial == 0).then(|| black(p.rect))).collect();
            let layers = key
                .parts
                .iter()
                .zip(&blacks)
                .map(|(p, black)| {
                    Ok(Layer {
                        image: match black {
                            Some(b) => b,
                            None => self.picture(p.hwnd, p.serial)?,
                        },
                        origin: [p.rect[0], p.rect[1]],
                        keep: p.keep,
                        see_through: p.see_through && black.is_none(),
                    })
                })
                .collect::<Result<Vec<Layer>, String>>()?;
            frame::composite(key.region, &layers)
        };
        let img = frame::downscale(img, frame::MAX_WIDTH);
        let (w, h) = (img.width as usize, img.height as usize);
        let ready = Ready {
            key,
            size: (img.width, img.height),
            grid: FrameGate::fine_grid(&img.data, w, h, w * 4),
            pixels: Some(img),
            jpeg: None,
        };
        self.times.compose.add(began.elapsed());
        Ok(ready)
    }

    /// When the pixels of a frame that are new since the last one were taken,
    /// if before `began` (the oldest of them). What is not new shows the
    /// screen as it is: Windows had nothing newer when it was asked. Except a
    /// window that changed size and drew nothing since ([`frame::REDRAWS`]).
    fn taken(&self, key: &Key, began: Instant) -> Option<Instant> {
        key.parts
            .iter()
            .filter(|p| p.serial != 0)
            .filter_map(|p| self.streams.get(&p.hwnd))
            .filter(|s| {
                let waits = s.resized.is_some_and(|t| began.saturating_duration_since(t) < frame::REDRAWS);
                waits || s.old || !self.shown.iter().any(|p| p.serial == s.serial)
            })
            .map(|s| s.taken)
            .filter(|t| *t < began)
            .min()
    }
}

/// The window is still on screen, asked again after its capture failed.
fn still_there(hwnd: isize) -> bool {
    winlist::still_there(&probe::raw_windows(), hwnd)
}

/// An app that hangs keeps one thread that prints it, not the session.
static PRINTS: Slots = Slots::new(1);
const PRINT_DEADLINE: Duration = Duration::from_millis(300);
/// How long one look may take to print, all windows together.
const PRINT_ALL: Duration = Duration::from_millis(600);
/// A window that is printed is tried the usual way again after this.
const PRINT_FOR: Duration = Duration::from_secs(10);
/// PW_RENDERFULLCONTENT and nothing else. Never 0: with that Windows also
/// prints what a window protected from capture shows, in full.
const PRINT_FLAG: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT);

/// [`print`] on a thread of its own, waited for at most `wait`.
fn print_within(hwnd: isize, pid: u32, rect: [f64; 4], wait: Duration) -> Result<Bgra, String> {
    if wait.is_zero() {
        return Err("print: other windows took all the time".into());
    }
    bounded(&PRINTS, pid, wait, &|| false, move || print(hwnd, rect))
        .unwrap_or_else(|_| Err("print: the app did not answer in time".into()))
}

/// The window as it is now, drawn by itself and Windows (PrintWindow), cut to
/// `rect`, its place without the invisible borders. Never a pixel of what is
/// over it or below it. Waits for the window's app.
fn print(hwnd: isize, rect: [f64; 4]) -> Result<Bgra, String> {
    let h = probe::hwnd(hwnd);
    // SAFETY: plain queries, then drawing into a bitmap of this call's own,
    // which is read while it exists and released with its DC.
    unsafe {
        let mut affinity = 0;
        if GetWindowDisplayAffinity(h, &mut affinity).is_ok() && affinity != 0 {
            return Err("print: it asks to be left out of pictures".into());
        }
        // Without attributes such a window is not on screen yet, or gives its
        // picture to Windows itself, which printing does not show. A print is
        // solid: a window one looks through would hide what the person sees.
        if see_through(hwnd) {
            let (mut alpha, mut flags) = (0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
            let known = GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut flags)).is_ok();
            let faint = flags.contains(LWA_ALPHA) && alpha < 128;
            if !known || faint || flags.contains(LWA_COLORKEY) {
                return Err("print: it is see-through".into());
            }
        }
        // Windows enlarges it on the screen, but not in a print.
        let (mut dpi, mut dy) = (0u32, 0u32);
        let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy).is_ok() && GetDpiForWindow(h) != dpi {
            return Err("print: it is drawn at another scale than its monitor's".into());
        }
        if IsHungAppWindow(h).as_bool() {
            return Err("print: the app hangs".into());
        }
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).map_err(|e| format!("print: {e}"))?;
        let (w, height) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || height <= 0 {
            return Err("print: it has no size".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let made = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let img = match made {
            Ok(bitmap) => {
                let old = SelectObject(dc, bitmap.into());
                let printed = PrintWindow(h, dc, PRINT_FLAG).as_bool();
                let _ = GdiFlush();
                let row = w as usize * 4;
                let img = if printed && !bits.is_null() {
                    let bytes = std::slice::from_raw_parts(bits as *const u8, row * height as usize);
                    // A window that has not painted yet is printed as black, and called a success.
                    if bytes.chunks_exact(4).all(|p| p[..3] == [0, 0, 0]) {
                        Err("print: it is all black".into())
                    } else {
                        Bgra::from_rows(w as u32, height as u32, row, bytes)
                    }
                } else {
                    Err("print: PrintWindow failed".into())
                };
                SelectObject(dc, old);
                let _ = DeleteObject(bitmap.into());
                img
            }
            Err(e) => Err(format!("print: {e}")),
        };
        let _ = DeleteDC(dc);
        frame::crop(&img?, [r.left as f64, r.top as f64], rect)
    }
}

/// WS_EX_LAYERED.
fn see_through(hwnd: isize) -> bool {
    // SAFETY: a plain query; a stale handle has no style.
    unsafe { GetWindowLongPtrW(probe::hwnd(hwnd), GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0 != 0 }
}

/// A see-through window whose picture says for each pixel how much of the
/// window is there: one without attributes for the window as a whole
/// (SetLayeredWindowAttributes). It never said how it looks, or it gives
/// Windows its picture itself (UpdateLayeredWindow): drawn by the alpha of
/// each pixel, all solid or with a colour cut out, what
/// Windows.Graphics.Capture sends of it has the alpha Windows shows it with
/// (tests/capture_windows.rs). With attributes for the whole window, Windows
/// itself makes it see-through or cuts a colour out of it, and what the alpha
/// of its picture says then is not known: that one is painted solid.
fn own_alpha(hwnd: isize) -> bool {
    // SAFETY: a plain query, which fails for a window without attributes.
    see_through(hwnd) && unsafe { GetLayeredWindowAttributes(probe::hwnd(hwnd), None, None, None) }.is_err()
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
        let windows = probe::windows();
        let ours = |h: &isize| windows.iter().any(|(w, i)| w == h && Some(i.owner) == self.target && i.on_screen);
        let astray = self.streams.keys().filter(|k| **k >= 0 && !ours(k));
        self.astray.borrow_mut().extend(astray);
        windows.into_iter().map(|(_, w)| w).collect()
    }

    fn show_again(&mut self, target: TargetBinding) -> bool {
        super::restore_target(target)
    }

    fn page_covered(&self, target: TargetBinding) -> bool {
        winlist::page_covered(&probe::raw_windows(), target, &probe::memo_start_time())
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let look = self.look(display, plan)?;
        self.encode(look.frame)
    }

    fn look(&mut self, display: u32, plan: &CapturePlan) -> Result<Seen, String> {
        let began = Instant::now();
        self.times.looks += 1;
        let before = self.ready.take();
        self.lost.clear();
        let key = match &plan.keep {
            None => self.whole_screen(display, plan, began)?,
            Some(keep) => self.own_windows(display, plan, keep, began)?,
        };
        let taken = self.taken(&key, began);
        let now = frame::with_lost(&key.parts, &self.lost);
        let blind = frame::blind(&self.shown, &now);
        let ready = match before {
            Some(r) if r.key == key => {
                self.times.reused += 1;
                r
            }
            _ => self.compose(key)?,
        };
        self.shown = now;
        let frame = Frame {
            jpeg: Vec::new(),
            width: ready.size.0,
            height: ready.size.1,
            owner: ready.key.owner,
            grid: Some(ready.grid.clone()),
        };
        self.ready = Some(ready);
        Ok(Seen { frame, taken, blind })
    }

    fn encode(&mut self, mut frame: Frame) -> Result<Frame, String> {
        if !frame.jpeg.is_empty() {
            return Ok(frame);
        }
        let ready = self
            .ready
            .as_mut()
            .filter(|r| {
                r.size == (frame.width, frame.height) && r.key.owner == frame.owner && frame.grid.as_ref() == Some(&r.grid)
            })
            .ok_or("capture: that frame is gone")?;
        if let Some(img) = &ready.pixels {
            let began = Instant::now();
            ready.jpeg = Some(self.jpeg.encode(img)?);
            ready.pixels = None;
            self.times.encode.add(began.elapsed());
        }
        frame.jpeg = ready.jpeg.clone().ok_or("capture: that frame is gone")?;
        Ok(frame)
    }

    fn notes(&mut self) -> Vec<String> {
        let mut notes = std::mem::take(&mut self.notes);
        if super::overlay::told_refused() {
            notes.push("this Windows does not keep SkyNet's badge and drawings out of its pictures".into());
        }
        notes.extend(self.times.line(Instant::now()));
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Sender, channel};
    use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, BLENDFUNCTION, CreateSolidBrush, HBRUSH};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
        SetLayeredWindowAttributes, SetWindowDisplayAffinity, ULW_ALPHA, UpdateLayeredWindow, WDA_MONITOR, WNDCLASSW,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    const AT: [f64; 4] = [20.0, 20.0, 80.0, 60.0];

    extern "system" fn plain(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: default handling for this test's own window.
        unsafe { DefWindowProcW(h, msg, wp, lp) }
    }

    /// A window with a thread that answers for it, until told to sleep (ms).
    struct Win(isize, Sender<u64>);

    impl Win {
        fn new(class: PCWSTR, color: Option<u32>, protect: bool) -> Win {
            let (tx, rx) = channel::<u64>();
            let (ready, made) = channel();
            let class = class.0 as usize;
            std::thread::spawn(move || {
                // SAFETY: a plain window of this thread; its messages; `class` is a constant string.
                unsafe {
                    let class = PCWSTR(class as *const u16);
                    let instance = GetModuleHandleW(None).unwrap();
                    RegisterClassW(&WNDCLASSW {
                        lpfnWndProc: Some(plain),
                        hInstance: instance.into(),
                        lpszClassName: class,
                        hbrBackground: color.map_or(HBRUSH::default(), |c| CreateSolidBrush(COLORREF(c))),
                        ..Default::default()
                    });
                    let [x, y, w, h] = AT.map(|v| v as i32);
                    let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
                    let hwnd = CreateWindowExW(
                        ex, class, w!("SkyNet print test"), WS_POPUP | WS_VISIBLE, x, y, w, h, None, None,
                        Some(instance.into()), None,
                    )
                    .unwrap();
                    if protect {
                        SetWindowDisplayAffinity(hwnd, WDA_MONITOR).unwrap();
                    }
                    ready.send(hwnd.0 as isize).unwrap();
                    loop {
                        let mut m = MSG::default();
                        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                            DispatchMessageW(&m);
                        }
                        match rx.recv_timeout(Duration::from_millis(5)) {
                            Ok(ms) => std::thread::sleep(Duration::from_millis(ms)),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            Err(_) => break,
                        }
                    }
                    let _ = DestroyWindow(hwnd);
                }
            });
            let hwnd = made.recv().unwrap();
            std::thread::sleep(Duration::from_millis(150)); // it paints
            Win(hwnd, tx)
        }

        fn print(&self, wait: u64) -> Result<Bgra, String> {
            print_within(self.0, std::process::id(), AT, Duration::from_millis(wait))
        }
    }

    /// Asked of real windows, without a capture: so it runs on a Windows that
    /// takes no capture of them (Windows Server 2022) too.
    #[test]
    fn only_a_see_through_window_without_attributes_says_for_each_pixel_how_much_of_it_is_there() {
        let window = |layered| {
            let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | if layered { WS_EX_LAYERED } else { Default::default() };
            // SAFETY: a window of this thread, of a class Windows registers; destroyed below.
            unsafe {
                CreateWindowExW(
                    ex, w!("STATIC"), w!("SkyNet alpha test"), WS_POPUP | WS_VISIBLE, 20, 100, 8, 8, None, None, None, None,
                )
            }
            .unwrap()
        };
        let own = |h: HWND| own_alpha(h.0 as isize);
        let (plain, never, drawn, faded) = (window(false), window(true), window(true), window(true));
        assert!(!own(plain), "not see-through");
        assert!(own(never), "see-through, and never said how it looks");
        // SAFETY: this test's own windows, and a bitmap of its own that is released with its DC.
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 8,
                    biHeight: -8,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let old = SelectObject(dc, bitmap.into());
            let blend = BLENDFUNCTION { SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
            let (size, from) = (SIZE { cx: 8, cy: 8 }, POINT::default());
            UpdateLayeredWindow(drawn, None, None, Some(&size), Some(dc), Some(&from), COLORREF(0), Some(&blend), ULW_ALPHA)
                .expect("UpdateLayeredWindow");
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            SetLayeredWindowAttributes(faded, COLORREF(0), 128, LWA_ALPHA).unwrap();
        }
        assert!(own(drawn), "it gives Windows its picture itself");
        assert!(!own(faded), "Windows itself fades it");
        for h in [plain, never, drawn, faded] {
            // SAFETY: windows of this thread.
            let _ = unsafe { DestroyWindow(h) };
            assert!(!own(h), "a window that is gone");
        }
    }

    /// One test, since a process has one thread at a time to print it ([`PRINTS`]).
    #[test]
    fn a_print_is_the_window_itself_or_a_failure_and_never_holds_the_session_up() {
        let _ = super::super::init();
        assert_eq!(PRINT_FLAG.0, 2, "0 prints what a protected window shows");
        let red = Win::new(w!("SkyNetPrintRed"), Some(0x0000FF), false);
        let img = red.print(3000).unwrap();
        assert_eq!((img.width, img.height), (80, 60));
        assert!(img.data.chunks_exact(4).all(|p| p[..3] == [0, 0, 255]), "{:?}", &img.data[..4]);

        let protected = Win::new(w!("SkyNetPrintProtected"), Some(0x0000FF), true);
        assert!(protected.print(3000).unwrap_err().contains("left out of pictures"));
        let bare = Win::new(w!("SkyNetPrintBare"), None, false);
        assert!(bare.print(3000).unwrap_err().contains("all black"));

        // Its thread is busy: given up in time, and at once while the first try still waits.
        red.1.send(1500).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let begun = Instant::now();
        assert!(red.print(200).unwrap_err().contains("did not answer"));
        assert!(begun.elapsed() < Duration::from_millis(900), "{:?}", begun.elapsed());
        let begun = Instant::now();
        assert!(red.print(1000).is_err());
        assert!(begun.elapsed() < Duration::from_millis(500), "a second thread waits too: {:?}", begun.elapsed());
        std::thread::sleep(Duration::from_millis(1800));
        assert!(red.print(3000).is_ok(), "it answers again");
        assert!(red.print(0).is_err(), "no time left in this look");
    }
}
