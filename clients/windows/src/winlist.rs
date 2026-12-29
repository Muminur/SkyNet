//! Top-level windows and process identity, pure: the real backend reads the
//! raw values with EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
//! IsIconic, DwmGetWindowAttribute (DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS),
//! GetClassNameW, EnumChildWindows (Store app frames only) and the process
//! image path, and hands them here. Process identity is pid plus creation
//! time (GetProcessTimes); a process counts as alive only while a zero-timeout
//! wait on its handle times out (win/probe.rs), never from its exit time.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::{Duration, Instant};

use skynet_client_core::privacy::{TargetBinding, WindowInfo};

/// A FILETIME (100 ns ticks since 1601) as one number: the process creation
/// time that pins a pid to one process instance.
pub fn filetime(low: u32, high: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// One top-level window as EnumWindows reports it, in z-order (topmost first).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawWindow {
    /// HWND as an integer, so this stays OS-neutral.
    pub hwnd: isize,
    pub pid: u32,
    pub visible: bool,
    /// DWMWA_CLOAKED: on another virtual desktop, or a suspended UWP frame.
    pub cloaked: bool,
    pub iconic: bool,
    /// WS_EX_TOOLWINDOW without WS_EX_APPWINDOW (tooltips, floating palettes
    /// still count: they are the app's pixels; only invisible ones are dropped).
    pub tool: bool,
    /// WS_EX_LAYERED: it may be see-through, so it hides nothing for sure.
    pub layered: bool,
    /// DWMWA_EXTENDED_FRAME_BOUNDS: `[left, top, right, bottom]` in physical
    /// pixels, without the invisible resize borders.
    pub bounds: [i32; 4],
    /// GetClassNameW.
    pub class: String,
    /// A Store app frame's child windows as (class, pid, hwnd); empty otherwise.
    pub hosted: Vec<(String, u32, isize)>,
    /// The window's own process image is ApplicationFrameHost.exe (read only
    /// for windows of FRAME_HOST_CLASS).
    pub frame_host: bool,
}

/// The frame every Store (UWP) app is drawn in. It belongs to
/// ApplicationFrameHost.exe, which all Store apps share.
pub const FRAME_HOST_CLASS: &str = "ApplicationFrameWindow";
/// The Store app's own window inside that frame, owned by the app's process.
pub const CORE_WINDOW_CLASS: &str = "Windows.UI.Core.CoreWindow";
/// The process that draws every Store app frame.
pub const FRAME_HOST_IMAGE: &str = "ApplicationFrameHost.exe";

/// The image path names the Store frame host (any folder, any case).
pub fn is_frame_host_image(image_path: &str) -> bool {
    image_path
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|f| f.eq_ignore_ascii_case(FRAME_HOST_IMAGE))
}

/// The app process a top-level window belongs to, and the window UI
/// Automation starts from. A Store app frame is attributed to the app's own
/// process through its CoreWindow child, so binding Calculator never binds
/// the frame host that draws every Store app. Only a window whose class is
/// the frame's *and* whose process is ApplicationFrameHost.exe is
/// re-attributed: any other program can register that class name. A frame
/// without that child (the app is suspended) stays with the frame host and
/// never matches a Store app target. (From public #75 by Kaviraj19.)
pub fn owner(w: &RawWindow) -> (u32, isize) {
    if w.class == FRAME_HOST_CLASS
        && w.frame_host
        && let Some((_, pid, hwnd)) = w
            .hosted
            .iter()
            .find(|(class, pid, _)| class == CORE_WINDOW_CLASS && *pid != w.pid)
    {
        return (*pid, *hwnd);
    }
    (w.pid, w.hwnd)
}

impl RawWindow {
    pub fn on_screen(&self) -> bool {
        self.visible
            && !self.cloaked
            && !self.iconic
            && self.bounds[2] > self.bounds[0]
            && self.bounds[3] > self.bounds[1]
    }
    pub fn rect(&self) -> [f64; 4] {
        let [l, t, r, b] = self.bounds;
        [l as f64, t as f64, (r - l) as f64, (b - t) as f64]
    }
}

/// Visible windows (not cloaked, not minimized) with their owning app
/// instance; windows whose process start time cannot be read are left out
/// (they can never match a binding). Order kept: topmost first.
pub fn window_infos(raws: &[RawWindow], start_time: &dyn Fn(u32) -> Option<u64>) -> Vec<(isize, WindowInfo)> {
    raws.iter()
        .filter(|w| w.visible)
        .filter_map(|w| {
            let (pid, _) = owner(w);
            let start_time = start_time(pid)?;
            Some((
                w.hwnd,
                WindowInfo {
                    owner: TargetBinding { pid, start_time },
                    rect: w.rect(),
                    on_screen: w.on_screen(),
                },
            ))
        })
        .collect()
}

/// The target's windows to capture in Private mode, bottom first (paint
/// order), so where two of its windows overlap the upper one wins.
pub fn paint_order(windows: &[(isize, WindowInfo)], binding: TargetBinding) -> Vec<(isize, [f64; 4])> {
    windows
        .iter()
        .rev()
        .filter(|(_, w)| w.owner == binding && w.on_screen)
        .map(|(h, w)| (*h, w.rect))
        .collect()
}

const WS_DISABLED: u32 = 0x0800_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

/// The refusal of input to a window that waits for a dialog of its app: a
/// modal dialog disables the windows behind it, and a posted message would
/// reach them all the same, as no click or key of the person can.
pub const BEHIND_DIALOG: &str = "input: post: that window takes no input now: a dialog of the app is open in front of \
                                 it. Answer the dialog first";

/// What a top-level window's class and styles (GWL_STYLE, GWL_EXSTYLE) say
/// about keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyTop {
    /// It takes them.
    Takes,
    /// A tooltip, a shadow or a glow around another window
    /// (WS_EX_TRANSPARENT), or a popup that is never active
    /// (WS_EX_NOACTIVATE): keys go there only after a click in it.
    Helper,
    /// Disabled: a modal dialog of the app is open.
    Disabled,
}

pub fn key_state(class: &str, style: u32, ex_style: u32) -> KeyTop {
    if style & WS_DISABLED != 0 {
        KeyTop::Disabled
    } else if ex_style & (WS_EX_TRANSPARENT | WS_EX_NOACTIVATE) != 0 || class.eq_ignore_ascii_case("tooltips_class32") {
        KeyTop::Helper
    } else {
        KeyTop::Takes
    }
}

/// The target's top-level window that background keys go to: the one the
/// last background click landed in while it is still on screen and enabled,
/// else the topmost one that takes keys (`state`, [`key_state`]; `order` is
/// painted last to first, so the frame shows it on top). Neither a window
/// disabled by its own modal dialog nor a tooltip is one; without any, the
/// refusal. `order` is [`paint_order`]; `clicked` is the clicked window's
/// top-level.
pub fn key_top(
    order: &[(isize, [f64; 4])],
    clicked: Option<isize>,
    state: &dyn Fn(isize) -> KeyTop,
) -> Result<isize, &'static str> {
    let clicked = clicked.filter(|c| order.iter().any(|(h, _)| h == c) && state(*c) != KeyTop::Disabled);
    let topmost = || order.iter().rev().map(|(h, _)| *h).find(|h| state(*h) == KeyTop::Takes);
    clicked.or_else(topmost).ok_or_else(|| {
        if order.iter().any(|(h, _)| state(*h) == KeyTop::Disabled) {
            BEHIND_DIALOG
        } else {
            "off_target_window"
        }
    })
}

/// The control that takes background keys inside the top-level window `top`.
/// `candidates` are the window thread's focus, caret and active windows,
/// each with its own top-level window (0 when Windows reports none). The
/// first that sits inside `top` wins: a process can draw several windows on
/// one thread, and the focus may be in another of them. Then the control
/// the last click landed in (`clicked`, already known to be inside `top`),
/// then `fallback` (the window itself).
pub fn key_window(candidates: &[(isize, isize)], top: isize, clicked: Option<isize>, fallback: isize) -> isize {
    candidates
        .iter()
        .find(|(h, root)| *h != 0 && *root == top)
        .map(|(h, _)| *h)
        .or(clicked)
        .unwrap_or(fallback)
}

/// Whether the focus `candidates` (as for [`key_window`]) have settled
/// after a click on `clicked` inside the top-level window `top`. The
/// target's thread handles a posted click on its own time: until then it
/// reports no focus, and while it activates its window the focus sits on
/// the bare top-level window for a moment before the clicked control takes
/// it. Keys sent to either are lost (seen on a real desktop: `click` then
/// `type` at once typed nothing). Settled: the focus is on a window other
/// than `top`, or the click landed on `top` itself, or there was no click.
pub fn focus_settled(candidates: &[(isize, isize)], top: isize, clicked: Option<isize>) -> bool {
    let focus = candidates.first().map_or(0, |(h, _)| *h);
    match clicked {
        Some(c) if c != top => focus != 0 && focus != top,
        _ => true,
    }
}

/// The target's top-level window under a point (global physical pixels):
/// the topmost of its on-screen windows whose rect holds the point, passing
/// over its click-through ones (`click_through`: WS_EX_TRANSPARENT, such as
/// tooltips and edge glows). Other apps' windows are passed over too: in
/// Background they may cover the target, while the frame shows the target's
/// own windows uncovered.
pub fn target_window_at(
    windows: &[(isize, WindowInfo)],
    binding: TargetBinding,
    (x, y): (f64, f64),
    click_through: &dyn Fn(isize) -> bool,
) -> Option<isize> {
    windows
        .iter()
        .filter(|(_, w)| w.owner == binding && w.on_screen)
        .filter(|(_, w)| {
            let [l, t, width, height] = w.rect;
            x >= l && y >= t && x < l + width && y < t + height
        })
        .find(|(h, _)| !click_through(*h))
        .map(|(h, _)| *h)
}

/// [`target_window_at`] for a click, checked: [`BEHIND_DIALOG`] when the
/// topmost of the target's windows there is disabled.
pub fn clickable_at(
    windows: &[(isize, WindowInfo)],
    binding: TargetBinding,
    point: (f64, f64),
    click_through: &dyn Fn(isize) -> bool,
    enabled: &dyn Fn(isize) -> bool,
) -> Result<Option<isize>, &'static str> {
    match target_window_at(windows, binding, point, click_through) {
        Some(h) if !enabled(h) => Err(BEHIND_DIALOG),
        found => Ok(found),
    }
}

/// The app a window belongs to when it sits in a Store app's frame, whose
/// own process (`frame_pid`) draws the frame for every Store app: `app`, the
/// frame's [`owner`], when the window (`pid`) is the app's or the frame's
/// own. Any other window belongs to its own process.
pub fn app_pid(pid: u32, frame_pid: u32, app: u32) -> u32 {
    if pid == frame_pid { app } else { pid }
}

/// Whether window `hwnd` is still one of the windows on screen: a capture
/// that failed because its window closed is skipped, any other fails the
/// whole frame. An empty list is one that could not be read: it says nothing.
pub fn still_there(raws: &[RawWindow], hwnd: isize) -> bool {
    raws.is_empty() || raws.iter().any(|w| w.hwnd == hwnd && w.on_screen())
}

/// The target's windows that could not be captured, when each was last tried
/// and after what time it is again. They are left black and never waited for
/// again; a capture that cannot be opened is tried after [`TRY_FIRST`], twice
/// as long each time, and in the end every [`TRY_AGAIN`]. A window whose capture is open but shows nothing costs
/// nothing to look at: its first picture is taken as soon as there is one.
#[derive(Debug, Default)]
pub struct Unseen(HashMap<isize, (Instant, Duration)>);

/// A menu or a dialog may be on screen a moment before it has a picture.
pub const TRY_FIRST: Duration = Duration::from_millis(250);
pub const TRY_AGAIN: Duration = Duration::from_secs(5);

impl Unseen {
    /// It could not be captured. True the first time: worth a word in the log.
    pub fn failed(&mut self, hwnd: isize, now: Instant) -> bool {
        match self.0.entry(hwnd) {
            Entry::Vacant(e) => {
                e.insert((now, TRY_FIRST));
                true
            }
            Entry::Occupied(mut e) => {
                let (tried, pause) = *e.get();
                if now.saturating_duration_since(tried) >= pause {
                    e.insert((now, (pause * 2).min(TRY_AGAIN)));
                }
                false
            }
        }
    }

    /// It was captured. True when it could not be before.
    pub fn captured(&mut self, hwnd: isize) -> bool {
        self.0.remove(&hwnd).is_some()
    }

    pub fn has(&self, hwnd: isize) -> bool {
        self.0.contains_key(&hwnd)
    }

    /// Whether its capture may be opened now.
    pub fn may_open(&self, hwnd: isize, now: Instant) -> bool {
        self.0.get(&hwnd).is_none_or(|(tried, pause)| now.saturating_duration_since(*tried) >= *pause)
    }

    /// Only `live` windows are remembered: a handle can be used again.
    pub fn keep(&mut self, live: &[isize]) {
        self.0.retain(|h, _| live.contains(h));
    }
}

const WS_EX_TRANSPARENT: u32 = 0x20;
const BS_TYPEMASK: u32 = 0xF;
const BS_GROUPBOX: u32 = 7;

/// A window a real click passes through to what lies below it: one with
/// WS_EX_TRANSPARENT, or a group box (a BUTTON with BS_GROUPBOX, which
/// answers HTTRANSPARENT and sits above the controls drawn inside it).
/// `style` and `ex_style` are GWL_STYLE and GWL_EXSTYLE, `class` its class.
pub fn click_through(class: &str, style: u32, ex_style: u32) -> bool {
    ex_style & WS_EX_TRANSPARENT != 0 || (class.eq_ignore_ascii_case("Button") && style & BS_TYPEMASK == BS_GROUPBOX)
}

/// The top-level window a real click at `point` (physical pixels) lands in.
/// `raws` is topmost first; `through`: a window it passes through.
pub fn top_at<'a>(raws: &'a [RawWindow], [x, y]: [i32; 2], through: &dyn Fn(isize) -> bool) -> Option<&'a RawWindow> {
    raws.iter().find(|w| {
        let [l, t, r, b] = w.bounds;
        w.on_screen() && l <= x && x < r && t <= y && y < b && !through(w.hwnd)
    })
}

/// Whether a focused element sits plainly in the top-level window `root`:
/// `parents` are what is around it, inside out (None: one could not be read).
/// Not in a dialog or another window inside it (what a button there does its
/// name alone does not say: "OK" may delete), not under a password field, and
/// not when `root` is never met (a popup in a window of its own).
pub fn plainly_in(parents: impl Iterator<Item = Option<Parent>>, root: isize) -> bool {
    /// The most parents looked at.
    const MAX_PARENTS: usize = 40;
    for p in parents.take(MAX_PARENTS) {
        let Some(p) = p else { return false };
        let top = p.window == root;
        if p.dialog || p.password || (p.is_window && !top) || p.class == DIALOG_CLASS {
            return false;
        }
        if top {
            return true;
        }
    }
    false
}

/// The class of Windows' own dialogs.
pub const DIALOG_CLASS: &str = "#32770";

/// What UI Automation says of one element around the focus.
#[derive(Debug, Clone, Default)]
pub struct Parent {
    /// Its window handle, 0 without one, and that window's class.
    pub window: isize,
    pub class: String,
    /// Its control type is Window.
    pub is_window: bool,
    /// It says it is a dialog (IsDialog, or its ARIA role).
    pub dialog: bool,
    pub password: bool,
}

/// The child a real click reaches among a window's children under the
/// point (topmost first, each with whether it is [`click_through`]): the
/// first solid one, else the first click-through one (nothing below it).
pub fn hit_child(children: &[(isize, bool)]) -> Option<isize> {
    children
        .iter()
        .find(|(_, through)| !through)
        .or(children.first())
        .map(|(h, _)| *h)
}

/// When the chain WindowFromPoint gives (the top-level window first) ends on
/// a click-through child (a group box), the parent to look again from with
/// [`descend`], as a real click does. WindowFromPoint does not ask another
/// process's windows WM_NCHITTEST, so it stops at a group box drawn above
/// the radio buttons inside it (seen on a real desktop); a real click goes
/// through to them. None when the deepest window is solid or top-level.
pub fn look_through(chain: &[isize], click_through: &dyn Fn(isize) -> bool) -> Option<isize> {
    match chain {
        [.., parent, last] if click_through(*last) => Some(*parent),
        _ => None,
    }
}

/// How deep [`descend`] goes at most (Windows nests far less).
pub const MAX_DEPTH: usize = 32;

/// From a top-level window down to the deepest child under the point.
/// `children_at` answers a window's direct children under the point,
/// topmost first (visible and enabled ones only), each with whether it is
/// click-through; [`hit_child`] picks one at each level. Returns the chain,
/// the window first.
pub fn descend(top: isize, children_at: &dyn Fn(isize) -> Vec<(isize, bool)>) -> Vec<isize> {
    let mut chain = vec![top];
    while chain.len() < MAX_DEPTH {
        let here = chain[chain.len() - 1];
        match hit_child(&children_at(here)) {
            Some(next) if next != 0 && next != here => chain.push(next),
            _ => break,
        }
    }
    chain
}

/// Where a point lands, from the chain of windows down to it (the
/// top-level window first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The target's own window: messages go there.
    Window(isize),
    /// The deepest window is another process's, drawn inside the target
    /// (WebView2, an embedded viewer): posting to the target's window
    /// around it would do nothing, so nothing is posted.
    Foreign,
    /// No window of the chain is the target's.
    Off,
}

/// The window a message goes to: the deepest of `chain` when it belongs to
/// the target, never another process's window and never its parent.
pub fn hit_window(chain: &[isize], owned: &dyn Fn(isize) -> bool) -> Hit {
    match chain.last() {
        Some(&h) if owned(h) => Hit::Window(h),
        _ if chain.iter().any(|h| owned(*h)) => Hit::Foreign,
        _ => Hit::Off,
    }
}

/// The target's minimized window to show again for Background: none while
/// one of its windows is on screen; else its topmost minimized window that
/// is visible and not cloaked (on this virtual desktop).
pub fn window_to_restore(
    raws: &[RawWindow],
    binding: TargetBinding,
    start_time: &dyn Fn(u32) -> Option<u64>,
) -> Option<isize> {
    let mine = |w: &&RawWindow| {
        let (pid, _) = owner(w);
        pid == binding.pid && start_time(pid) == Some(binding.start_time)
    };
    if raws.iter().filter(|w| w.on_screen()).any(|w| mine(&w)) {
        return None;
    }
    raws.iter()
        .filter(|w| w.visible && w.iconic && !w.cloaked)
        .find(mine)
        .map(|w| w.hwnd)
}

/// Background: every window of the target that a browser engine draws is
/// completely behind other windows. Such a window stops drawing its page
/// until a part of it shows, so its picture stays the old one (measured with
/// Edge: 20 pixels in view are enough). False for other apps: they draw all
/// the same.
pub fn page_covered(raws: &[RawWindow], binding: TargetBinding, start_time: &dyn Fn(u32) -> Option<u64>) -> bool {
    let mut any = false;
    for (i, w) in raws.iter().enumerate().filter(|(_, w)| w.on_screen() && crate::secure::web_class(&w.class)) {
        let (pid, _) = owner(w);
        if pid != binding.pid || start_time(pid) != Some(binding.start_time) {
            continue;
        }
        any = true;
        // What the windows above it leave of it, as rectangles.
        let mut left = vec![w.bounds];
        for above in raws[..i].iter().filter(|a| a.on_screen() && !a.layered) {
            left = left.into_iter().flat_map(|r| without(r, above.bounds)).collect();
        }
        if !left.is_empty() {
            return false;
        }
    }
    any
}

/// The parts of `r` outside `cut`, both `[left, top, right, bottom]`.
fn without(r: [i32; 4], cut: [i32; 4]) -> Vec<[i32; 4]> {
    let [l, t, rr, b] = r;
    let (cl, ct, cr, cb) = (cut[0].max(l), cut[1].max(t), cut[2].min(rr), cut[3].min(b));
    if cl >= cr || ct >= cb {
        return vec![r];
    }
    [[l, t, rr, ct], [l, cb, rr, b], [l, ct, cl, cb], [cr, ct, rr, cb]]
        .into_iter()
        .filter(|p| p[0] < p[2] && p[1] < p[3])
        .collect()
}

/// Windows' own surfaces: the taskbar, the tray's overflow, Start, the
/// desktop. Never "the window the person worked in".
const SHELL_CLASSES: [&str; 8] = [
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "XamlExplorerHostIslandWindow",
    CORE_WINDOW_CLASS,
    "Progman",
    "WorkerW",
];

pub fn is_shell(class: &str) -> bool {
    SHELL_CLASSES.contains(&class)
}

/// The window that gets the front back when one of this process's own
/// windows (the popover, the confirm pill) has it: the last window of
/// another program that had it (`last`), while it is still there, else the
/// topmost ordinary window of another program. `raws` is topmost first.
pub fn front_again(raws: &[RawWindow], own_pid: u32, last: Option<isize>) -> Option<isize> {
    let ordinary = |w: &&RawWindow| {
        w.pid != own_pid && w.on_screen() && !w.iconic && !w.tool && !is_shell(&w.class)
    };
    let mut there = raws.iter().filter(ordinary);
    last.and_then(|h| there.clone().find(|w| w.hwnd == h)).or_else(|| there.next()).map(|w| w.hwnd)
}

/// `--private NAME`: the executable's file stem, case-insensitive
/// (`notepad`, `Notepad.exe` and a full path all match notepad.exe).
pub fn exe_matches(image_path: &str, name: &str) -> bool {
    let file = image_path.rsplit(['\\', '/']).next().unwrap_or(image_path);
    let stem = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file);
    let want = name.rsplit(['\\', '/']).next().unwrap_or(name);
    let want = want
        .strip_suffix(".exe")
        .or_else(|| want.strip_suffix(".EXE"))
        .unwrap_or(want);
    !want.is_empty() && stem.eq_ignore_ascii_case(want)
}

/// Pick the app instance for `--private NAME`: the process of the topmost
/// on-screen window whose executable matches, else of its topmost minimized
/// window (Background shows it again, see [`window_to_restore`]). A window
/// only on another virtual desktop is not taken, and the error says so.
/// `start_time` answers a pid's start time (a process whose start time
/// cannot be read never binds); `image` its image path
/// (QueryFullProcessImageNameW).
pub fn find_target(
    raws: &[RawWindow],
    name: &str,
    start_time: &dyn Fn(u32) -> Option<u64>,
    image: &dyn Fn(u32) -> Option<String>,
) -> Result<TargetBinding, String> {
    let named = |w: &&RawWindow| image(owner(w).0).is_some_and(|p| exe_matches(&p, name));
    let bind = |w: &RawWindow| {
        let (pid, _) = owner(w);
        start_time(pid).map(|start_time| TargetBinding { pid, start_time })
    };
    let on_screen = raws.iter().filter(|w| w.on_screen()).filter(named).find_map(bind);
    let minimized = || {
        raws.iter()
            .filter(|w| w.visible && w.iconic && !w.cloaked)
            .filter(named)
            .find_map(bind)
    };
    if let Some(t) = on_screen.or_else(minimized) {
        return Ok(t);
    }
    if raws.iter().filter(|w| w.visible && w.cloaked).any(|w| named(&w)) {
        return Err(format!(
            "the window of {name:?} is on another virtual desktop (or Windows has hidden it); \
             switch to that desktop or move the window to this one, then choose it again"
        ));
    }
    Err(format!("no open window of an app named {name:?}; start it first"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(hwnd: isize, pid: u32, bounds: [i32; 4]) -> RawWindow {
        RawWindow {
            hwnd,
            pid,
            visible: true,
            bounds,
            ..Default::default()
        }
    }

    #[test]
    fn a_window_that_cannot_be_captured_is_told_once_and_tried_rarely() {
        let t = Instant::now();
        let s = Duration::from_secs;
        let mut u = Unseen::default();
        assert!(u.may_open(5, t) && !u.has(5));
        assert!(u.failed(5, t), "told in the log");
        assert!(u.has(5) && u.may_open(6, t), "only that window");
        // Four looks a second, and it fails each time.
        let mut tries = Vec::new();
        for ms in (250..20_000).step_by(250) {
            let now = t + Duration::from_millis(ms);
            if u.may_open(5, now) {
                tries.push(ms);
            }
            assert!(!u.failed(5, now), "told once: {ms}");
        }
        assert_eq!(tries, [250, 750, 1750, 3750, 7750, 12_750, 17_750]);
        assert!(u.captured(5) && !u.captured(5));
        assert!(u.failed(5, t + s(90)), "a new failure is told again");
        assert!(u.may_open(5, t + s(91)), "and soon tried again");
        u.keep(&[6]);
        assert!(!u.has(5), "closed: its handle may be another window's now");
    }

    #[test]
    fn a_click_lands_in_the_topmost_window_it_does_not_pass_through() {
        let mut minimized = raw(1, 1, [0, 0, 500, 500]);
        minimized.iconic = true;
        let mut cloaked = raw(2, 2, [0, 0, 500, 500]);
        cloaked.cloaked = true;
        // An overlay, a window left of the main monitor, and one below both.
        let all = [minimized, cloaked, raw(3, 3, [-500, -500, 500, 500]), raw(4, 4, [-300, 0, 0, 200]), raw(5, 5, [-400, 0, 400, 400])];
        let at = |p: [i32; 2]| top_at(&all, p, &|h| h == 3).map(|w| w.hwnd);
        assert_eq!(at([-300, 0]), Some(4), "its first pixel");
        assert_eq!(at([-1, 199]), Some(4));
        assert_eq!(at([0, 199]), Some(5), "its right edge is outside");
        assert_eq!(at([-1, 200]), Some(5), "and its bottom edge");
        assert_eq!(at([400, 10]), None, "only what is not there, not shown or passed through");
        assert_eq!(top_at(&all, [400, 10], &|_| false).map(|w| w.hwnd), Some(3));
    }

    #[test]
    fn a_focus_counts_only_plainly_in_its_window() {
        const ROOT: isize = 7;
        let root = || Parent { window: ROOT, is_window: true, class: "Editor".into(), ..Default::default() };
        let pane = Parent::default;
        let placed = |chain: Vec<Option<Parent>>| plainly_in(chain.into_iter(), ROOT);
        assert!(placed(vec![Some(root())]));
        assert!(placed(vec![Some(pane()), Some(pane()), Some(root()), None]), "nothing above it matters");
        // The window is never met: a popup in a top-level window of its own.
        assert!(!placed(vec![]) && !placed(vec![Some(pane())]));
        assert!(!placed(vec![Some(Parent { window: 8, ..root() })]));
        assert!(!placed(vec![Some(pane()), None, Some(root())]), "a step could not be read");
        assert!(!placed((0..50).map(|_| Some(pane())).chain([Some(root())]).collect()), "too deep to tell");
        // A dialog, a window or a password field around it, also when that is the window itself.
        for around in [
            Parent { dialog: true, ..pane() },
            Parent { password: true, ..pane() },
            Parent { is_window: true, ..pane() },
            Parent { window: 9, class: DIALOG_CLASS.into(), ..pane() },
        ] {
            assert!(!placed(vec![Some(around.clone()), Some(root())]), "{around:?}");
        }
        assert!(!placed(vec![Some(Parent { dialog: true, ..root() })]));
        assert!(!placed(vec![Some(Parent { class: DIALOG_CLASS.into(), ..root() })]));
    }

    #[test]
    fn the_front_goes_back_to_the_window_the_person_worked_in() {
        let class = |h, pid, c: &str| RawWindow { class: c.into(), ..raw(h, pid, [0, 0, 100, 100]) };
        let (ours, tray) = (class(1, 7, "Window Class"), class(2, 20, "Shell_TrayWnd"));
        let mut floating = raw(3, 21, [0, 0, 100, 100]);
        floating.tool = true;
        let mut minimized = raw(4, 22, [0, 0, 100, 100]);
        minimized.iconic = true;
        let (player, editor) = (raw(5, 23, [0, 0, 100, 100]), raw(6, 24, [0, 0, 100, 100]));
        let all = [ours.clone(), tray.clone(), floating, minimized, player, editor, class(9, 20, "Progman")];
        assert_eq!(front_again(&all, 7, Some(6)), Some(6), "the last one, even under another");
        assert_eq!(front_again(&all, 7, None), Some(5), "unknown: the topmost ordinary one");
        assert_eq!(front_again(&all, 7, Some(4)), Some(5), "it was minimized since");
        assert_eq!(front_again(&all, 7, Some(1)), Some(5), "never one of ours");
        assert_eq!(front_again(&all, 7, Some(2)), Some(5), "nor the taskbar (the tray icon was clicked)");
        assert_eq!(front_again(&[ours, tray], 7, None), None);
    }

    #[test]
    fn a_browser_completely_behind_other_windows_is_covered() {
        let me = TargetBinding { pid: 9, start_time: 1 };
        let start = |_: u32| Some(1);
        let web = |h, bounds| RawWindow { class: "Chrome_WidgetWin_1".into(), ..raw(h, 9, bounds) };
        let page = web(1, [40, 40, 560, 460]);
        let over = |bounds| raw(2, 5, bounds);
        let covered = |raws: &[RawWindow]| page_covered(raws, me, &start);
        assert!(!covered(std::slice::from_ref(&page)), "nothing above it");
        assert!(covered(&[over([-8, -8, 1928, 1040]), page.clone()]), "a maximized window");
        assert!(!covered(&[page.clone(), over([-8, -8, 1928, 1040])]), "that one is below");
        assert!(!covered(&[over([0, 0, 760, 440]), page.clone()]), "a strip shows");
        assert!(covered(&[over([0, 0, 300, 500]), over([300, 0, 700, 500]), page.clone()]), "two side by side");
        assert!(!covered(&[over([0, 0, 299, 500]), over([300, 0, 700, 500]), page.clone()]), "a gap between them");
        // What hides nothing: see-through, minimized, cloaked, invisible.
        let all = [0, 0, 2000, 2000];
        assert!(!covered(&[RawWindow { layered: true, ..over(all) }, page.clone()]));
        assert!(!covered(&[RawWindow { iconic: true, ..over(all) }, page.clone()]));
        assert!(!covered(&[RawWindow { cloaked: true, ..over(all) }, page.clone()]));
        assert!(!covered(&[RawWindow { visible: false, ..over(all) }, page.clone()]));
        // One of its windows shows: that one is drawn.
        assert!(!covered(&[web(3, [600, 0, 900, 300]), over([0, 0, 580, 500]), page.clone()]));
        // Notepad draws behind others too; another app's browser is not ours.
        assert!(!covered(&[over(all), raw(1, 9, [40, 40, 560, 460])]));
        assert!(!page_covered(&[over(all), page.clone()], TargetBinding { pid: 8, start_time: 1 }, &start));
        assert!(!page_covered(&[over(all), page], TargetBinding { pid: 9, start_time: 2 }, &start), "its pid reused");
    }

    #[test]
    fn filetime_joins_the_halves() {
        assert_eq!(filetime(0x0000_0001, 0x01DB_0000), 0x01DB_0000_0000_0001);
    }

    #[test]
    fn lists_visible_uncloaked_windows_with_their_instance() {
        let mut cloaked = raw(3, 20, [0, 0, 100, 100]);
        cloaked.cloaked = true;
        let mut minimized = raw(4, 10, [0, 0, 100, 100]);
        minimized.iconic = true;
        let mut hidden = raw(5, 10, [0, 0, 100, 100]);
        hidden.visible = false;
        let raws = [
            raw(1, 10, [100, 50, 500, 350]),
            raw(2, 99, [0, 0, 10, 10]),
            cloaked,
            minimized,
            hidden,
        ];
        let start = |pid: u32| (pid != 99).then_some(pid as u64 * 1000);
        let list = window_infos(&raws, &start);
        assert_eq!(list.len(), 3, "hidden and unreadable processes dropped: {list:?}");
        assert_eq!(
            list[0].1,
            WindowInfo {
                owner: TargetBinding {
                    pid: 10,
                    start_time: 10000
                },
                rect: [100.0, 50.0, 400.0, 300.0],
                on_screen: true
            }
        );
        assert!(!list[1].1.on_screen, "cloaked is not on screen");
        assert!(!list[2].1.on_screen, "minimized is not on screen");
    }

    #[test]
    fn a_store_app_frame_belongs_to_the_app_not_the_frame_host() {
        let mut frame = raw(1, 500, [0, 0, 300, 400]);
        frame.class = FRAME_HOST_CLASS.into();
        frame.frame_host = true;
        frame.hosted = vec![
            ("ApplicationFrameTitleBarWindow".into(), 500, 11),
            (CORE_WINDOW_CLASS.into(), 42, 12),
        ];
        assert_eq!(owner(&frame), (42, 12), "the app's process, read from its CoreWindow");
        // The class name alone is not enough: any program can register it.
        let mut imposter = frame.clone();
        imposter.frame_host = false;
        assert_eq!(
            owner(&imposter),
            (500, 1),
            "not ApplicationFrameHost.exe: never re-attributed"
        );
        let list = window_infos(&[frame.clone()], &|pid| Some(pid as u64));
        assert_eq!(
            (list[0].0, list[0].1.owner.pid),
            (1, 42),
            "the frame is listed (captured) as the app's window"
        );
        // Suspended: the CoreWindow is gone, the frame stays with the host.
        frame.hosted.truncate(1);
        assert_eq!(owner(&frame), (500, 1));
        // Only the frame class is re-attributed, never an ordinary window.
        let mut other = raw(2, 7, [0, 0, 1, 1]);
        other.hosted = vec![(CORE_WINDOW_CLASS.into(), 42, 12)];
        assert_eq!(owner(&other), (7, 2));
    }

    #[test]
    fn names_the_frame_host_image_in_any_folder_and_case() {
        assert!(is_frame_host_image(r"C:\Windows\System32\ApplicationFrameHost.exe"));
        assert!(is_frame_host_image(r"C:\WINDOWS\system32\applicationframehost.EXE"));
        // A look-alike name in a writable folder (not a user profile path, which the leak scan refuses).
        assert!(!is_frame_host_image(r"C:\Windows\Temp\ApplicationFrameHost.exe.evil"));
        assert!(!is_frame_host_image(r"C:\x\NotApplicationFrameHost.exe"));
        assert!(!is_frame_host_image(""));
    }

    #[test]
    fn binding_one_store_app_never_captures_another() {
        let frame = |hwnd, app_pid, core| RawWindow {
            class: FRAME_HOST_CLASS.into(),
            frame_host: true,
            hosted: vec![(CORE_WINDOW_CLASS.into(), app_pid, core)],
            ..raw(hwnd, 500, [0, 0, 100, 100])
        };
        let list = window_infos(&[frame(1, 42, 11), frame(2, 43, 12)], &|pid| Some(pid as u64));
        let calculator = TargetBinding {
            pid: 42,
            start_time: 42,
        };
        let order = paint_order(&list, calculator);
        assert_eq!(
            order.iter().map(|(h, _)| *h).collect::<Vec<_>>(),
            vec![1],
            "only Calculator's frame, not every Store app"
        );
        let host = TargetBinding {
            pid: 500,
            start_time: 500,
        };
        assert!(
            paint_order(&list, host).is_empty(),
            "the frame host owns no attributed frame"
        );
    }

    #[test]
    fn private_mode_paints_only_the_target_bottom_first() {
        let me = TargetBinding { pid: 10, start_time: 1 };
        let other = TargetBinding { pid: 11, start_time: 1 };
        let reused = TargetBinding { pid: 10, start_time: 2 };
        let w = |owner, x| WindowInfo {
            owner,
            rect: [x, 0.0, 10.0, 10.0],
            on_screen: true,
        };
        let list = vec![
            (1, w(me, 1.0)),
            (2, w(other, 2.0)),
            (3, w(reused, 3.0)),
            (4, w(me, 4.0)),
        ];
        assert_eq!(
            paint_order(&list, me),
            vec![(4, [4.0, 0.0, 10.0, 10.0]), (1, [1.0, 0.0, 10.0, 10.0])]
        );
    }

    #[test]
    fn keys_go_to_the_focus_then_caret_then_active_window_of_one_window() {
        // (window, its top-level window) for focus, caret, active.
        assert_eq!(key_window(&[(7, 1), (8, 1), (9, 1)], 1, None, 1), 7);
        assert_eq!(
            key_window(&[(0, 0), (8, 1), (9, 1)], 1, None, 1),
            8,
            "no focus (app in the background): the caret's window"
        );
        assert_eq!(key_window(&[(0, 0), (0, 0), (9, 1)], 1, None, 1), 9);
        assert_eq!(
            key_window(&[(0, 0), (0, 0), (0, 0)], 1, None, 1),
            1,
            "the window itself last"
        );
        // One process, one thread, two windows: the focus is in the other
        // document. Keys stay in the window the brain is looking at.
        assert_eq!(
            key_window(&[(7, 2), (8, 2), (2, 2)], 1, Some(5), 1),
            5,
            "the control the last click landed in"
        );
        assert_eq!(key_window(&[(7, 2), (0, 0), (2, 2)], 1, None, 1), 1);
    }

    #[test]
    fn keys_wait_for_the_focus_to_leave_the_bare_window_after_a_click() {
        // A click on control 5 of window 1, not handled yet: no focus.
        assert!(!focus_settled(&[(0, 0), (0, 0), (0, 0)], 1, Some(5)));
        // Activating: the focus is on the window itself for a moment.
        assert!(!focus_settled(&[(1, 1), (0, 0), (1, 1)], 1, Some(5)));
        // The control (or any other one) took it.
        assert!(focus_settled(&[(5, 1), (5, 1), (1, 1)], 1, Some(5)));
        assert!(focus_settled(&[(6, 1), (0, 0), (1, 1)], 1, Some(5)));
        // A click on the bare window, or no click: nothing to wait for.
        assert!(focus_settled(&[(0, 0), (0, 0), (0, 0)], 1, Some(1)));
        assert!(focus_settled(&[(0, 0), (0, 0), (0, 0)], 1, None));
        assert!(focus_settled(&[], 1, None));
    }

    #[test]
    fn keys_follow_the_window_of_the_last_click_else_the_topmost() {
        let order = vec![(4, [0.0, 0.0, 10.0, 10.0]), (1, [20.0, 0.0, 10.0, 10.0])];
        let takes = |_: isize| KeyTop::Takes;
        assert_eq!(key_top(&order, None, &takes), Ok(1), "the topmost (painted last)");
        assert_eq!(key_top(&order, Some(4), &takes), Ok(4), "the window the last click landed in");
        assert_eq!(key_top(&order, Some(9), &takes), Ok(1), "that window is gone or minimized");
        assert_eq!(key_top(&[], Some(4), &takes), Err("off_target_window"));
    }

    #[test]
    fn keys_never_go_behind_a_modal_dialog_or_to_a_tooltip() {
        const DISABLED: u32 = 0x0800_0000;
        assert_eq!(key_state("Notepad", 0x14CF_0000, 0x100), KeyTop::Takes);
        assert_eq!(key_state("Notepad", 0x14CF_0000 | DISABLED, 0x100), KeyTop::Disabled);
        assert_eq!(key_state("SysShadow", 0x9400_0000, 0x0008_0020), KeyTop::Helper, "WS_EX_TRANSPARENT");
        assert_eq!(key_state("Glow", 0x9400_0000, 0x0800_0080), KeyTop::Helper, "WS_EX_NOACTIVATE");
        assert_eq!(key_state("tooltips_class32", 0x9400_0000, 0x88), KeyTop::Helper);

        // Bottom first: the main window, its dialog, the dialog's tooltip.
        let at = [0.0, 0.0, 10.0, 10.0];
        let order = vec![(1, at), (2, at), (3, at)];
        let state = |h: isize| match h {
            1 => KeyTop::Disabled,
            2 => KeyTop::Takes,
            _ => KeyTop::Helper,
        };
        assert_eq!(key_top(&order, None, &state), Ok(2), "the dialog");
        assert_eq!(key_top(&order, Some(1), &state), Ok(2), "the main window was clicked before the dialog came");
        assert_eq!(key_top(&order, Some(3), &state), Ok(3), "a popup that was clicked");
        assert_eq!(key_top(&order[..1], Some(1), &state), Err(BEHIND_DIALOG), "the dialog is another process's");
        assert_eq!(key_top(&order[2..], None, &state), Err("off_target_window"));
        assert!(BEHIND_DIALOG.starts_with("input: post:"), "the brain looks at the screen again");
    }

    #[test]
    fn a_click_behind_a_modal_dialog_is_refused() {
        let me = TargetBinding { pid: 10, start_time: 1 };
        let w = |rect| WindowInfo { owner: me, rect, on_screen: true };
        // Topmost first: the dialog over its disabled main window.
        let list = vec![(2, w([100.0, 100.0, 50.0, 50.0])), (1, w([0.0, 0.0, 400.0, 300.0]))];
        let at = |p| clickable_at(&list, me, p, &|_| false, &|h| h != 1);
        assert_eq!(at((110.0, 110.0)), Ok(Some(2)), "the dialog");
        assert_eq!(at((10.0, 10.0)), Err(BEHIND_DIALOG));
        assert_eq!(at((900.0, 10.0)), Ok(None), "off the target");
    }

    #[test]
    fn a_store_app_frame_and_its_title_bar_are_the_apps_own() {
        // The frame host is process 500, Calculator 42.
        assert_eq!(app_pid(500, 500, 42), 42, "the frame, its title bar");
        assert_eq!(app_pid(42, 500, 42), 42, "the app's own window inside it");
        assert_eq!(app_pid(7, 500, 42), 7, "another process inside it is still another");
        assert_eq!(app_pid(7, 7, 7), 7, "an ordinary window");
        assert_eq!(app_pid(8, 7, 7), 8, "web content another process draws in one");
    }

    #[test]
    fn only_a_window_that_is_gone_may_be_left_out_of_a_frame() {
        let mut hidden = raw(2, 10, [0, 0, 100, 100]);
        hidden.visible = false;
        let raws = [raw(1, 10, [0, 0, 100, 100]), hidden];
        assert!(still_there(&raws, 1));
        assert!(!still_there(&raws, 2), "a closing menu is hidden first");
        assert!(!still_there(&raws, 3), "gone");
        assert!(still_there(&[], 1), "the windows could not be read");
    }

    #[test]
    fn a_point_hits_the_target_window_even_when_another_app_covers_it() {
        let me = TargetBinding { pid: 10, start_time: 1 };
        let other = TargetBinding { pid: 11, start_time: 1 };
        let reused = TargetBinding { pid: 10, start_time: 2 };
        let w = |owner, rect, on_screen| WindowInfo { owner, rect, on_screen };
        // Topmost first: the user's own app on top of everything.
        let list = vec![
            (9, w(other, [0.0, 0.0, 1000.0, 1000.0], true)),
            (8, w(reused, [0.0, 0.0, 1000.0, 1000.0], true)),
            (7, w(me, [0.0, 0.0, 1000.0, 1000.0], false)),
            (4, w(me, [100.0, 100.0, 200.0, 100.0], true)),
            (1, w(me, [0.0, 0.0, 400.0, 300.0], true)),
        ];
        let solid = |_: isize| false;
        assert_eq!(
            target_window_at(&list, me, (150.0, 150.0), &solid),
            Some(4),
            "the upper of its two windows"
        );
        assert_eq!(target_window_at(&list, me, (50.0, 50.0), &solid), Some(1));
        assert_eq!(target_window_at(&list, me, (399.5, 299.5), &solid), Some(1));
        assert_eq!(
            target_window_at(&list, me, (400.0, 50.0), &solid),
            None,
            "the right edge is outside"
        );
        assert_eq!(
            target_window_at(&list, me, (900.0, 900.0), &solid),
            None,
            "outside every target window"
        );
        assert_eq!(target_window_at(&list, other, (900.0, 900.0), &solid), Some(9));
    }

    #[test]
    fn a_click_through_top_level_window_of_the_target_is_passed_over() {
        let me = TargetBinding { pid: 10, start_time: 1 };
        let w = |rect| WindowInfo {
            owner: me,
            rect,
            on_screen: true,
        };
        // Topmost first: the target's tooltip (WS_EX_TRANSPARENT) over its window.
        let list = vec![(5, w([100.0, 100.0, 50.0, 20.0])), (1, w([0.0, 0.0, 400.0, 300.0]))];
        assert_eq!(
            target_window_at(&list, me, (110.0, 110.0), &|h| h == 5),
            Some(1),
            "the window under the tooltip"
        );
        assert_eq!(target_window_at(&list, me, (110.0, 110.0), &|_| false), Some(5));
        assert!(click_through("tooltips_class32", 0, 0x20), "WS_EX_TRANSPARENT");
        assert!(!click_through("Notepad", 0x10CF_0000, 0x100));
    }

    #[test]
    fn a_click_in_a_group_box_reaches_the_radio_button_inside_it() {
        const BS_GROUPBOX: u32 = 7;
        const BS_AUTORADIOBUTTON: u32 = 9;
        assert!(click_through("Button", 0x5000_0000 | BS_GROUPBOX, 0));
        assert!(click_through("BUTTON", BS_GROUPBOX, 0), "any case");
        assert!(!click_through("Button", 0x5000_0000 | BS_AUTORADIOBUTTON, 0));
        assert!(!click_through("Static", BS_GROUPBOX, 0), "only a button's style bits");
        // The dialog's children under the point, topmost first: the group
        // box (created later, so above), then the radio button inside it.
        assert_eq!(hit_child(&[(20, true), (21, false)]), Some(21));
        assert_eq!(hit_child(&[(20, true)]), Some(20), "nothing under it: the group box");
        assert_eq!(hit_child(&[]), None);
        let children = |h: isize| match h {
            1 => vec![(20, true), (21, false)],
            _ => vec![],
        };
        assert_eq!(descend(1, &children), vec![1, 21]);
        // WindowFromPoint stopped at the group box: look again from the dialog.
        let through = |h: isize| h == 20;
        assert_eq!(look_through(&[1, 20], &through), Some(1));
        assert_eq!(look_through(&[1, 21], &through), None, "a solid control");
        assert_eq!(look_through(&[20], &through), None, "a top-level window");
        assert_eq!(look_through(&[], &through), None);
    }

    #[test]
    fn the_point_goes_to_the_deepest_child_of_the_target() {
        // Notepad: the window, NotepadTextBox, then RichEditD2DPT (the only
        // one that takes a posted click).
        let tree = |h: isize| match h {
            1 => vec![(2, false)],
            2 => vec![(3, false)],
            _ => vec![],
        };
        assert_eq!(descend(1, &tree), vec![1, 2, 3]);
        assert_eq!(descend(1, &|_| vec![]), vec![1], "no child there: the window itself");
        assert_eq!(
            descend(1, &|h| vec![(if h == 1 { 2 } else { 1 }, false)]).len(),
            MAX_DEPTH,
            "a loop ends"
        );
        let mine = |h: isize| h != 3 && h != 6;
        assert_eq!(
            hit_window(&[1, 2, 3], &mine),
            Hit::Foreign,
            "another process draws there (WebView2): never its parent"
        );
        assert_eq!(hit_window(&[1, 2, 5], &mine), Hit::Window(5));
        // A Store frame: the frame host's frame, the app's CoreWindow.
        assert_eq!(hit_window(&[6, 5], &mine), Hit::Window(5));
        assert_eq!(
            hit_window(&[6, 3], &mine),
            Hit::Off,
            "the frame's title bar is not the app's"
        );
        assert_eq!(hit_window(&[], &mine), Hit::Off);
    }

    fn named(hwnd: isize, pid: u32) -> RawWindow {
        raw(hwnd, pid, [0, 0, 100, 100])
    }

    #[test]
    fn finds_the_target_by_executable_name() {
        assert!(exe_matches(r"C:\Windows\System32\notepad.exe", "Notepad"));
        assert!(exe_matches(r"C:\x\skynet-fixture.exe", "skynet-fixture.exe"));
        assert!(!exe_matches(r"C:\x\notepad++.exe", "notepad"));
        assert!(!exe_matches(r"C:\x\a.exe", ""));
        let a = TargetBinding { pid: 1, start_time: 1 };
        let mut off = named(1, 1);
        off.visible = false;
        let raws = vec![off, named(2, 2), named(3, 1)];
        let image = |pid: u32| {
            Some(if pid == 1 {
                r"C:\a\notepad.exe".to_string()
            } else {
                r"C:\b\calc.exe".to_string()
            })
        };
        let start = |pid: u32| Some(pid as u64);
        assert_eq!(find_target(&raws, "notepad", &start, &image).unwrap(), a);
        assert!(find_target(&raws, "word", &start, &image).is_err());
        assert!(
            find_target(&raws, "notepad", &|_| None, &image).is_err(),
            "a process whose start time cannot be read never binds"
        );
    }

    #[test]
    fn a_minimized_app_is_a_target_and_is_restored_without_focus() {
        let notepad = TargetBinding { pid: 1, start_time: 1 };
        let image = |pid: u32| Some(if pid == 1 { "notepad.exe" } else { "calc.exe" }.to_string());
        let start = |pid: u32| Some(pid as u64);
        let mut minimized = named(3, 1);
        minimized.iconic = true;
        let raws = vec![named(2, 2), minimized.clone()];
        assert_eq!(find_target(&raws, "notepad", &start, &image).unwrap(), notepad);
        assert_eq!(window_to_restore(&raws, notepad, &start), Some(3));
        // One of its windows is on screen already: nothing is restored.
        let raws = vec![named(2, 2), minimized, named(4, 1)];
        assert_eq!(window_to_restore(&raws, notepad, &start), None);
        assert_eq!(window_to_restore(&raws, notepad, &|_| Some(9)), None, "pid reused");
    }

    #[test]
    fn a_window_on_another_desktop_says_so() {
        let image = |_: u32| Some("notepad.exe".to_string());
        let mut away = named(3, 1);
        away.cloaked = true;
        let e = find_target(&[away], "notepad", &|pid| Some(pid as u64), &image).unwrap_err();
        assert!(e.contains("another virtual desktop"), "{e}");
        let e = find_target(&[], "notepad", &|pid| Some(pid as u64), &image).unwrap_err();
        assert!(e.contains("start it first"), "{e}");
    }
}
