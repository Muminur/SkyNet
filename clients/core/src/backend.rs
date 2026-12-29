//! The OS seams. Each client implements these for its platform; `fakes`
//! implements them for tests on any OS.

use std::time::Instant;

use crate::displays::Monitor;
use crate::open::{AppWindow, KnownFolder, OpenTarget, PackagedApp, Shortcut};
use crate::plan::PlannedEvent;
use crate::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{AxElement, DisplayInfo, FocusKind, Mode};
use crate::safety::StopFlag;

/// One encoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The process the pixels came from: Some(binding) for a Private-mode
    /// frame built only from that process's windows, None for full screen.
    pub owner: Option<TargetBinding>,
    /// The luma sample grid of the pixels sent (`FrameGate::grid`), for
    /// the session's change gate. None: the backend cannot tell, and every
    /// frame is sent.
    pub grid: Option<Vec<u8>>,
}

/// What [`Capture::look`] saw.
#[derive(Debug, Clone)]
pub struct Seen {
    /// `jpeg` may still be empty: [`Capture::encode`] fills it in.
    pub frame: Frame,
    /// When the pixels were taken, if that was before the look began (the
    /// newest picture the OS had is an older one). None: they show the screen
    /// as it was when the look began.
    pub taken: Option<Instant>,
    /// Where (global points) the picture is black because a window that was
    /// there before cannot be captured now. That is no change of the screen:
    /// the area is compared again once it can be seen.
    pub blind: Vec<[f64; 4]>,
}

impl From<Frame> for Seen {
    fn from(frame: Frame) -> Seen {
        Seen {
            frame,
            taken: None,
            blind: Vec::new(),
        }
    }
}

pub trait Capture {
    /// Re-read the display layout before bounds are used for a frame
    /// (#748). Default: no-op for backends that already read live
    /// coordinates (X11) or cannot change (portal snapshots). The session
    /// calls this at the top of every capture cycle.
    fn refresh(&mut self) {}
    fn displays(&self) -> Vec<DisplayInfo>;
    /// `[x, y, w, h]` of a display in global points.
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]>;
    /// The monitors with their stable keys, names and DPI (the session's
    /// display rule and Settings' picker). Default: the displays, the
    /// first one primary.
    fn monitors(&self) -> Vec<Monitor> {
        self.displays()
            .iter()
            .enumerate()
            .map(|(i, d)| Monitor::from_display(d, i == 0))
            .collect()
    }
    /// The pointer in global points, when the backend can read it.
    fn pointer(&self) -> Option<(f64, f64)> {
        None
    }
    /// Top-level windows with their owning process (for Private mode).
    fn windows(&self) -> Vec<WindowInfo>;
    /// Background: the target has no window on screen. Show its minimized one
    /// again behind the person's windows, never activated; true when one was
    /// shown. Default: nothing to show.
    fn show_again(&mut self, _target: TargetBinding) -> bool {
        false
    }
    /// Background: the target draws its windows with a browser engine and all
    /// of them are completely behind others, where such an engine stops
    /// drawing: the picture stays an old one. Default: not known, so no.
    fn page_covered(&self, _target: TargetBinding) -> bool {
        false
    }
    /// Capture what `plan` allows: its region, masked to `plan.keep` when set.
    /// Windows: Windows.Graphics.Capture (per window in Private mode).
    /// Linux: X11 per-window capture, or the ScreenCast portal on Wayland.
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String>;
    /// [`Capture::grab`] for the session, which looks far more often than it
    /// sends: a backend may leave the JPEG out and make it in
    /// [`Capture::encode`], called only for a frame that goes out. Default:
    /// the whole frame, at once.
    fn look(&mut self, display: u32, plan: &CapturePlan) -> Result<Seen, String> {
        self.grab(display, plan).map(Seen::from)
    }
    /// The frame of the last [`Capture::look`], with its JPEG.
    fn encode(&mut self, frame: Frame) -> Result<Frame, String> {
        Ok(frame)
    }
    /// What the backend has to say for the local log since the last call
    /// (times, a window that could not be captured): never pixels, text or
    /// window titles.
    fn notes(&mut self) -> Vec<String> {
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AxAction {
    Press,
    Focus,
    Insert(String),
}

pub trait Accessibility {
    /// The bound target's accessibility tree, rects in pixels of the frame
    /// that shows `region` at `frame` size. Reads only that process.
    /// Windows: UI Automation. Linux: AT-SPI.
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String>;
    /// Act on an element without the pointer (invoke, focus, set value).
    /// Returns the `observed.via` value: ax-press, ax-focus, ax-insert, ax-value,
    /// edit-message.
    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String>;
    /// Whether the last `tree` left some of the app's elements out (more than
    /// the backend reads at once, or a part that could not be read): the
    /// table made of it then says there is more (`truncated`).
    fn cut(&self) -> bool {
        false
    }
    /// Whether the last `tree` lacks a whole window that did not answer. A
    /// table without it would let a click on a "Delete" in there through
    /// without a question, so the brain keeps the one it has for a while.
    fn missed_window(&self) -> bool {
        false
    }
    /// The person's Stop (`Client::set_stop_flag`). A backend that waits on
    /// the app gives up on it once it is raised: `tree`, and an `act` that had
    /// not begun, fail with `safety::STOPPED_BY_USER`. An action that may
    /// still take effect says so instead ("uia: act: ...").
    fn watch_stop(&mut self, _stop: StopFlag) {}
}

/// The app whose window is in front ([`Input::front_app`]).
#[derive(Debug, Clone, PartialEq)]
pub struct FrontApp {
    pub owner: TargetBinding,
    /// Its name as the person knows it.
    pub name: Option<String>,
    /// Its window, `[x, y, w, h]` in global points.
    pub rect: [f64; 4],
}

/// What has the keyboard focus ([`Input::focus_read`]). Never holds a value.
#[derive(Debug, Clone, PartialEq)]
pub enum Focused {
    /// `role` as in [`crate::privacy::AxNode`], `rect` in global points.
    /// `id`: what the OS tells this very element and its window from others by.
    Element { role: String, name: String, owner: TargetBinding, rect: [f64; 4], id: String },
    Password { owner: TargetBinding },
    /// Not read in time, or there is nothing to tell by.
    Unknown,
}

impl Focused {
    /// Both are the same known element, wherever it is by now.
    pub fn same(&self, other: &Focused) -> bool {
        match (self, other) {
            (
                Focused::Element { role, name, owner, id, .. },
                Focused::Element { role: role2, name: name2, owner: owner2, id: id2, .. },
            ) => !id.is_empty() && (role, name, owner, id) == (role2, name2, owner2, id2),
            _ => false,
        }
    }
}

/// Where the pointer was when the person asked for something, in global
/// points, and the app whose window was under it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerAt {
    pub x: f64,
    pub y: f64,
    pub owner: Option<TargetBinding>,
}

pub trait Input {
    /// `input_backend` in session.create.
    fn name(&self) -> &'static str;
    /// Post events. Background mode delivers to `target` only (no pointer
    /// takeover); drive mode posts system input. Returns `observed.via`.
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String>;
    /// Whether the user confirmed the next posts as keys typed into a
    /// password field (the brain's `secure_ok` on the line). The session
    /// sets it before each post and clears it after. A backend that can
    /// tell what control its keys reach refuses keys and text to a password
    /// field without it (`safety::secure_entry`); the default ignores it.
    fn confirm_secure_entry(&mut self, _confirmed: bool) {}
    /// Whether this backend can tell what the focus is
    /// ([`Input::focus_kind`]): the session then offers `focus.kind`.
    fn tells_focus_kind(&self) -> bool {
        false
    }
    /// What the floor would decide for the control keys would reach now, in
    /// `mode` (Background: inside `target`): a password field, not one, or
    /// it cannot be checked. Never reads a value.
    fn focus_kind(&mut self, _mode: Mode, _target: Option<TargetBinding>) -> FocusKind {
        FocusKind::Unknown
    }
    /// What must have the focus for the lines posted from now on; None: they
    /// need not care. Read anew after the password-field check, right before
    /// the first key, and again before each later part of typed text; another
    /// focus, or one that is not known in time, refuses the line with
    /// `protocol::FOCUS_CHANGED`. Only asked of a backend that
    /// [`Input::tells_state`].
    fn expect_focus(&mut self, _expected: Option<Focused>) {}
    /// Whether this backend can tell the app in front and the focus
    /// ([`Input::front_app`], [`Input::focus_read`]): the session then sends
    /// `client.state`.
    fn tells_state(&self) -> bool {
        false
    }
    /// The app in front, never this client itself: with one of its own
    /// windows in front, the app that gets the front back. Quick.
    fn front_app(&mut self) -> Option<FrontApp> {
        None
    }
    /// Begins to read what the control keys would reach in `mode`
    /// (Background: inside `target`). Returns at once: an app that does not
    /// answer holds nothing up. One begun before is forgotten.
    fn begin_focus_read(&mut self, _mode: Mode, _target: Option<TargetBinding>) {}
    /// What [`Input::begin_focus_read`] came to, once. None: still reading.
    /// It ends within a second or so, as `Unknown` when the app is silent.
    fn focus_read(&mut self) -> Option<Focused> {
        Some(Focused::Unknown)
    }
    /// After a post refused by the password-field floor
    /// (`safety::secure_entry`): how many characters of the line's text went
    /// out before it (focus-moving keys included; 0 when nothing did). None
    /// for any other outcome. Taking it clears it.
    fn take_typed(&mut self) -> Option<usize> {
        None
    }
    /// An element action (`press #N`, `focus #N`, `type #N`, through the
    /// accessibility backend) just ran: it may have moved the focus, so the
    /// next `focus_kind` waits for the target first, as after a click.
    fn focus_moved(&mut self) {}
    /// The person's Stop (`Client::set_stop_flag`). A backend whose post can
    /// take long looks at it as it goes, and once it is raised lets go of
    /// what it holds and fails with `safety::STOPPED_BY_USER`.
    fn watch_stop(&mut self, _stop: StopFlag) {}
    /// Keys and buttons the agent holds down now (`plan::Held::names`). A
    /// backend that posts system input tracks them, leaves them out of its
    /// "user holds a modifier" check, and lets go of them in `release_all`.
    fn held(&self) -> Vec<String> {
        Vec::new()
    }
    /// Let go of everything the agent holds; returns what was released. The
    /// session calls it on Esc twice, user takeover, a failed post, `release
    /// all` and exit. A backend whose post fails part way through also
    /// releases before returning the error.
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Let go as a stop does (Esc twice, takeover, a failed post, exit): a
    /// held mouse button first goes back to where it went down
    /// (`Held::let_go_events`), so the control it was dragged onto does not
    /// fire. Backends that hold a button override it.
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_all()
    }
    /// Try again to let go of what the OS would not let the last release put
    /// up (Windows blocks input while a secure desktop, such as UAC, is up).
    /// The session calls it on every poll; it does nothing when nothing is stuck.
    fn retry_release(&mut self) {}
}

/// `open "name"`: what is on this computer, and opening it. The decisions
/// (which name means what, what a session may open) are in [`crate::open`].
pub trait Launcher {
    /// Top-level windows the user can see (minimized included), topmost
    /// first, never this client's own.
    fn windows(&self) -> Vec<AppWindow>;
    /// Start menu shortcuts: the user's own first, then everyone's.
    fn shortcuts(&self) -> Vec<Shortcut>;
    /// Store and packaged apps (shell:AppsFolder).
    fn packaged(&self) -> Vec<PackagedApp>;
    /// `name.exe` in a PATH folder (never a script).
    fn on_path(&self, name: &str) -> Option<String>;
    fn known_folder(&self, folder: KnownFolder) -> Option<String>;
    fn is_dir(&self, path: &str) -> bool;
    /// The executable of process `pid` when it is a registered web browser.
    fn browser(&self, pid: u32) -> Option<String>;
    /// Restore a minimized window; with `foreground`, bring it to the front.
    /// Returns whether it is in front now.
    fn bring(&mut self, window: &AppWindow, foreground: bool) -> Result<bool, String>;
    /// Launch an app, open a folder or a link; without `foreground`, it
    /// starts without taking focus. Returns the new process, when known.
    fn launch(&mut self, target: &OpenTarget, foreground: bool) -> Result<Option<u32>, String>;
}

/// Every OS seam a client needs, boxed so the session is OS-neutral.
pub struct Backends {
    pub capture: Box<dyn Capture>,
    pub ax: Box<dyn Accessibility>,
    pub input: Box<dyn Input>,
    pub probe: Box<dyn ProcessProbe>,
    /// `open`; None: the client cannot open apps (it says so).
    pub launcher: Option<Box<dyn Launcher>>,
}
