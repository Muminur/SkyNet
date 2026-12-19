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
//! SKYNET_WINDOWS_E2E=1. Elsewhere they return at once. Run them one at a
//! time:
//!
//! ```text
//! SKYNET_WINDOWS_E2E=1 cargo test -p skynet-windows --test e2e_background -- --test-threads=1
//! ```
#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use skynet_client_core::backend::{AxAction, Backends};
use skynet_client_core::lines::{self, Line};
use skynet_client_core::plan::{self, Mapping};
use skynet_client_core::privacy::{self, AxNode, TargetBinding};
use skynet_client_core::protocol::{AxElement, Mode};
use skynet_windows::win::{self, probe};
use skynet_windows::winlist;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_ROOT, GW_CHILD, GW_HWNDNEXT, GetAncestor,
    GetCursorPos, GetDlgItem, GetForegroundWindow, GetSystemMetrics, GetWindow, GetWindowRect, HWND_TOP, IsIconic,
    IsZoomed, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SW_SHOWMINNOACTIVE, SWP_NOMOVE,
    SWP_NOSIZE, SendMessageTimeoutW, SetForegroundWindow, SetWindowPos, ShowWindow, TranslateMessage, WM_GETTEXT,
    WNDCLASSW, WS_EX_TOPMOST, WS_BORDER, WS_POPUP, WS_VISIBLE, WindowFromPoint,
};
use windows::core::w;

const SECRET: &str = "fixture-secret-7f3a";
const NAME_ID: i32 = 1;
const BUTTON_ID: i32 = 3;
const GROUP_ID: i32 = 4;
const RADIO_A_ID: i32 = 5;
const RADIO_B_ID: i32 = 6;
const EM_GETSEL: u32 = 0x00B0;
const BM_GETCHECK: u32 = 0x00F0;
const MODIFIERS_REFUSED: &str = "bad_command: shortcuts with modifiers need drive mode on Windows";

fn enabled() -> bool {
    if std::env::var("SKYNET_WINDOWS_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: set SKYNET_WINDOWS_E2E=1 on a Windows desktop you can give to the test");
        return false;
    }
    true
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

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
        let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-fixture"))
            .arg("--inactive")
            .args(flags)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the fixture");
        let stdout = child.stdout.take().unwrap();
        let proc = Proc(child);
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

/// A window's class and process id, for messages (no title: it may be the person's).
fn describe(h: HWND) -> String {
    format!("{:?} ({} of pid {})", h.0, probe::class_name(h), probe::pid_of(h))
}

fn foreground() -> HWND {
    // SAFETY: a plain read.
    unsafe { GetForegroundWindow() }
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
    // SAFETY: a read-only message to the fixture's own control; times out if it hangs.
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
    /// of the fixtures), no click on the helper. The pointer is reported
    /// when it moved (the person's hand, or a bug: [`Bg::run`] tells which).
    fn check(&self, fixtures: &[&Fixture], what: &str) {
        let front = foreground();
        assert_eq!(
            front,
            self.front,
            "{what}: the foreground window changed from {} to {}",
            describe(self.front),
            describe(front)
        );
        for fx in fixtures {
            assert_ne!(probe::pid_of(front), fx.pid, "{what}: the fixture is the foreground window");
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
    if !enabled() {
        return;
    }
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
    if !enabled() {
        return;
    }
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
    assert!(win::restore_target(fx.target), "restore_target shows the window");
    pump(500);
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
    if !enabled() {
        return;
    }
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let fx = Fixture::start(&["--report"]);
    helper.front();
    minimized_round(fx, &helper, false, "was minimized");
}

/// 3b. Maximized, then minimized.
#[test]
fn a_maximized_then_minimized_fixture_comes_back_maximized_without_focus() {
    if !enabled() {
        return;
    }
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
    if !enabled() {
        return;
    }
    desktop();
    let helper = Helper::new(HELPER_ASIDE);
    let fx = Fixture::start(&["--report"]);
    let held_front = helper.front();
    pump(3000);
    if held_front {
        assert_eq!(foreground(), helper.hwnd, "the helper kept the foreground");
    }
    minimized_round(fx, &helper, false, "later");
}

/// 4. Plain keys work; modifier chords are refused and post nothing.
#[test]
fn plain_keys_reach_the_field_and_modifier_chords_are_refused() {
    if !enabled() {
        return;
    }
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

/// 5. A double click is a double click; a held button is let go of.
#[test]
fn double_click_selects_a_word_and_held_buttons_are_let_go() {
    if !enabled() {
        return;
    }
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
    if !enabled() {
        return;
    }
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
    if !enabled() {
        return;
    }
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
    // The Name field, by its number, still takes text (the path is live).
    // UI Automation's ValuePattern.SetValue on a Win32 edit may activate
    // the target (plan_act lets it run in Background on purpose), so the
    // foreground is reported here, not asserted.
    assert_eq!(
        bg.b.ax.act(fx.target, fields[0], &AxAction::Insert("by element".into())).unwrap(),
        "ax-value"
    );
    fx.wait("the Name field's text", |l| l == "changed name=by element");
    if foreground() != watch.front {
        eprintln!(
            "note: type #N (UIA SetValue) moved the foreground from {} to {}",
            describe(watch.front),
            describe(foreground())
        );
    }
    fx.drain(300);
    assert!(
        !fx.seen.iter().any(|l| l == "changed password"),
        "the password field changed: {:?}",
        fx.seen
    );
}

/// 8a. A restarted app is a new binding; the old one is dead.
#[test]
fn a_restarted_fixture_is_a_new_binding_and_the_old_one_is_dead() {
    if !enabled() {
        return;
    }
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
    if !enabled() {
        return;
    }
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

/// The backends are made again on a new thread after the thread that made
/// them first has ended (as each test here does, and as a session thread
/// may): Windows.Graphics.Capture's factory, cached for the process, must
/// still be good. (It crashed the process, STATUS_ACCESS_VIOLATION, while
/// the first thread's COM apartment went away with it.)
#[test]
fn backends_are_made_again_on_a_new_thread() {
    if !enabled() {
        return;
    }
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
        proc: Proc(child),
        url: format!("ws://127.0.0.1:{port}/v1/session"),
        dir,
    }
}

/// Size and area (`[x, y, w, h]` global) of every frame the session captured.
struct FrameSizes {
    inner: Box<dyn skynet_client_core::backend::Capture>,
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
    if !enabled() {
        return;
    }
    if std::env::var_os("SKYNET_BRAIN_EXE").is_none() {
        eprintln!("skipped: set SKYNET_BRAIN_EXE to the skynet-brain binary");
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
    // The brain may ask before typing where the focused element is unknown
    // (the target is not the foreground window): the person's answer, yes,
    // to exactly that line only.
    cfg.confirm = skynet_client_core::safety::ConfirmPolicy::Ask;
    let mut c = Client::new(cfg, t, b);
    c.set_confirmer(Box::new(|r| r.summary.starts_with("type \"via the brain\"")));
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
