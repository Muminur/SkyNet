//! What `client.state` tells of this desktop: the app in front and what the
//! control keys would reach is, and where the pointer is when the person asks
//! for something. What of it may leave the client is decided in the core
//! (`privacy::frontmost_for_wire`, `privacy::focus_for_wire`).
//!
//! The focus is read on a thread of its own with a deadline
//! ([`crate::bounded`]): one element and the chain of its parents, never a
//! search of a window and never a value. What cannot be read, and a focus
//! whose meaning its name does not give (a browser's page, a control in a
//! dialog: "OK" may delete), is `Unknown`, for which the brain asks.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use skynet_client_core::backend::{Focused, FrontApp, PointerAt};
use skynet_client_core::privacy::{TargetBinding, listed_role};
use skynet_client_core::protocol::Mode;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement, TreeScope_Element, UIA_AriaRolePropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_FrameworkIdPropertyId,
    UIA_HelpTextPropertyId, UIA_IsDialogPropertyId, UIA_IsPasswordPropertyId, UIA_NamePropertyId,
    UIA_NativeWindowHandlePropertyId, UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_RuntimeIdPropertyId,
};
use windows::Win32::System::Variant::VariantToInt32Array;
use windows::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetPhysicalCursorPos, GetWindow, GetWindowDisplayAffinity,
    GetWindowLongPtrW, IsWindowVisible, WS_EX_DLGMODALFRAME,
};
use windows::core::BSTR;

use super::{desktop, front, input, probe};
use crate::bounded::{Later, Slots, bounded, later};
use crate::uia::control;
use crate::{apps, secure, uia, winlist};

/// How long an app has to say what has the focus in it. One read at a time in
/// each app: one that hangs is asked no more until that call came back.
const READ_DEADLINE: Duration = Duration::from_secs(1);
static READS: Slots = Slots::new(1);
/// The same for the look right before a line is posted ([`now`]): a read for
/// `client.state` that hangs, or just runs, does not stand in its way.
static CHECKS: Slots = Slots::new(2);

/// The app instance that process is now.
fn binding(pid: u32) -> Option<TargetBinding> {
    probe::start_time(pid).map(|start_time| TargetBinding { pid, start_time })
}

/// The app's name as `open` and the notes know it: its description, else its
/// file name. An image's description is read once.
fn app_name(pid: u32) -> Option<String> {
    static NAMES: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(Mutex::default);
    let image = probe::image_path(pid)?;
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let known = names.entry(image.to_lowercase()).or_insert_with(|| desktop::description(&image));
    Some(known.clone().filter(|d| !d.trim().is_empty()).unwrap_or_else(|| apps::exe_stem(&image).to_string()))
}

/// The window asks to be left out of pictures of the screen, so of what is in
/// it nothing is told that the frames do not show.
fn hides(h: HWND) -> bool {
    let mut affinity = 0;
    // SAFETY: fills `affinity`; a window that is gone is an error.
    unsafe { GetWindowDisplayAffinity(h, &mut affinity) }.is_ok() && affinity != 0
}

/// The app in front; with a window of this process in front, the one that
/// gets the front back ([`front::behind`]). None for Windows' own surfaces.
/// Without its name when its window [`hides`].
pub fn front_app() -> Option<FrontApp> {
    let h = front::behind()?;
    let raw = probe::raw_window(h);
    if winlist::is_shell(&raw.class) || !raw.on_screen() {
        return None;
    }
    let (pid, _) = winlist::owner(&raw);
    let name = if hides(h) { None } else { app_name(pid) };
    Some(FrontApp { owner: binding(pid)?, name, rect: raw.rect() })
}

/// Where the pointer is now, in physical pixels, and the app under it. None
/// over this process's own windows (the popover the request is typed in).
pub fn pointer() -> Option<PointerAt> {
    let mut p = POINT::default();
    // SAFETY: fills `p`.
    unsafe { GetPhysicalCursorPos(&mut p) }.ok()?;
    let through = |h| input::is_click_through(probe::hwnd(h));
    let raw = winlist::top_at(&probe::raw_windows(), [p.x, p.y], &through).cloned();
    if raw.as_ref().is_some_and(|w| w.pid == std::process::id()) {
        return None;
    }
    let owner = raw.and_then(|w| binding(winlist::owner(&w).0));
    Some(PointerAt { x: f64::from(p.x), y: f64::from(p.y), owner })
}

/// A focus read in progress.
pub struct Read(Option<Later<Focused>>);

impl Read {
    /// Begins to read what the control keys would reach now: the system's
    /// focus in Drive; in Background the control of `target` they are posted
    /// to (`clicked`: the one clicked last).
    pub fn begin(mode: Mode, target: Option<TargetBinding>, clicked: Option<isize>) -> Read {
        Read(question(mode, target, clicked).map(|(app, work)| later(&READS, app, READ_DEADLINE, work)))
    }

    /// What it came to; None: not yet.
    pub fn answer(&self) -> Option<Focused> {
        match &self.0 {
            None => Some(Focused::Unknown),
            Some(read) => read.answer().map(|a| a.unwrap_or(Focused::Unknown)),
        }
    }
}

/// What is asked for `mode`, and of which app.
fn question(
    mode: Mode,
    target: Option<TargetBinding>,
    clicked: Option<isize>,
) -> Option<(u32, Box<dyn FnOnce() -> Focused + Send>)> {
    match (mode, target) {
        (Mode::Background, Some(t)) => Some((t.pid, Box::new(move || posted_focus(t, clicked)))),
        // SAFETY: a plain read.
        (Mode::Drive, _) => Some((probe::pid_of(unsafe { GetForegroundWindow() }), Box::new(system_focus))),
        _ => None,
    }
}

/// What keys go to, waited for, right before a line is posted that counts on
/// it: the control `posted_to` (Background), else what has the system's focus
/// (Drive). Unknown past the deadline, or once `stopped`.
pub fn now(posted_to: Option<HWND>, stopped: &dyn Fn() -> bool) -> Focused {
    let answer = match posted_to {
        Some(h) => {
            let (app, h) = (probe::pid_of(h), h.0 as isize);
            bounded(&CHECKS, app, READ_DEADLINE, stopped, move || {
                let _ = super::init(); // this thread's COM apartment
                control(probe::hwnd(h))
            })
        }
        // SAFETY: a plain read.
        None => bounded(&CHECKS, probe::pid_of(unsafe { GetForegroundWindow() }), READ_DEADLINE, stopped, system_focus),
    };
    answer.unwrap_or(Focused::Unknown)
}

/// Drive: the element that has the system's focus, while the same window is
/// in front before and after.
fn system_focus() -> Focused {
    let _ = super::init(); // this thread's COM apartment
    // SAFETY: a plain read.
    let in_front = || unsafe { GetForegroundWindow() };
    let front = in_front();
    if front.0.is_null() || front::is_own(front) {
        return Focused::Unknown;
    }
    let focused = match password_window(input::keys_window()) {
        Some(owner) => Focused::Password { owner },
        None => read(front, false, |uia, cache| {
            // SAFETY: asks UI Automation for one element, with its properties.
            unsafe { uia.GetFocusedElementBuildCache(cache) }.ok()
        }),
    };
    if in_front() == front { focused } else { Focused::Unknown }
}

/// Background: the control of `target` keys are posted to.
fn posted_focus(target: TargetBinding, clicked: Option<isize>) -> Focused {
    let _ = super::init(); // this thread's COM apartment
    input::focus_window(target, clicked, false).map_or(Focused::Unknown, control)
}

/// The control `h`. Only one that is itself what has the focus: a window that
/// draws its controls itself (a browser, a Store app) does not say which of
/// them has it.
fn control(h: HWND) -> Focused {
    if let Some(owner) = password_window(h) {
        return Focused::Password { owner };
    }
    let root = probe::hwnd(input::root_of(h));
    if h == root {
        return Focused::Unknown;
    }
    read(root, true, |uia, cache| {
        // SAFETY: a window handle just checked; a stale one is an error.
        unsafe { uia.ElementFromHandleBuildCache(h, cache) }.ok()
    })
}

/// The app of `h` when that is a classic edit control for a password.
fn password_window(h: HWND) -> Option<TargetBinding> {
    // SAFETY: a plain query; a stale handle answers 0.
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    (secure::classic(&probe::class_name(h), style) == Some(true)).then(|| binding(probe::pid_of(h)))?
}

/// The element `find` gives, in the top-level window `root`. `whole`: a
/// window and not one of its parts, so only a control without parts counts.
fn read(
    root: HWND,
    whole: bool,
    find: impl FnOnce(&IUIAutomation, &IUIAutomationCacheRequest) -> Option<IUIAutomationElement>,
) -> Focused {
    describe(root, whole, find).unwrap_or(Focused::Unknown)
}

fn describe(
    root: HWND,
    whole: bool,
    find: impl FnOnce(&IUIAutomation, &IUIAutomationCacheRequest) -> Option<IUIAutomationElement>,
) -> Option<Focused> {
    let uia = input::uia_client()?;
    let cache = cached(
        &uia,
        &[
            UIA_IsPasswordPropertyId,
            UIA_ProcessIdPropertyId,
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_HelpTextPropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_FrameworkIdPropertyId,
            UIA_ClassNamePropertyId,
            UIA_RuntimeIdPropertyId,
        ],
    )?;
    let e = find(&uia, &cache)?;
    let text = |t: windows::core::Result<BSTR>| t.unwrap_or_default().to_string();
    // SAFETY: cached reads on an element with all of these in its cache.
    unsafe {
        let password = e.CachedIsPassword().ok()?.as_bool();
        let pid = u32::try_from(e.CachedProcessId().ok()?).ok()?;
        if pid == std::process::id() {
            return None;
        }
        let owner = binding(pid)?;
        if password {
            return Some(Focused::Password { owner });
        }
        let control_type = e.CachedControlType().ok()?.0;
        let web = secure::web_framework(&text(e.CachedFrameworkId())) || secure::web_class(&text(e.CachedClassName()));
        let role = uia::role(control_type);
        let page = web && secure::bare_focus(control_type, false);
        if !listed_role(role) || page || (whole && !single(control_type)) || !plain_window(root, owner) {
            return None;
        }
        if !winlist::plainly_in(parents(&uia, &e)?, root.0 as isize) {
            return None;
        }
        // As in the element table: with a password field inside it is one.
        if control_type == control::COMBO_BOX {
            match input::search_password(&uia, &e) {
                secure::Scan::Found => return Some(Focused::Password { owner }),
                secure::Scan::NoneFound => {}
                _ => return None,
            }
        }
        let r = e.CachedBoundingRectangle().ok()?;
        Some(Focused::Element {
            role: role.into(),
            name: full_name(&text(e.CachedName()), &text(e.CachedHelpText())),
            owner,
            rect: [r.left, r.top, r.right - r.left, r.bottom - r.top].map(f64::from),
            id: format!("{:x} {:?}", root.0 as isize, runtime_id(&e)?),
        })
    }
}

/// The element's name with its help text, which may say what the name does
/// not (a bin for a name, "Delete" for the help): the gate judges by both.
fn full_name(name: &str, help: &str) -> String {
    match (name.trim(), help.trim()) {
        (name, help) if name.contains(help) => name.into(),
        ("", help) => help.into(),
        (name, help) => format!("{name} ({help})"),
    }
}

/// What UI Automation tells this element from every other of its time by.
fn runtime_id(e: &IUIAutomationElement) -> Option<Vec<i32>> {
    let (mut id, mut n) = ([0; 64], 0);
    // SAFETY: a cached read, then a copy of its numbers into `id`.
    unsafe {
        let v = e.GetCachedPropertyValue(UIA_RuntimeIdPropertyId).ok()?;
        VariantToInt32Array(&v, &mut id, &mut n).ok()?;
    }
    id.get(..n as usize).filter(|id| !id.is_empty()).map(<[i32]>::to_vec)
}

/// A control that is one window and has no parts that take the focus.
fn single(control_type: i32) -> bool {
    use control::*;
    matches!(control_type, BUTTON | CHECK_BOX | RADIO_BUTTON | EDIT | DOCUMENT | COMBO_BOX | SPLIT_BUTTON | SLIDER)
}

/// A request for these properties of one element.
fn cached(uia: &IUIAutomation, properties: &[UIA_PROPERTY_ID]) -> Option<IUIAutomationCacheRequest> {
    // SAFETY: a new request of this client, filled before anything uses it.
    unsafe {
        let cache = uia.CreateCacheRequest().ok()?;
        for p in properties {
            cache.AddProperty(*p).ok()?;
        }
        cache.SetTreeScope(TreeScope_Element).ok()?;
        Some(cache)
    }
}

/// The top-level window `root` is an ordinary one of `owner`: no dialog, none
/// that belongs to another window (as dialogs do), and none that [`hides`].
fn plain_window(root: HWND, owner: TargetBinding) -> bool {
    // SAFETY: plain queries. (Some programs own their main window through a hidden one.)
    let (owned, ex) = unsafe {
        (
            GetWindow(root, GW_OWNER).is_ok_and(|o| IsWindowVisible(o).as_bool()),
            GetWindowLongPtrW(root, GWL_EXSTYLE) as u32,
        )
    };
    !owned
        && ex & WS_EX_DLGMODALFRAME.0 == 0
        && probe::class_name(root) != winlist::DIALOG_CLASS
        && winlist::owner(&probe::raw_window(root)).0 == owner.pid
        && !hides(root)
}

/// What is around `e`, inside out, for [`winlist::plainly_in`].
fn parents(uia: &IUIAutomation, e: &IUIAutomationElement) -> Option<impl Iterator<Item = Option<winlist::Parent>>> {
    let cache = cached(
        uia,
        &[
            UIA_ControlTypePropertyId,
            UIA_NativeWindowHandlePropertyId,
            UIA_IsDialogPropertyId,
            UIA_AriaRolePropertyId,
            UIA_IsPasswordPropertyId,
        ],
    )?;
    // SAFETY: a walker of this client.
    let walker = unsafe { uia.ControlViewWalker() }.ok()?;
    let mut here = e.clone();
    let mut step = move || {
        // SAFETY: one step up from an element of this client, then cached reads.
        // Above the desktop there is nothing: an error like any other here.
        unsafe {
            here = walker.GetParentElementBuildCache(&here, &cache).ok()?;
            let window = here.CachedNativeWindowHandle().unwrap_or_default();
            let aria = here.CachedAriaRole().unwrap_or_default().to_string().to_ascii_lowercase();
            let dialog = here.GetCachedPropertyValue(UIA_IsDialogPropertyId);
            Some(winlist::Parent {
                window: window.0 as isize,
                class: if window.0.is_null() { String::new() } else { probe::class_name(window) },
                is_window: here.CachedControlType().ok()?.0 == control::WINDOW,
                dialog: aria.contains("dialog") || dialog.is_ok_and(|v| bool::try_from(&v).unwrap_or(false)),
                password: here.CachedIsPassword().ok()?.as_bool(),
            })
        }
    };
    Some(std::iter::from_fn(move || Some(step())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_goes_with_its_help_text() {
        assert_eq!(full_name(" Save ", ""), "Save");
        assert_eq!(full_name("", "Delete item"), "Delete item");
        assert_eq!(full_name("\u{e74d}", "Delete item"), "\u{e74d} (Delete item)");
        assert_eq!(full_name("Save as", "Save"), "Save as");
        assert_eq!(full_name(&"n".repeat(500), "Delete").len(), 509, "never cut: too long is not told at all");
    }
}
