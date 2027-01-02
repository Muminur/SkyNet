//! Background mode on a real, unlocked Windows desktop: the real input
//! backend's post path (`Input::post` with `Mode::Background` and the bound
//! target), `win::restore_target`, UI Automation and the process probe,
//! against the Win32 fixture app this test starts itself. Each test checks
//! what the fixture reports (its stdout, or its controls' state read with
//! WM_GETTEXT, EM_GETSEL and BM_GETCHECK), never a return value alone, and
//! that the person's foreground window and pointer did not change.
//!
//! Only the fixture processes this test starts, bound by pid and start
//! time, and small helper windows of this test's own process are touched.
//! No Python, no brain, no network.
//!
//! These take the desktop for a few seconds each, so they only run when
//! SKYNET_WINDOWS_E2E=1. Elsewhere they skip, or fail if SKYNET_REQUIRE_E2E=1
//! (CI sets both). They run one at a time:
//!
//! ```text
//! SKYNET_WINDOWS_E2E=1 cargo test -p skynet-windows --test e2e_background -- --test-threads=1
//! ```
#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skynet_client_core::backend::{AxAction, Backends, Focused};
use skynet_client_core::lines::{self, Line};
use skynet_client_core::plan::{self, Mapping};
use skynet_client_core::privacy::{self, AxNode, CaptureScope, TargetBinding};
use skynet_client_core::protocol::{self, AxElement, Mode, OFF_TARGET_UNSENT};
use skynet_client_core::safety::{STOPPED_BY_USER, StopFlag};
use skynet_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use skynet_client_core::{Client, ClientConfig};
use skynet_windows::win::{self, focus, probe};
use skynet_windows::winlist;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_ROOT, GUITHREADINFO, GW_CHILD, GW_HWNDNEXT,
    GetAncestor, GetCursorPos, GetDlgItem, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindow,
    GWL_STYLE, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_TOP, HWND_TOPMOST, IsIconic,
    IsZoomed, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    PostMessageW, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SW_SHOWMINNOACTIVE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageTimeoutW, SetForegroundWindow, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_GETTEXT,
    WNDCLASSW, WS_EX_TOPMOST, WS_BORDER, WS_POPUP, WS_VISIBLE, WindowFromPoint,
};
use windows::core::w;

#[path = "../../core/tests/gated/mod.rs"]
mod gated;

/// Password fields in a page in Edge, Chrome, Brave and Firefox, and in a WPF window.
mod real_apps;

const SECRET: &str = "fixture-secret-7f3a";
const NAME_ID: i32 = 1;
const PASSWORD_ID: i32 = 2;
const BUTTON_ID: i32 = 3;
const LIST_ID: i32 = 7;
const GROUP_ID: i32 = 4;
const RADIO_A_ID: i32 = 5;
const RADIO_B_ID: i32 = 6;
/// The "Name" label next to the Name field (a STATIC: it takes no focus).
const LABEL_ID: i32 = 100;
const ES_PASSWORD: u32 = 0x0020;
const EM_GETSEL: u32 = 0x00B0;
const EM_SETPASSWORDCHAR: u32 = 0x00CC;
const EM_GETPASSWORDCHAR: u32 = 0x00D2;
const BM_GETCHECK: u32 = 0x00F0;
const MODIFIERS_REFUSED: &str = "bad_command: shortcuts with modifiers need drive mode on Windows";

/// One test at a time has the desktop, also without `--test-threads=1`.
static DESKTOP: Mutex<()> = Mutex::new(());

/// The desktop, for as long as the test keeps the guard; None to skip.
fn enabled() -> Option<MutexGuard<'static, ()>> {
    if std::env::var("SKYNET_WINDOWS_E2E").as_deref() != Ok("1") {
        gated::skip("set SKYNET_WINDOWS_E2E=1 on a Windows desktop you can give to the test");
        return None;
    }
    // A test that failed poisons the lock; the next one still runs.
    Some(DESKTOP.lock().unwrap_or_else(|e| e.into_inner()))
}

/// This thread's COM apartment and DPI awareness (`win::init`), on a desktop
/// that is not locked: on the lock screen none of this means anything.
fn desktop() {
    win::init().unwrap();
    let image = probe::image_path(probe::pid_of(foreground())).unwrap_or_default();
    let file = image.rsplit(['\\', '/']).next().unwrap_or_default().to_ascii_lowercase();
    assert!(
        !matches!(file.as_str(), "lockapp.exe" | "logonui.exe"),
        "the desktop is locked; unlock it and run again"
    );
}

/// A process this test started: killed when dropped, also on a panic.
struct Proc(Child);

/// The processes this test has started and not stopped, by pid ("a fixture",
/// "the brain"). A window of one of them in front of the person's is
/// SkyNet's doing; a window of any other program is the person's.
static STARTED: Mutex<Vec<(u32, &'static str)>> = Mutex::new(Vec::new());

impl Proc {
    fn new(child: Child, what: &'static str) -> Proc {
        STARTED.lock().unwrap_or_else(|e| e.into_inner()).push((child.id(), what));
        Proc(child)
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let pid = self.0.id();
        STARTED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, _)| *p != pid);
    }
}

/// What this test is, when `pid` is a process of its own: the helper windows
/// (this process), a fixture, the brain. None for any other program's.
fn started_by_test(pid: u32) -> Option<&'static str> {
    if pid == std::process::id() {
        return Some("this test's own helper window");
    }
    let started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    started.iter().find(|(p, _)| *p == pid).map(|(_, what)| *what)
}

/// Runs this thread's messages (the helper window's) for `ms`.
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
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The fixture app, started by this test, bound by pid and start time.
struct Fixture {
    proc: Proc,
    pid: u32,
    target: TargetBinding,
    hwnd: HWND,
    out: Receiver<String>,
    seen: Vec<String>,
}

/// The binding the app makes for a running app, kept to this pid: the same
/// `winlist::find_target` as `win::find_target`, its image path read only
/// for this process (so no other app named alike can ever match).
fn bind(pid: u32) -> Result<TargetBinding, String> {
    winlist::find_target(
        &probe::raw_windows(),
        "skynet-fixture",
        &probe::memo_start_time(),
        &|p| if p == pid { probe::image_path(p) } else { None },
    )
}

impl Fixture {
    /// Always `--inactive`: the person's window keeps (or gets back) the
    /// foreground, and the fixture no longer holds a new process's right to
    /// take it, as a real app shown at launch (see the fixture's flags).
    fn start(flags: &[&str]) -> Fixture {
        Fixture::shown(&[&["--inactive"], flags].concat())
    }

    /// As the person starts an app: Windows gives it the foreground when this
    /// process may give it.
    fn shown(flags: &[&str]) -> Fixture {
        let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-fixture"))
            .args(flags)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the fixture");
        let stdout = child.stdout.take().unwrap();
        let proc = Proc::new(child, "a fixture");
        let (tx, out) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let ready = out.recv_timeout(Duration::from_secs(10)).expect("fixture not ready");
        let pid: u32 = ready
            .strip_prefix("ready pid=")
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("{ready:?}"));
        let deadline = Instant::now() + Duration::from_secs(5);
        let (hwnd, target) = loop {
            let found = probe::raw_windows()
                .into_iter()
                .find(|w| w.pid == pid && w.class == "SkyNetFixture");
            if let (Some(w), Ok(t)) = (found, bind(pid)) {
                break (probe::hwnd(w.hwnd), t);
            }
            assert!(Instant::now() < deadline, "the fixture's window did not appear");
            pump(50);
        };
        assert_eq!(target.pid, pid);
        eprintln!("fixture {pid} {flags:?} up; the foreground is {}", describe(foreground()));
        Fixture {
            proc,
            pid,
            target,
            hwnd,
            out,
            seen: Vec::new(),
        }
    }

    fn item(&self, id: i32) -> HWND {
        // SAFETY: a plain query on the fixture's own window.
        unsafe { GetDlgItem(Some(self.hwnd), id) }.expect("fixture control")
    }

    /// Lines printed since the last call (after letting it run `ms`).
    fn drain(&mut self, ms: u64) -> Vec<String> {
        pump(ms);
        let new: Vec<String> = self.out.try_iter().collect();
        self.seen.extend(new.iter().cloned());
        new
    }

    /// Waits until `n` lines that `want` accepts were printed after line
    /// `from` of `seen`; returns them.
    fn wait_n(&mut self, from: usize, n: usize, what: &str, want: impl Fn(&str) -> bool) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.drain(20);
            let got: Vec<String> = self.seen[from..].iter().filter(|l| want(l)).cloned().collect();
            if got.len() >= n {
                return got;
            }
            assert!(
                Instant::now() < deadline,
                "the fixture never printed {what}; it printed {:?}",
                self.seen
            );
        }
    }

    /// Waits for a printed line that `want` accepts; all lines are kept in `seen`.
    fn wait(&mut self, what: &str, want: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            for line in self.drain(20) {
                if want(&line) {
                    return line;
                }
            }
            assert!(
                Instant::now() < deadline,
                "the fixture never printed {what}; it printed {:?}",
                self.seen
            );
        }
    }
}

/// Mouse buttons the helper window got (it must never get any from SkyNet).
static HELPER_CLICKS: AtomicUsize = AtomicUsize::new(0);

extern "system" fn helper_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if (0x0201..=0x0209).contains(&msg) {
        HELPER_CLICKS.fetch_add(1, Ordering::SeqCst);
    }
    // SAFETY: default handling for this test's own window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// A small window of this test's own process, topmost: "the person's app"
/// over the fixture. Windows gives it the foreground only when this process
/// may take it (a test started from the foreground app, a CI runner); on a
/// desktop where someone is working, the foreground stays their window, and
/// the tests check that it stays exactly that.
struct Helper {
    hwnd: HWND,
}

impl Helper {
    fn new(rect: [i32; 4]) -> Helper {
        // SAFETY: a plain top-level window of this thread.
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(helper_proc),
                hInstance: instance.into(),
                lpszClassName: w!("SkyNetE2EHelper"),
                ..Default::default()
            };
            RegisterClassW(&wc); // 0 when a test before registered it: fine
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("SkyNetE2EHelper"),
                w!("SkyNet e2e helper"),
                WS_POPUP | WS_BORDER | WS_VISIBLE,
                rect[0],
                rect[1],
                rect[2],
                rect[3],
                None,
                None,
                Some(instance.into()),
                None,
            )
            .expect("helper window");
            pump(50);
            Helper { hwnd }
        }
    }

    /// Takes the foreground (and the top of the z-order). True when Windows let it.
    fn front(&self) -> bool {
        // SAFETY: this test's own window.
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            let _ = SetForegroundWindow(self.hwnd);
        }
        pump(150);
        let ok = foreground() == self.hwnd;
        if !ok {
            eprintln!("note: Windows did not give the helper window the foreground");
        }
        ok
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // SAFETY: this test's own window.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// A window's class, process id and program (the executable's file name),
/// for messages (no title: it may be the person's).
fn describe(h: HWND) -> String {
    let pid = probe::pid_of(h);
    let program = probe::image_path(pid)
        .and_then(|path| path.rsplit(['\\', '/']).next().map(str::to_string))
        .unwrap_or_else(|| "?".into());
    format!("{:?} (class {}, pid {pid}, {program})", h.0, probe::class_name(h))
}

/// The foreground window is not `expected` any more. If it is a window of
/// something this test started (a fixture, the brain, its own helper window),
/// SkyNet took the focus: a product bug, and the panic names the window. If
/// it is any other program's (the person clicked their browser meanwhile) it
/// is only recorded in the output: not a window SkyNet could have made it.
fn foreground_moved(what: &str, expected: HWND, now: HWND) {
    let pid = probe::pid_of(now);
    match started_by_test(pid) {
        Some(owner) => panic!(
            "{what}: the foreground window changed from {} to {}: {owner} took the focus (SkyNet's doing)",
            describe(expected),
            describe(now)
        ),
        None => eprintln!(
            "note: {what}: the foreground window changed from {} to {}: not a window this test started (the \
             person's own change), so not counted as SkyNet taking the focus",
            describe(expected),
            describe(now)
        ),
    }
}

fn foreground() -> HWND {
    // SAFETY: a plain read.
    unsafe { GetForegroundWindow() }
}

/// The foreground window, read every 2 ms on a thread of its own while a
/// call runs: the windows that were in front in turn (as raw handles, with
/// when each came to the front). A window that is in front for a moment
/// during the call shows here, as it would not in one look afterwards.
struct FrontTrace {
    stop: Arc<AtomicBool>,
    reader: std::thread::JoinHandle<Vec<(Duration, isize)>>,
}

impl FrontTrace {
    fn start() -> FrontTrace {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let reader = std::thread::spawn(move || {
            let begun = Instant::now();
            let mut seen: Vec<(Duration, isize)> = Vec::new();
            loop {
                let now = foreground().0 as isize;
                if seen.last().map(|(_, h)| *h) != Some(now) {
                    seen.push((begun.elapsed(), now));
                }
                if flag.load(Ordering::SeqCst) {
                    return seen;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        FrontTrace { stop, reader }
    }

    /// Stops reading; the windows that were in front, in order.
    fn finish(self) -> Vec<(Duration, isize)> {
        self.stop.store(true, Ordering::SeqCst);
        self.reader.join().expect("the foreground reader")
    }
}

/// `what` ran between the person's foreground window `expected` and the
/// windows `seen` ([`FrontTrace`]): says which were in front, and fails if a
/// window this test started was ever one of them ([`foreground_moved`]).
fn check_trace(what: &str, expected: HWND, seen: &[(Duration, isize)]) {
    let list: Vec<String> = seen
        .iter()
        .map(|(at, h)| {
            let h = probe::hwnd(*h);
            let who = if h == expected { "the one before".to_string() } else { describe(h) };
            format!("{:?} {who}", at.as_millis())
        })
        .collect();
    eprintln!("{what}: the foreground window, by ms from the start: {list:?}");
    for (_, h) in seen {
        let h = probe::hwnd(*h);
        if h != expected {
            foreground_moved(what, expected, h);
        }
    }
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    // SAFETY: a valid out pointer.
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

fn rect_of(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: a valid out pointer; physical pixels (win::init made this process per-monitor aware).
    unsafe { GetWindowRect(h, &mut r) }.expect("window rect");
    r
}

/// A point inside a window, `fx` and `fy` of the way across and down.
fn inside(h: HWND, fx: f64, fy: f64) -> POINT {
    let r = rect_of(h);
    POINT {
        x: r.left + ((r.right - r.left) as f64 * fx) as i32,
        y: r.top + ((r.bottom - r.top) as f64 * fy) as i32,
    }
}

fn center(h: HWND) -> POINT {
    inside(h, 0.5, 0.5)
}

fn window_at(p: POINT) -> HWND {
    // SAFETY: a plain query.
    unsafe { WindowFromPoint(p) }
}

fn root(h: HWND) -> HWND {
    // SAFETY: a plain query.
    unsafe { GetAncestor(h, GA_ROOT) }
}

fn send(h: HWND, msg: u32, wparam: usize, lparam: isize) -> usize {
    let mut result = 0usize;
    // SAFETY: a message to the fixture's own control (this test started it); times out if it hangs.
    unsafe {
        SendMessageTimeoutW(
            h,
            msg,
            WPARAM(wparam),
            LPARAM(lparam),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        );
    }
    result
}

/// A control's text as the fixture holds it (WM_GETTEXT, which Windows
/// carries across processes).
fn text_of(h: HWND) -> String {
    let mut buf = vec![0u16; 1024];
    let n = send(h, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize);
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// `h` is somewhere below `upper` in the z-order.
fn below(upper: HWND, h: HWND) -> bool {
    let mut next = upper;
    for _ in 0..10_000 {
        // SAFETY: a plain query.
        next = match unsafe { GetWindow(next, GW_HWNDNEXT) } {
            Ok(n) if !n.0.is_null() => n,
            _ => return false,
        };
        if next == h {
            return true;
        }
    }
    false
}

fn virtual_screen() -> [i32; 4] {
    // SAFETY: plain reads.
    unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ]
    }
}

/// A frame of the whole virtual screen, one pixel per physical pixel, as
/// the session maps a line's frame pixels to global points.
fn mapping() -> Mapping {
    let [x, y, w, h] = virtual_screen();
    Mapping {
        region: [x as f64, y as f64, w as f64, h as f64],
        frame: [w as u32, h as u32],
    }
}

/// A screen point in that frame's pixels, for a line.
fn px(p: POINT) -> String {
    let [x, y, _, _] = virtual_screen();
    format!("{} {}", p.x - x, p.y - y)
}

/// The real backends for a Background session bound to `target`, and lines
/// run the way the session runs them (core `session.rs`): parsed, planned
/// against the frame mapping, posted with Mode::Background and the target;
/// `release all` is `release_all`; a failed post lets go of what is held.
struct Bg {
    b: Backends,
    target: TargetBinding,
}

impl Bg {
    fn new(target: TargetBinding) -> Bg {
        Bg {
            b: win::backends(Some(target), true).expect("backends"),
            target,
        }
    }

    /// One line. The real pointer must not go to the line's point: the
    /// person may move it meanwhile, but never there (and SkyNet never
    /// moves it at all in Background).
    fn run(&mut self, line: &str) -> Result<&'static str, String> {
        let parsed = lines::parse(line).map_err(|e| format!("bad_command: {e}"))?;
        if matches!(&parsed, Line::Release { key } if key == "all") {
            return self.b.input.release_all().map(|_| "hid-events");
        }
        let map = mapping();
        let point = parsed.point().map(|(x, y)| map.to_global(x, y).unwrap());
        let events = plan::plan(&parsed, &map)?;
        let before = cursor();
        let result = match self.b.input.post(&events, Mode::Background, Some(self.target)) {
            Ok(via) => Ok(via),
            Err(e) => {
                let _ = self.b.input.let_go();
                Err(e)
            }
        };
        let after = cursor();
        if let Some((x, y)) = point
            && (after.x, after.y) != (before.x, before.y)
        {
            assert_ne!(
                (after.x, after.y),
                (x.floor() as i32, y.floor() as i32),
                "{line}: the real pointer went to the line's point"
            );
        }
        result
    }

    fn ok(&mut self, line: &str) {
        let via = self.run(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        assert_eq!(via, "pid-events", "{line}");
    }
}

/// The person's foreground window before SkyNet acts (the pointer is
/// checked line by line, [`Bg::run`]: the person may be moving it).
struct Watch {
    front: HWND,
    cursor: POINT,
    clicks: usize,
}

impl Watch {
    /// The state to keep. The foreground window must be the person's (or
    /// the helper), never one of the fixtures: they give it back at launch.
    fn now(fixtures: &[&Fixture]) -> Watch {
        let front = foreground();
        for fx in fixtures {
            assert_ne!(
                probe::pid_of(front),
                fx.pid,
                "setup: a fixture is the foreground window already: {}",
                describe(front)
            );
        }
        Watch {
            front,
            cursor: cursor(),
            clicks: HELPER_CLICKS.load(Ordering::SeqCst),
        }
    }

    /// Nothing the person sees moved: the same foreground window (never one
    /// of the fixtures), no click on the helper. A foreground window that
    /// changed fails only when the new one is something this test started
    /// ([`foreground_moved`]); another program's is only reported, as the
    /// pointer is when it moved (the person's hand, or a bug: [`Bg::run`]
    /// tells which).
    fn check(&self, fixtures: &[&Fixture], what: &str) {
        let front = foreground();
        if front != self.front {
            foreground_moved(what, self.front, front);
        }
        for fx in fixtures {
            assert_ne!(
                probe::pid_of(front),
                fx.pid,
                "{what}: the fixture is the foreground window: {}",
                describe(front)
            );
        }
        let now = cursor();
        if (now.x, now.y) != (self.cursor.x, self.cursor.y) {
            eprintln!("{what}: the pointer moved (by hand: never to a point SkyNet clicked)");
        }
        assert_eq!(
            HELPER_CLICKS.load(Ordering::SeqCst),
            self.clicks,
            "{what}: a click reached the helper window"
        );
    }
}

/// Click the Name field, type, click the button: what the planner does by
/// coordinates in Background. The fixture must report the press with the text.
fn fill_and_press(bg: &mut Bg, fx: &mut Fixture, text: &str) {
    let field = center(fx.item(NAME_ID));
    let button = center(fx.item(BUTTON_ID));
    bg.ok(&format!("click {}", px(field)));
    bg.ok(&format!("type \"{text}\""));
    bg.ok(&format!("click {}", px(button)));
    let want = format!("pressed name={text}");
    fx.wait(&want, |l| l == want);
    assert_eq!(text_of(fx.item(NAME_ID)), text);
    assert!(bg.b.input.held().is_empty(), "nothing held: {:?}", bg.b.input.held());
}

/// Away from the screen centre and from the fixture (at 120,120, 440x200).
const HELPER_ASIDE: [i32; 4] = [640, 120, 220, 120];

/// 1. Uncovered, not foreground.
#[test]
fn uncovered_fixture_takes_click_type_and_press_without_focus_or_pointer() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    for id in [NAME_ID, BUTTON_ID] {
        let at = window_at(center(fx.item(id)));
        assert_eq!(
            root(at),
            fx.hwnd,
            "the fixture is uncovered at control {id}: {} of pid {} is there; foreground {} of pid {}",
            probe::class_name(root(at)),
            probe::pid_of(at),
            probe::class_name(foreground()),
            probe::pid_of(foreground()),
        );
    }
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    fill_and_press(&mut bg, &mut fx, "hello background");
    watch.check(&[&fx], "uncovered");
}

/// 2. Covered by another window.
#[test]
fn covered_fixture_takes_input_and_a_point_off_it_is_refused() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut fx = Fixture::start(&["--report"]);
    let r = rect_of(fx.hwnd);
    // Over the whole fixture and 120 pixels to its right.
    let helper = Helper::new([r.left, r.top, r.right - r.left + 120, r.bottom - r.top]);
    helper.front();
    for id in [NAME_ID, BUTTON_ID] {
        assert_eq!(
            window_at(center(fx.item(id))),
            helper.hwnd,
            "the helper covers control {id}"
        );
    }
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    fill_and_press(&mut bg, &mut fx, "under cover");

    // On the helper, outside every window of the fixture: refused, nothing posted.
    let off = POINT {
        x: r.right + 60,
        y: (r.top + r.bottom) / 2,
    };
    assert_eq!(window_at(off), helper.hwnd);
    let e = bg.run(&format!("click {}", px(off))).unwrap_err();
    assert!(e.contains("off_target_window"), "{e}");
    assert!(bg.b.input.held().is_empty());
    let e = bg.run(&format!("double {}", px(off))).unwrap_err();
    assert!(e.contains("off_target_window"), "{e}");
    let late = fx.drain(200);
    assert!(late.is_empty(), "the fixture got something: {late:?}");
    assert_eq!(text_of(fx.item(NAME_ID)), "under cover");
    watch.check(&[&fx], "covered");
}

fn minimize(fx: &Fixture) {
    // SAFETY: the fixture's own window; minimized without activating anything.
    unsafe {
        let _ = ShowWindow(fx.hwnd, SW_SHOWMINNOACTIVE);
    }
    pump(400);
    // SAFETY: a plain query.
    assert!(unsafe { IsIconic(fx.hwnd) }.as_bool(), "minimized");
}

/// Minimize, bind as the app does, restore as Background does: shown, not
/// activated, under the helper; then the sequence works.
fn minimized_round(mut fx: Fixture, helper: &Helper, maximized: bool, text: &str) {
    minimize(&fx);
    assert_eq!(bind(fx.pid).unwrap(), fx.target, "a minimized app is still found");
    let watch = Watch::now(&[&fx]);
    // The foreground window is read every 2 ms through the restore and the
    // half second after it: no window of this test's (the fixture, the
    // helper) may be in front, not even for a moment.
    let trace = FrontTrace::start();
    assert!(win::restore_target(fx.target), "restore_target shows the window");
    pump(500);
    check_trace("restore_target", watch.front, &trace.finish());
    // SAFETY: plain queries.
    let (iconic, zoomed) = unsafe { (IsIconic(fx.hwnd).as_bool(), IsZoomed(fx.hwnd).as_bool()) };
    assert!(!iconic, "restored");
    assert_eq!(zoomed, maximized, "comes back as it was before it was minimized");
    watch.check(&[&fx], "restore_target");
    assert!(below(helper.hwnd, fx.hwnd), "the restored fixture is below the helper");
    assert!(
        !win::restore_target(fx.target),
        "nothing to restore while a window is on screen"
    );
    let mut bg = Bg::new(fx.target);
    fill_and_press(&mut bg, &mut fx, text);
    watch.check(&[&fx], "after restore");
}

/// 3a. Minimized.
#[test]
fn a_minimized_fixture_is_restored_without_focus_and_takes_input() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let fx = Fixture::start(&["--report"]);
    helper.front();
    minimized_round(fx, &helper, false, "was minimized");
}

/// 3b. Maximized, then minimized.
#[test]
fn a_maximized_then_minimized_fixture_comes_back_maximized_without_focus() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let fx = Fixture::start(&["--report", "--maximized"]);
    // SAFETY: a plain query.
    assert!(unsafe { IsZoomed(fx.hwnd) }.as_bool(), "started maximized");
    helper.front();
    minimized_round(fx, &helper, true, "was maximized");
}

/// 3c. The fixture has had no foreground rights for a while when it is
/// minimized and restored.
#[test]
fn a_fixture_minimized_long_after_launch_is_restored_without_focus() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let fx = Fixture::start(&["--report"]);
    let held_front = helper.front();
    pump(3000);
    if held_front && foreground() != helper.hwnd {
        // Not an assertion: the person may have gone to another window
        // meanwhile. Fails only when it is a window this test started.
        foreground_moved("the 3 s wait after launch", helper.hwnd, foreground());
    }
    minimized_round(fx, &helper, false, "later");
}

/// 4. Plain keys work; modifier chords are refused and post nothing.
#[test]
fn plain_keys_reach_the_field_and_modifier_chords_are_refused() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost", "--multiline"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    let field = fx.item(NAME_ID);
    bg.ok(&format!("click {}", px(center(field))));
    bg.ok("type \"abc\"");
    fx.wait("abc", |l| l == "changed name=abc");
    bg.ok("press backspace");
    fx.wait("ab", |l| l == "changed name=ab");
    assert_eq!(text_of(field), "ab");
    bg.ok("press return");
    fx.wait("a line break", |l| l == "changed name=ab\\r\\n");
    bg.ok("type \"x\"");
    bg.ok("press tab");
    fx.wait("a tab", |l| l == "changed name=ab\\r\\nx\\t");
    assert_eq!(text_of(field), "ab\r\nx\t");

    for chord in ["press ctrl+a", "press shift+tab", "hold ctrl", "press alt+f4"] {
        assert_eq!(bg.run(chord).unwrap_err(), MODIFIERS_REFUSED, "{chord}");
    }
    let late = fx.drain(300);
    assert!(late.is_empty(), "a refused chord reached the fixture: {late:?}");
    assert_eq!(text_of(field), "ab\r\nx\t", "nothing selected or replaced");
    assert!(bg.b.input.held().is_empty());
    watch.check(&[&fx], "keys");
}

/// 4b. Alt's messages (WM_SYSKEYDOWN, WM_SYSCHAR) are Alt accelerators, not
/// text: neither puts a character in an edit control, the password field
/// included. Background never posts them (it refuses Alt), and
/// `secure::enters` counts them as typing all the same.
#[test]
fn alt_messages_put_no_text_in_a_field() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    const WM_SYSKEYDOWN: u32 = 0x0104;
    const WM_SYSKEYUP: u32 = 0x0105;
    const WM_SYSCHAR: u32 = 0x0106;
    /// lParam of a message with Alt held: the context code (bit 29), repeat 1.
    const ALT: isize = 0x2000_0001;
    let (name, password) = (fx.item(NAME_ID), fx.item(PASSWORD_ID));
    for field in [name, password] {
        for (msg, wparam) in [
            (WM_SYSKEYDOWN, 'X' as usize),
            (WM_SYSCHAR, 'x' as usize),
            (WM_SYSCHAR, 'é' as usize),
            (WM_SYSKEYUP, 'X' as usize),
        ] {
            send(field, msg, wparam, ALT);
        }
    }
    let late = fx.drain(400);
    assert!(!late.iter().any(|l| l.starts_with("changed ")), "an Alt message changed a field: {late:?}");
    assert_eq!(text_of(name), "", "the Name field took a character from an Alt message");
}

/// 5. A double click is a double click; a held button is let go of.
#[test]
fn double_click_selects_a_word_and_held_buttons_are_let_go() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    let field = fx.item(NAME_ID);
    bg.ok(&format!("click {}", px(center(field))));
    bg.ok("type \"hello world\"");
    fx.wait("the text", |l| l == "changed name=hello world");
    let sel = send(field, EM_GETSEL, 0, 0);
    assert_eq!((sel & 0xFFFF, sel >> 16), (11, 11), "the caret after the text");
    // On the first word: the edit selects it (a real WM_LBUTTONDBLCLK).
    let r = rect_of(field);
    let word = POINT {
        x: r.left + 12,
        y: (r.top + r.bottom) / 2,
    };
    bg.ok(&format!("double {}", px(word)));
    pump(200);
    let sel = send(field, EM_GETSEL, 0, 0);
    let (start, end) = (sel & 0xFFFF, sel >> 16);
    assert!(start == 0 && (5..=6).contains(&end), "the first word is selected: {start}..{end}");

    // On the fixture's own window (its class takes double clicks).
    let blank = inside(fx.hwnd, 0.06, 0.70);
    let blank2 = inside(fx.hwnd, 0.15, 0.85);
    assert_eq!(window_at(blank), fx.hwnd, "a blank part of the fixture");
    assert_eq!(window_at(blank2), fx.hwnd, "a blank part of the fixture");
    fx.drain(50);
    let from = fx.seen.len();
    bg.ok(&format!("double {}", px(blank)));
    let clicks = fx.wait_n(from, 4, "the double click", |l| {
        l.starts_with("mouse ") && !l.starts_with("mouse drag")
    });
    let kinds: Vec<&str> = clicks.iter().map(|l| l.split(' ').nth(1).unwrap()).collect();
    assert_eq!(kinds, ["down", "up", "dblclk", "up"]);

    // hold, move, release all: up where the pointer is, nothing left held.
    bg.ok(&format!("move {}", px(blank)));
    bg.ok("hold mouse left");
    let down = fx.wait("the press", |l| l.starts_with("mouse down"));
    assert_eq!(bg.b.input.held(), ["mouse_left"]);
    bg.ok(&format!("move {}", px(blank2)));
    fx.wait("a drag", |l| l.starts_with("mouse drag"));
    fx.drain(300);
    let to = fx.seen.iter().rev().find(|l| l.starts_with("mouse drag")).unwrap().clone();
    bg.run("release all").expect("release all");
    let up = fx.wait("the release", |l| l.starts_with("mouse up"));
    assert_eq!(up["mouse up".len()..], to["mouse drag".len()..], "released where it was dragged to");
    assert!(bg.b.input.held().is_empty());

    // hold, move, a stop (let_go): back to where it went down, then up.
    bg.ok(&format!("move {}", px(blank)));
    bg.ok("hold mouse left");
    fx.wait("the press", |l| l.starts_with("mouse down"));
    bg.ok(&format!("move {}", px(blank2)));
    fx.wait("a drag", |l| l.starts_with("mouse drag"));
    assert_eq!(bg.b.input.let_go().unwrap(), ["mouse_left"]);
    let up = fx.wait("the release", |l| l.starts_with("mouse up"));
    assert_eq!(up["mouse up".len()..], down["mouse down".len()..], "let go where it went down");
    assert!(bg.b.input.held().is_empty());
    assert!(bg.b.input.release_all().unwrap().is_empty(), "nothing left to release");
    let late = fx.drain(200);
    assert!(
        !late.iter().any(|l| l.starts_with("mouse up") || l.starts_with("mouse down")),
        "{late:?}"
    );
    watch.check(&[&fx], "mouse");
}

/// 5b. `hold KEY` is told as held, and a stop, `release all` and a line for
/// another app let go of it: the app gets the key up.
#[test]
fn a_held_key_comes_up_when_it_is_let_go_of() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report-input", "--topmost", "--no-password"]);
    helper.front();
    assert_no_control_has_the_focus(&fx);
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    let up_after = |bg: &mut Bg, fx: &mut Fixture, what: &str, let_go: &dyn Fn(&mut Bg)| {
        bg.ok("hold w");
        fx.wait("the key down", |l| l == "key down 87");
        assert_eq!(bg.b.input.held(), ["w"], "{what}");
        assert!(!fx.drain(200).iter().any(|l| l.starts_with("key up")), "{what}: it stays down");
        let_go(bg);
        fx.wait("the key up", |l| l == "key up 87");
        assert!(bg.b.input.held().is_empty(), "{what}");
    };
    // Stop, Esc twice, a takeover and a failed line all come to `let_go`.
    up_after(&mut bg, &mut fx, "stop", &|bg| assert_eq!(bg.b.input.let_go().unwrap(), ["w"]));
    up_after(&mut bg, &mut fx, "release all", &|bg| assert!(bg.run("release all").is_ok()));
    up_after(&mut bg, &mut fx, "release w", &|bg| bg.ok("release w"));
    up_after(&mut bg, &mut fx, "a line that fails", &|bg| assert_eq!(bg.run("press ctrl+a").unwrap_err(), MODIFIERS_REFUSED));
    let late = fx.drain(200);
    assert!(late.is_empty(), "one key up each: {late:?}");
    watch.check(&[&fx], "held key");
}

/// 5c. The window closes on the Tab in the middle of a line: the line says
/// that a part of it went out. One that finds no window says nothing did.
#[test]
fn a_line_whose_window_closes_part_way_says_so() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report-input", "--topmost", "--no-password", "--close-on-tab"]);
    helper.front();
    assert_no_control_has_the_focus(&fx);
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    let e = bg.run("type \"a\\tb\"").unwrap_err();
    assert!(e.starts_with("input: post: only part of the line reached the app: "), "{e}");
    fx.wait("the close", |l| l == "closed by a tab");
    for line in ["type \"b\"", "press return"] {
        assert_eq!(bg.run(line).unwrap_err(), OFF_TARGET_UNSENT, "{line}");
    }
    watch.check(&[&fx], "a window that closes");
}

/// 5d. A scroll of 100 notches arrives whole, and a stop part way ends it
/// there. Prints what a notch costs.
#[test]
fn a_long_scroll_arrives_and_ends_at_a_stop() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report-input", "--topmost"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    let blank = px(inside(fx.hwnd, 0.06, 0.70));
    let stop = StopFlag::default();
    bg.b.input.watch_stop(stop.clone());
    let notches = |fx: &Fixture, from: usize| fx.seen[from..].iter().filter(|l| *l == "wheel -120").count();

    let begun = Instant::now();
    bg.ok(&format!("scroll {blank} 0 12000"));
    let whole = begun.elapsed();
    fx.wait_n(0, 100, "100 notches", |l| l == "wheel -120");
    // A line of one notch looks for the window twice: for the move and for the notch.
    let begun = Instant::now();
    (0..20).for_each(|_| bg.ok(&format!("scroll {blank} 0 120")));
    let look = begun.elapsed() / 40;
    eprintln!(
        "100 notches took {whole:?}; one search for the window under a point {look:?}, so with one for each notch, as \
         before, {:?}",
        look * 101
    );
    fx.drain(300);
    assert_eq!(notches(&fx, 0), 120);

    let from = fx.seen.len();
    let raise = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            stop.raise();
        })
    };
    let r = bg.run(&format!("scroll {blank} 0 12000"));
    raise.join().unwrap();
    assert_eq!(r, Err(STOPPED_BY_USER.into()));
    fx.drain(500);
    let got = notches(&fx, from);
    eprintln!("stopped after 50 ms: {got} notches arrived");
    assert!((1..100).contains(&got), "{got}");
    watch.check(&[&fx], "scroll");
}

/// The fixture's children in z-order, topmost first.
fn children(h: HWND) -> Vec<HWND> {
    let mut out = Vec::new();
    // SAFETY: plain queries.
    let mut c = unsafe { GetWindow(h, GW_CHILD) }.unwrap_or_default();
    while !c.0.is_null() && out.len() < 64 {
        out.push(c);
        c = unsafe { GetWindow(c, GW_HWNDNEXT) }.unwrap_or_default();
    }
    out
}

/// 6. A radio button inside a group box, uncovered and covered.
#[test]
fn a_radio_button_inside_a_group_box_is_checked_uncovered_and_covered() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost", "--group"]);
    let (group, a, b) = (fx.item(GROUP_ID), fx.item(RADIO_A_ID), fx.item(RADIO_B_ID));
    let order = children(fx.hwnd);
    let pos = |h: HWND| order.iter().position(|c| *c == h).unwrap();
    assert!(
        pos(group) < pos(a) && pos(group) < pos(b),
        "the group box is above its radio buttons (the hard case)"
    );
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    assert_eq!((send(a, BM_GETCHECK, 0, 0), send(b, BM_GETCHECK, 0, 0)), (0, 0));

    // Uncovered.
    bg.ok(&format!("click {}", px(center(a))));
    fx.wait("radio a", |l| l == "clicked radio=a");
    assert_eq!((send(a, BM_GETCHECK, 0, 0), send(b, BM_GETCHECK, 0, 0)), (1, 0));
    watch.check(&[&fx], "group box, uncovered");

    // Covered by the helper.
    let r = rect_of(fx.hwnd);
    let cover = Helper::new([r.left, r.top, r.right - r.left, r.bottom - r.top]);
    cover.front();
    assert_eq!(window_at(center(b)), cover.hwnd, "the helper covers the radio button");
    let watch = Watch::now(&[&fx]);
    bg.ok(&format!("click {}", px(center(b))));
    fx.wait("radio b", |l| l == "clicked radio=b");
    assert_eq!((send(a, BM_GETCHECK, 0, 0), send(b, BM_GETCHECK, 0, 0)), (0, 1));
    watch.check(&[&fx], "group box, covered");
    drop(helper);
}

fn walk<'a>(nodes: &'a [AxNode], out: &mut Vec<&'a AxNode>) {
    for n in nodes {
        out.push(n);
        walk(&n.children, out);
    }
}

/// 7. The password field: never read, never listed, never acted on by element.
#[test]
fn the_password_field_is_never_read_listed_or_acted_on() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    let m = mapping();
    let tree = bg.b.ax.tree(fx.target, m.region, m.frame).expect("tree");
    let mut all = Vec::new();
    walk(&tree, &mut all);
    let secure: Vec<&&AxNode> = all.iter().filter(|n| n.secure).collect();
    assert_eq!(secure.len(), 1, "one password field: {tree:#?}");
    let pw = secure[0];
    assert_eq!(pw.value, None, "its value is never read");
    assert!(pw.children.is_empty(), "nothing under it is read");
    for n in &all {
        for v in [&n.value, &n.title, &n.label, &n.placeholder, &n.id].into_iter().flatten() {
            assert!(!v.contains(SECRET), "the secret was read: {n:?}");
        }
    }
    let (table, _) = privacy::element_table(&tree, fx.target, m.frame);
    let fields: Vec<&AxElement> = table.iter().filter(|e| e.role == "field").collect();
    assert_eq!(fields.len(), 1, "only the Name field is listed: {table:?}");
    assert!(
        !table.iter().any(|e| [e.x, e.y, e.w, e.h] == pw.rect),
        "the password field has no number: {table:?}"
    );

    // An element line aimed at it anyway (a made-up entry with its role and
    // place): refused before anything is read or written.
    let aimed = AxElement {
        role: pw.role.clone(),
        title: pw.title.clone(),
        label: pw.label.clone(),
        id: pw.id.clone(),
        x: pw.rect[0],
        y: pw.rect[1],
        w: pw.rect[2],
        h: pw.rect[3],
        ..Default::default()
    };
    for action in [AxAction::Insert("typed".into()), AxAction::Press, AxAction::Focus] {
        let e = bg.b.ax.act(fx.target, &aimed, &action).unwrap_err();
        assert_eq!(e, "stale_target", "{action:?}");
    }
    let late = fx.drain(300);
    assert!(late.is_empty(), "the refused actions reached the fixture: {late:?}");
    watch.check(&[&fx], "password");
    // The Name field, by its number, still takes text (the path is live),
    // and the fixture stays where it is.
    assert_eq!(
        bg.b.ax.act(fx.target, fields[0], &AxAction::Insert("by element".into())).unwrap(),
        "edit-message"
    );
    fx.wait("the Name field's text", |l| l == "changed name=by element");
    fx.drain(300);
    watch.check(&[&fx], "type #N");
    assert!(
        !fx.seen.iter().any(|l| l == "changed password"),
        "the password field changed: {:?}",
        fx.seen
    );
}

/// `type #N "text"` into the Name field of a fixture in the background; the
/// person's window stays in front, whatever comes of it.
fn type_by_number(fx: &mut Fixture, texts: &[&str]) -> Vec<Result<&'static str, String>> {
    let helper = Helper::new(HELPER_ASIDE);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[fx]);
    let m = mapping();
    let mut typed = Vec::new();
    for text in texts {
        let tree = bg.b.ax.tree(fx.target, m.region, m.frame).expect("tree");
        let (table, _) = privacy::element_table(&tree, fx.target, m.frame);
        let field = table.iter().find(|e| e.role == "field").expect("the Name field is listed");
        // Also a window that is in front for a moment only.
        let trace = FrontTrace::start();
        typed.push(bg.b.ax.act(fx.target, field, &AxAction::Insert(text.to_string())));
        fx.drain(300);
        check_trace("type #N", watch.front, &trace.finish());
        watch.check(&[fx], "type #N");
    }
    typed
}

/// 7a. `type #N` adds at the end, keeps line breaks, and leaves the
/// foreground alone each time.
#[test]
fn typing_by_number_leaves_the_front_window_where_it_is() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut fx = Fixture::start(&["--report", "--topmost", "--multiline"]);
    let typed = type_by_number(&mut fx, &["one", " two\nthree", "\u{1F600}"]);
    assert_eq!(typed, [const { Ok("edit-message") }; 3]);
    assert_eq!(text_of(fx.item(NAME_ID)), "one two\r\nthree\u{1F600}");
}

/// The app moves its own focus when the text changes, which activates its window.
#[test]
fn an_app_that_moves_its_focus_when_typed_into_by_number_stays_behind() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut fx = Fixture::start(&["--report", "--topmost", "--focus-on-change"]);
    let typed = type_by_number(&mut fx, &["one", " two"]);
    assert_eq!(typed, [const { Ok("edit-message") }; 2]);
    assert_eq!(text_of(fx.item(NAME_ID)), "one two");
}

#[test]
fn a_field_that_takes_only_part_of_the_text_says_so() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut fx = Fixture::start(&["--report", "--topmost", "--limit=5"]);
    let typed = type_by_number(&mut fx, &["abcdefgh"]);
    assert_eq!(typed, [Err("uia: act: the field took only 5 of 8 characters: it is full".to_string())]);
    assert_eq!(text_of(fx.item(NAME_ID)), "abcde");
}

#[test]
fn a_read_only_field_is_refused_by_number() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut fx = Fixture::start(&["--report", "--topmost", "--read-only"]);
    let typed = type_by_number(&mut fx, &["x"]);
    assert_eq!(typed, [Err("bad_command: the field is read-only".to_string())]);
    assert_eq!(text_of(fx.item(NAME_ID)), "");
}

/// 7b. The password field clicked by its position (it has no number): the
/// click goes through, but keys and text after it are refused before
/// anything is posted, with the secure-field error, unless the user
/// confirmed that line for it. The Name field still takes typing.
#[test]
fn keys_into_the_password_field_clicked_by_position_need_the_users_yes() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    let pw = center(fx.item(PASSWORD_ID));
    // Clicking (focusing) it stays allowed.
    bg.ok(&format!("click {}", px(pw)));
    for line in ["type \"pw-test\"", "press a", "press delete", "press return"] {
        assert_eq!(
            bg.run(line),
            Err(skynet_client_core::safety::SECURE_FIELD_KEYS.to_string()),
            "{line}"
        );
    }
    let late = fx.drain(400);
    assert!(
        !fx.seen.iter().any(|l| l == "changed password"),
        "keys reached the password field: {late:?}"
    );
    watch.check(&[&fx], "password by position");

    // The Name field, clicked by its position, still types (no confirmation).
    fill_and_press(&mut bg, &mut fx, "after the password");
    assert!(!fx.seen.iter().any(|l| l == "changed password"), "{:?}", fx.seen);

    // A line the user confirmed for it (the brain's `secure_ok`) goes through.
    bg.ok(&format!("click {}", px(pw)));
    bg.b.input.confirm_secure_entry(true);
    let typed = bg.run("type \"pw\"");
    bg.b.input.confirm_secure_entry(false);
    assert_eq!(typed, Ok("pid-events"));
    fx.wait("the password field's change", |l| l == "changed password");
    // And the next line is not confirmed again by that yes.
    assert_eq!(
        bg.run("type \"more\""),
        Err(skynet_client_core::safety::SECURE_FIELD_KEYS.to_string())
    );
    watch.check(&[&fx], "password confirmed");
}

/// 7h. One typed line whose Tab moves the focus to the password field, as
/// in a login form (`type "user\tpassword"`): the user name goes in, and
/// the floor, checked again after the Tab, stops the line before the
/// password with how much went out (5: "user" and the Tab). The rest, sent
/// again as its own line and confirmed, lands in the password field.
#[test]
fn a_tab_in_typed_text_that_reaches_the_password_field_stops_the_line_there() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost", "--dialog-keys"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    bg.ok(&format!("click {}", px(center(fx.item(NAME_ID)))));
    assert_eq!(bg.run("type \"user\\tpassword\""), secure_refusal());
    assert_eq!(bg.b.input.take_typed(), Some(5), "\"user\" and the Tab went out first");
    fx.wait("the user name", |l| l == "changed name=user");
    fx.drain(300);
    assert_eq!(text_of(fx.item(NAME_ID)), "user", "nothing after the Tab went to the Name field");
    assert!(!fx.seen.iter().any(|l| l == "changed password"), "the password went out: {:?}", fx.seen);
    // What the brain is told about the focus now: a password field.
    assert_eq!(
        bg.b.input.focus_kind(Mode::Background, Some(fx.target)),
        skynet_client_core::protocol::FocusKind::Password
    );
    // The remainder, confirmed for the password field.
    bg.b.input.confirm_secure_entry(true);
    let typed = bg.run("type \"password\"");
    bg.b.input.confirm_secure_entry(false);
    assert_eq!(typed, Ok("pid-events"));
    assert_eq!(bg.b.input.take_typed(), None);
    fx.wait("the password field's change", |l| l == "changed password");
    assert_eq!(text_of(fx.item(NAME_ID)), "user");
    watch.check(&[&fx], "tab into the password field");
}

/// 7i. A line confirmed for a password field is never typed where the focus
/// is now a plain field (it moved during the pill): refused, nothing posted.
#[test]
fn a_line_confirmed_for_a_password_field_is_refused_at_a_plain_field() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    bg.ok(&format!("click {}", px(center(fx.item(NAME_ID)))));
    assert_eq!(
        bg.b.input.focus_kind(Mode::Background, Some(fx.target)),
        skynet_client_core::protocol::FocusKind::Plain
    );
    bg.b.input.confirm_secure_entry(true);
    let typed = bg.run("type \"pw-test\"");
    bg.b.input.confirm_secure_entry(false);
    assert_eq!(typed, Err(skynet_client_core::safety::NOT_SECURE_FIELD.to_string()));
    assert_eq!(bg.b.input.take_typed(), Some(0));
    let late = fx.drain(400);
    assert!(!late.iter().any(|l| l.starts_with("changed ")), "a field changed: {late:?}");
    assert_eq!(text_of(fx.item(NAME_ID)), "");
    // Unconfirmed, the same line types there as ever.
    fill_and_press(&mut bg, &mut fx, "plain");
    watch.check(&[&fx], "confirmed line at a plain field");
}

/// The error a line gets for keys into a password field nobody confirmed.
fn secure_refusal() -> Result<&'static str, String> {
    Err(skynet_client_core::safety::SECURE_FIELD_KEYS.to_string())
}

/// The error a line gets for keys where it could not be checked whether
/// they reach a password field (and nobody confirmed the line).
fn unchecked() -> Result<&'static str, String> {
    Err(skynet_client_core::safety::SECURE_FIELD_UNCHECKED.to_string())
}

/// The fixture's thread focus, caret and active windows now (plain reads of
/// its input state): a window that is not in front has none of them, so which
/// control keys would reach is not told by the window system.
fn thread_focus(fx: &Fixture) -> [HWND; 3] {
    // SAFETY: plain reads of the state of the fixture's own thread.
    unsafe {
        let thread = GetWindowThreadProcessId(fx.hwnd, None);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let _ = GetGUIThreadInfo(thread, &mut gui);
        [gui.hwndFocus, gui.hwndCaret, gui.hwndActive]
    }
}

/// The premise of the unknown-focus tests: no control of the fixture has the
/// focus (the window itself, or nothing, may be reported).
fn assert_no_control_has_the_focus(fx: &Fixture) {
    let focus = thread_focus(fx);
    let named: Vec<(isize, String)> = focus.iter().map(|h| (h.0 as isize, probe::class_name(*h))).collect();
    eprintln!("the fixture's focus, caret and active windows: {named:?}");
    assert!(
        focus.iter().all(|h| h.0.is_null() || *h == fx.hwnd),
        "a control of the fixture has the focus: {named:?}"
    );
}

/// 7c. The focused element is not known (nothing was clicked in the fixture,
/// which is not in front, so its window has no focused control) and the
/// window holds a password field: keys and text are refused, with the
/// "could not check" error of the same family, until the user confirms the
/// line; a classic edit still says for itself.
#[test]
fn keys_where_the_focused_element_is_unknown_are_refused_in_a_window_with_a_password_field() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    assert_no_control_has_the_focus(&fx);
    // Every line that types, to the window (a non-edit receiver).
    for line in ["type \"pw-test\"", "type \"é\"", "press a", "hold a", "press delete", "press return"] {
        assert_eq!(bg.run(line), unchecked(), "{line}");
        assert_eq!(bg.b.input.take_typed(), Some(0), "{line}: nothing went out");
    }
    // The same answer the brain gets when it asks before such a line.
    assert_eq!(
        bg.b.input.focus_kind(Mode::Background, Some(fx.target)),
        skynet_client_core::protocol::FocusKind::Unknown
    );
    assert!(bg.b.input.held().is_empty());
    assert!(fx.drain(400).is_empty(), "keys reached the fixture: {:?}", fx.seen);
    watch.check(&[&fx], "unknown focus, refused");

    // A click on a label (it takes no focus): the keys would go to the label,
    // a child of the window that holds the password field. Refused as well.
    bg.ok(&format!("click {}", px(center(fx.item(LABEL_ID)))));
    assert_no_control_has_the_focus(&fx);
    assert_eq!(bg.run("type \"pw-test\""), unchecked(), "after a click on a label");

    // The user's yes, for that line only (what it types goes nowhere: the
    // label takes no text).
    bg.b.input.confirm_secure_entry(true);
    let typed = bg.run("type \"yes\"");
    bg.b.input.confirm_secure_entry(false);
    assert_eq!(typed, Ok("pid-events"));
    assert_eq!(bg.run("type \"again\""), unchecked(), "that yes was for one line");
    let late = fx.drain(300);
    assert!(
        !late.iter().any(|l| l.starts_with("changed ")),
        "a field changed: {late:?}"
    );

    // A classic edit says for itself: the Name field takes text as before.
    fill_and_press(&mut bg, &mut fx, "after the password field");
    assert!(!fx.seen.iter().any(|l| l == "changed password"), "{:?}", fx.seen);
    watch.check(&[&fx], "unknown focus");
}

/// 7d. The same with no password field in the window at all: not asked.
/// (Also: how the bindings answer a search that found nothing, and a search
/// that failed, on a real UI Automation: what `secure` relies on.)
#[test]
fn keys_where_the_focused_element_is_unknown_are_typed_in_a_window_without_a_password_field() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost", "--no-password"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    assert_no_control_has_the_focus(&fx);
    for line in ["type \"hello\"", "press a", "press return"] {
        assert_eq!(bg.run(line), Ok("pid-events"), "{line}: the window has no password field");
    }
    bg.ok(&format!("click {}", px(center(fx.item(LABEL_ID)))));
    assert_no_control_has_the_focus(&fx);
    assert_eq!(bg.run("type \"hello\""), Ok("pid-events"), "after a click on a label");
    // Nothing of that was a field's: it went to the window and the label.
    assert!(fx.drain(300).is_empty(), "{:?}", fx.seen);
    fill_and_press(&mut bg, &mut fx, "typed as ever");
    watch.check(&[&fx], "no password field");

    // A search under the fixture's window that matches nothing: an error
    // whose code is a success code (what the bindings make of a null
    // result); a search that cannot be made: a failure code.
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_NamePropertyId};
    // SAFETY: COM is initialized (`desktop`); read-only queries on the fixture's own window.
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
        let window = uia.ElementFromHandle(fx.hwnd).unwrap();
        let nothing = uia
            .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from("no element is called this"))
            .unwrap();
        let e = window.FindFirst(TreeScope_Descendants, &nothing).unwrap_err();
        assert!(e.code().is_ok(), "nothing found is not a failure code: {e:?}");
        let e = uia.ElementFromHandle(HWND(0x7FFF_FFF0 as *mut _)).unwrap_err();
        assert!(!e.code().is_ok(), "a window that is not there is a failure code: {e:?}");
    }
}

/// 7e. UI Automation does not answer (the fixture's window does not take
/// WM_GETOBJECT for 20 s, as a hung app): it cannot be told what the keys
/// would reach, so the line is refused as unchecked (not as a password
/// field: the pill must not claim one), and soon. (UI Automation's own
/// timeouts do not end that: a search held for 140 s, seen here before the
/// backend gave the questions a deadline of their own.)
#[test]
fn keys_are_refused_where_ui_automation_does_not_answer() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let fx = Fixture::start(&["--report", "--topmost", "--no-password", "--hang-uia"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    assert_no_control_has_the_focus(&fx);
    // No password field in it: only the failure to ask can refuse this line.
    let begun = Instant::now();
    let refused = bg.run("type \"hello\"");
    let took = begun.elapsed();
    eprintln!("UI Automation did not answer: the line was refused after {took:?}");
    assert_eq!(refused, unchecked());
    assert!(took < Duration::from_secs(8), "refused only after {took:?}");
    // The next lines are refused as soon, or sooner: no search piles up.
    let begun = Instant::now();
    assert_eq!(bg.run("press a"), unchecked());
    eprintln!("and the next line, after {:?}", begun.elapsed());
    assert!(begun.elapsed() < Duration::from_secs(8), "{:?}", begun.elapsed());
    watch.check(&[&fx], "ui automation hangs");
    drop(fx);
}

/// 7e2. The same window, and the person presses Stop 200 ms into the wait:
/// the line ends at once and says it was stopped (not that the focus cannot
/// be checked), with nothing typed; so does a read of the elements.
#[test]
fn a_stop_ends_the_wait_where_ui_automation_does_not_answer() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost", "--no-password", "--hang-uia"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let watch = Watch::now(&[&fx]);
    let stop = StopFlag::default();
    bg.b.input.watch_stop(stop.clone());
    bg.b.ax.watch_stop(stop.clone());
    let stop_soon = || {
        stop.clear();
        let stop = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.raise();
            Instant::now()
        })
    };
    let raised = stop_soon();
    let line = bg.run("type \"hello\"");
    let took = raised.join().unwrap().elapsed();
    eprintln!("the line ended {took:?} after the stop");
    assert_eq!(line, Err(STOPPED_BY_USER.into()));
    assert!(took < Duration::from_millis(500), "the line held on for {took:?}");
    let m = mapping();
    let raised = stop_soon();
    let tree = bg.b.ax.tree(fx.target, m.region, m.frame);
    let took = raised.join().unwrap().elapsed();
    eprintln!("the read ended {took:?} after the stop");
    assert_eq!(tree.unwrap_err(), STOPPED_BY_USER);
    assert!(took < Duration::from_millis(500), "the read held on for {took:?}");
    assert!(fx.drain(300).is_empty(), "{:?}", fx.seen);
    watch.check(&[&fx], "a stop while ui automation hangs");
}

/// 7f. A field that turns into a password field after the tree was read: `type #N`
/// on its (now stale) entry is refused before anything is read or written.
#[test]
fn an_element_that_became_a_password_field_since_the_tree_was_read_is_never_typed_into() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    let mut bg = Bg::new(fx.target);
    let m = mapping();
    let tree = bg.b.ax.tree(fx.target, m.region, m.frame).expect("tree");
    let (table, _) = privacy::element_table(&tree, fx.target, m.frame);
    let name = table
        .iter()
        .find(|e| e.role == "field")
        .expect("the Name field is listed")
        .clone();

    // It becomes a password field: a "show password" toggle turned off, say.
    let field = fx.item(NAME_ID);
    assert!(!password_style(field), "the Name field is a plain field");
    send(field, EM_SETPASSWORDCHAR, '*' as usize, 0);
    assert_eq!(send(field, EM_GETPASSWORDCHAR, 0, 0), '*' as usize, "the Name field is a password field now");
    // The style bit follows (what a classic edit's check reads).
    assert!(password_style(field), "EM_SETPASSWORDCHAR sets ES_PASSWORD");
    // UI Automation says so too (read through backends of their own: this
    // one's table must stay as it was).
    let mut other = Bg::new(fx.target);
    let again = other.b.ax.tree(fx.target, m.region, m.frame).expect("tree");
    let mut all = Vec::new();
    walk(&again, &mut all);
    assert_eq!(all.iter().filter(|n| n.secure).count(), 2, "both fields are password fields: {again:#?}");

    let e = bg.b.ax.act(fx.target, &name, &AxAction::Insert("typed".into())).unwrap_err();
    assert_eq!(e, "bad_command: secure text fields are never read or typed by element");
    let late = fx.drain(400);
    assert!(late.is_empty(), "the refused action reached the fixture: {late:?}");
    assert_eq!(text_of(field), "", "nothing was written");

    // (That an entry still types while its field is a plain one is the
    // Name field's `type #N` in the password test above: the same live
    // check runs there. A user32 edit does not turn back into a plain field
    // by EM_SETPASSWORDCHAR 0: its password char stays.)
}

/// The edit's ES_PASSWORD style, which user32 sets with EM_SETPASSWORDCHAR.
fn password_style(h: HWND) -> bool {
    // SAFETY: a plain read of a window style.
    unsafe { GetWindowLongPtrW(h, GWL_STYLE) as u32 & ES_PASSWORD != 0 }
}

/// 7g. What the unknown-focus check costs: one search of the window's UI
/// Automation tree per line that types, against a classic edit's style bit.
/// Printed (least, mean, most of 5 lines), for a window with 0, 500 and
/// 2000 more controls in it; only the plain fixture has a bound.
#[test]
fn the_unknown_focus_check_costs_one_search_of_the_window() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    for extra in [0usize, 500, 2000] {
        let flag = format!("--controls={extra}");
        let fx = Fixture::start(&["--report", "--topmost", &flag]);
        helper.front();
        let mut bg = Bg::new(fx.target);
        assert_no_control_has_the_focus(&fx);
        // Unknown focus, a password field in the window: refused after the search.
        let unknown = timings(&mut bg, "type \"x\"", 5);
        assert_eq!(bg.run("type \"x\""), unchecked());
        // The Name field clicked: a classic edit, the style bit alone.
        bg.ok(&format!("click {}", px(center(fx.item(NAME_ID)))));
        let classic = timings(&mut bg, "type \"x\"", 5);
        eprintln!(
            "{extra:>5} more controls: unknown focus {unknown:?} (least, mean, most); classic edit {classic:?}"
        );
        if extra == 0 {
            assert!(unknown.1 < Duration::from_secs(2), "the check is slow: {unknown:?}");
        }
    }
}

/// How long `n` runs of a line take: (least, mean, most).
fn timings(bg: &mut Bg, line: &str, n: u32) -> (Duration, Duration, Duration) {
    let mut all = Vec::new();
    for _ in 0..n {
        let begun = Instant::now();
        let _ = bg.run(line);
        all.push(begun.elapsed());
    }
    let total: Duration = all.iter().sum();
    (*all.iter().min().unwrap(), total / n, *all.iter().max().unwrap())
}

/// 8a. A restarted app is a new binding; the old one is dead.
#[test]
fn a_restarted_fixture_is_a_new_binding_and_the_old_one_is_dead() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut old = Fixture::start(&["--report"]);
    let dead = old.target;
    let field = center(old.item(NAME_ID));
    assert_eq!(probe::start_time(dead.pid), Some(dead.start_time));
    let _ = old.proc.0.kill();
    let _ = old.proc.0.wait();
    assert_ne!(
        probe::start_time(dead.pid),
        Some(dead.start_time),
        "the app's liveness probe reports the old binding dead"
    );
    assert!(bind(dead.pid).is_err(), "the dead process binds no more");
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    assert_ne!(fx.target, dead);
    assert_eq!(probe::start_time(fx.target.pid), Some(fx.target.start_time));
    let watch = Watch::now(&[&fx]);
    // The old binding posts nothing, even where the new fixture is.
    let mut stale = Bg::new(dead);
    let e = stale.run(&format!("click {}", px(field))).unwrap_err();
    assert!(e.contains("off_target_window"), "{e}");
    let e = stale.run("type \"stale\"").unwrap_err();
    assert!(e.contains("off_target_window"), "{e}");
    assert!(fx.drain(200).is_empty(), "the new fixture got the old binding's input");
    // The new binding works.
    let mut bg = Bg::new(fx.target);
    fill_and_press(&mut bg, &mut fx, "rebound");
    watch.check(&[&fx], "rebind");
    drop(old);
}

/// 8b. Two instances: input bound to A never reaches B, even with B in front.
#[test]
fn input_bound_to_one_fixture_never_reaches_another_in_front() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let mut a = Fixture::start(&["--report", "--topmost"]);
    let mut b = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    assert_eq!(rect_of(a.hwnd), rect_of(b.hwnd), "B lies exactly over A");
    assert_eq!(root(window_at(center(a.item(NAME_ID)))), b.hwnd, "B is in front");
    let mut bg = Bg::new(a.target);
    let watch = Watch::now(&[&a, &b]);
    fill_and_press(&mut bg, &mut a, "only a");
    // The button has the focus now, as after a real click: back to the field.
    bg.ok(&format!("click {}", px(center(a.item(NAME_ID)))));
    bg.ok("press backspace");
    a.wait("a backspace", |l| l == "changed name=only ");
    assert_eq!(text_of(b.item(NAME_ID)), "", "B's field stays empty");
    let got = b.drain(300);
    assert!(got.is_empty(), "B got input: {got:?}");
    watch.check(&[&a, &b], "two instances");
}

/// What a session of `mode` bound to `target` tells of this desktop with a
/// request: its `client.state`, from the real backends.
fn told(mode: Mode, target: TargetBinding) -> Value {
    Told::new(mode, target).state
}

/// A session of `mode` bound to `target` with the real backends, its brain
/// played by the test, and the `client.state` told last.
struct Told {
    c: Client<MemTransport>,
    brain: MemTransport,
    state: Value,
}

impl Told {
    fn new(mode: Mode, target: TargetBinding) -> Told {
        let (c, brain, state) = told_session(mode, target);
        Told { c, brain, state }
    }

    /// Runs `line`, which counts on the focus `id`; its result.
    fn run(&mut self, line: &str, id: &str) -> Value {
        let cmd = json!({"cmd_id": "c_0001", "line": line, "mode": self.c.cfg.mode, "expect_focus": id});
        let text = protocol::encode(protocol::ev::COMMANDS, Some("s_1"), 0.0, 2, &json!({"cmds": [cmd]}));
        self.brain.send_text(text).unwrap();
        self.c.pump(Duration::from_secs(5)).unwrap();
        self.pump_until("computer.command.results", 10)["results"][0].clone()
    }

    /// The next message `kind` within `ms`, the session going on meanwhile.
    fn pump_until(&mut self, kind: &str, ms: u64) -> Value {
        let mut found = Value::Null;
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            while let Some(m) = self.brain.recv(Duration::from_millis(1)).unwrap() {
                if let Incoming::Text(t) = m {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["type"] == "client.state" {
                        self.state = v["data"].clone();
                    }
                    if v["type"] == kind {
                        found = v["data"].clone();
                    }
                }
            }
            if Instant::now() >= end {
                return found;
            }
            self.c.pump(Duration::from_millis(20)).unwrap();
        }
    }
}

fn told_session(mode: Mode, target: TargetBinding) -> (Client<MemTransport>, MemTransport, Value) {
    let (client_end, mut brain) = mem_pair();
    let created = json!({"session": "s_1", "brain": "test", "request_pointer": true, "expect_focus": true});
    brain.send_text(protocol::encode(protocol::ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = mode;
    cfg.drive_consent = mode == Mode::Drive;
    cfg.scope = CaptureScope::Private { display: 1, binding: target, name: "Bound app".into() };
    let mut c = Client::new(cfg, client_end, win::backends(Some(target), mode == Mode::Background).unwrap());
    c.start(Duration::from_secs(5)).unwrap();
    // Once so that UI Automation has met the fixture; the second is told on.
    let (mut state, mut took) = (Value::Null, vec![]);
    for _ in 0..2 {
        let begun = Instant::now();
        let frame = c.capture_for_request();
        took.push(begun.elapsed());
        assert!(frame.is_ok(), "{frame:?}: {:?}", c.log);
        let end = Instant::now() + Duration::from_millis(600);
        while Instant::now() < end {
            c.pump(Duration::from_millis(20)).unwrap();
        }
        while let Some(m) = brain.recv(Duration::from_millis(20)).unwrap() {
            if let Incoming::Text(t) = m
                && let v = serde_json::from_str::<Value>(&t).unwrap()
                && v["type"] == "client.state"
            {
                state = v["data"].clone();
            }
        }
    }
    eprintln!("{mode:?}: a request's frame and state took {took:?}; told {state}");
    (c, brain, state)
}

/// One focus read, from its start to its answer.
fn read_focus(mode: Mode, target: Option<TargetBinding>) -> (Focused, Duration) {
    let begun = Instant::now();
    let read = focus::Read::begin(mode, target, None);
    loop {
        if let Some(f) = read.answer() {
            return (f, begun.elapsed());
        }
        assert!(begun.elapsed() < Duration::from_secs(5), "a focus read never ended");
        std::thread::yield_now(); // no sleep: this is timed
    }
}

/// `client.state` in Background: the fixture's focused control with its role
/// and name; a password field as one, without a name; the other fixture's
/// focus is not told at all.
#[test]
fn the_state_tells_the_bound_apps_focus_with_role_and_name() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    for (id, role, name) in [(NAME_ID, "field", "Name"), (BUTTON_ID, "button", "Press me")] {
        let fx = Fixture::start(&["--topmost", &format!("--focus={id}")]);
        pump(200);
        let mut took = vec![];
        for _ in 0..10 {
            let (f, t) = read_focus(Mode::Background, Some(fx.target));
            took.push(t);
            let Focused::Element { role: r, name: n, owner, .. } = &f else { panic!("{role}: {f:?}") };
            assert_eq!((r.as_str(), n.as_str(), *owner), (role, name, fx.target));
        }
        took.sort();
        eprintln!("a focus read of the fixture ({role}): median {:?}, slowest {:?}", took[5], took[9]);
        let state = told(Mode::Background, fx.target);
        assert_eq!(state["ax_focus"]["role"], role, "{state}");
        assert_eq!(state["ax_focus"]["title"], name, "{state}");
    }
    let fx = Fixture::start(&["--topmost", "--focus=2"]);
    pump(200);
    let state = told(Mode::Background, fx.target);
    assert_eq!(state["ax_focus"], json!({"role": "password", "title": ""}));
    assert!(!state.to_string().contains(SECRET));
}

/// `client.state` in Drive: what the system's focus is on, only when that is
/// in the bound app; of another app in front neither the focus nor the name.
#[test]
fn the_state_never_tells_the_focus_or_name_of_another_app() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let bound = Fixture::start(&["--topmost", "--focus=1"]);
    let other = Fixture::shown(&["--focus=1"]);
    pump(300);
    assert_eq!(root(foreground()), other.hwnd, "the second fixture is not in front but {}", describe(foreground()));
    let mut took = vec![];
    for _ in 0..10 {
        let (f, t) = read_focus(Mode::Drive, None);
        took.push(t);
        let Focused::Element { role, name, owner, .. } = &f else { panic!("{f:?}") };
        assert_eq!((role.as_str(), name.as_str(), *owner), ("field", "Name", other.target));
    }
    took.sort();
    eprintln!("a read of the system's focus: median {:?}, slowest {:?}", took[5], took[9]);
    let begun = Instant::now();
    let front = focus::front_app().expect("the app in front");
    eprintln!("the app in front in {:?}: {front:?}", begun.elapsed());
    assert_eq!(front.owner, other.target);

    let state = told(Mode::Drive, bound.target);
    assert_eq!((state.get("ax_focus"), &state["frontmost_app"]), (None, &Value::Null), "{state}");
    assert!(state["held"].is_array(), "a state was told: {state}");
    let state = told(Mode::Drive, other.target);
    assert_eq!(state["ax_focus"]["role"], "field", "{state}");
    assert_eq!((&state["ax_focus"]["title"], &state["frontmost_app"]), (&"Name".into(), &"Bound app".into()), "{state}");

    // A password field in the app in front: told as one only of the bound app.
    drop(other);
    let other = Fixture::shown(&["--focus=2"]);
    pump(300);
    assert_eq!(read_focus(Mode::Drive, None).0, Focused::Password { owner: other.target });
    assert_eq!(told(Mode::Drive, bound.target).get("ax_focus"), None);
}

/// Has the fixture open a window by itself (see its WM_APP), and waits for it.
fn open_window(fx: &mut Fixture, kind: usize) {
    // SAFETY: a message to the fixture's own window.
    unsafe { PostMessageW(Some(fx.hwnd), WM_APP, WPARAM(kind), LPARAM(0)) }.unwrap();
    fx.wait("its new window", |l| l == "opened");
    pump(200);
}

/// The focus on a button in a dialog, and in a window that belongs to another,
/// is unknown: "OK" does not say what it does. In a plain window of its own it
/// is another element than the one before, though the app is the same.
#[test]
fn a_focus_in_a_dialog_or_an_owned_window_is_unknown() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    for (kind, what) in [(1, "a dialog"), (2, "an owned window"), (3, "a window of its own")] {
        for mode in [Mode::Background, Mode::Drive] {
            let mut fx = Fixture::shown(&["--topmost", "--focus=1"]);
            pump(300);
            let before = read_focus(mode, Some(fx.target)).0;
            assert!(before.same(&read_focus(mode, Some(fx.target)).0), "{mode:?}: the same element twice: {before:?}");
            open_window(&mut fx, kind);
            let after = read_focus(mode, Some(fx.target)).0;
            eprintln!("{mode:?}, {what}: {after:?}");
            assert!(!after.same(&before), "{mode:?}, {what}");
            if kind == 3 {
                assert!(matches!(&after, Focused::Element { name, .. } if name == "OK"), "{mode:?}, {what}: {after:?}");
            } else {
                assert_eq!(after, Focused::Unknown, "{mode:?}, {what}");
            }
        }
    }
}

/// The focus moves between the report and the key: the app opened a window of
/// its own with a default button. Nothing is posted, and the brain is told why
/// (it then asks: `secure_field.rs`). Where it did not move, the line goes out.
#[test]
fn a_key_that_counts_on_the_focus_is_refused_once_it_moved() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let told = |mode, fx: &Fixture| {
        let s = Told::new(mode, fx.target);
        let id = s.state["ax_focus"]["id"].as_str().unwrap_or_else(|| panic!("{}", s.state)).to_string();
        (s, id)
    };
    // A session of its own for each line: after a refusal the client has
    // nothing left to count on, and would refuse without looking.
    for (kind, line) in [
        (1, "press return"),
        (2, "press return"),
        (3, "press return"),
        (1, "press space"),
        (3, "press space"),
        (1, "type \"c d\""),
        (3, "type \"c d\""),
    ] {
        let mut fx = Fixture::start(&["--report", "--topmost", "--focus=1"]);
        pump(200);
        let (mut s, id) = told(Mode::Background, &fx);
        open_window(&mut fx, kind);
        let begun = Instant::now();
        let r = s.run(line, &id);
        eprintln!("window {kind}, {line}: refused in {:?}", begun.elapsed());
        assert_eq!((&r["ok"], &r["error"]), (&json!(false), &json!(protocol::FOCUS_CHANGED)), "{line}: {r}");
        let got = fx.drain(300);
        assert!(got.is_empty(), "window {kind}: the fixture got input: {got:?}");
    }
    // Drive: the same, before SendInput is called.
    for line in ["press return", "press space", "type \"c d\""] {
        let mut fx = Fixture::shown(&["--report", "--topmost", "--focus=1"]);
        pump(300);
        let (mut s, id) = told(Mode::Drive, &fx);
        open_window(&mut fx, 1);
        let r = s.run(line, &id);
        assert_eq!(r["error"], json!(protocol::FOCUS_CHANGED), "{line}: {r}");
        assert!(fx.drain(300).is_empty(), "{line}");
    }
    // Where it did not move, the line goes out, and the field is told again.
    for (mode, fx) in [
        (Mode::Background, Fixture::start(&["--report", "--topmost", "--focus=1"])),
        (Mode::Drive, Fixture::shown(&["--report", "--topmost", "--focus=1"])),
    ] {
        let mut fx = fx;
        pump(300);
        let (mut s, id) = told(mode, &fx);
        let r = s.run("type \"a b\"", &id);
        assert_eq!(r["ok"], true, "{mode:?}: {r}");
        fx.wait("the text", |l| l == "changed name=a b");
        s.state = Value::Null;
        s.pump_until("", 600);
        assert_eq!(s.state["ax_focus"]["id"], json!(id), "{mode:?}: the same field, soon: {}", s.state);
        let r = s.run("press return", &id);
        assert_eq!(r["ok"], true, "{mode:?}: {r}");
        if mode == Mode::Background {
            continue;
        }
        // Return is no field to rest in: it is told once a dialog had its time.
        s.state = Value::Null;
        s.pump_until("", 600);
        assert_eq!(s.state.get("ax_focus"), None, "{}", s.state);
        s.pump_until("", 1200);
        assert_eq!(s.state["ax_focus"]["id"], json!(id), "{}", s.state);
    }
}

fn typed(text: &str) -> Vec<plan::PlannedEvent> {
    vec![plan::PlannedEvent::Unicode { text: text.into() }]
}

/// Drive types into the system's focus. When that moves inside the window
/// while the text goes out, the rest stays out: a space must not press a
/// button, nor letters go on into a password field.
#[test]
fn text_stops_when_the_focus_moves_inside_the_window() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let spaced = "ab ".repeat(40);
    let letters = "a".repeat(120);
    for (to, text, error) in [
        (BUTTON_ID, spaced.trim_end(), protocol::FOCUS_MOVED),
        (BUTTON_ID, letters.as_str(), protocol::FOCUS_MOVED),
        // An item of a list, but the focus is really there: the field says no.
        (LIST_ID, spaced.trim_end(), protocol::FOCUS_MOVED),
        (PASSWORD_ID, letters.as_str(), protocol::SECURE_FIELD_KEYS),
    ] {
        let mut fx = Fixture::shown(&["--report", "--topmost", "--focus=1", "--list"]);
        pump(300);
        let mut b = win::backends(Some(fx.target), false).unwrap();
        let hwnd = fx.hwnd.0 as isize;
        let mover = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            // SAFETY: a message to the fixture's own window.
            unsafe { PostMessageW(Some(probe::hwnd(hwnd)), WM_APP, WPARAM(10 + to as usize), LPARAM(0)) }.unwrap();
        });
        let got = b.input.post(&typed(text), Mode::Drive, Some(fx.target));
        mover.join().unwrap();
        let sent = b.input.take_typed();
        if to == LIST_ID {
            let now = read_focus(Mode::Drive, None).0;
            assert!(matches!(&now, Focused::Element { role, .. } if role == "row"), "a list item has it: {now:?}");
        }
        let seen = fx.drain(400);
        let count = |what: &str| seen.iter().filter(|l| l.starts_with(what)).count();
        eprintln!("to {to}: {got:?}, {sent:?} of {} typed; {} went on after the move", text.len(), count("changed password"));
        assert_eq!(got, Err(error.to_string()), "{seen:?}");
        assert!(sent.is_some_and(|n| n > 0 && n < text.len()), "{sent:?}");
        assert!(seen.iter().any(|l| l == "moved"), "{seen:?}");
        assert_eq!(count("pressed"), 0, "a space pressed the button: {seen:?}");
        // 250 ms of typing at most, and what the looks themselves take.
        assert!(count("changed password") <= 30, "{seen:?}");
    }
}

/// What looking at the focus costs the typing: the same text, and the same
/// characters with the same pauses between them written out as a line's own
/// events, which are typed without a look.
#[test]
fn looking_at_the_focus_hardly_slows_the_typing() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    // Also where the focus is unknown (a window that belongs to another).
    for owned in [false, true] {
        let mut fx = Fixture::shown(&["--report", "--topmost", "--focus=1"]);
        pump(300);
        if owned {
            open_window(&mut fx, 4);
        }
        let mut b = win::backends(Some(fx.target), false).unwrap();
        for text in ["hello", "hello big world", &"the quick brown fox ".repeat(5), &"a".repeat(100)] {
            let n = text.len();
            let mut plain = vec![];
            for c in text.chars() {
                plain.extend([plan::PlannedEvent::Sleep { ms: skynet_windows::keys::type_gap_ms(n) }]);
                plain.extend(typed(&c.to_string()));
            }
            let mut time = |events: &[plan::PlannedEvent]| {
                let begun = Instant::now();
                b.input.post(events, Mode::Drive, Some(fx.target)).unwrap();
                begun.elapsed()
            };
            let (without, with) = (time(&plain[1..]), time(&typed(text)));
            eprintln!("typing {n} characters (owned window {owned}): {without:?} without looks, {with:?} with");
            assert!(with < without * 2 + Duration::from_millis(150), "{n}: {with:?} against {without:?}");
        }
    }
}

/// Where the pointer is, with the app whose window is under it; nothing over a
/// window of this process. (The windows move under the pointer, never it.)
#[test]
fn the_pointer_is_told_with_the_app_under_it() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let mut at = POINT::default();
    // SAFETY: fills `at`.
    unsafe { GetCursorPos(&mut at) }.unwrap();
    let under = |h: HWND| {
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
        // SAFETY: moves a window of the test under the pointer.
        unsafe { SetWindowPos(h, Some(HWND_TOPMOST), at.x - 40, at.y - 40, 200, 160, flags) }.unwrap();
        pump(200);
    };
    let fx = Fixture::start(&["--topmost"]);
    under(fx.hwnd);
    let p = focus::pointer().expect("over the fixture");
    assert_eq!((p.x, p.y, p.owner), (f64::from(at.x), f64::from(at.y), Some(fx.target)));
    let helper = Helper::new([0, 0, 100, 100]);
    under(helper.hwnd);
    assert_eq!(focus::pointer(), None, "over a window of this process");
}

/// A focus read ends in time in an app that does not answer, as unknown.
#[test]
fn the_focus_of_an_app_that_does_not_answer_is_unknown() {
    let Some(_desktop) = enabled() else { return };
    desktop();
    let fx = Fixture::start(&["--focus=3", "--hang-uia"]);
    pump(200);
    let (f, took) = read_focus(Mode::Background, Some(fx.target));
    assert_eq!(f, Focused::Unknown);
    assert!(took < Duration::from_millis(1500), "{took:?}");
}

/// The backends are made again on a new thread after the thread that made
/// them first has ended (as each test here does, and as a session thread
/// may): Windows.Graphics.Capture's factory, cached for the process, must
/// still be good. (It crashed the process, STATUS_ACCESS_VIOLATION, while
/// the first thread's COM apartment went away with it.)
#[test]
fn backends_are_made_again_on_a_new_thread() {
    let Some(_desktop) = enabled() else { return };
    for round in 0..2 {
        std::thread::spawn(move || {
            win::init().unwrap();
            let b = win::backends(None, true).expect("backends");
            assert!(b.capture.display_bounds(1).is_some(), "round {round}");
        })
        .join()
        .unwrap();
    }
}
/// The real brain process (`skynet-brain --provider fake:scripted`, no key,
/// no network: the planner replies with the lines in the script file) on a
/// loopback port, with a home of its own so no config of the person's is
/// read. Stops when dropped.
struct Brain {
    proc: Proc,
    url: String,
    dir: std::path::PathBuf,
}

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.proc.0.stdin.take());
        let _ = self.proc.0.kill();
        let _ = self.proc.0.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn brain(script: &std::path::Path, dir: std::path::PathBuf) -> Brain {
    let exe = std::env::var("SKYNET_BRAIN_EXE").expect("SKYNET_BRAIN_EXE");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(exe)
        .args(["--port", "0", "--print-port", "--provider", "fake:scripted"])
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("SKYNET_DATA_DIR", dir.join("data"))
        .env("SKYNET_FAKE_SCRIPT_FILE", script)
        .env_remove("SKYNET_FAKE_ANSWERS")
        .env_remove("SKYNET_PROVIDER")
        .env_remove("SKYNET_DECIDER")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start skynet-brain");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line
        .trim()
        .strip_prefix("PORT ")
        .unwrap_or_else(|| panic!("skynet-brain said {line:?}"))
        .to_string();
    Brain {
        proc: Proc::new(child, "the brain"),
        url: format!("ws://127.0.0.1:{port}/v1/session"),
        dir,
    }
}

/// Size and area (`[x, y, w, h]` global) of every frame the session captured.
struct FrameSizes {
    inner: Box<dyn skynet_client_core::backend::Capture>,
    #[allow(clippy::type_complexity)]
    sizes: std::rc::Rc<std::cell::RefCell<Vec<(u32, u32, [f64; 4])>>>,
}

impl skynet_client_core::backend::Capture for FrameSizes {
    fn refresh(&mut self) {
        self.inner.refresh()
    }
    fn monitors(&self) -> Vec<skynet_client_core::displays::Monitor> {
        self.inner.monitors()
    }
    fn pointer(&self) -> Option<(f64, f64)> {
        self.inner.pointer()
    }
    fn displays(&self) -> Vec<skynet_client_core::protocol::DisplayInfo> {
        self.inner.displays()
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        self.inner.display_bounds(display)
    }
    fn windows(&self) -> Vec<skynet_client_core::privacy::WindowInfo> {
        self.inner.windows()
    }
    fn grab(
        &mut self,
        display: u32,
        plan: &skynet_client_core::privacy::CapturePlan,
    ) -> Result<skynet_client_core::backend::Frame, String> {
        let f = self.inner.grab(display, plan)?;
        self.sizes.borrow_mut().push((f.width, f.height, plan.region));
        Ok(f)
    }
}

/// The whole pipeline, optional: the real brain plans scripted raw lines
/// for a Background session of the real client, which posts them to the
/// fixture covered by the helper window. Also needs SKYNET_BRAIN_EXE (the
/// skynet-brain binary).
#[test]
fn a_background_session_with_the_real_brain_types_and_presses_by_coordinates() {
    let Some(_desktop) = enabled() else { return };
    if std::env::var_os("SKYNET_BRAIN_EXE").is_none() {
        gated::skip("set SKYNET_BRAIN_EXE to the skynet-brain binary");
        return;
    }
    use skynet_client_core::privacy::CaptureScope;
    use skynet_client_core::protocol::BrainEvent;
    use skynet_client_core::transport::WsTransport;
    use skynet_client_core::{Client, ClientConfig};

    desktop();
    let dir = std::env::temp_dir().join(format!("skynet-e2e-background-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("script.txt");
    std::fs::write(&script, "done \"nothing yet\"\n").unwrap();
    let brain = brain(&script, dir);
    let mut fx = Fixture::start(&["--report"]);
    let r = rect_of(fx.hwnd);
    let helper = Helper::new([r.left, r.top, r.right - r.left, r.bottom - r.top]);
    helper.front();
    assert_eq!(window_at(center(fx.item(NAME_ID))), helper.hwnd, "covered");

    let mut b = win::backends(Some(fx.target), true).unwrap();
    let sizes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    b.capture = Box::new(FrameSizes {
        inner: b.capture,
        sizes: sizes.clone(),
    });
    let mut cfg = ClientConfig::new(skynet_windows::CLIENT_NAME);
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: fx.target,
        name: "skynet-fixture".into(),
    };
    let t = WsTransport::connect(&brain.url, Duration::from_secs(5)).unwrap();
    // The brain may ask before typing: its own gate where the focused
    // element is unknown (the target is not the foreground window), or the
    // pill for a focus the client could not check. The person's answer, yes,
    // to exactly that line only (its summary shown, or masked), and never to
    // a pill that says it is a password field: the Name field is not one.
    cfg.confirm = skynet_client_core::safety::ConfirmPolicy::Ask;
    let mut c = Client::new(cfg, t, b);
    let masked = format!("type \"{}\"", skynet_client_core::protocol::PASSWORD_MASK);
    c.set_confirmer(Box::new(move |r, _| {
        let entry = r
            .reason
            .as_deref()
            .is_some_and(|why| why.starts_with(skynet_client_core::protocol::CONFIRM_SECURE_ENTRY));
        !entry && (r.summary.starts_with("type \"via the brain\"") || r.summary.starts_with(&masked))
    }));
    c.start(Duration::from_secs(10)).unwrap();
    assert!(c.capture_once().unwrap(), "first frame: {:?}", c.log);
    let (w, h, area) = *sizes.borrow().last().unwrap();
    // A screen point as a pixel of that frame (Private: the target's
    // windows with a margin, maybe scaled down).
    let frame_px = |p: POINT| {
        let x = ((p.x as f64 - area[0]) * w as f64 / area[2]).floor() as i64;
        let y = ((p.y as f64 - area[1]) * h as f64 / area[3]).floor() as i64;
        format!("{x} {y}")
    };
    std::fs::write(
        &script,
        format!(
            "click {}\ntype \"via the brain\"\nclick {}\ndone \"typed and pressed\"\n",
            frame_px(center(fx.item(NAME_ID))),
            frame_px(center(fx.item(BUTTON_ID)))
        ),
    )
    .unwrap();
    let watch = Watch::now(&[&fx]);
    c.send_text("fill in the name and press the button").unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut last = Instant::now();
    loop {
        assert!(Instant::now() < deadline, "task did not finish: {:?} {:?}", c.results, c.log);
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
            && t.state == "done"
        {
            break;
        }
        pump(0);
        if last.elapsed() > Duration::from_millis(500) {
            c.capture_once().unwrap();
            last = Instant::now();
        }
    }
    assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
    let via: Vec<String> = c
        .results
        .iter()
        .map(|r| r.observed.as_ref().map(|o| o["via"].to_string()).unwrap_or_default())
        .collect();
    // Every input line went out as window messages; how often the brain
    // goes through its script (it may check its own work and go again) is
    // the brain's business.
    let posted = via.iter().filter(|v| v.contains("pid-events")).count();
    assert!(posted >= 3 && posted % 3 == 0, "{via:?}");
    if posted != 3 {
        eprintln!("note: the brain ran the script {} times: {via:?} {:?}", posted / 3, c.log);
    }
    fx.wait("the press", |l| l == "pressed name=via the brain");
    watch.check(&[&fx], "the real brain");
}

/// The whole pipeline for the password field: the real brain plans a click
/// on it by position and `type "pw-test"` (no space, low risk: the gate did
/// not ask). The real client refuses the keys before posting them, the brain
/// asks the person in the confirm pill: no types nothing and stops the
/// task; yes types it. Also needs SKYNET_BRAIN_EXE.
#[test]
fn the_real_brain_asks_before_typing_into_the_password_field() {
    let Some(_desktop) = enabled() else { return };
    if std::env::var_os("SKYNET_BRAIN_EXE").is_none() {
        gated::skip("set SKYNET_BRAIN_EXE to the skynet-brain binary");
        return;
    }
    use skynet_client_core::privacy::CaptureScope;
    use skynet_client_core::protocol::BrainEvent;
    use skynet_client_core::transport::WsTransport;
    use skynet_client_core::{Client, ClientConfig};

    desktop();
    let dir = std::env::temp_dir().join(format!("skynet-e2e-password-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("script.txt");
    std::fs::write(&script, "done \"nothing yet\"\n").unwrap();
    let brain = brain(&script, dir);
    let helper = Helper::new(HELPER_ASIDE);
    let mut fx = Fixture::start(&["--report", "--topmost"]);
    helper.front();
    let mut b = win::backends(Some(fx.target), true).unwrap();
    let sizes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    b.capture = Box::new(FrameSizes {
        inner: b.capture,
        sizes: sizes.clone(),
    });
    let mut cfg = ClientConfig::new(skynet_windows::CLIENT_NAME);
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: fx.target,
        name: "skynet-fixture".into(),
    };
    cfg.confirm = skynet_client_core::safety::ConfirmPolicy::Ask;
    let t = WsTransport::connect(&brain.url, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, b);
    // The person's answer to each pill, and what each pill said.
    let yes = std::rc::Rc::new(std::cell::Cell::new(false));
    let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, Option<String>)>::new()));
    let (y, a) = (yes.clone(), asked.clone());
    c.set_confirmer(Box::new(move |r, _| {
        a.borrow_mut().push((r.summary.clone(), r.reason.clone()));
        y.get()
    }));
    c.start(Duration::from_secs(10)).unwrap();
    assert!(c.capture_once().unwrap(), "first frame: {:?}", c.log);
    let (w, h, area) = *sizes.borrow().last().unwrap();
    let frame_px = |p: POINT| {
        let x = ((p.x as f64 - area[0]) * w as f64 / area[2]).floor() as i64;
        let y = ((p.y as f64 - area[1]) * h as f64 / area[3]).floor() as i64;
        format!("{x} {y}")
    };
    std::fs::write(
        &script,
        format!("click {}\ntype \"pw-test\"\ndone \"signed in\"\n", frame_px(center(fx.item(PASSWORD_ID)))),
    )
    .unwrap();
    let watch = Watch::now(&[&fx]);
    let run = |c: &mut Client<WsTransport>, answer: bool| -> String {
        yes.set(answer);
        asked.borrow_mut().clear();
        c.results.clear();
        c.send_text("sign in to the fixture").unwrap();
        let deadline = Instant::now() + Duration::from_secs(40);
        let mut last = Instant::now();
        loop {
            assert!(Instant::now() < deadline, "task did not finish: {:?} {:?}", c.results, c.log);
            if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
                && (t.state == "done" || t.state == "stopped")
            {
                return t.state.clone();
            }
            pump(0);
            if last.elapsed() > Duration::from_millis(500) {
                c.capture_once().unwrap();
                last = Instant::now();
            }
        }
    };

    // No: nothing reaches the field, the task stops.
    let state = run(&mut c, false);
    assert_eq!(state, "stopped", "{:?} {:?}", c.results, c.log);
    let pills = asked.borrow().clone();
    // The pill shows the line masked (seven dots, whatever was typed), and
    // what was typed is in no part of any pill: not the summary, not the reason.
    let masked = format!("type \"{}\"", "\u{2022}".repeat(7));
    assert!(!pills.is_empty() && pills.iter().all(|(s, _)| s.starts_with(&masked)), "{pills:?}");
    assert!(
        pills.iter().all(|(s, why)| !s.contains("pw-test") && !why.as_deref().unwrap_or("").contains("pw-test")),
        "the secret text is in a pill: {pills:?}"
    );
    assert_eq!(pills[0].1.as_deref(), Some("enters text into a password field"), "{pills:?}");
    let refused: Vec<_> = c.results.iter().filter(|r| !r.ok).collect();
    assert!(
        refused
            .iter()
            .all(|r| r.error.as_deref() == Some(skynet_client_core::safety::SECURE_FIELD_KEYS)),
        "{refused:?}"
    );
    fx.drain(400);
    assert!(!fx.seen.iter().any(|l| l == "changed password"), "the field changed: {:?}", fx.seen);

    // Yes: typed into it, once confirmed.
    let state = run(&mut c, true);
    assert_eq!(state, "done", "{:?} {:?}", c.results, c.log);
    assert!(!asked.borrow().is_empty(), "the pill asked again");
    fx.wait("the password field's change", |l| l == "changed password");
    watch.check(&[&fx], "the real brain and the password field");
}
