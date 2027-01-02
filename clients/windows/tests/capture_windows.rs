//! The pixels of real captures on a real, unlocked Windows desktop, read
//! before they are encoded (`WinCapture::pixels`): SkyNet's own badge and
//! drawings are not in them, a Private frame holds the app's windows and
//! nothing of what covers them, is whole after a window grew, shows below a
//! see-through window of the app what the screen shows there, is not older
//! than it says, and costs nothing while nothing changes.
//!
//! Only the fixture processes this test starts and windows of this test's own
//! process are touched. No input is sent and the pointer is not moved.
//!
//! They only run when SKYNET_WINDOWS_E2E=1. Elsewhere they skip, or fail if
//! SKYNET_REQUIRE_E2E=1 (CI sets both). They run one at a time:
//!
//! ```text
//! SKYNET_WINDOWS_E2E=1 cargo test -p skynet-windows --test capture_windows -- --test-threads=1 --nocapture
//! ```
#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use skynet_client_core::backend::{Capture, Seen};
use skynet_client_core::draw::{Companion, DrawLine, Drawing, Overlay, Scene, Shape};
use skynet_client_core::privacy::{CapturePlan, CaptureScope, TargetBinding, plan_capture};
use skynet_windows::frame::{self, Bgra};
use skynet_windows::win::capture::WinCapture;
use skynet_windows::win::overlay::{BADGE, WinOverlay};
use skynet_windows::win::{self, probe};
use skynet_windows::winlist::RawWindow;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{COLORREF, FILETIME, HMODULE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection,
    CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow, GetWindowDisplayAffinity,
    MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowDisplayAffinity, SetWindowPos,
    TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WNDCLASSW, WS_EX_LAYERED, GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, PostMessageW, WM_APP, WS_EX_NOACTIVATE,
    ULW_ALPHA, ULW_COLORKEY, ULW_OPAQUE, UpdateLayeredWindow, WINDOW_EX_STYLE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{Interface, w};

#[path = "../../core/tests/gated/mod.rs"]
mod gated;

/// One test at a time has the desktop, also without `--test-threads=1`.
static DESKTOP: Mutex<()> = Mutex::new(());

/// The desktop, for as long as the test keeps the guard; None to skip.
fn enabled() -> Option<MutexGuard<'static, ()>> {
    if std::env::var("SKYNET_WINDOWS_E2E").as_deref() != Ok("1") {
        gated::skip("set SKYNET_WINDOWS_E2E=1 on a Windows desktop you can give to the test");
        return None;
    }
    // A test that failed poisons the lock; the next one still runs.
    let guard = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    win::init().unwrap();
    // SAFETY: a plain read.
    let image = probe::image_path(probe::pid_of(unsafe { GetForegroundWindow() })).unwrap_or_default();
    let file = image.rsplit(['\\', '/']).next().unwrap_or_default().to_ascii_lowercase();
    assert!(
        !matches!(file.as_str(), "lockapp.exe" | "logonui.exe"),
        "the desktop is locked; unlock it and run again"
    );
    Some(guard)
}

/// Runs this thread's messages for `ms`.
fn pump(ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        let mut msg = MSG::default();
        // SAFETY: this thread's own message queue.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The fixture app, started by this test: killed when dropped.
struct Fixture {
    child: Child,
    target: TargetBinding,
    hwnd: HWND,
    out: Receiver<String>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Fixture {
    fn start(flags: &[&str]) -> Fixture {
        let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-fixture"))
            .arg("--inactive")
            .args(flags)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the fixture");
        let stdout = child.stdout.take().unwrap();
        let (tx, out) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let pid = child.id();
        let mut fx = Fixture {
            child,
            target: TargetBinding { pid, start_time: 0 },
            hwnd: HWND::default(),
            out,
        };
        fx.wait_for(&format!("ready pid={pid}"));
        fx.target.start_time = probe::start_time(pid).expect("the fixture runs");
        fx.hwnd = probe::hwnd(fx.window("SkyNetFixture").hwnd);
        pump(200); // shown and drawn
        fx
    }

    fn wait_for(&self, line: &str) {
        let end = Instant::now() + Duration::from_secs(15);
        while let Ok(l) = self.out.recv_timeout(end.saturating_duration_since(Instant::now())) {
            if l == line {
                return;
            }
        }
        panic!("the fixture never printed {line:?}");
    }

    fn window(&self, class: &str) -> RawWindow {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let found = probe::raw_windows()
                .into_iter()
                .find(|w| w.pid == self.target.pid && w.class == class && w.on_screen());
            if let Some(w) = found {
                return w;
            }
            assert!(Instant::now() < end, "no window {class} of the fixture");
            pump(50);
        }
    }

    fn plan(&self, c: &WinCapture) -> CapturePlan {
        let scope = CaptureScope::Private {
            display: 1,
            binding: self.target,
            name: "skynet-fixture".into(),
        };
        plan_capture(&scope, c.display_bounds(1).unwrap(), &c.windows()).expect("the fixture is on screen")
    }

    fn look(&self, c: &mut WinCapture) -> (Seen, [f64; 4]) {
        let plan = self.plan(c);
        (c.look(1, &plan).unwrap(), plan.region)
    }
}

extern "system" fn plain(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: default handling for this test's own window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Magenta (BGR): no control and no part of SkyNet is.
const COVER: [u8; 3] = [255, 0, 255];

/// A topmost window of this test in one colour, never activated.
struct Cover(HWND);

impl Cover {
    fn new(at: [i32; 4]) -> Cover {
        Cover::styled(at, WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)
    }

    fn styled([x, y, w, h]: [i32; 4], ex_style: WINDOW_EX_STYLE) -> Cover {
        // SAFETY: a plain top-level window of this thread.
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(plain),
                hInstance: instance.into(),
                lpszClassName: w!("SkyNetCaptureCover"),
                hbrBackground: CreateSolidBrush(COLORREF(0xFF00FF)),
                ..Default::default()
            }); // 0 when a test before registered it: fine
            let hwnd = CreateWindowExW(
                ex_style,
                w!("SkyNetCaptureCover"),
                w!("SkyNet capture cover"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .expect("cover window");
            pump(200);
            Cover(hwnd)
        }
    }
}

impl Drop for Cover {
    fn drop(&mut self) {
        // SAFETY: this test's own window.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn at(img: &Bgra, x: i32, y: i32) -> [u8; 3] {
    assert!(
        x >= 0 && y >= 0 && (x as u32) < img.width && (y as u32) < img.height,
        "({x}, {y}) is outside {}x{}",
        img.width,
        img.height
    );
    let i = (y as usize * img.width as usize + x as usize) * 4;
    [img.data[i], img.data[i + 1], img.data[i + 2]]
}

/// How many pixels of `[left, top, right, bottom]` are not `color`.
fn others(img: &Bgra, [l, t, r, b]: [i32; 4], color: [u8; 3]) -> usize {
    (t..b).flat_map(|y| (l..r).map(move |x| (x, y))).filter(|(x, y)| at(img, *x, *y) != color).count()
}

fn qpc_ms() -> i64 {
    let (mut count, mut per_s) = (0i64, 1i64);
    // SAFETY: valid out pointers.
    unsafe {
        QueryPerformanceCounter(&mut count).unwrap();
        QueryPerformanceFrequency(&mut per_s).unwrap();
    }
    (count as i128 * 1000 / per_s as i128) as i64
}

/// The CPU time this process has used, all threads.
fn cpu() -> Duration {
    let (mut a, mut b, mut kernel, mut user) = Default::default();
    // SAFETY: valid out pointers.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut kernel, &mut user) }.unwrap();
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
}

/// The layers of this process's overlay on screen: the badge, the drawings.
fn layers() -> (RawWindow, RawWindow) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let mine: Vec<RawWindow> = probe::raw_windows()
            .into_iter()
            .filter(|w| w.pid == std::process::id() && w.class == "SkyNetOverlay" && w.on_screen())
            .collect();
        let is_badge = |w: &&RawWindow| (w.bounds[2] - w.bounds[0], w.bounds[3] - w.bounds[1]) == BADGE;
        if let (Some(b), Some(d)) = (mine.iter().find(is_badge), mine.iter().find(|w| !is_badge(w))) {
            return (b.clone(), d.clone());
        }
        assert!(Instant::now() < end, "the overlay is not on screen: {mine:?}");
        pump(50);
    }
}

fn affinity(w: &RawWindow) -> u32 {
    let mut now = 0;
    // SAFETY: a valid out pointer and this process's own window.
    unsafe { GetWindowDisplayAffinity(probe::hwnd(w.hwnd), &mut now) }.unwrap();
    now
}

/// Lets Windows capture one of the overlay's layers again. Windows 10 and
/// Server 2022 take that only while the window is not layered, which also
/// takes its picture away: it has to be painted again after this.
fn let_be_captured(w: &RawWindow) {
    let h = probe::hwnd(w.hwnd);
    // SAFETY: this process's own window.
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
        SetWindowDisplayAffinity(h, WDA_NONE).expect("SetWindowDisplayAffinity");
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex);
    }
    assert_eq!(affinity(w), WDA_NONE.0);
}

#[test]
fn the_badge_and_the_drawings_are_on_screen_but_in_no_frame() {
    let Some(_desktop) = enabled() else { return };
    let mut c = WinCapture::new(None).unwrap();
    let (px, py) = c.pointer().expect("the pointer");
    let cover = [px as i32 - 40, py as i32 - 40, 500, 260];
    let _cover = Cover::new(cover);
    let mut overlay = WinOverlay::start().unwrap();
    let mut scene = Scene::default();
    // A red box over the cover, left of nothing the badge covers.
    let (bx, by) = (px + 40.0, py + 100.0);
    let drawing = Drawing {
        id: None,
        shape: Shape::Box { x: bx, y: by, w: 200.0, h: 80.0 },
        text: None,
        color: [255, 0, 0, 255],
        keep: true,
        width: 8.0,
        speed: 1000.0,
    };
    scene.apply(DrawLine::Draw(drawing), 0.0).unwrap();
    overlay.update(&scene, 0.0, Companion::Working, None);
    let (badge, drawings) = layers();
    let hidden = (affinity(&badge), affinity(&drawings));
    eprintln!("the affinity of the badge and the drawings: {hidden:?}");
    assert_eq!(
        hidden,
        (WDA_EXCLUDEFROMCAPTURE.0, WDA_EXCLUDEFROMCAPTURE.0),
        "this Windows did not take WDA_EXCLUDEFROMCAPTURE (10 version 2004 and later do)"
    );

    let bounds = c.display_bounds(1).unwrap();
    let plan = plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &[]).unwrap();
    // On the cover, clear of the pointer, which Windows draws into the picture.
    let inside = |r: [i32; 4]| {
        let r = [
            r[0].max(cover[0]).max(px as i32 + 32),
            r[1].max(cover[1]),
            r[2].min(cover[0] + cover[2]).min(bounds[2] as i32),
            r[3].min(cover[1] + cover[3]).min(bounds[3] as i32),
        ];
        assert!(r[2] - r[0] > 40 && r[3] - r[1] > 20, "too near the edge of the screen: {r:?}");
        r
    };
    let badge_at = inside(badge.bounds);
    let box_at = inside([bx as i32 - 8, by as i32 - 8, bx as i32 + 208, by as i32 + 88]);
    let mut count = |what: &str| {
        pump(300);
        let began = Instant::now();
        let old = c.look(1, &plan).unwrap().taken.map(|t| began.saturating_duration_since(t));
        let img = c.pixels().expect("not encoded yet");
        assert!(img.width as f64 == bounds[2], "not scaled down: {}", img.width);
        let n = (others(img, badge_at, COVER), others(img, box_at, COVER));
        eprintln!("{what}: {} pixels of the badge and {} of the drawing in the frame; how old it says it is: {old:?}", n.0, n.1);
        eprintln!("{}", c.times());
        n
    };
    assert_eq!(count("as SkyNet shows them"), (0, 0), "SkyNet is in its own picture");
    // The same places, once Windows may capture the layers: they are there.
    let_be_captured(&badge);
    let_be_captured(&drawings);
    overlay.update(&scene, 0.1, Companion::Error, None); // both are painted again
    // When the overlay paints is its own thread's business, so it is waited
    // for. What a look finds has to agree with a capture opened just then: if
    // only that one has the overlay in it, the look gave an old picture.
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let (b, d) = count("with the affinity taken off");
        if b > 300 && d > 300 {
            break;
        }
        let mut fresh = WinCapture::new(None).unwrap();
        fresh.look(1, &plan).unwrap();
        let img = fresh.pixels().unwrap();
        let there = (others(img, badge_at, COVER), others(img, box_at, COVER));
        eprintln!("a capture opened just now: {there:?}; the affinity: {:?}", (affinity(&badge), affinity(&drawings)));
        assert!(there.0 <= 300 || there.1 <= 300, "the look gave an old picture: ({b}, {d}), a fresh one {there:?}");
        assert!(Instant::now() < end, "the overlay is not where the test looks, or never painted: {there:?}");
    }
}

#[test]
fn a_private_frame_is_the_app_alone_at_its_place_and_whole_after_it_grew() {
    let Some(_desktop) = enabled() else { return };
    let fx = Fixture::start(&[]);
    let r = fx.window("SkyNetFixture").bounds;
    // Over the right half and beyond every edge there.
    let _cover = Cover::new([(r[0] + r[2]) / 2, r[1] - 40, r[2] - r[0], r[3] - r[1] + 80]);
    let mut c = WinCapture::new(Some(fx.target)).unwrap();
    let foreign = |img: &Bgra| img.data.chunks_exact(4).filter(|p| p[..3] == COVER).count();
    let place = |region: [f64; 4], b: [i32; 4]| {
        // The window's corners inside the frame.
        [
            b[0] - region[0] as i32,
            b[1] - region[1] as i32,
            b[2] - region[0] as i32,
            b[3] - region[1] as i32,
        ]
    };
    let check = |c: &WinCapture, region: [f64; 4], b: [i32; 4], what: &str| {
        let img = c.pixels().expect("not encoded yet");
        assert_eq!((img.width as f64, img.height as f64), (region[2], region[3]), "{what}");
        assert_eq!(foreign(img), 0, "{what}: pixels of the window over it");
        let [x1, y1, x2, y2] = place(region, b);
        for (x, y) in [(x1 - 1, y1 - 1), (x1 - 1, y2 - 3), (x2, y1 + 3), (x2, y2)] {
            assert_eq!(at(img, x, y), [0, 0, 0], "{what}: black around the window at ({x}, {y})");
        }
        // Inside its border the window is white in every corner.
        for (x, y) in [(x1 + 4, y1 + 4), (x1 + 4, y2 - 5), (x2 - 5, y1 + 4), (x2 - 5, y2 - 5)] {
            assert_eq!(at(img, x, y), [255, 255, 255], "{what}: the window at ({x}, {y})");
        }
    };
    let (_, region) = fx.look(&mut c);
    check(&c, region, r, "at first");

    for (w, h) in [(700, 480), (300, 180), (640, 420)] {
        // SAFETY: the window of the fixture this test started.
        unsafe { SetWindowPos(fx.hwnd, None, r[0], r[1], w, h, SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
        pump(150); // it draws itself; nobody has looked since it was resized
        let b = fx.window("SkyNetFixture").bounds;
        assert_eq!([b[2] - b[0], b[3] - b[1]], [w, h]);
        let begun = Instant::now();
        let (_, region) = fx.look(&mut c);
        eprintln!("resized to {w}x{h}: the first look took {:?}", begun.elapsed());
        check(&c, region, b, "the first frame after it was resized");
    }

    // It moves: a new frame, still at its place.
    // SAFETY: as above.
    unsafe { SetWindowPos(fx.hwnd, None, r[0] + 60, r[1] + 30, 640, 420, SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
    pump(150);
    let b = fx.window("SkyNetFixture").bounds;
    assert_eq!([b[0], b[1]], [r[0] + 60, r[1] + 30]);
    let (_, region) = fx.look(&mut c);
    check(&c, region, b, "after it moved");
}

/// What Windows itself has of a window, asked with a capture of this test's
/// own (nothing of SkyNet's is in it): how long its first picture took, or
/// why there is none.
fn windows_has_a_picture(hwnd: HWND, wait: Duration) -> Result<Duration, String> {
    let told = |what: &'static str| move |e: windows::core::Error| format!("{what}: {e}");
    // SAFETY: valid out pointers, and a window of a fixture this test started.
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .expect("a D3D11 device");
        let dxgi: IDXGIDevice = device.expect("a D3D11 device").cast().unwrap();
        let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).and_then(|d| d.cast()).unwrap();
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().unwrap();
        let item: GraphicsCaptureItem = interop.CreateForWindow(hwnd).map_err(told("Windows takes no capture of it"))?;
        let size = item.Size().map_err(told("no size"))?;
        let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format, 1, size).map_err(told("no frame pool"))?;
        let session = pool.CreateCaptureSession(&item).map_err(told("no capture session"))?;
        session.StartCapture().map_err(told("the capture did not start"))?;
        let begun = Instant::now();
        let took = loop {
            // A picture with pixels, as SkyNet counts them (`frame::has_pixels`).
            let size = pool.TryGetNextFrame().and_then(|f| f.ContentSize());
            if size.is_ok_and(|s| frame::has_pixels(s.Width, s.Height)) {
                break Ok(begun.elapsed());
            }
            if begun.elapsed() >= wait {
                break Err(format!("Windows sent no picture of it in {wait:?}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let _ = session.Close();
        let _ = pool.Close();
        took
    }
}

/// Of two points in one part of a window, the one further from the pointer:
/// Windows draws the pointer into its pictures, of the screen and of a window.
fn clear_of(pointer: (f64, f64), a: (i32, i32), b: (i32, i32)) -> (i32, i32) {
    let far = |p: (i32, i32)| (p.0 as f64 - pointer.0).hypot(p.1 as f64 - pointer.1);
    if far(a) >= far(b) { a } else { b }
}

/// A see-through window that never said how it looks is on screen as far as
/// every call can tell, and the screen shows what is below it. What Windows
/// makes of a capture of it differs:
///
/// - Windows Server 2022 (the CI job) takes no capture of the fixture's one
///   at all. SkyNet leaves it out and says so once.
/// - Windows 11 (seen on build 26300) sends a picture at once, with nothing
///   in it. SkyNet lays it over the windows below, where it covers nothing.
///
/// Which of the two this Windows does is asked of Windows itself, and then
/// the frame has to show what the screen shows, on either.
#[test]
fn a_window_that_never_painted_covers_nothing_and_holds_nothing_up() {
    let Some(_desktop) = enabled() else { return };
    const WHITE: [u8; 3] = [255, 255, 255];
    let pictured = {
        let other = Fixture::start(&["--unpainted=0"]);
        let second = other.window("SkyNetFixtureUnpainted");
        // As long as SkyNet waits for the first picture of a window.
        windows_has_a_picture(probe::hwnd(second.hwnd), frame::FIRST_WAIT)
    };
    eprintln!("Windows itself, asked for a picture of a window that never painted: {pictured:?}");

    // Topmost: the screen shows it, whatever else is open.
    let fx = Fixture::start(&["--topmost", "--unpainted=9000"]);
    fx.window("SkyNetFixtureUnpainted"); // on screen as far as every call can tell
    let mut c = WinCapture::new(Some(fx.target)).unwrap();
    // Global points in the main window, where the second one covers it, and in the second alone.
    let pointer = c.pointer().expect("the pointer");
    let main = clear_of(pointer, (420, 300), (300, 300));
    let both = clear_of(pointer, (530, 215), (530, 305));
    let alone = clear_of(pointer, (650, 350), (600, 230));
    let bounds = c.display_bounds(1).unwrap();
    let whole = plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &[]).unwrap();
    let mut screen = WinCapture::new(None).unwrap();
    let mut on_screen = |points: &[(i32, i32)]| -> Vec<[u8; 3]> {
        screen.look(1, &whole).unwrap();
        let img = screen.pixels().expect("not encoded yet");
        points.iter().map(|p| at(img, p.0 - bounds[0] as i32, p.1 - bounds[1] as i32)).collect()
    };
    // What a person sees, once Windows has put the new windows on the screen.
    let end = Instant::now() + Duration::from_secs(2);
    let shown = loop {
        let shown = on_screen(&[main, both, alone]);
        if shown[..2] == [WHITE, WHITE] || Instant::now() >= end {
            break shown;
        }
        pump(100);
    };
    eprintln!("the pointer is at {pointer:?}; the screen at {:?}: {shown:?}", [main, both, alone]);
    assert_eq!(shown[..2], [WHITE, WHITE], "the screen shows the main window whole: nothing of the second one");

    let begun = Instant::now();
    let (look, region) = fx.look(&mut c);
    let first = begun.elapsed();
    let notes = c.notes();
    eprintln!("the first look took {first:?}; notes {notes:?}");
    assert!(first < Duration::from_millis(3500), "{first:?}");
    let left_out = notes.iter().filter(|n| n.contains("gives no picture and is left out")).count();
    match &pictured {
        // Its picture was there: nothing is left out, nothing is told, and
        // the look did not sit out the wait for a first picture.
        Ok(_) => {
            assert!(notes.is_empty(), "Windows has a picture of it, and it is not in the frame: {notes:?}");
            assert!(first < frame::FIRST_WAIT, "a picture that was there was waited for: {first:?}");
        }
        Err(_) => assert_eq!(left_out, 1, "Windows has no picture of it, and the log does not say so once: {notes:?}"),
    }
    assert!(look.blind.is_empty(), "nothing in the frame is unknown");
    let pixel = |c: &WinCapture, region: [f64; 4], p: (i32, i32)| {
        at(c.pixels().expect("not encoded yet"), p.0 - region[0] as i32, p.1 - region[1] as i32)
    };
    assert_eq!(pixel(&c, region, main), WHITE, "the window that can be captured is there");
    assert_eq!(pixel(&c, region, both), WHITE, "as on the screen: the window below shows");
    assert_eq!(pixel(&c, region, alone), [0, 0, 0], "nothing of the app is there, whatever the screen has behind it");
    for i in 0..8 {
        std::thread::sleep(Duration::from_millis(100));
        let begun = Instant::now();
        fx.look(&mut c);
        assert!(begun.elapsed() < Duration::from_millis(400), "look {i} took {:?}", begun.elapsed());
    }
    assert!(c.notes().is_empty(), "told once");

    // It paints at last: it is in the next frame. Looked at all the while
    // and often, as a session does: it says how it looks a moment before its
    // picture comes, and until then the main window below it stays whole, as
    // on the screen.
    let end = Instant::now() + Duration::from_secs(20);
    let mut notes = Vec::new();
    let mut looks = 0;
    loop {
        let (_, region) = fx.look(&mut c);
        notes.extend(c.notes());
        looks += 1;
        assert_eq!(pixel(&c, region, both), WHITE, "look {looks}: something that is not on the screen covers the main window");
        if pixel(&c, region, alone) == WHITE {
            break;
        }
        assert!(Instant::now() < end, "its first picture never came: {notes:?}, {:?}", pixel(&c, region, alone));
        pump(5);
    }
    fx.wait_for("painted");
    eprintln!("after it painted: in the frame at look {looks}; notes {notes:?}");
    // "Captured now" is told of a window that was left out, and of no other.
    let captured_now = notes.iter().filter(|n| n.contains("is captured now")).count();
    assert_eq!(captured_now, usize::from(pictured.is_err()), "{notes:?}");
    assert_eq!(notes.len(), captured_now, "{notes:?}");
    loop {
        let shown = on_screen(&[main, both, alone]);
        if shown == [WHITE; 3] {
            break;
        }
        assert!(Instant::now() < end, "the screen does not show the window that painted: {shown:?}");
        pump(100);
    }
}

/// The bands of a [`Glass`], left to right, as blue, green, red and alpha
/// with the colours multiplied by the alpha: nothing, green that lets half of
/// what is below it through, and solid green.
const GLASS: [[u8; 4]; 3] = [[0, 0, 0, 0], [0, 128, 0, 128], [0, 255, 0, 255]];

/// How a [`Glass`] tells Windows which of its pixels are there.
#[derive(Debug, Clone, Copy)]
enum Drawn {
    /// As much of each as its alpha says (ULW_ALPHA).
    Alpha,
    /// All of them, whatever their alpha says (ULW_OPAQUE).
    Solid,
    /// All but the black ones (ULW_COLORKEY).
    Keyed,
}

/// The styles of the two windows one test looks at: topmost and never
/// activated, as a [`Cover`], but no tool windows, so that a Windows that
/// takes no capture of them does not do so for that. (Windows Server 2022
/// takes none of the see-through one either way.)
const PLAIN: WINDOW_EX_STYLE = WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0);

/// A topmost see-through window of this test that gives Windows its picture
/// itself (UpdateLayeredWindow), never activated.
struct Glass(HWND);

impl Glass {
    fn new([x, y, w, h]: [i32; 4], drawn: Drawn) -> Glass {
        // SAFETY: a plain top-level window of this thread, and a bitmap of this
        // call's own that is written while it exists and released with its DC.
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(plain),
                hInstance: instance.into(),
                lpszClassName: w!("SkyNetCaptureGlass"),
                ..Default::default()
            }); // 0 when a test before registered it: fine
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | PLAIN,
                w!("SkyNetCaptureGlass"),
                w!("SkyNet capture glass"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .expect("glass window");
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).expect("bitmap");
            let pixels = std::slice::from_raw_parts_mut(bits as *mut [u8; 4], (w * h) as usize);
            for (i, pixel) in pixels.iter_mut().enumerate() {
                *pixel = GLASS[(i as i32 % w * 3 / w) as usize];
            }
            let old = SelectObject(dc, bitmap.into());
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let (at, size) = (POINT { x, y }, SIZE { cx: w, cy: h });
            let how = match drawn {
                Drawn::Alpha => ULW_ALPHA,
                Drawn::Solid => ULW_OPAQUE,
                Drawn::Keyed => ULW_COLORKEY,
            };
            // The colour that is cut out with ULW_COLORKEY: black.
            let key = COLORREF(0);
            UpdateLayeredWindow(hwnd, None, Some(&at), Some(&size), Some(dc), Some(&POINT::default()), key, Some(&blend), how)
                .expect("UpdateLayeredWindow");
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            pump(200);
            Glass(hwnd)
        }
    }
}

impl Drop for Glass {
    fn drop(&mut self) {
        // SAFETY: this test's own window.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// A magenta window and a [`Glass`] over its lower part, which also reaches
/// below it, on a thread of their own that answers for them while the test
/// looks: where Windows takes no capture of a window SkyNet prints it, and a
/// window that is printed has to answer.
struct Pair {
    /// The glass, as a number: a window handle does not go from thread to thread.
    glass: isize,
    done: Option<Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Pair {
    fn new(drawn: Drawn) -> Pair {
        let (done, ended) = channel::<()>();
        let (made, ready) = channel();
        let thread = std::thread::spawn(move || {
            let _lower = Cover::styled([140, 140, 460, 200], PLAIN); // to x 600, y 340
            let glass = Glass::new([200, 240, 360, 220], drawn); // to x 560, y 460: three bands of 120
            made.send(glass.0.0 as isize).unwrap();
            // Until the test lets go of them. Both are destroyed here, by their own thread.
            while ended.recv_timeout(Duration::from_millis(5)) == Err(RecvTimeoutError::Timeout) {
                pump(0);
            }
        });
        Pair { glass: ready.recv().expect("the two windows"), done: Some(done), thread: Some(thread) }
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        drop(self.done.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A see-through window that gives Windows its picture itself covers the
/// window below it as far as it says: not at all where it drew nothing, half
/// where it is half there, all of it where it says that it is solid or where
/// only one colour is cut out. SkyNet's frame has to show there what the
/// screen shows. The test looks at two windows of its own: a magenta one, and
/// over its lower part a [`Glass`], which also reaches below it.
///
/// Where Windows takes no capture of the glass, SkyNet cannot know how it
/// looks: it is left out, the log says so, and the window below is whole.
#[test]
fn a_see_through_window_shows_the_window_below_it_as_the_screen_does() {
    let Some(_desktop) = enabled() else { return };
    let pid = std::process::id();
    let me = TargetBinding { pid, start_time: probe::start_time(pid).expect("this process") };
    let mut screen = WinCapture::new(None).unwrap();
    // Windows rounds its own way: two steps of a colour are no difference.
    let same = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2);
    // What the screen has to show in the three bands, over the magenta window.
    for (drawn, on_magenta) in [
        (Drawn::Alpha, [COVER, [127, 128, 127], [0, 255, 0]]),
        (Drawn::Solid, [[0, 0, 0], [0, 128, 0], [0, 255, 0]]),
        (Drawn::Keyed, [COVER, [0, 128, 0], [0, 255, 0]]),
    ] {
        let pair = Pair::new(drawn);
        let pictured = windows_has_a_picture(probe::hwnd(pair.glass), frame::FIRST_WAIT);
        eprintln!("{drawn:?}: Windows itself, asked for a picture of the see-through window: {pictured:?}");

        let mut c = WinCapture::new(Some(me)).unwrap();
        let pointer = c.pointer().expect("the pointer");
        // In each band: a point where the glass lies over the magenta window, and one where it is alone.
        let over = [260, 380, 500].map(|x| clear_of(pointer, (x, 255), (x, 325)));
        let alone = [260, 380, 500].map(|x| clear_of(pointer, (x, 370), (x, 440)));
        let bounds = c.display_bounds(1).unwrap();
        let whole = plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &[]).unwrap();
        screen.look(1, &whole).unwrap();
        let img = screen.pixels().expect("not encoded yet");
        let shown = over.map(|p| at(img, p.0 - bounds[0] as i32, p.1 - bounds[1] as i32));
        eprintln!("{drawn:?}: the pointer is at {pointer:?}; the screen where the glass is over the window, at {over:?}: {shown:?}");
        for band in 0..3 {
            let (seen, wanted) = (shown[band], on_magenta[band]);
            assert!(same(seen, wanted), "{drawn:?}: the screen in band {band} shows {seen:?} and not {wanted:?}: is a window over the test's?");
        }

        let scope = CaptureScope::Private { display: 1, binding: me, name: "capture_windows".into() };
        let plan = plan_capture(&scope, bounds, &c.windows()).expect("the test's windows are on screen");
        let look = c.look(1, &plan).unwrap();
        let notes = c.notes();
        let img = c.pixels().expect("not encoded yet");
        let frame_at = |p: (i32, i32)| at(img, p.0 - plan.region[0] as i32, p.1 - plan.region[1] as i32);
        let (framed, beside) = (over.map(frame_at), alone.map(frame_at));
        eprintln!("{drawn:?}: SkyNet's frame there: {framed:?}; where the glass is alone, at {alone:?}: {beside:?}; notes {notes:?}");
        assert!(look.blind.is_empty(), "{drawn:?}: nothing in the frame is unknown");
        let left_out = notes.iter().filter(|n| n.contains("gives no picture and is left out")).count();
        match &pictured {
            Ok(_) => {
                assert!(notes.is_empty(), "{drawn:?}: Windows has a picture of it, and it is not in the frame: {notes:?}");
                for band in 0..3 {
                    let (has, wanted) = (framed[band], shown[band]);
                    assert!(same(has, wanted), "{drawn:?}, band {band}: the frame has {has:?}, the screen {wanted:?}");
                    // Alone it lies over nothing of the app: its own colours on black.
                    let [b, g, r, _] = GLASS[band];
                    assert!(same(beside[band], [b, g, r]), "{drawn:?}, band {band} alone: the frame has {:?}", beside[band]);
                }
            }
            Err(_) => {
                assert_eq!(left_out, 1, "{drawn:?}: Windows has no picture of it, and the log does not say so once: {notes:?}");
                assert_eq!((framed, beside), ([COVER; 3], [[0, 0, 0]; 3]), "{drawn:?}: the window below is whole, and nothing else is there");
            }
        }
    }
}

#[test]
fn a_window_the_app_opens_over_its_own_is_in_the_next_frame() {
    let Some(_desktop) = enabled() else { return };
    let fx = Fixture::start(&[]);
    let mut c = WinCapture::new(Some(fx.target)).unwrap();
    // On the button of the window that opens, and on the bare main window before that.
    let pixel = |c: &WinCapture, region: [f64; 4]| {
        at(c.pixels().expect("not encoded yet"), 230 - region[0] as i32, 204 - region[1] as i32)
    };
    let (_, region) = fx.look(&mut c);
    assert_eq!(pixel(&c, region), [255, 255, 255]);
    // SAFETY: a message for the fixture this test started (its module doc says what it does).
    unsafe { PostMessageW(Some(fx.hwnd), WM_APP, WPARAM(2), LPARAM(0)) }.unwrap();
    fx.wait_for("opened");
    pump(200);
    let _cover = Cover::new([190, 150, 280, 140]); // all of it is behind another app's window
    let begun = Instant::now();
    let (look, region) = fx.look(&mut c);
    let (took, notes, seen) = (begun.elapsed(), c.notes(), pixel(&c, region));
    eprintln!("the look at two windows took {took:?}; notes {notes:?}; its button is {seen:?}");
    assert!(notes.is_empty() && look.blind.is_empty(), "it was not captured: {notes:?}");
    // The gray of a button, neither the window below nor black.
    assert!(seen.iter().all(|v| (180..255).contains(v)), "the window it opened is not in the frame: {seen:?}");
    let img = c.pixels().unwrap();
    assert_eq!(img.data.chunks_exact(4).filter(|p| p[..3] == COVER).count(), 0, "pixels of the window over it");
    // Nothing changes: the finished frame is used again.
    let reused = c.times().reused;
    for _ in 0..3 {
        fx.look(&mut c);
    }
    eprintln!("{}", c.times());
    assert!(c.times().reused > reused, "a dialog that stands still is put together each time");
}

/// The time in the fixture's clock strip, as ms before `now`: negative when
/// it was painted after that. Good to 8 ms, and for one second either way.
fn strip_age(gray: u8, now: i64) -> i64 {
    let units = (now / 8 - gray as i64).rem_euclid(256);
    (if units >= 128 { units - 256 } else { units }) * 8
}

#[test]
fn a_frame_is_from_after_the_look_began_or_says_how_old_it_is() {
    let Some(_desktop) = enabled() else { return };
    let fx = Fixture::start(&["--clock=60000"]);
    let mut c = WinCapture::new(Some(fx.target)).unwrap();
    let r = fx.window("SkyNetFixture").bounds;
    fx.look(&mut c);
    let mut ages = Vec::new();
    for _ in 0..24 {
        std::thread::sleep(Duration::from_millis(230)); // the session's pace
        let (now, began) = (qpc_ms(), Instant::now());
        let (look, region) = fx.look(&mut c);
        let img = c.pixels().expect("a new picture each time");
        let [b, g, red] = at(img, r[0] + 420 - region[0] as i32, r[1] + 180 - region[1] as i32);
        assert!(b == g && g == red, "the clock strip is gray: {:?}", [b, g, red]);
        let age = strip_age(b, now);
        let told = look.taken.map_or(0, |t| began.saturating_duration_since(t).as_millis() as i64);
        eprintln!("the pixels are {age} ms older than the look; it says {told}; the look took {:?}", began.elapsed());
        // The strip is painted every 16 ms, and shown up to two frames later.
        assert!(age - told < 120, "pixels {age} ms old are passed off as {told} ms old");
        ages.push(age);
    }
    ages.sort();
    eprintln!("{}", c.times());
    assert!(ages[ages.len() / 2] < 100, "most frames are from before the look: {ages:?}");
}

#[test]
fn the_last_picture_of_an_animation_is_not_lost() {
    let Some(_desktop) = enabled() else { return };
    let fx = Fixture::start(&["--clock=3000"]);
    let mut c = WinCapture::new(Some(fx.target)).unwrap();
    let r = fx.window("SkyNetFixture").bounds;
    fx.look(&mut c);
    // Nobody looks while the pictures come: Windows keeps the first two.
    fx.wait_for("settled");
    pump(300);
    let (_, region) = fx.look(&mut c);
    let now = at(c.pixels().unwrap(), r[0] + 420 - region[0] as i32, r[1] + 180 - region[1] as i32);
    eprintln!("the strip after it settled: {now:?}; {}", c.times());
    assert_eq!(now, [0, 255, 0], "an old picture stands for the screen");
}

/// How often in 4 rounds a look at the fixture's strip after an animation finds
/// an old picture that says nothing newer is there (the look after it finds
/// nothing new either): on the whole screen or in the app's own window.
fn stale_after_an_animation(whole: bool) -> u32 {
    let mut stale = 0;
    for round in 0..4 {
        let fx = Fixture::start(&["--topmost", "--clock=700"]);
        let mut c = WinCapture::new((!whole).then_some(fx.target)).unwrap();
        let bounds = c.display_bounds(1).unwrap();
        let screen = plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &[]).unwrap();
        let r = fx.window("SkyNetFixture").bounds;
        let look = |c: &mut WinCapture| {
            let region = if whole { c.look(1, &screen).map(|_| bounds).unwrap() } else { fx.look(c).1 };
            at(c.pixels().unwrap(), r[0] + 420 - region[0] as i32, r[1] + 180 - region[1] as i32)
        };
        look(&mut c);
        fx.wait_for("settled");
        pump(300);
        let (first, second) = (look(&mut c), look(&mut c));
        eprintln!("round {round}, whole screen {whole}: the strip after it settled: {first:?}, then {second:?}; {}", c.times());
        stale += u32::from(second != [0, 255, 0] || first != [0, 255, 0]);
    }
    stale
}

#[test]
fn what_changed_between_two_looks_is_never_lost() {
    let Some(_desktop) = enabled() else { return };
    WinCapture::empty_pools(false);
    let before = [true, false].map(stale_after_an_animation);
    WinCapture::empty_pools(true);
    let now = [true, false].map(stale_after_an_animation);
    eprintln!("old pictures in 4 rounds [whole screen, one app]: {before:?} when pools are only emptied by a look, {now:?} now");
    assert_eq!(now, [0, 0], "an old picture stands for the screen");
}

#[test]
fn an_unchanged_app_is_not_put_together_or_encoded_again() {
    let Some(_desktop) = enabled() else { return };
    const LOOKS: u32 = 60;
    let fx = Fixture::start(&[]);
    // SAFETY: the window of the fixture this test started.
    unsafe { SetWindowPos(fx.hwnd, None, 0, 0, 1000, 700, SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
    pump(500);
    let mut c = WinCapture::new(Some(fx.target)).unwrap();
    // Let the last pictures of the resize come in.
    for _ in 0..4 {
        fx.look(&mut c);
        pump(250);
    }
    // As it was before: each look put the frame together and encoded it.
    let (cpu_before, wall) = (cpu(), Instant::now());
    let encoded = c.times().encode.count;
    for _ in 0..LOOKS {
        c.forget();
        let (look, _) = fx.look(&mut c);
        c.encode(look.frame).unwrap();
    }
    let was = (c.times().encode.count - encoded, cpu() - cpu_before, wall.elapsed());

    let (cpu_before, wall) = (cpu(), Instant::now());
    let (encoded, reused) = (c.times().encode.count, c.times().reused);
    for i in 0..LOOKS {
        let (look, _) = fx.look(&mut c);
        // The session sends one of four as a heartbeat.
        if i % 4 == 0 {
            assert_eq!(c.encode(look.frame).unwrap().jpeg[..2], [0xFF, 0xD8]);
        }
    }
    let is = (c.times().encode.count - encoded, cpu() - cpu_before, wall.elapsed());
    let each = |d: Duration| d.as_secs_f64() * 1000.0 / LOOKS as f64;
    eprintln!(
        "{LOOKS} looks at an unchanged app: encoded {} -> {} times; CPU per look {:.2} -> {:.2} ms; time per look \
         {:.2} -> {:.2} ms",
        was.0,
        is.0,
        each(was.1),
        each(is.1),
        each(was.2),
        each(is.2)
    );
    eprintln!("{}", c.times());
    assert_eq!(was.0, LOOKS);
    assert_eq!(is.0, 0, "the JPEG is kept with the frame");
    assert_eq!(c.times().reused - reused, LOOKS, "every look found the same picture");
}
