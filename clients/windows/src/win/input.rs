//! Input. Background mode: window messages posted to the bound target only
//! (the target's control under the point, as WindowFromPoint finds it where
//! the target is on top, else found among the target's own windows where
//! another app covers them; or the focused control of the target window
//! last clicked), checked against the target's pid and start time; the
//! pointer never moves. Buttons a line leaves held are let go of by
//! `release_all` and `let_go`.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

use std::time::{Duration, Instant};

use skynet_client_core::backend::Input;
use skynet_client_core::plan::{Held, PlannedEvent};
use skynet_client_core::privacy::TargetBinding;
use skynet_client_core::protocol::Mode;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow, PtInRect, ScreenToClient};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_PER_MONITOR_AWARE, GetAwarenessFromDpiAwarenessContext, GetDpiForMonitor, GetDpiForWindow,
    GetWindowDpiAwarenessContext, MDT_EFFECTIVE_DPI, PhysicalToLogicalPointForPerMonitorDPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, IsWindowEnabled,
    KEYBD_EVENT_FLAGS, KEYBDINPUT, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput,
    VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, GA_PARENT, GA_ROOT, GCL_STYLE, GUITHREADINFO, GW_CHILD, GW_HWNDNEXT, GWL_EXSTYLE, GWL_STYLE,
    GetAncestor, GetClassLongPtrW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, LSFW_LOCK, LSFW_UNLOCK,
    LockSetForegroundWindow, PostMessageW, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WindowFromPoint,
};

use super::{monitor, probe};
use crate::background::{self, Msg};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::winlist;

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it. In background mode: the
/// pointer the posted messages describe, the window a held button went
/// down in, and the control the last click landed in (keys go there).
#[derive(Default)]
pub struct WinInput {
    held: Held,
    pointer: background::Pointer,
    grab: background::Grab,
    clicked: Option<isize>,
    /// When that click went out (keys right after it wait for the focus).
    pressed: Option<Instant>,
    /// The target the last Background line went to (a stop lets go there).
    bound: Option<TargetBinding>,
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// How long keys after a click wait at most for the target to move its
/// focus ([`focus_window`]), and how recent a click must be to wait at all.
const FOCUS_SETTLE: Duration = Duration::from_millis(250);
const JUST_CLICKED: Duration = Duration::from_secs(2);

/// The least a click line keeps the foreground locked ([`ForegroundLock`]).
const LOCK_AT_LEAST: Duration = Duration::from_millis(50);

/// No other process may take the foreground while a Background click is
/// handled (LockSetForegroundWindow), when this process may lock it: it has
/// the foreground, or Windows would give it to it. A posted click makes a
/// control call SetFocus, which activates the target's window; a target
/// that still holds the right to take the foreground (started from the
/// foreground app's process tree and never shown active, as SkyNet or the
/// person's terminal may start one) takes it from the person's window
/// (seen on a real desktop). Without that right the target cannot take it,
/// and when this process cannot lock it holds nothing. Let go when
/// dropped; the person's own Alt or click lets go of it too.
struct ForegroundLock(bool);

impl ForegroundLock {
    fn take() -> ForegroundLock {
        // SAFETY: no arguments beyond the flag; fails when this process may not.
        ForegroundLock(unsafe { LockSetForegroundWindow(LSFW_LOCK) }.is_ok())
    }
}

impl Drop for ForegroundLock {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: undoes the lock taken above.
            unsafe {
                let _ = LockSetForegroundWindow(LSFW_UNLOCK);
            }
        }
    }
}

/// The window is the bound instance's (same pid, same start time).
fn owned_by(h: HWND, target: TargetBinding) -> bool {
    !h.0.is_null() && probe::pid_of(h) == target.pid && probe::start_time(target.pid) == Some(target.start_time)
}

/// The top-level window a window sits in (itself for a top-level one).
fn root_of(h: HWND) -> isize {
    if h.0.is_null() {
        return 0;
    }
    // SAFETY: a plain query; a stale handle answers null.
    unsafe { GetAncestor(h, GA_ROOT) }.0 as isize
}

/// The target's control that takes keys, inside the target window the
/// last click landed in, else its topmost window (the one the frame shows
/// on top). In that window's thread: the focus window; when that is null
/// (the app is in the background, so Windows reports no focus), the
/// caret's window, then the active window, then the clicked control, then
/// the window itself. A candidate in another top-level window of the same
/// thread is passed over. The result must belong to the target.
/// `just_clicked`: a click went out moments ago, so the thread may still be
/// moving its focus; up to [`FOCUS_SETTLE`] is given for it to settle
/// ([`winlist::focus_settled`]) before the candidates are read.
fn focus_window(target: TargetBinding, clicked: Option<isize>, just_clicked: bool) -> Result<HWND, String> {
    let windows = probe::windows();
    let order = winlist::paint_order(&windows, target);
    let clicked_top = clicked.map(|c| root_of(probe::hwnd(c)));
    let top = winlist::key_top(&order, clicked_top).ok_or("off_target_window")?;
    let clicked = clicked.filter(|_| clicked_top == Some(top));
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    let window = probe::hwnd(probe::owner_of(probe::hwnd(top)).1);
    // SAFETY: plain queries on a window of the target.
    unsafe {
        let thread = GetWindowThreadProcessId(window, None);
        let read = || {
            let mut gui = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if GetGUIThreadInfo(thread, &mut gui).is_ok() {
                [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| (h.0 as isize, root_of(h)))
            } else {
                [(0, 0); 3]
            }
        };
        let mut candidates = read();
        let deadline = Instant::now() + FOCUS_SETTLE;
        while just_clicked && !winlist::focus_settled(&candidates, top, clicked) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            candidates = read();
        }
        let h = probe::hwnd(winlist::key_window(&candidates, top, clicked, window.0 as isize));
        if !owned_by(h, target) {
            return Err("off_target_window".into());
        }
        Ok(h)
    }
}

/// The error for a point where another process draws inside the target.
const FOREIGN: &str = "input: post: that part of the app is drawn by another process (embedded web or \
                       document content), so it cannot be clicked by position in Background; use its numbered \
                       elements instead";

/// The window and its parents up to its top-level window, top-level first.
fn ancestry(h: HWND) -> Vec<isize> {
    let mut chain = vec![h.0 as isize];
    let mut here = h;
    while chain.len() < winlist::MAX_DEPTH {
        // SAFETY: plain queries; a stale handle answers null.
        let (root, parent) = unsafe { (GetAncestor(here, GA_ROOT), GetAncestor(here, GA_PARENT)) };
        if root.0.is_null() || root == here || parent.0.is_null() {
            break;
        }
        chain.push(parent.0 as isize);
        here = parent;
    }
    chain.reverse();
    chain
}

/// A window a real click passes through ([`winlist::click_through`]).
fn is_click_through(h: HWND) -> bool {
    // SAFETY: plain queries on a window handle; a stale one answers 0.
    let (style, ex) = unsafe { (GetWindowLongPtrW(h, GWL_STYLE) as u32, GetWindowLongPtrW(h, GWL_EXSTYLE) as u32) };
    winlist::click_through(&probe::class_name(h), style, ex)
}

/// A window's direct children under a screen point, topmost first, visible
/// and enabled ones only, each with whether a click passes through it.
fn children_at(parent: isize, screen: POINT) -> Vec<(isize, bool)> {
    let mut out = Vec::new();
    // SAFETY: plain queries on window handles; a stale one answers null or false.
    unsafe {
        let mut child = GetWindow(probe::hwnd(parent), GW_CHILD).unwrap_or_default();
        while !child.0.is_null() && out.len() < 4096 {
            let mut r = RECT::default();
            if IsWindowVisible(child).as_bool()
                && IsWindowEnabled(child).as_bool()
                && GetWindowRect(child, &mut r).is_ok()
                && PtInRect(&r, screen).as_bool()
            {
                out.push((child.0 as isize, is_click_through(child)));
            }
            child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    out
}

/// The target's control under a screen point. Where the target is on top
/// there, the window WindowFromPoint answers; when that is a group box
/// (WindowFromPoint does not ask another process's windows WM_NCHITTEST,
/// so it stops there), the control under it, as a real click reaches
/// ([`winlist::look_through`]). Where another app covers the target
/// (Background: the frame shows the target uncovered), the target's own
/// windows are searched: its topmost non-transparent top-level window
/// there, then down the children a click would reach (group boxes passed
/// over). Only a point outside every window of the target is off target; a
/// point where another process draws inside the target (WebView2) is
/// refused, never posted to the target's window around it.
fn window_at(screen: POINT, target: TargetBinding) -> Result<HWND, String> {
    let owned = |h: isize| owned_by(probe::hwnd(h), target);
    // SAFETY: a plain query; the result is checked before use.
    let front = unsafe { WindowFromPoint(screen) };
    let mut chain = ancestry(front);
    if let Some(parent) = winlist::look_through(&chain, &|h| is_click_through(probe::hwnd(h))) {
        // A group box of another process: on to the control under it.
        chain.truncate(chain.len() - 2);
        chain.extend(winlist::descend(parent, &|h| children_at(h, screen)));
    }
    let hit = match winlist::hit_window(&chain, &owned) {
        winlist::Hit::Off => {
            let windows = probe::windows();
            let point = (screen.x as f64, screen.y as f64);
            let top = winlist::target_window_at(&windows, target, point, &|h| is_click_through(probe::hwnd(h)))
                .ok_or("off_target_window")?;
            winlist::hit_window(&winlist::descend(top, &|h| children_at(h, screen)), &owned)
        }
        hit => hit,
    };
    match hit {
        winlist::Hit::Window(h) => Ok(probe::hwnd(h)),
        winlist::Hit::Foreign => Err(FOREIGN.into()),
        winlist::Hit::Off => Err("off_target_window".into()),
    }
}

/// The window's DPI, its monitor's DPI, and whether it is per-monitor aware.
fn dpi_of(h: HWND) -> (u32, u32, bool) {
    // SAFETY: plain queries on a window handle; failures answer 0.
    unsafe {
        let aware =
            GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(h)) == DPI_AWARENESS_PER_MONITOR_AWARE;
        let (mut dx, mut dy) = (0u32, 0u32);
        let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let monitor_dpi = match GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) {
            Ok(()) => dx,
            Err(_) => 0,
        };
        (GetDpiForWindow(h), monitor_dpi, aware)
    }
}

/// A screen point as lParam in the window's client coordinates, in the
/// window's own DPI ([`background::client_point`]).
fn client_lparam(h: HWND, screen: POINT) -> isize {
    let mut client = screen;
    // SAFETY: valid window and out pointer.
    unsafe {
        let _ = ScreenToClient(h, &mut client);
    }
    let (dpi, monitor_dpi, aware) = dpi_of(h);
    let (x, y) = background::client_point(client.x, client.y, dpi, monitor_dpi, aware);
    background::point_lparam(x, y)
}

/// A screen point as lParam for a wheel message, which carries screen
/// coordinates: logical ones for a window that is not per-monitor aware.
fn screen_lparam(h: HWND, screen: POINT) -> isize {
    let mut p = screen;
    if !dpi_of(h).2 {
        // SAFETY: valid window and in/out pointer; on failure p is left as it was.
        unsafe {
            let _ = PhysicalToLogicalPointForPerMonitorDPI(Some(h), &mut p);
        }
    }
    background::point_lparam(p.x, p.y)
}

/// The window's class asks for double clicks (CS_DBLCLKS). Windows sends
/// any other window a second press instead.
fn takes_double_clicks(h: HWND) -> bool {
    // SAFETY: a plain query; a stale handle answers 0.
    unsafe { GetClassLongPtrW(h, GCL_STYLE) as u32 & CS_DBLCLKS.0 != 0 }
}

fn post(h: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<(), String> {
    // SAFETY: PostMessageW copies the values; the window was checked to be the target's.
    unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
}

fn is_press(msg: u32) -> bool {
    use background::*;
    matches!(
        msg,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK
    )
}

fn screen_point(x: f64, y: f64) -> POINT {
    POINT {
        x: x.floor() as i32,
        y: y.floor() as i32,
    }
}

impl WinInput {
    /// A Background click went out moments ago ([`JUST_CLICKED`]).
    fn just_clicked(&self) -> bool {
        self.pressed.is_some_and(|t| t.elapsed() < JUST_CLICKED)
    }

    /// Posts a line's messages. The pointer and the grab follow each message
    /// as it is posted, never ahead of it: a line refused part way leaves
    /// them as the target saw them (a press that went out stays held, so
    /// `release_all`, which the session calls after a failed post, lets go
    /// of it; a press that did not go out holds nothing).
    fn background(&mut self, events: &[PlannedEvent], target: TargetBinding) -> Result<&'static str, String> {
        if self.bound != Some(target) {
            // Another target: what the last one holds is not this one's.
            let _ = self.release_pointer(false);
            self.bound = Some(target);
        }
        let msgs = background::messages_with(events, &self.pointer)?;
        let clicks = msgs.iter().any(|m| matches!(*m, Msg::Mouse { msg, .. } if is_press(msg)));
        let lock = if clicks { ForegroundLock::take() } else { ForegroundLock(false) };
        let mut focus: Option<HWND> = None;
        for m in msgs {
            match m {
                Msg::Mouse { msg, x, y, wparam } => {
                    let screen = screen_point(x, y);
                    // While a button is held, the window it went down in
                    // (mouse capture), else the target's control under the point.
                    let mut grab = self.grab.clone();
                    let h = probe::hwnd(grab.window(wparam, || window_at(screen, target).map(|h| h.0 as isize))?);
                    if !owned_by(h, target) {
                        // The window the buttons went down in is gone: no
                        // one is left to let go of them.
                        self.grab.clear();
                        self.pointer.buttons = 0;
                        self.pointer.pressed_at = None;
                        return Err("off_target_window".into());
                    }
                    let single = background::single_click(msg);
                    let posted = if single != msg && !takes_double_clicks(h) {
                        single
                    } else {
                        msg
                    };
                    post(h, posted, wparam, client_lparam(h, screen))?;
                    self.grab = grab;
                    self.pointer.posted(&m);
                    if is_press(posted) {
                        // Keys typed next go to the window clicked.
                        self.clicked = Some(h.0 as isize);
                        self.pressed = Some(Instant::now());
                        focus = None;
                    }
                }
                Msg::Wheel { msg, x, y, delta } => {
                    let screen = screen_point(x, y);
                    let h = window_at(screen, target)?;
                    post(h, msg, ((delta as u16) as usize) << 16, screen_lparam(h, screen))?;
                }
                Msg::Key { msg, vk } => {
                    let h = match focus {
                        Some(h) => h,
                        None => *focus.insert(focus_window(target, self.clicked, self.just_clicked())?),
                    };
                    // SAFETY: a pure mapping call.
                    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
                    let extended = keys::EXTENDED_VKS.contains(&vk);
                    post(h, msg, vk as usize, background::key_lparam(msg, scan, extended))?;
                }
                Msg::Char { unit } => {
                    let h = match focus {
                        Some(h) => h,
                        None => *focus.insert(focus_window(target, self.clicked, self.just_clicked())?),
                    };
                    post(h, background::WM_CHAR, unit as usize, 1)?;
                }
                Msg::Sleep { ms } => std::thread::sleep(Duration::from_millis(ms)),
            }
        }
        if lock.0 {
            // Kept until the target has handled the click: its focus has
            // settled (a control's SetFocus activates its window first).
            let start = Instant::now();
            let _ = focus_window(target, self.clicked, true);
            std::thread::sleep(LOCK_AT_LEAST.saturating_sub(start.elapsed()));
        }
        drop(lock);
        Ok("pid-events")
    }
}

fn input(r: &Record) -> Option<INPUT> {
    Some(match *r {
        Record::Mouse { dx, dy, data, flags } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Key { vk, scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Sleep { .. } => return None,
    })
}

/// One SendInput call; returns how many records Windows accepted.
fn send(records: &[Record]) -> usize {
    let inputs: Vec<INPUT> = records.iter().filter_map(input).collect();
    if inputs.is_empty() {
        return records.len();
    }
    // SAFETY: a slice of fully initialized INPUT records.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) as usize }
}

/// The virtual screen and the foreground thread's keyboard layout.
fn screen_and_layout() -> (keys::VirtualScreen, HKL) {
    // SAFETY: system metrics and the foreground thread's layout are plain reads.
    unsafe {
        let screen = [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        (screen, GetKeyboardLayout(thread))
    }
}

fn layout_fn(layout: HKL) -> impl Fn(char) -> Option<i16> {
    move |c| {
        let mut units = [0u16; 2];
        // SAFETY: VkKeyScanExW is a pure lookup in the layout.
        (c.encode_utf16(&mut units).len() == 1).then(|| unsafe { VkKeyScanExW(units[0], layout) })
    }
}

impl WinInput {
    fn drive(&mut self, events: &[PlannedEvent], target: Option<TargetBinding>) -> Result<&'static str, String> {
        // SAFETY: GetAsyncKeyState only reads key state.
        keys::modifier_guard(
            &|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
            &keys::held_vks(&self.held),
        )?;
        if let Some(target) = target {
            // Private mode: the pointer and the keys stay on the bound app,
            // as in background mode. Checked before anything is sent.
            let mut cursor = POINT::default();
            // SAFETY: plain reads; results are checked before use.
            let (cursor, front) = unsafe {
                let _ = GetCursorPos(&mut cursor);
                (cursor, GetForegroundWindow())
            };
            let on_target = |x: f64, y: f64| {
                // SAFETY: a plain query; the window is checked against the target.
                owned_by(
                    unsafe {
                        WindowFromPoint(POINT {
                            x: x.floor() as i32,
                            y: y.floor() as i32,
                        })
                    },
                    target,
                )
            };
            keys::require_on_target(
                events,
                (cursor.x as f64, cursor.y as f64),
                &on_target,
                owned_by(front, target),
            )?;
        }
        let (screen, layout) = screen_and_layout();
        // Checked again before each typed character after the first (#939
        // review): Esc, a takeover, a held modifier or another window in
        // front stops the line within one pause.
        let user_input = monitor::user_input_count;
        // SAFETY: GetAsyncKeyState only reads key state.
        let modifiers =
            |held: &Held| keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &keys::held_vks(held));
        // SAFETY: a plain read.
        let front = || unsafe { GetForegroundWindow() }.0 as isize;
        let on_target = |w: isize| target.is_none_or(|t| owned_by(HWND(w as *mut _), t));
        let mut watch = keys::TypingWatch::new(&user_input, &modifiers, &front, &on_target);
        keys::drive(
            events,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut send,
            &mut |ms| std::thread::sleep(Duration::from_millis(ms)),
            &mut |ms, held| {
                std::thread::sleep(Duration::from_millis(ms));
                watch.check(held)
            },
        )?;
        Ok("hid-events")
    }
}

impl Input for WinInput {
    fn name(&self) -> &'static str {
        "win32"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        match mode {
            Mode::Background => self.background(events, target.ok_or("no_target_app")?),
            Mode::Drive => self.drive(events, target),
            Mode::DryRun | Mode::Guide => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    /// Drive mode's held keys and buttons, then the buttons the Background
    /// pointer holds.
    fn held(&self) -> Vec<String> {
        let mut names = self.held.names();
        for b in background::button_names(self.pointer.buttons) {
            if !names.iter().any(|n| n == b) {
                names.push(b.to_string());
            }
        }
        names
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let (mut names, posted) = self.release_pointer(false);
        names.extend(self.release_with(keys::release_records)?);
        posted.map(|()| names)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let (mut names, posted) = self.release_pointer(true);
        names.extend(self.release_with(keys::let_go_records)?);
        posted.map(|()| names)
    }
}

type Records = fn(&Held, keys::VirtualScreen, &dyn Fn(char) -> Option<i16>) -> Vec<keys::Record>;

impl WinInput {
    /// Lets go of the buttons the Background pointer holds: their button
    /// ups ([`background::release_messages`]; for a stop, `back`, first a
    /// move back to where they went down) posted to the window they went
    /// down in, when that window is still the target's. The state is
    /// cleared either way (a window that is gone needs no button up).
    /// Returns the buttons' names and whether the posts went out.
    fn release_pointer(&mut self, back: bool) -> (Vec<String>, Result<(), String>) {
        let names: Vec<String> = background::button_names(self.pointer.buttons)
            .into_iter()
            .map(String::from)
            .collect();
        if names.is_empty() {
            self.grab.clear();
            return (names, Ok(()));
        }
        let msgs = background::release_messages(&self.pointer, back);
        let window = self.grab.held().map(probe::hwnd);
        self.grab.clear();
        let mut posted = Ok(());
        // The grabbed window was the target's when it was pressed; checked
        // again, as every post is (the app may have exited since).
        if let (Some(h), Some(target)) = (window, self.bound)
            && owned_by(h, target)
        {
            for m in &msgs {
                if let Msg::Mouse { msg, x, y, wparam } = *m
                    && post(h, msg, wparam, client_lparam(h, screen_point(x, y))).is_err()
                {
                    posted = Err(format!("input: Windows blocked releasing {}", names.join(", ")));
                    break;
                }
                self.pointer.posted(m);
            }
        }
        self.pointer.buttons = 0;
        self.pointer.pressed_at = None;
        (names, posted)
    }

    fn release_with(&mut self, records_for: Records) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let (screen, layout) = screen_and_layout();
        let records = records_for(&self.held, screen, &layout_fn(layout));
        // Forget them either way: retrying a blocked release would only repeat.
        self.held.clear();
        if send(&records) < records.len() {
            return Err(format!("input: Windows blocked releasing {}", names.join(", ")));
        }
        Ok(names)
    }
}
