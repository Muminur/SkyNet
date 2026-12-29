//! What a client may capture and read.
//!
//! Two capture scopes. Full screen is the default: the display the user picked.
//! Private mode binds the session to one app instance (pid plus process start
//! time) and fails closed: frames hold only that process's windows, a frame
//! from anything else or after the process is gone stops capture for good, and
//! no window means no frame (never a fallback to the full display).
//!
//! Accessibility reads are always limited to the bound target: element tables
//! never hold another process's elements, and secure (password) fields and
//! everything under them are never listed. The OS crates normalize roles
//! (UI Automation control types, AT-SPI roles) before calling in here.

use crate::backend::{Focused, FrontApp};
use crate::protocol::{AxElement, AxFocus, DisplayInfo};

/// One app instance. A pid alone can be reused; the start time pins it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TargetBinding {
    pub pid: u32,
    /// OS process start time (Windows: creation FILETIME, Linux: /proc start ticks).
    pub start_time: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureScope {
    FullScreen {
        display: u32,
    },
    Private {
        display: u32,
        binding: TargetBinding,
        name: String,
    },
}

impl CaptureScope {
    pub fn binding(&self) -> Option<TargetBinding> {
        match self {
            CaptureScope::Private { binding, .. } => Some(*binding),
            CaptureScope::FullScreen { .. } => None,
        }
    }
    pub fn display(&self) -> u32 {
        match self {
            CaptureScope::FullScreen { display } | CaptureScope::Private { display, .. } => *display,
        }
    }
}

/// A top-level window as the OS lists it, rect in global points.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub owner: TargetBinding,
    pub rect: [f64; 4],
    pub on_screen: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CapturePlan {
    /// Area captured, `[x, y, w, h]` in global points.
    pub region: [f64; 4],
    /// Private mode: everything outside these rects (global points) is blacked out.
    pub keep: Option<Vec<[f64; 4]>>,
    /// Private mode: number of the target's windows in the frame.
    pub windows: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Private mode and the target has no on-screen window: capture nothing.
    NoTargetWindow,
}

pub const CROP_PADDING_PT: f64 = 8.0;

fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

/// Windows lists windows topmost first. For the first visible window of
/// this app instance, pick the display showing the largest part of it.
/// On equal areas keep the earlier display (primary first).
pub(crate) fn private_display(binding: TargetBinding, displays: &[DisplayInfo], windows: &[WindowInfo]) -> Option<u32> {
    for window in windows.iter().filter(|w| w.owner == binding && w.on_screen) {
        let mut best = None;
        let mut area = 0.0;
        for d in displays {
            let [x, y] = d.origin;
            if let Some([_, _, w, h]) = intersect(window.rect, [x, y, d.width_pt, d.height_pt])
                && w * h > area
            {
                area = w * h;
                best = Some(d.id);
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

/// Decide what one frame may show.
pub fn plan_capture(
    scope: &CaptureScope,
    display_bounds: [f64; 4],
    windows: &[WindowInfo],
) -> Result<CapturePlan, Refusal> {
    let binding = match scope {
        CaptureScope::FullScreen { .. } => {
            return Ok(CapturePlan {
                region: display_bounds,
                keep: None,
                windows: None,
            });
        }
        CaptureScope::Private { binding, .. } => *binding,
    };
    let mine: Vec<[f64; 4]> = windows
        .iter()
        .filter(|w| w.owner == binding && w.on_screen && w.rect[2] > 0.0 && w.rect[3] > 0.0)
        .filter_map(|w| intersect(w.rect, display_bounds))
        .collect();
    if mine.is_empty() {
        return Err(Refusal::NoTargetWindow);
    }
    let (mut x1, mut y1, mut x2, mut y2) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for r in &mine {
        x1 = x1.min(r[0]);
        y1 = y1.min(r[1]);
        x2 = x2.max(r[0] + r[2]);
        y2 = y2.max(r[1] + r[3]);
    }
    let p = CROP_PADDING_PT;
    let region = intersect([x1 - p, y1 - p, x2 - x1 + 2.0 * p, y2 - y1 + 2.0 * p], display_bounds)
        .ok_or(Refusal::NoTargetWindow)?;
    Ok(CapturePlan {
        region,
        windows: Some(mine.len() as u32),
        keep: Some(mine),
    })
}

/// Answers whether a pid is still the same process.
pub trait ProcessProbe {
    fn start_time(&self, pid: u32) -> Option<u64>;
}

/// Checks every frame before it is sent. In Private mode the first frame from
/// another process, or any frame after the target exited or its pid was
/// reused, latches the guard: capture stops for the rest of the session.
#[derive(Debug, Clone)]
pub struct FrameGuard {
    binding: Option<TargetBinding>,
    tripped: Option<String>,
    /// It latched because the bound process is gone (exited or pid reused).
    exited: bool,
}

impl FrameGuard {
    pub fn new(scope: &CaptureScope) -> Self {
        FrameGuard {
            binding: scope.binding(),
            tripped: None,
            exited: false,
        }
    }
    pub fn tripped(&self) -> Option<&str> {
        self.tripped.as_deref()
    }
    /// The guard latched because the bound process exited or its pid was
    /// reused (not because of a frame from another process).
    pub fn target_exited(&self) -> bool {
        self.exited
    }
    /// `owner` is the process the capture backend says the frame came from.
    pub fn allow(&mut self, owner: Option<TargetBinding>, probe: &dyn ProcessProbe) -> bool {
        if self.tripped.is_some() {
            return false;
        }
        let Some(binding) = self.binding else { return true };
        let why = if owner != Some(binding) {
            Some("frame not from the bound target")
        } else if probe.start_time(binding.pid) != Some(binding.start_time) {
            self.exited = true;
            Some("target exited or its pid was reused")
        } else {
            None
        };
        if let Some(why) = why {
            self.tripped = Some(why.to_string());
            return false;
        }
        true
    }
}

/// One accessibility node as an OS backend reads it, rect in frame pixels.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AxNode {
    /// Normalized role: button, field, link, tab, menuitem, cell, row, checkbox,
    /// radio, combobox, slider, text, image, group, window, ...
    pub role: String,
    pub title: Option<String>,
    pub label: Option<String>,
    pub placeholder: Option<String>,
    pub id: Option<String>,
    pub value: Option<String>,
    /// A text field whose text was not read: it may hold some.
    pub unread: bool,
    pub enabled: bool,
    /// Password or other protected text: never listed, nor anything under it.
    pub secure: bool,
    pub owner: Option<TargetBinding>,
    pub rect: [i64; 4],
    pub children: Vec<AxNode>,
}

pub const MAX_ELEMENTS: usize = 150;
const CONTROLS: [&str; 13] = [
    "button", "field", "link", "tab", "menuitem", "cell", "row", "checkbox", "radio", "combobox", "slider", "document",
    "terminal",
];
const CONTENT: [&str; 2] = ["text", "image"];

/// Whether the element table lists elements of this role.
pub fn listed_role(role: &str) -> bool {
    CONTROLS.contains(&role) || CONTENT.contains(&role)
}

/// Build the numbered element table of the bound target: enabled controls,
/// then disabled ones, then text and images, each in reading order; at most
/// 150 (`truncated` when more). Nodes of other processes, secure fields and
/// their subtrees, and nodes whose centre is outside the frame are dropped.
pub fn element_table(roots: &[AxNode], binding: TargetBinding, frame: [u32; 2]) -> (Vec<AxElement>, bool) {
    let mut found: Vec<(u8, &AxNode)> = Vec::new();
    fn walk<'a>(n: &'a AxNode, binding: TargetBinding, frame: [u32; 2], out: &mut Vec<(u8, &'a AxNode)>) {
        if n.secure || n.owner != Some(binding) {
            return; // the whole subtree
        }
        let (cx, cy) = (n.rect[0] + n.rect[2] / 2, n.rect[1] + n.rect[3] / 2);
        let inside = cx >= 0 && cy >= 0 && cx < frame[0] as i64 && cy < frame[1] as i64;
        let group = if CONTROLS.contains(&n.role.as_str()) {
            Some(if n.enabled { 0 } else { 1 })
        } else if CONTENT.contains(&n.role.as_str()) {
            Some(2)
        } else {
            None
        };
        if let (Some(g), true) = (group, inside) {
            out.push((g, n));
        }
        for c in &n.children {
            walk(c, binding, frame, out);
        }
    }
    for r in roots {
        walk(r, binding, frame, &mut found);
    }
    found.sort_by_key(|(g, n)| (*g, n.rect[1], n.rect[0]));
    let truncated = found.len() > MAX_ELEMENTS;
    let table = found
        .into_iter()
        .take(MAX_ELEMENTS)
        .enumerate()
        .map(|(i, (_, n))| AxElement {
            n: Some(i as u32 + 1),
            role: n.role.clone(),
            title: n.title.clone(),
            label: n.label.clone(),
            placeholder: n.placeholder.clone(),
            id: n.id.clone(),
            value: n.value.clone(),
            unread: (n.unread && n.value.is_none()).then_some(true),
            enabled: (!n.enabled).then_some(false),
            x: n.rect[0],
            y: n.rect[1],
            w: n.rect[2],
            h: n.rect[3],
        })
        .collect();
    (table, truncated)
}

/// The most characters of a name in `client.state`.
const MAX_STATE_NAME: usize = 200;

fn state_name(name: &str) -> String {
    name.trim().chars().take(MAX_STATE_NAME).collect()
}

/// `client.state.frontmost_app`. Private mode: the target's name when it is in
/// front, else None: another app's name never leaves the client. Full screen:
/// the app in front, when the display that is captured (`display`, global
/// points) shows its window: no more than the frames tell.
pub fn frontmost_for_wire(front: Option<&FrontApp>, scope: &CaptureScope, display: Option<[f64; 4]>) -> Option<String> {
    let front = front?;
    match scope {
        CaptureScope::Private { binding, name, .. } => (front.owner == *binding).then(|| name.clone()),
        CaptureScope::FullScreen { .. } => {
            intersect(front.rect, display?)?;
            front.name.as_deref().map(state_name).filter(|n| !n.is_empty())
        }
    }
}

/// `client.state.ax_focus`: what the element table would tell of the focused
/// element, without its text. None (the brain then holds the focus for
/// unknown): it could not be read, another app than the target has it, the
/// table would not list it, or it is outside `region`, the area the newest
/// frame shows. Also a button or the like without a name: what Enter does
/// there is not known by "button".
pub fn focus_for_wire(focused: &Focused, scope: &CaptureScope, region: Option<[f64; 4]>, after: Option<String>) -> Option<AxFocus> {
    let ours = |owner: &TargetBinding| scope.binding().is_none_or(|b| b == *owner);
    match focused {
        Focused::Password { owner } if ours(owner) => {
            Some(AxFocus { role: AxFocus::PASSWORD.into(), title: String::new(), after_cmd: after, id: None })
        }
        // (A name too long to be told in full may end in what the gate looks for.)
        Focused::Element { role, name, owner, rect, .. }
            if ours(owner) && listed_role(role) && name.trim().chars().count() <= MAX_STATE_NAME =>
        {
            let ([x, y, w, h], r) = (region?, rect);
            let (cx, cy) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            let shown = x <= cx && cx < x + w && y <= cy && cy < y + h;
            let title = state_name(name);
            let text = matches!(role.as_str(), "field" | "combobox" | "document" | "terminal");
            // (A glyph is no name either: the brain leaves it out.)
            let named = title.chars().any(char::is_alphanumeric);
            (shown && (text || named)).then(|| AxFocus { role: role.clone(), title, after_cmd: after, id: None })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: TargetBinding = TargetBinding {
        pid: 42,
        start_time: 1000,
    };
    const OTHER: TargetBinding = TargetBinding { pid: 7, start_time: 5 };
    const REUSED: TargetBinding = TargetBinding {
        pid: 42,
        start_time: 2000,
    };

    fn private() -> CaptureScope {
        CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        }
    }

    struct Probe(Option<u64>);
    impl ProcessProbe for Probe {
        fn start_time(&self, _pid: u32) -> Option<u64> {
            self.0
        }
    }

    #[test]
    fn full_screen_is_the_default_scope_and_captures_the_display() {
        let plan = plan_capture(
            &CaptureScope::FullScreen { display: 1 },
            [0.0, 0.0, 1920.0, 1080.0],
            &[],
        )
        .unwrap();
        assert_eq!(
            plan,
            CapturePlan {
                region: [0.0, 0.0, 1920.0, 1080.0],
                keep: None,
                windows: None
            }
        );
    }

    #[test]
    fn private_display_follows_the_top_window_of_the_bound_instance() {
        let display = |id, origin| DisplayInfo {
            id,
            origin,
            width_pt: 1280.0,
            height_pt: 800.0,
            scale: 1.0,
        };
        let displays = [display(1, [0.0, 0.0]), display(7, [-1280.0, -200.0])];
        let win = |owner, rect, on_screen| WindowInfo { owner, rect, on_screen };
        let primary = [50.0, 50.0, 800.0, 500.0];
        let windows = [
            win(OTHER, primary, true),
            win(REUSED, primary, true),
            win(APP, primary, false),
            win(APP, [10.0, -150.0, 100.0, 50.0], true), // gap between displays
            win(APP, [-320.0, 50.0, 400.0, 200.0], true),
            win(APP, primary, true),
        ];
        assert_eq!(private_display(APP, &displays, &windows), Some(7));
        assert_eq!(private_display(APP, &displays, &windows[..4]), None);
        let tie = win(APP, [-100.0, 10.0, 200.0, 50.0], true);
        assert_eq!(private_display(APP, &displays, &[tie]), Some(1));
    }

    #[test]
    fn private_mode_crops_to_the_target_and_fails_closed() {
        let win = |owner, rect, on_screen| WindowInfo { owner, rect, on_screen };
        let windows = [
            win(APP, [100.0, 100.0, 400.0, 300.0], true),
            win(APP, [600.0, 120.0, 100.0, 100.0], true),
            win(OTHER, [0.0, 0.0, 1920.0, 1080.0], true),
            win(REUSED, [50.0, 50.0, 10.0, 10.0], true),
            win(APP, [900.0, 900.0, 50.0, 50.0], false),
        ];
        let plan = plan_capture(&private(), [0.0, 0.0, 1920.0, 1080.0], &windows).unwrap();
        assert_eq!(plan.region, [92.0, 92.0, 616.0, 316.0]);
        assert_eq!(plan.windows, Some(2));
        assert_eq!(plan.keep.unwrap().len(), 2);
        // Only other apps' windows, or the target minimized: nothing at all.
        assert_eq!(
            plan_capture(&private(), [0.0, 0.0, 1920.0, 1080.0], &windows[2..]),
            Err(Refusal::NoTargetWindow)
        );
    }

    #[test]
    fn frame_guard_latches_on_a_foreign_frame_or_pid_reuse() {
        let alive = Probe(Some(1000));
        let mut g = FrameGuard::new(&private());
        assert!(g.allow(Some(APP), &alive));
        assert!(!g.allow(Some(OTHER), &alive));
        assert!(!g.allow(Some(APP), &alive), "stays stopped for good");
        assert!(!g.target_exited(), "a foreign frame: the target still runs");
        let mut g = FrameGuard::new(&private());
        assert!(!g.allow(Some(APP), &Probe(Some(2000))), "pid reused");
        assert!(g.target_exited());
        let mut g = FrameGuard::new(&private());
        assert!(!g.allow(None, &alive), "unknown owner");
        let mut g = FrameGuard::new(&CaptureScope::FullScreen { display: 1 });
        assert!(g.allow(None, &Probe(None)));
    }

    fn node(role: &str, title: &str, owner: TargetBinding, rect: [i64; 4]) -> AxNode {
        AxNode {
            role: role.into(),
            title: Some(title.into()),
            enabled: true,
            owner: Some(owner),
            rect,
            ..Default::default()
        }
    }

    #[test]
    fn element_table_holds_only_the_target_and_skips_secure_fields() {
        let mut login = node("group", "login", APP, [0, 0, 400, 300]);
        let mut password = node("field", "Password", APP, [10, 50, 200, 20]);
        password.secure = true;
        password.children.push(node("text", "inner", APP, [12, 52, 10, 10]));
        let mut disabled = node("button", "Later", APP, [10, 10, 50, 20]);
        disabled.enabled = false;
        login.children = vec![
            node("text", "Welcome", APP, [10, 0, 80, 10]),
            password,
            node("button", "Sign in", APP, [100, 100, 60, 20]),
            disabled,
            node("field", "User", APP, [10, 20, 200, 20]),
            node("button", "Other app", OTHER, [10, 200, 60, 20]),
            node("button", "Offscreen", APP, [5000, 5000, 10, 10]),
        ];
        let (table, truncated) = element_table(&[login], APP, [400, 300]);
        let names: Vec<_> = table
            .iter()
            .map(|e| (e.n.unwrap(), e.title.clone().unwrap(), e.enabled))
            .collect();
        assert_eq!(
            names,
            vec![
                (1, "User".to_string(), None),
                (2, "Sign in".to_string(), None),
                (3, "Later".to_string(), Some(false)),
                (4, "Welcome".to_string(), None),
            ]
        );
        assert!(!truncated);
        let many: Vec<AxNode> = (0..200).map(|i| node("button", "b", APP, [i, 0, 1, 1])).collect();
        let (table, truncated) = element_table(&many, APP, [400, 300]);
        assert_eq!((table.len(), truncated), (MAX_ELEMENTS, true));
    }

    #[test]
    fn other_apps_names_never_reach_the_wire() {
        let display = Some([0.0, 0.0, 1920.0, 1080.0]);
        let front = |owner| FrontApp { owner, name: Some(" Diary ".into()), rect: [100.0, 100.0, 300.0, 200.0] };
        let private = private();
        assert_eq!(frontmost_for_wire(Some(&front(APP)), &private, display), Some("FixtureApp".into()));
        assert_eq!(frontmost_for_wire(Some(&front(OTHER)), &private, display), None);
        assert_eq!(frontmost_for_wire(Some(&front(REUSED)), &private, display), None);
        // Full screen: its window is in the frames, so its name may be told;
        // on a display that is not captured it is not.
        let full = CaptureScope::FullScreen { display: 1 };
        assert_eq!(frontmost_for_wire(Some(&front(OTHER)), &full, display), Some("Diary".into()));
        assert_eq!(frontmost_for_wire(Some(&front(OTHER)), &full, Some([-1920.0, 0.0, 1920.0, 1080.0])), None);
        assert_eq!(frontmost_for_wire(Some(&front(OTHER)), &full, None), None);
        assert_eq!(frontmost_for_wire(None, &full, display), None);
    }

    #[test]
    fn the_focus_tells_no_more_than_the_element_table() {
        let region = Some([-100.0, 0.0, 400.0, 300.0]);
        let el = |role: &str, name: &str, owner, x: f64| Focused::Element {
            role: role.into(),
            name: name.into(),
            owner,
            rect: [x, 10.0, 80.0, 20.0],
            id: "1".into(),
        };
        let told = |f: Focused, scope: &CaptureScope| {
            focus_for_wire(&f, scope, region, Some("c_1".into())).map(|f| (f.role, f.title))
        };
        let some = |role: &str, title: &str| Some((role.to_string(), title.to_string()));
        let (private, full) = (private(), CaptureScope::FullScreen { display: 1 });
        assert_eq!(told(el("button", "Save", APP, -90.0), &private), some("button", "Save"));
        assert_eq!(told(el("field", "", APP, 0.0), &private), some("field", ""), "a field is known by its role");
        for unnamed in [" ", "\u{e74d}"] {
            assert_eq!(told(el("button", unnamed, APP, 0.0), &private), None, "a button is not");
        }
        assert_eq!(told(el("group", "Pane", APP, 0.0), &private), None);
        assert_eq!(told(el("button", "Save", APP, 290.0), &private), None, "not in the frame");
        assert_eq!(told(Focused::Password { owner: APP }, &private), some("password", ""));
        assert_eq!(told(Focused::Unknown, &private), None);
        for other in [OTHER, REUSED] {
            assert_eq!(told(el("field", "Dear diary", other, 0.0), &private), None);
            assert_eq!(told(Focused::Password { owner: other }, &private), None);
        }
        assert_eq!(told(el("field", "Dear diary", OTHER, 0.0), &full), some("field", "Dear diary"));
        assert_eq!(focus_for_wire(&el("field", "x", APP, 0.0), &full, None, None), None, "no frame yet");
        let named = |n: usize| told(el("row", &"x".repeat(n), APP, 0.0), &private);
        assert!(named(MAX_STATE_NAME).is_some() && named(MAX_STATE_NAME + 1).is_none(), "told whole or not at all");
    }
}
