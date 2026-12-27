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
//! and released (`keys::drive`, `Input::release_all`), and what Windows would
//! not let go is tried again on every poll (`Input::retry_release`). The
//! window in front, the modifiers and the user's own input are looked at once
//! more after every password check, right before the keys go out.
//! One line never takes longer than [`keys::LINE_LIMIT`].
//! In both modes, keys and text never go to a password field, or to a focus
//! that cannot be checked, unless the user confirmed the line for it
//! (`Input::confirm_secure_entry`, [`crate::secure`],
//! `safety::secure_entry`); a confirmed line never goes to a field known not
//! to be one. The check runs before the first key, and again before each
//! part of typed text after a Tab or line break ([`SEGMENT_SETTLE`] after
//! it): a refusal says how many characters went out first
//! (`Input::take_typed`). The same check answers the brain's question about
//! the focus (`Input::focus_kind`).

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use skynet_client_core::backend::{Focused, FrontApp, Input};
use skynet_client_core::plan::{Held, PlannedEvent};
use skynet_client_core::privacy::TargetBinding;
use skynet_client_core::protocol::{FOCUS_CHANGED, FOCUS_MOVED, FocusKind, Mode};
use skynet_client_core::safety;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomation2, IUIAutomationElement, TreeScope_Subtree, UIA_ControlTypePropertyId,
    UIA_HasKeyboardFocusPropertyId, UIA_IsPasswordPropertyId,
};
use windows::core::Interface;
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
    GetAncestor, GetClassLongPtrW, GetClientRect, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
    GetSystemMetrics, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, LSFW_LOCK, LSFW_UNLOCK,
    LockSetForegroundWindow, PostMessageW, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WindowFromPoint,
};

use super::{focus, front, monitor, probe};
use crate::background::{self, Msg};
use crate::bounded::{Slots, bounded};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::secure;
use crate::uia::control;
use crate::winlist;

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it. In background mode: the
/// pointer the posted messages describe, the window a held button went
/// down in, and the control the last click landed in (keys go there).
#[derive(Default)]
pub struct WinInput {
    held: Held,
    /// Windows blocked a release: what `held` still names is let go of on
    /// the next poll (`Input::retry_release`), and before the next line.
    stuck: bool,
    pointer: background::Pointer,
    grab: background::Grab,
    clicked: Option<isize>,
    /// When that click went out (keys right after it wait for the focus).
    pressed: Option<Instant>,
    /// The target the last Background line went to (a stop lets go there).
    bound: Option<TargetBinding>,
    /// The user confirmed the line being posted as keys into a password
    /// field (`Input::confirm_secure_entry`); false for every other line.
    secure_ok: bool,
    /// The last post was refused by the password-field floor after this
    /// many characters of its text (`Input::take_typed`).
    typed: Option<usize>,
    /// The person's Stop (`Input::watch_stop`).
    stop: safety::StopFlag,
    /// When the last line that may move the focus (a click, a Tab or line
    /// break: [`keys::moves_focus`]) went out.
    focus_moved: Option<Instant>,
    /// The focus being read for `client.state` (`Input::begin_focus_read`).
    focus_read: Option<focus::Read>,
    /// What must have the focus for this line (`Input::expect_focus`).
    expected: Option<Focused>,
}

/// `expected` has the focus right now, as far as it can be told in time: the
/// system's, or in Background it is `posted_to`, the control the keys go to.
/// `sent`: how much of the line's text went out before.
fn still_focused(
    expected: &Option<Focused>,
    posted_to: Option<HWND>,
    sent: usize,
    stopped: &dyn Fn() -> bool,
) -> Result<(), String> {
    let Some(e) = expected else { return Ok(()) };
    let there = focus::now(posted_to, stopped).same(e);
    if stopped() {
        return Err(safety::STOPPED_BY_USER.into()); // it ended the look early
    }
    if there { Ok(()) } else { Err(if sent == 0 { FOCUS_CHANGED } else { FOCUS_MOVED }.into()) }
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// How long keys after a click wait at most for the target to move its
/// focus ([`focus_window`]), and how recent a click must be to wait at all.
const FOCUS_SETTLE: Duration = Duration::from_millis(250);
const JUST_CLICKED: Duration = Duration::from_secs(2);

/// How often a wait inside a line looks whether the person stopped it.
const STOP_POLL: Duration = Duration::from_millis(20);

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

/// The window is the bound instance's, or part of the frame Windows draws a
/// Store app in (`probe::owner_of`): the window in front of a Store app is
/// that frame, and it belongs to another process.
fn in_app(h: HWND, target: TargetBinding) -> bool {
    let root = probe::hwnd(root_of(h));
    owned_by(h, target)
        || (!root.0.is_null()
            && winlist::app_pid(probe::pid_of(h), probe::pid_of(root), probe::owner_of(root).0) == target.pid
            && probe::start_time(target.pid) == Some(target.start_time))
}

/// What a top-level window's class and styles say about keys.
fn key_state(h: isize) -> winlist::KeyTop {
    let h = probe::hwnd(h);
    // SAFETY: plain queries on a window handle; a stale one answers 0.
    let (style, ex) = unsafe { (GetWindowLongPtrW(h, GWL_STYLE) as u32, GetWindowLongPtrW(h, GWL_EXSTYLE) as u32) };
    winlist::key_state(&probe::class_name(h), style, ex)
}

/// The top-level window a window sits in (itself for a top-level one).
pub(super) fn root_of(h: HWND) -> isize {
    if h.0.is_null() {
        return 0;
    }
    // SAFETY: a plain query; a stale handle answers null.
    unsafe { GetAncestor(h, GA_ROOT) }.0 as isize
}

/// The target's control that takes keys, inside the target window the
/// last click landed in, else its topmost window (the one the frame shows
/// on top) that takes keys: not one its own modal dialog disabled, not a
/// tooltip ([`winlist::key_top`]). In that window's thread: the focus
/// window; when that is null
/// (the app is in the background, so Windows reports no focus), the
/// caret's window, then the active window, then the clicked control, then
/// the window itself. A candidate in another top-level window of the same
/// thread is passed over. The result must belong to the target.
/// `just_clicked`: a click went out moments ago, so the thread may still be
/// moving its focus; up to [`FOCUS_SETTLE`] is given for it to settle
/// ([`winlist::focus_settled`]) before the candidates are read.
pub(super) fn focus_window(target: TargetBinding, clicked: Option<isize>, just_clicked: bool) -> Result<HWND, String> {
    let windows = probe::windows();
    let order = winlist::paint_order(&windows, target);
    let clicked_top = clicked.map(|c| root_of(probe::hwnd(c)));
    let top = winlist::key_top(&order, clicked_top, &key_state)?;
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

/// A search that found nothing is no error: UI Automation answers it with a
/// null result, which the bindings turn into an error whose code is S_OK (a
/// failure's code is negative). The two must never be taken for each other:
/// "nothing found" is an answer, a failure is not ([`secure::Scan::Failed`]).
pub(super) fn nothing_found(e: &windows::core::Error) -> bool {
    e.code().is_ok()
}

/// A UI Automation client for this thread, which gives an app that does not
/// answer a second.
pub(super) fn uia_client() -> Option<IUIAutomation> {
    // SAFETY: COM is initialized on the calling thread (`win::init`).
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        if let Ok(u2) = uia.cast::<IUIAutomation2>() {
            let _ = u2.SetConnectionTimeout(1000);
            let _ = u2.SetTransactionTimeout(1000);
        }
        Some(uia)
    }
}

/// [`uia_client`], and the element of window `h`. None when it cannot be had
/// (a window that is gone, an app that does not answer within a second).
fn uia_window(h: HWND) -> Option<(IUIAutomation, IUIAutomationElement)> {
    let uia = uia_client()?;
    // SAFETY: `h` is a window the caller checked.
    let window = unsafe { uia.ElementFromHandle(h) }.ok()?;
    Some((uia, window))
}

/// Whether the element `window` or anything under it is a password field:
/// its own IsPassword, then one search that stops at the first. IsPassword
/// only, never a value.
pub(super) fn search_password(uia: &IUIAutomation, window: &IUIAutomationElement) -> secure::Scan {
    use secure::Scan;
    // SAFETY: property reads and one search on elements UI Automation gave.
    unsafe {
        match window.CurrentIsPassword() {
            Ok(password) if password.as_bool() => return Scan::Found,
            Ok(_) => {}
            Err(_) => return Scan::Failed,
        }
        let Ok(password) = uia.CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true)) else {
            return Scan::Failed;
        };
        match window.FindFirst(TreeScope_Subtree, &password) {
            Ok(_) => Scan::Found,
            Err(e) if nothing_found(&e) => Scan::NoneFound,
            Err(_) => Scan::Failed,
        }
    }
}

/// Whether a browser engine draws in window `h`, in a window around it, or
/// in a visible one inside it (a WebView2 in another app).
fn is_web(h: HWND) -> bool {
    ancestry(h).into_iter().any(|a| secure::web_class(&probe::class_name(probe::hwnd(a))))
        || probe::child_classes(h).iter().any(|c| secure::web_class(c))
}

/// Something is under the element, as controls go.
fn has_children(uia: &IUIAutomation, e: &IUIAutomationElement) -> bool {
    // SAFETY: a walk of one step from an element UI Automation gave; nothing
    // there is an error (a null result), as a failure is.
    unsafe { uia.ControlViewWalker().and_then(|w| w.GetFirstChildElement(e)) }.is_ok()
}

/// The page of the browser in the top-level window of `h` is in UI
/// Automation's tree: a document with something in it.
fn page_there(h: HWND) -> bool {
    /// A few pages at most (frames, developer tools).
    const MAX_DOCUMENTS: i32 = 16;
    let Some((uia, window)) = uia_window(probe::hwnd(root_of(h))) else {
        return false;
    };
    // SAFETY: one search on an element UI Automation gave, and its results.
    unsafe {
        let Ok(document) = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(control::DOCUMENT))
        else {
            return false;
        };
        let Ok(found) = window.FindAll(TreeScope_Subtree, &document) else {
            return false;
        };
        (0..found.Length().unwrap_or(0).min(MAX_DOCUMENTS))
            .any(|i| found.GetElement(i).is_ok_and(|d| has_children(&uia, &d)))
    }
}

/// A wait for a browser's page ([`secure::settled`]): [`secure::WEB_POLL`]
/// at a time, false once [`secure::WEB_WAIT`] is over.
fn web_wait() -> impl FnMut() -> bool {
    let end = Instant::now() + secure::WEB_WAIT;
    move || {
        std::thread::sleep(secure::WEB_POLL);
        Instant::now() < end
    }
}

/// [`any_password`], which a browser answers for its page only once that is
/// in the tree. The page is looked for before the password field: one that
/// comes between the two is found by the second.
fn scan(h: HWND) -> secure::Scan {
    use secure::Scan;
    if !is_web(h) {
        return any_password(h);
    }
    let ask = || {
        let there = page_there(h);
        match any_password(h) {
            Scan::NoneFound if !there => Scan::Bare,
            answer => answer,
        }
    };
    secure::settled(Scan::Bare, ask, web_wait())
}

/// Background: whether window `h` (itself and everything under it), or else
/// the top-level window it sits in, holds any password field.
fn any_password(h: HWND) -> secure::Scan {
    use secure::Scan;
    let Some((uia, window)) = uia_window(h) else {
        return Scan::Failed;
    };
    match search_password(&uia, &window) {
        Scan::NoneFound => {}
        found_or_failed => return found_or_failed,
    }
    // SAFETY: a plain query; a stale handle answers null.
    let root = unsafe { GetAncestor(h, GA_ROOT) };
    if root.0.is_null() {
        return Scan::Failed;
    }
    if root == h {
        return Scan::NoneFound;
    }
    match uia_window(root) {
        Some((uia, window)) => search_password(&uia, &window),
        None => Scan::Failed,
    }
}

/// Background: the element in window `h` (itself or under it) that has the
/// keyboard focus, and whether it is a password field. A window that is not
/// in front usually has none: `Nothing`, which is not "no password field".
fn focused_element(h: HWND) -> secure::Focus {
    use secure::Focus;
    // Never more than a few elements have the focus (a container and its leaf).
    const MAX_FOCUSED: i32 = 16;
    let Some((uia, window)) = uia_window(h) else {
        return Focus::Failed;
    };
    // SAFETY: property reads and one search on elements of window `h`.
    unsafe {
        let Ok(focused) = uia.CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &VARIANT::from(true)) else {
            return Focus::Failed;
        };
        let found = match window.FindAll(TreeScope_Subtree, &focused) {
            Ok(found) => found,
            Err(e) if nothing_found(&e) => return Focus::Nothing,
            Err(_) => return Focus::Failed,
        };
        let n = match found.Length() {
            Ok(n) if (0..=MAX_FOCUSED).contains(&n) => n,
            _ => return Focus::Failed,
        };
        if n == 0 {
            return Focus::Nothing;
        }
        let (mut password, mut unread) = (false, false);
        // In a browser: nothing but its window or pane has the focus.
        let mut bare = is_web(h);
        for i in 0..n {
            let Ok(e) = found.GetElement(i) else {
                return Focus::Failed;
            };
            match e.CurrentIsPassword() {
                Ok(b) => password |= b.as_bool(),
                Err(_) => unread = true,
            }
            bare &= e.CurrentControlType().is_ok_and(|t| secure::bare_focus(t.0, true));
        }
        // A password field among them is one; else what cannot be read is not "no".
        if password {
            Focus::Element { password: true }
        } else if unread {
            Focus::Failed
        } else if bare {
            Focus::Bare
        } else {
            Focus::Element { password: false }
        }
    }
}

/// Drive: the system's focused element is where keys go; its IsPassword
/// (and the window's own). A focus, or an IsPassword, that cannot be read
/// is `Failed`. In a browser whose page is not in the tree yet the focus is
/// asked for again for a moment, and then `Bare`.
fn drive_focus(h: HWND) -> secure::Focus {
    use secure::Focus;
    let Some((uia, window)) = uia_window(h) else {
        return Focus::Failed;
    };
    // SAFETY: property reads on the window and on the system's focused element.
    unsafe {
        match window.CurrentIsPassword() {
            Ok(password) if password.as_bool() => return Focus::Element { password: true },
            Ok(_) => {}
            Err(_) => return Focus::Failed,
        }
    }
    let web = is_web(h);
    // The focused element: whether it is a password field, whether a browser
    // engine reports it, its control type, and itself.
    let focused = || -> windows::core::Result<(bool, bool, i32, IUIAutomationElement)> {
        // SAFETY: property reads on the system's focused element.
        unsafe {
            let e = uia.GetFocusedElement()?;
            let masked = e.CurrentIsPassword()?.as_bool();
            let web = web
                || secure::web_framework(&e.CurrentFrameworkId().unwrap_or_default().to_string())
                || secure::web_class(&e.CurrentClassName().unwrap_or_default().to_string());
            let control_type = e.CurrentControlType()?.0;
            Ok((masked, web, control_type, e))
        }
    };
    let ask = || {
        let Ok((masked, web, control_type, e)) = focused() else {
            return Focus::Failed;
        };
        if masked || !web || !secure::bare_focus(control_type, false) {
            return Focus::Element { password: masked };
        }
        if secure::bare_focus(control_type, has_children(&uia, &e)) {
            return Focus::Bare;
        }
        // The page is there: its focus, read again now that it is.
        match focused() {
            Ok((false, _, control_type, _)) if secure::bare_focus(control_type, true) => Focus::Bare,
            Ok((masked, ..)) => Focus::Element { password: masked },
            Err(_) => Focus::Failed,
        }
    };
    secure::settled(Focus::Bare, ask, web_wait())
}

/// How long the UI Automation questions about one line may take in all,
/// before they count as not answered. UI Automation's own timeouts
/// (SetConnectionTimeout, SetTransactionTimeout) do not bound them: a window
/// whose app did not answer held one search for 140 s (the fixture's
/// `--hang-uia`, e2e_background.rs). A search of a big window takes seconds
/// (about a millisecond per classic control, measured there).
const SEARCH_DEADLINE: Duration = Duration::from_secs(5);

/// Searches that may run at once in one app, counting those past their
/// deadline, which cannot be stopped: with that many unanswered, no more are
/// started in it (their lines are refused at once, as for any search that
/// fails). Another app's go on.
static SEARCHES: Slots = Slots::new(3);

/// What window `h`, which keys would go to, is (or holds the focus on): a
/// password field, not one, or unknown. A classic edit control says itself
/// by its style; any other is asked through UI Automation on a thread of its
/// own, within `deadline` (at most [`SEARCH_DEADLINE`]), and what is not
/// answered in time, or cannot be asked (no free search slot, a null
/// window), is Unknown ([`secure::receiver_kind`], [`secure::focus_kind`]).
/// Unknown at once too when `stopped`: a caller that posts then says so.
/// `background`: the Background rules (any password field in `h` or its
/// top-level window, then the element of `h` that has the focus), else
/// Drive's (the system's focus).
fn receiver_kind(h: HWND, background: bool, deadline: Duration, stopped: &dyn Fn() -> bool) -> FocusKind {
    if h.0.is_null() {
        return FocusKind::Unknown;
    }
    // SAFETY: a plain query; a stale handle answers 0.
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let class = probe::class_name(h);
    if let Some(password) = secure::classic(&class, style) {
        return if password { FocusKind::Password } else { FocusKind::Plain };
    }
    let raw = h.0 as isize;
    let kind = bounded(&SEARCHES, probe::pid_of(h), deadline.min(SEARCH_DEADLINE), stopped, move || {
        let _ = super::init(); // this thread's COM apartment
        let h = probe::hwnd(raw);
        if background {
            secure::receiver_kind(&class, style, || scan(h), || focused_element(h))
        } else {
            secure::focus_kind(&class, style, || drive_focus(h))
        }
    });
    kind.unwrap_or(FocusKind::Unknown)
}

/// Drive: the control that has the keyboard focus now, in the foreground
/// window's thread, else the foreground window itself.
pub(super) fn keys_window() -> HWND {
    // SAFETY: plain reads of the foreground window and its thread's focus.
    unsafe {
        let front = GetForegroundWindow();
        let thread = GetWindowThreadProcessId(front, None);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(thread, &mut gui).is_ok() && !gui.hwndFocus.0.is_null() {
            gui.hwndFocus
        } else {
            front
        }
    }
}

/// Drive: what [`keys_window`] is.
fn drive_focus_kind(deadline: Duration, stopped: &dyn Fn() -> bool) -> FocusKind {
    receiver_kind(keys_window(), false, deadline, stopped) // a null window: nothing to tell by, Unknown
}

/// Before each later part of a typed line is checked again
/// ([`skynet_client_core::safety::segments`]), the target gets this long to
/// handle the Tab or line break before it (it may move the focus).
pub const SEGMENT_SETTLE: Duration = Duration::from_millis(100);

/// The waits and checks again of one line, in all: past it, every later
/// part's focus is Unknown (asked for, never typed blind).
const RECHECK_BUDGET: Duration = Duration::from_secs(8);

/// What each later part of a typed line adds to [`RECHECK_BUDGET`]: its wait and a quick check.
const RECHECK_PER_PART: Duration = Duration::from_millis(200);

/// The most one line's checks again may take, however many parts it has:
/// well inside the brain's 30 s wait for the line's result, so a very long
/// text stops part way as unchecked (and says how much it typed) rather
/// than run on after the brain gave up on it.
const RECHECK_BUDGET_CAP: Duration = Duration::from_secs(20);

/// The budget of one line's checks again: [`RECHECK_BUDGET`], and more for
/// each later part (`later_parts`), so a long text with many line breaks
/// still has each part checked rather than called unchecked part way, up to
/// [`RECHECK_BUDGET_CAP`].
fn recheck_budget(parts: usize) -> Duration {
    (RECHECK_BUDGET + RECHECK_PER_PART * u32::try_from(parts).unwrap_or(u32::MAX)).min(RECHECK_BUDGET_CAP)
}

/// The parts of the line's typed text after the first (after each Tab or
/// line break, `safety::segments`): each is checked again.
fn later_parts(events: &[PlannedEvent]) -> usize {
    events
        .iter()
        .map(|e| match e {
            PlannedEvent::Unicode { text } => safety::segments(text).len().saturating_sub(1),
            _ => 0,
        })
        .sum()
}

/// The checks again of one line, within [`recheck_budget`] and before the
/// line's end.
struct Recheck {
    left: Duration,
    end: Option<Instant>,
}

impl Recheck {
    fn new(budget: Duration) -> Recheck {
        Recheck { left: budget, end: None }
    }

    /// The whole line, its typing too, ends by `end` ([`keys::LINE_LIMIT`]).
    fn until(mut self, end: Instant) -> Recheck {
        self.end = Some(end);
        self
    }

    /// Waits [`SEGMENT_SETTLE`], then asks `check` with the time left (its
    /// deadline). Once the budget is spent: Unknown, and nothing is asked.
    fn kind(&mut self, check: impl FnOnce(Duration) -> FocusKind) -> FocusKind {
        let start = Instant::now();
        if let Some(end) = self.end {
            self.left = self.left.min(end.saturating_duration_since(start));
        }
        if self.left <= SEGMENT_SETTLE {
            self.left = Duration::ZERO;
            return FocusKind::Unknown;
        }
        std::thread::sleep(SEGMENT_SETTLE);
        let left = self.left.saturating_sub(start.elapsed());
        let kind = if left.is_zero() { FocusKind::Unknown } else { check(left) };
        self.left = self.left.saturating_sub(start.elapsed());
        kind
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
pub(super) fn is_click_through(h: HWND) -> bool {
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
/// refused, never posted to the target's window around it. So is a point on
/// a window that the target's own modal dialog disabled.
fn window_at(screen: POINT, target: TargetBinding) -> Result<HWND, String> {
    let owned = |h: isize| owned_by(probe::hwnd(h), target);
    let enabled = |h: isize| key_state(h) != winlist::KeyTop::Disabled;
    let windows = probe::windows();
    let point = (screen.x as f64, screen.y as f64);
    let top = winlist::clickable_at(&windows, target, point, &|h| is_click_through(probe::hwnd(h)), &enabled)?;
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
            let top = top.ok_or("off_target_window")?;
            winlist::hit_window(&winlist::descend(top, &|h| children_at(h, screen)), &owned)
        }
        hit => hit,
    };
    match hit {
        winlist::Hit::Window(h) if !enabled(root_of(probe::hwnd(h))) => Err(winlist::BEHIND_DIALOG.into()),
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

/// [`window_at`], where a posted click reaches the control: not on the
/// window's frame ([`background::in_client`]).
fn client_window_at(screen: POINT, target: TargetBinding) -> Result<HWND, String> {
    let h = window_at(screen, target)?;
    let (mut client, mut r) = (screen, RECT::default());
    // SAFETY: valid window and out pointers. Both answer in physical pixels,
    // as this process is per-monitor aware.
    let read = unsafe { ScreenToClient(h, &mut client).as_bool() && GetClientRect(h, &mut r).is_ok() };
    if !read || !background::in_client((client.x, client.y), (r.right, r.bottom)) {
        return Err(background::OUTSIDE_CLIENT.into());
    }
    Ok(h)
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
    /// Whether the person stopped it: Stop, or Esc twice ([`super::stop_watch`]).
    fn stop_watch(&self) -> impl Fn() -> bool + use<> {
        super::stop_watch(self.stop.clone())
    }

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
        // The line's messages, each later part of its typed text (after a
        // Tab or line break) marked with how many characters went before it:
        // the focus is found and checked again there.
        let mut msgs: Vec<(Msg, Option<usize>)> = Vec::new();
        for (before, part) in keys::typed_parts(events) {
            let start = msgs.len();
            msgs.extend(background::messages_with(&part, &self.pointer)?.into_iter().map(|m| (m, None)));
            if before > 0
                && let Some(first) = msgs.get_mut(start)
            {
                first.1 = Some(before);
            }
        }
        let clicks = msgs.iter().any(|(m, _)| matches!(*m, Msg::Mouse { msg, .. } if is_press(msg)));
        let lock = if clicks { ForegroundLock::take() } else { ForegroundLock(false) };
        let mut focus: Option<HWND> = None;
        // The window keys were last checked against for a password field
        // (again after every click: it may move the focus inside a window).
        let mut checked: Option<HWND> = None;
        // Characters of the line's text sent before the part being posted.
        let mut sent = 0;
        let line_end = Instant::now() + keys::LINE_LIMIT;
        let mut recheck = Recheck::new(recheck_budget(later_parts(events))).until(line_end);
        let secure_ok = self.secure_ok;
        // Stop and Esc twice end the line between two messages.
        let stopped = self.stop_watch();
        for (m, part) in msgs {
            if stopped() && !background::completes(&m) {
                return Err(safety::STOPPED_BY_USER.into());
            }
            if let Some(before) = part {
                // The Tab or line break just posted may have moved the focus
                // (to a password field): found and checked again, after a
                // moment for the target to handle it.
                sent = before;
                let (clicked, just) = (self.clicked, self.just_clicked());
                let mut found = None;
                let kind = recheck.kind(|left| {
                    let h = focus_window(target, clicked, just);
                    let kind = match &h {
                        Ok(h) => receiver_kind(*h, true, left, &stopped),
                        Err(_) => FocusKind::Unknown,
                    };
                    found = Some(h);
                    kind
                });
                // A stop ends the check early: it is a stop, not a focus that cannot be checked.
                if stopped() && !background::completes(&m) {
                    return Err(safety::STOPPED_BY_USER.into());
                }
                // Past the budget the focus was not asked about: still found, to post to.
                let h = match found {
                    Some(h) => h?,
                    None => focus_window(target, clicked, just)?,
                };
                let there = || still_focused(&self.expected, Some(h), sent, &stopped);
                if let Err(e) = safety::secure_entry(kind, secure_ok).and_then(|()| there()) {
                    self.typed = Some(sent);
                    return Err(e);
                }
                focus = Some(h);
                checked = Some(h);
            }
            if secure::enters(&m) {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(target, self.clicked, self.just_clicked())?),
                };
                if checked != Some(h) {
                    // Before anything is typed there: never into a password
                    // field the user did not confirm this line for.
                    let left = line_end.saturating_duration_since(Instant::now());
                    let kind = receiver_kind(h, true, left, &stopped);
                    if stopped() && !background::completes(&m) {
                        return Err(safety::STOPPED_BY_USER.into());
                    }
                    let there = || still_focused(&self.expected, Some(h), sent, &stopped);
                    if let Err(e) = safety::secure_entry(kind, secure_ok).and_then(|()| there()) {
                        self.typed = Some(sent);
                        return Err(e);
                    }
                    checked = Some(h);
                }
            }
            match m {
                Msg::Mouse { msg, x, y, wparam } => {
                    let screen = screen_point(x, y);
                    // While a button is held, the window it went down in
                    // (mouse capture), else the target's control under the point.
                    let mut grab = self.grab.clone();
                    let under = || client_window_at(screen, target).map(|h| h.0 as isize);
                    let h = probe::hwnd(grab.window(wparam, under)?);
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
                        checked = None;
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
                Msg::Sleep { ms } => {
                    let end = Instant::now() + Duration::from_millis(ms);
                    while !stopped() && Instant::now() < end {
                        std::thread::sleep(STOP_POLL.min(end.saturating_duration_since(Instant::now())));
                    }
                }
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
        let line_end = Instant::now() + keys::LINE_LIMIT;
        self.retry_release();
        if self.stuck {
            // A key left down would turn this line's keys into shortcuts.
            return Err("input: Windows still blocks SkyNet from letting go of a key or button it held, so nothing \
                        was sent"
                .into());
        }
        // SAFETY: GetAsyncKeyState only reads key state.
        keys::modifier_guard(
            &|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
            &keys::held_vks(&self.held),
        )?;
        let mut cursor = POINT::default();
        // SAFETY: plain reads; results are checked before use.
        let (cursor, in_front) = unsafe {
            let _ = GetCursorPos(&mut cursor);
            ((cursor.x as f64, cursor.y as f64), GetForegroundWindow())
        };
        // From before the first check: what the user does from here on, or
        // another window that comes to the front, stops the line.
        let user_input = monitor::user_input_count;
        // SAFETY: GetAsyncKeyState only reads key state.
        let modifiers =
            |held: &Held| keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &keys::held_vks(held));
        // SAFETY: a plain read.
        let front_now = || unsafe { GetForegroundWindow() }.0 as isize;
        let on_target = |w: isize| {
            let w = probe::hwnd(w);
            target.map_or_else(|| !front::is_own(w), |t| in_app(w, t))
        };
        let mut watch = keys::TypingWatch::new(&user_input, &modifiers, &front_now, &on_target);
        if !events.iter().any(|e| matches!(e, PlannedEvent::MouseDown { .. })) {
            // A click in the line itself may bring its window forward.
            watch = watch.from_window(in_front.0 as isize);
        }
        // SAFETY: a plain query; the window is checked by the callers.
        let window_there = |x: f64, y: f64| unsafe {
            WindowFromPoint(POINT {
                x: x.floor() as i32,
                y: y.floor() as i32,
            })
        };
        match target {
            // Private mode: the pointer and the keys stay on the bound app,
            // as in background mode. Checked before anything is sent.
            Some(target) => keys::require_on_target(
                events,
                cursor,
                &|x, y| in_app(window_there(x, y), target),
                in_app(in_front, target),
            )?,
            // Full screen: any window but SkyNet's own.
            None => keys::refuse_own_windows(
                events,
                cursor,
                self.held.release_events().iter().any(|e| matches!(e, PlannedEvent::MouseUp { .. })),
                &|x, y| front::is_own(window_there(x, y)),
                front::is_own(in_front),
            )?,
        }
        let (screen, layout) = screen_and_layout();
        let (stop, secure_ok) = (self.stop.clone(), self.secure_ok);
        let expected = self.expected.clone();
        // While text is typed: the focus is looked at again and again.
        let gaps = keys::after_gaps(events);
        let typing = RefCell::new(focus::Typing::new(&gaps, secure_ok, expected.clone()));
        let gap = Cell::new(0);
        let running = || if stop.raised() { Err(safety::STOPPED_BY_USER.to_string()) } else { Ok(()) };
        let stopped = self.stop_watch();
        let refused_at = Cell::new(None);
        // The outcome of a password check made after `sent` characters. A
        // stop ends the check early: it is a stop, and no refusal.
        let allowed = |kind: FocusKind, sent: usize| {
            if stopped() {
                return Err(safety::STOPPED_BY_USER.to_string());
            }
            safety::secure_entry(kind, secure_ok)
                .and_then(|()| still_focused(&expected, None, sent, &stopped))
                .and_then(|()| typing.borrow_mut().begin(&stopped))
                .inspect_err(|_| refused_at.set(Some(sent)))
        };
        if safety::enters_keys(events) {
            // Keys go to whatever has the focus: never a password field the
            // user did not confirm this line for (nor a confirmed line to a
            // field that is not one). Checked before anything is sent. It may
            // take seconds, so the window it was checked in is looked at
            // again right after it.
            let checked = watch.check_after(&self.held, || {
                allowed(drive_focus_kind(SEARCH_DEADLINE, &stopped), 0)
            });
            if let Err(e) = checked.and_then(|()| running()) {
                self.typed = refused_at.get();
                return Err(e);
            }
        }
        // Checked again before each typed character after the first (#939
        // review): Esc, a takeover, a held modifier or another window in
        // front stops the line within one pause.
        let watch = RefCell::new(watch);
        // Typed text is checked again before each part after a Tab or line
        // break: it may have moved the system's focus to a password field.
        let mut recheck = Recheck::new(recheck_budget(later_parts(events))).until(line_end);
        let driven = keys::drive_checked(
            events,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut send,
            &mut |ms| std::thread::sleep(Duration::from_millis(ms)),
            &mut |ms, held| {
                std::thread::sleep(typing.borrow_mut().pause(Duration::from_millis(ms)));
                running()?;
                if Instant::now() >= line_end {
                    return Err(keys::LINE_TOO_LONG.into());
                }
                // Another window in front, or the user's own input, comes first.
                watch.borrow_mut().check(held)?;
                match gaps.get(gap.replace(gap.get() + 1)) {
                    Some(next) if typing.borrow().due(next) => watch.borrow_mut().check_after(held, || {
                        typing.borrow_mut().check(&stopped).inspect_err(|_| refused_at.set(Some(next.typed)))
                    }),
                    _ => Ok(()),
                }
            },
            &mut |before, held| {
                watch.borrow_mut().check_after(held, || {
                    let kind = recheck.kind(|left| drive_focus_kind(left, &stopped));
                    allowed(kind, before)
                })?;
                running()
            },
        );
        if driven.is_err() {
            self.typed = refused_at.get();
            // Everything held was let go of, except what Windows kept down.
            self.stuck = !self.held.is_empty();
        }
        driven?;
        Ok("hid-events")
    }
}

impl Input for WinInput {
    fn name(&self) -> &'static str {
        "win32"
    }

    fn confirm_secure_entry(&mut self, confirmed: bool) {
        self.secure_ok = confirmed;
    }

    fn watch_stop(&mut self, stop: safety::StopFlag) {
        self.stop = stop;
    }

    fn tells_focus_kind(&self) -> bool {
        true
    }

    /// What the floor would decide for the focus now: Background, the
    /// control of the target keys would reach ([`focus_window`]; none found
    /// is Unknown); Drive, the system's focus. A line that may have moved the
    /// focus less than [`SEGMENT_SETTLE`] ago is waited out first.
    fn focus_kind(&mut self, mode: Mode, target: Option<TargetBinding>) -> FocusKind {
        if let Some(wait) = self.focus_moved.map(|t| SEGMENT_SETTLE.saturating_sub(t.elapsed())) {
            std::thread::sleep(wait);
        }
        let stopped = self.stop_watch();
        match (mode, target) {
            (Mode::Background, Some(target)) => match focus_window(target, self.clicked, self.just_clicked()) {
                Ok(h) => receiver_kind(h, true, SEARCH_DEADLINE, &stopped),
                Err(_) => FocusKind::Unknown,
            },
            (Mode::Drive, _) => drive_focus_kind(SEARCH_DEADLINE, &stopped),
            _ => FocusKind::Unknown,
        }
    }

    fn tells_state(&self) -> bool {
        true
    }

    fn expect_focus(&mut self, expected: Option<Focused>) {
        self.expected = expected;
    }

    fn front_app(&mut self) -> Option<FrontApp> {
        focus::front_app()
    }

    fn begin_focus_read(&mut self, mode: Mode, target: Option<TargetBinding>) {
        self.focus_read = Some(focus::Read::begin(mode, target, self.clicked));
    }

    fn focus_read(&mut self) -> Option<Focused> {
        let answer = self.focus_read.as_ref().map_or(Some(Focused::Unknown), focus::Read::answer)?;
        self.focus_read = None;
        Some(answer)
    }

    fn take_typed(&mut self) -> Option<usize> {
        self.typed.take()
    }

    /// An element action through UI Automation (Focus, Invoke, a value set)
    /// may have moved the focus: the next `focus_kind` waits as after a click.
    fn focus_moved(&mut self) {
        self.focus_moved = Some(Instant::now());
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        self.typed = None;
        let posted = match mode {
            Mode::Background => match target {
                Some(target) => self.background(events, target),
                None => Err("no_target_app".into()),
            },
            Mode::Drive => self.drive(events, target),
            Mode::DryRun | Mode::Guide => return Err("bad_command: nothing is posted in this mode".into()),
        };
        if keys::moves_focus(events) {
            // Even when it stopped part way: what went out may move the focus.
            self.focus_moved = Some(Instant::now());
        }
        posted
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
        names.extend(self.release_with(false)?);
        posted.map(|()| names)
    }

    fn retry_release(&mut self) {
        if self.stuck {
            let _ = self.release_with(false);
        }
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let (mut names, posted) = self.release_pointer(true);
        names.extend(self.release_with(true)?);
        posted.map(|()| names)
    }
}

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

    /// Lets go of what Drive holds (`back`: as a stop does, [`keys::let_go`]).
    /// What Windows blocks stays held, and is tried again on the next poll.
    fn release_with(&mut self, back: bool) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            self.stuck = false;
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let (screen, layout) = screen_and_layout();
        self.stuck = !keys::let_go(&mut self.held, Vec::new(), back, screen, &layout_fn(layout), &mut send);
        if self.stuck {
            return Err(format!("input: Windows blocked releasing {}", self.held.names().join(", ")));
        }
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::{Error, HRESULT};

    /// A search that found nothing comes back from UI Automation as a null
    /// result, which the bindings make an error whose code is S_OK; every
    /// failure has a negative code. Mixing them up is the bug this guards:
    /// "nothing found" is an answer ("no password field here"), a failure
    /// is not ("cannot tell", which counts as a password field).
    #[test]
    fn nothing_found_is_told_from_a_failure() {
        assert!(nothing_found(&Error::empty()));
        for code in [
            0x8013_1505u32, // UIA_E_TIMEOUT
            0x8013_1501,    // UIA_E_ELEMENTNOTAVAILABLE
            0x8000_4005,    // E_FAIL
            0x8007_0005,    // E_ACCESSDENIED
            0x8001_0108,    // RPC_E_DISCONNECTED
            0x8000_FFFF,    // E_UNEXPECTED
        ] {
            assert!(!nothing_found(&Error::from_hresult(HRESULT(code as i32))), "{code:#x}");
        }
    }

    /// The waits and checks again of one line share one budget: each waits
    /// for the target first and gets what is left as its deadline; once it
    /// is spent, every later part is Unknown without asking.
    #[test]
    fn checks_again_share_one_budget_and_past_it_the_focus_is_unknown() {
        let mut r = Recheck::new(Duration::from_millis(300));
        let begun = Instant::now();
        let mut deadlines = Vec::new();
        let kind = r.kind(|left| {
            deadlines.push(left);
            std::thread::sleep(Duration::from_millis(150));
            FocusKind::Password
        });
        assert_eq!(kind, FocusKind::Password);
        assert!(begun.elapsed() >= SEGMENT_SETTLE + Duration::from_millis(150), "waited for the target first");
        assert!(deadlines[0] <= Duration::from_millis(200), "the deadline is what is left: {deadlines:?}");
        // About 50 ms left: less than one wait, so no more asking.
        let kind = r.kind(|_| panic!("nothing is asked past the budget"));
        assert_eq!(kind, FocusKind::Unknown);
        assert_eq!(r.kind(|_| FocusKind::Plain), FocusKind::Unknown, "and it stays spent");
        const { assert!(RECHECK_BUDGET.as_secs() == 8 && SEGMENT_SETTLE.as_millis() == 100) };
    }

    /// The checks again end with the line, whatever budget they have left:
    /// the typing between them takes time too.
    #[test]
    fn checks_again_end_with_the_line() {
        let mut r = Recheck::new(RECHECK_BUDGET_CAP).until(Instant::now() + Duration::from_millis(400));
        let kind = r.kind(|left| {
            assert!(left <= Duration::from_millis(300), "{left:?}");
            FocusKind::Plain
        });
        assert_eq!(kind, FocusKind::Plain);
        std::thread::sleep(Duration::from_millis(250)); // typing
        assert_eq!(r.kind(|_| panic!("the line is over")), FocusKind::Unknown);
    }

    /// A long text with many Tabs or line breaks: the budget grows with its
    /// parts, so each still gets its wait and a check of its own (not
    /// "could not check" part way because the line is long).
    #[test]
    fn the_budget_grows_with_the_parts_of_the_line() {
        let text = |breaks: usize| vec![PlannedEvent::Unicode { text: "line\n".repeat(breaks) + "end" }];
        assert_eq!(later_parts(&text(0)), 0);
        assert_eq!(later_parts(&text(90)), 90);
        assert_eq!(recheck_budget(0), RECHECK_BUDGET);
        let parts = 90;
        let mut r = Recheck::new(recheck_budget(later_parts(&text(parts))));
        // Every part waits its settle and takes a quick check: none comes back Unknown.
        for i in 0..parts {
            let kind = r.kind(|left| {
                assert!(left > Duration::ZERO);
                FocusKind::Plain
            });
            assert_eq!(kind, FocusKind::Plain, "part {i}");
        }
        // Never past the cap, well inside the brain's 30 s wait for the result: a text of
        // very many parts stops part way as unchecked rather than outlast that wait.
        assert_eq!(recheck_budget(60), RECHECK_BUDGET + RECHECK_PER_PART * 60);
        assert_eq!(recheck_budget(60), RECHECK_BUDGET_CAP);
        assert_eq!(recheck_budget(300), RECHECK_BUDGET_CAP);
        assert_eq!(recheck_budget(usize::MAX), RECHECK_BUDGET_CAP);
        const { assert!(RECHECK_BUDGET_CAP.as_secs() == 20) };
    }

    /// A focus that cannot be told about is never "plain": a null window,
    /// and a search slot that is not free.
    #[test]
    fn what_cannot_be_asked_is_unknown() {
        assert_eq!(receiver_kind(HWND(std::ptr::null_mut()), true, SEARCH_DEADLINE, &|| false), FocusKind::Unknown);
        assert_eq!(receiver_kind(HWND(std::ptr::null_mut()), false, SEARCH_DEADLINE, &|| false), FocusKind::Unknown);
    }
}