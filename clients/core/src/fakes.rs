//! Fake OS backends: a fixture frame, a scripted accessibility tree, an input
//! recorder. They run on any OS and never touch the real screen, pointer or
//! keyboard, so the whole client is testable on a Mac.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::backend::{Accessibility, AxAction, Backends, Capture, Focused, Frame, FrontApp, Input, Launcher};
use crate::open::{AppWindow, KnownFolder, OpenTarget, PackagedApp, Shortcut};
use crate::plan::{Held, PlannedEvent};
use crate::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{AxElement, DisplayInfo, FocusKind, Mode};

/// What a fake was asked, in order, readable while the client holds the fake.
pub type Shared<T> = Rc<RefCell<Vec<T>>>;

/// 1280x800 JPEG: white, a blue button-sized block in the middle.
pub const FIXTURE_JPEG: &[u8] = include_bytes!("../fixtures/frame.jpg");
pub const FIXTURE_SIZE: [u32; 2] = [1280, 800];

pub struct FakeCapture {
    pub display: DisplayInfo,
    pub windows: Vec<WindowInfo>,
    /// The owner the next frames report (Private mode). None = full screen.
    pub owner: Option<TargetBinding>,
    pub grabs: Rc<RefCell<u32>>,
    /// A screen that never stands still: every picture differs (in bytes
    /// after the JPEG's end, which no reader looks at).
    pub busy: bool,
}

impl FakeCapture {
    pub fn new() -> Self {
        FakeCapture {
            display: DisplayInfo {
                id: 1,
                width_pt: 1280.0,
                height_pt: 800.0,
                scale: 1.0,
                origin: [0.0, 0.0],
            },
            windows: Vec::new(),
            owner: None,
            grabs: Rc::new(RefCell::new(0)),
            busy: false,
        }
    }
}

impl Default for FakeCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl Capture for FakeCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        vec![self.display.clone()]
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == self.display.id).then_some([
            self.display.origin[0],
            self.display.origin[1],
            self.display.width_pt,
            self.display.height_pt,
        ])
    }
    fn windows(&self) -> Vec<WindowInfo> {
        self.windows.clone()
    }
    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        *self.grabs.borrow_mut() += 1;
        // The fixture stands in for whatever the plan allows; Private-mode
        // frames report the owner the test set.
        let owner = if plan.keep.is_some() { self.owner } else { None };
        let mut jpeg = FIXTURE_JPEG.to_vec();
        if self.busy {
            jpeg.extend(self.grabs.borrow().to_le_bytes());
        }
        Ok(Frame {
            jpeg,
            width: FIXTURE_SIZE[0],
            height: FIXTURE_SIZE[1],
            owner,
            grid: None,
        })
    }
}

#[derive(Default)]
pub struct FakeAccessibility {
    pub tree: Rc<RefCell<Vec<AxNode>>>,
    pub acted: Rc<RefCell<Vec<(String, AxAction)>>>,
    pub reads: Rc<RefCell<Vec<TargetBinding>>>,
}

impl Accessibility for FakeAccessibility {
    fn tree(&mut self, target: TargetBinding, _region: [f64; 4], _frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.reads.borrow_mut().push(target);
        Ok(self.tree.borrow().clone())
    }
    fn act(&mut self, _target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let name = element.title.clone().or(element.label.clone()).unwrap_or_default();
        self.acted.borrow_mut().push((name, action.clone()));
        Ok(match action {
            AxAction::Press => "ax-press",
            AxAction::Focus => "ax-focus",
            AxAction::Insert(_) => "ax-insert",
        })
    }
}

/// Records what would be posted and what the agent would hold. `fail_after`
/// makes the next post stop after that many events, like a SendInput call
/// that Windows cuts short; the fake then releases, as a real backend must.
pub struct FakeInput {
    pub posted: Rc<RefCell<Vec<(Mode, PlannedEvent)>>>,
    pub held: Rc<RefCell<Held>>,
    /// Every release, with what it let go of.
    pub released: Rc<RefCell<Vec<Vec<String>>>>,
    pub fail_after: Rc<RefCell<Option<usize>>>,
    /// What the control keys would reach is (a password field, not one, or
    /// it cannot be checked): the floor (`safety::secure_entry`) decides on
    /// it as the Windows backend does. Plain by default.
    pub focus_kind: Rc<RefCell<FocusKind>>,
    /// What the focus is after the first Tab or line break of typed text
    /// (the text moved it to another field); None: the same as `focus_kind`.
    pub focus_after_tab: Rc<RefCell<Option<FocusKind>>>,
    /// The app in front and the focus (`Input::front_app`, `focus_read`);
    /// None: this backend cannot tell (`Input::tells_state`).
    pub desk: Rc<RefCell<Option<FakeDesk>>>,
    /// The backend says it can tell the focus kind (`Input::tells_focus_kind`).
    pub tells_focus_kind: Rc<RefCell<bool>>,
    /// Every `Input::focus_kind` question, with its mode and target.
    pub focus_asked: Shared<(Mode, Option<TargetBinding>)>,
    /// How often it was told an element action may have moved the focus (Input::focus_moved).
    pub focus_moved: Rc<RefCell<u32>>,
    /// How often the session asked to let go again (Input::retry_release).
    pub release_retries: Rc<RefCell<u32>>,
    /// The next this many tries to let go are blocked, as Windows does while
    /// a secure desktop is up: what is held stays held.
    pub release_blocked: Rc<RefCell<u32>>,
    confirmed: bool,
    expected: Option<Focused>,
    typed: Option<usize>,
    stuck: bool,
}

/// What `client.state` is made from.
#[derive(Default)]
pub struct FakeDesk {
    pub front: Option<FrontApp>,
    /// None: the app does not answer.
    pub focus: Option<Focused>,
    /// Every focus read that was begun, with its mode and target.
    pub reads: Vec<(Mode, Option<TargetBinding>)>,
}

impl Default for FakeInput {
    fn default() -> Self {
        FakeInput {
            posted: Rc::default(),
            held: Rc::default(),
            released: Rc::default(),
            fail_after: Rc::default(),
            focus_kind: Rc::new(RefCell::new(FocusKind::Plain)),
            focus_after_tab: Rc::default(),
            desk: Rc::default(),
            tells_focus_kind: Rc::default(),
            focus_asked: Rc::default(),
            focus_moved: Rc::default(),
            release_retries: Rc::default(),
            release_blocked: Rc::default(),
            confirmed: false,
            expected: None,
            typed: None,
            stuck: false,
        }
    }
}

impl FakeInput {
    /// The floor over a line, as the Windows backend applies it: before the
    /// first key, then before each part of typed text after a Tab or line
    /// break (`safety::segments`). Ok: all of it may go. Err: the events that
    /// go out before the refusal (typed text cut where it stops), the
    /// refusal, and the characters of the text sent before it.
    fn floor(&self, events: &[PlannedEvent]) -> Result<(), (Vec<PlannedEvent>, String, usize)> {
        if !crate::safety::enters_keys(events) {
            return Ok(());
        }
        let first = *self.focus_kind.borrow();
        crate::safety::secure_entry(first, self.confirmed).map_err(|e| (Vec::new(), e, 0))?;
        if let Some(expected) = &self.expected {
            let desk = self.desk.borrow();
            if !desk.as_ref().and_then(|d| d.focus.as_ref()).is_some_and(|f| f.same(expected)) {
                return Err((Vec::new(), crate::protocol::FOCUS_CHANGED.into(), 0));
            }
        }
        let later = self.focus_after_tab.borrow().unwrap_or(first);
        // A Tab or line break that went out moved the focus: from then on it is `later`.
        let moved = || {
            *self.focus_kind.borrow_mut() = later;
            self.focus_after_tab.borrow_mut().take();
        };
        let mut sent = Vec::new();
        let mut typed = 0;
        for e in events {
            if let PlannedEvent::Unicode { text } = e {
                for (i, part) in crate::safety::segments(text).into_iter().enumerate() {
                    if i > 0 {
                        moved();
                    }
                    if i > 0
                        && let Err(why) = crate::safety::secure_entry(later, self.confirmed)
                    {
                        let done: String = text.chars().take(typed).collect();
                        sent.push(PlannedEvent::Unicode { text: done });
                        return Err((sent, why, typed));
                    }
                    typed += part.chars().count();
                }
            }
            sent.push(e.clone());
        }
        Ok(())
    }
}

impl Input for FakeInput {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn confirm_secure_entry(&mut self, confirmed: bool) {
        self.confirmed = confirmed;
    }
    fn expect_focus(&mut self, expected: Option<Focused>) {
        self.expected = expected;
    }
    fn tells_focus_kind(&self) -> bool {
        *self.tells_focus_kind.borrow()
    }
    fn focus_kind(&mut self, mode: Mode, target: Option<TargetBinding>) -> FocusKind {
        self.focus_asked.borrow_mut().push((mode, target));
        *self.focus_kind.borrow()
    }
    fn tells_state(&self) -> bool {
        self.desk.borrow().is_some()
    }
    fn front_app(&mut self) -> Option<FrontApp> {
        self.desk.borrow().as_ref()?.front.clone()
    }
    fn begin_focus_read(&mut self, mode: Mode, target: Option<TargetBinding>) {
        if let Some(d) = self.desk.borrow_mut().as_mut() {
            d.reads.push((mode, target));
        }
    }
    fn focus_read(&mut self) -> Option<Focused> {
        self.desk.borrow().as_ref()?.focus.clone()
    }
    fn take_typed(&mut self) -> Option<usize> {
        self.typed.take()
    }
    fn focus_moved(&mut self) {
        *self.focus_moved.borrow_mut() += 1;
    }
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        assert!(
            !mode.posts_nothing(),
            "dry-run and guide must never reach an input backend"
        );
        self.typed = None;
        if let Err((sent, why, typed)) = self.floor(events) {
            for e in &sent {
                self.posted.borrow_mut().push((mode, e.clone()));
                self.held.borrow_mut().apply(e);
            }
            self.typed = Some(typed);
            return Err(why);
        }
        let cut = self.fail_after.borrow_mut().take();
        for e in events.iter().take(cut.unwrap_or(usize::MAX)) {
            self.posted.borrow_mut().push((mode, e.clone()));
            self.held.borrow_mut().apply(e);
        }
        if cut.is_some_and(|n| n < events.len()) {
            self.release_all()?;
            return Err("input: blocked part way (fake)".into());
        }
        Ok(if mode == Mode::Background && target.is_some() {
            "pid-events"
        } else {
            "hid-events"
        })
    }
    fn held(&self) -> Vec<String> {
        self.held.borrow().names()
    }
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let ups = self.held.borrow().release_events();
        self.release_with(ups)
    }
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let ups = self.held.borrow().let_go_events();
        self.release_with(ups)
    }
    fn retry_release(&mut self) {
        *self.release_retries.borrow_mut() += 1;
        if self.stuck {
            let _ = self.release_all();
        }
    }
}

impl FakeInput {
    fn release_with(&mut self, ups: Vec<PlannedEvent>) -> Result<Vec<String>, String> {
        let names = self.held.borrow().names();
        self.stuck = !names.is_empty() && *self.release_blocked.borrow() > 0;
        if self.stuck {
            *self.release_blocked.borrow_mut() -= 1;
            return Err("input: blocked (fake)".into());
        }
        let mode = self.posted.borrow().last().map(|(m, _)| *m).unwrap_or(Mode::Drive);
        self.posted.borrow_mut().extend(ups.into_iter().map(|e| (mode, e)));
        self.held.borrow_mut().clear();
        self.released.borrow_mut().push(names.clone());
        Ok(names)
    }
}

#[derive(Default, Clone)]
pub struct FakeProbe {
    pub alive: Rc<RefCell<HashMap<u32, u64>>>,
}

impl ProcessProbe for FakeProbe {
    fn start_time(&self, pid: u32) -> Option<u64> {
        self.alive.borrow().get(&pid).copied()
    }
}

/// A clipboard that keeps every picture put on it (PNG, bitmap).
#[derive(Clone, Default)]
pub struct FakeClipboard {
    pub pictures: Shared<(Vec<u8>, Vec<u8>)>,
    pub fail: Rc<RefCell<Option<String>>>,
}

impl crate::clip::Clipboard for FakeClipboard {
    fn put_picture(&mut self, png: &[u8], dib: &[u8]) -> Result<(), String> {
        if let Some(e) = self.fail.borrow().clone() {
            return Err(e);
        }
        self.pictures.borrow_mut().push((png.to_vec(), dib.to_vec()));
        Ok(())
    }
}

/// What a fake computer has to open, and what was asked of it.
#[derive(Debug, Default)]
pub struct LauncherState {
    pub windows: Vec<AppWindow>,
    pub shortcuts: Vec<Shortcut>,
    pub packaged: Vec<PackagedApp>,
    /// Executables on PATH by name ("notepad" -> its path).
    pub path: HashMap<String, String>,
    pub folders: HashMap<String, String>,
    pub dirs: Vec<String>,
    /// pid -> executable of a registered browser.
    pub browsers: HashMap<u32, String>,
    /// Which lists were read, in order (windows, shortcuts, packaged, path).
    pub asked: Vec<&'static str>,
    /// Every bring and launch, with its foreground flag.
    pub brought: Vec<(AppWindow, bool)>,
    pub launched: Vec<(OpenTarget, bool)>,
    /// Bring answers this (in front); default true in the foreground.
    pub stays_behind: bool,
    /// Bring leaves a minimized window minimized (its app hangs).
    pub stays_minimized: bool,
    pub fail: Option<String>,
}

/// A launcher over a scripted computer: nothing is started or brought forward.
#[derive(Clone, Default)]
pub struct FakeLauncher {
    pub state: Rc<RefCell<LauncherState>>,
}

fn folder_key(f: KnownFolder) -> &'static str {
    match f {
        KnownFolder::Home => "home",
        KnownFolder::Desktop => "desktop",
        KnownFolder::Documents => "documents",
        KnownFolder::Downloads => "downloads",
        KnownFolder::Pictures => "pictures",
        KnownFolder::Music => "music",
        KnownFolder::Videos => "videos",
        KnownFolder::Public => "public",
    }
}

impl Launcher for FakeLauncher {
    fn windows(&self) -> Vec<AppWindow> {
        self.state.borrow_mut().asked.push("windows");
        self.state.borrow().windows.clone()
    }
    fn shortcuts(&self) -> Vec<Shortcut> {
        self.state.borrow_mut().asked.push("shortcuts");
        self.state.borrow().shortcuts.clone()
    }
    fn packaged(&self) -> Vec<PackagedApp> {
        self.state.borrow_mut().asked.push("packaged");
        self.state.borrow().packaged.clone()
    }
    fn on_path(&self, name: &str) -> Option<String> {
        self.state.borrow_mut().asked.push("path");
        self.state.borrow().path.get(name).cloned()
    }
    fn known_folder(&self, folder: KnownFolder) -> Option<String> {
        self.state.borrow().folders.get(folder_key(folder)).cloned()
    }
    fn is_dir(&self, path: &str) -> bool {
        self.state.borrow().dirs.iter().any(|d| d.eq_ignore_ascii_case(path))
    }
    fn browser(&self, pid: u32) -> Option<String> {
        self.state.borrow().browsers.get(&pid).cloned()
    }
    fn bring(&mut self, window: &AppWindow, foreground: bool) -> Result<bool, String> {
        let mut s = self.state.borrow_mut();
        if let Some(e) = s.fail.clone() {
            return Err(e);
        }
        s.brought.push((window.clone(), foreground));
        let stays = s.stays_minimized;
        for w in s.windows.iter_mut().filter(|w| w.hwnd == window.hwnd) {
            w.minimized &= stays;
        }
        Ok(foreground && !s.stays_behind)
    }
    fn launch(&mut self, target: &OpenTarget, foreground: bool) -> Result<Option<u32>, String> {
        let mut s = self.state.borrow_mut();
        if let Some(e) = s.fail.clone() {
            return Err(e);
        }
        s.launched.push((target.clone(), foreground));
        Ok(Some(9000 + s.launched.len() as u32))
    }
}

/// Handles to inspect the fakes after they are boxed into `Backends`.
pub struct FakeHandles {
    pub grabs: Rc<RefCell<u32>>,
    pub tree: Rc<RefCell<Vec<AxNode>>>,
    pub acted: Rc<RefCell<Vec<(String, AxAction)>>>,
    pub ax_reads: Rc<RefCell<Vec<TargetBinding>>>,
    pub posted: Rc<RefCell<Vec<(Mode, PlannedEvent)>>>,
    pub held: Rc<RefCell<Held>>,
    pub released: Rc<RefCell<Vec<Vec<String>>>>,
    pub fail_after: Rc<RefCell<Option<usize>>>,
    /// What the focus keys would reach is (`FakeInput::focus_kind`).
    pub focus_kind: Rc<RefCell<FocusKind>>,
    /// What it is after a Tab or line break in typed text (`FakeInput::focus_after_tab`).
    pub focus_after_tab: Rc<RefCell<Option<FocusKind>>>,
    /// The app in front and the focus (`FakeInput::desk`).
    pub desk: Rc<RefCell<Option<FakeDesk>>>,
    /// The fake input offers `focus.kind` (`FakeInput::tells_focus_kind`).
    pub tells_focus_kind: Rc<RefCell<bool>>,
    pub focus_asked: Shared<(Mode, Option<TargetBinding>)>,
    pub focus_moved: Rc<RefCell<u32>>,
    pub release_retries: Rc<RefCell<u32>>,
    pub release_blocked: Rc<RefCell<u32>>,
    pub alive: Rc<RefCell<HashMap<u32, u64>>>,
    pub launcher: Rc<RefCell<LauncherState>>,
}

/// Fake backends. `target` makes the fake capture report frames from that
/// app instance and lists one window for it; it is also alive in the probe.
pub fn backends(target: Option<TargetBinding>) -> (Backends, FakeHandles) {
    let mut capture = FakeCapture::new();
    let probe = FakeProbe::default();
    if let Some(t) = target {
        capture.owner = Some(t);
        capture.windows.push(WindowInfo {
            owner: t,
            rect: [100.0, 100.0, 800.0, 500.0],
            on_screen: true,
        });
        probe.alive.borrow_mut().insert(t.pid, t.start_time);
    }
    let ax = FakeAccessibility::default();
    let input = FakeInput::default();
    let launcher = FakeLauncher::default();
    let handles = FakeHandles {
        grabs: capture.grabs.clone(),
        tree: ax.tree.clone(),
        acted: ax.acted.clone(),
        ax_reads: ax.reads.clone(),
        posted: input.posted.clone(),
        held: input.held.clone(),
        released: input.released.clone(),
        fail_after: input.fail_after.clone(),
        focus_kind: input.focus_kind.clone(),
        focus_after_tab: input.focus_after_tab.clone(),
        desk: input.desk.clone(),
        tells_focus_kind: input.tells_focus_kind.clone(),
        focus_asked: input.focus_asked.clone(),
        focus_moved: input.focus_moved.clone(),
        release_retries: input.release_retries.clone(),
        release_blocked: input.release_blocked.clone(),
        alive: probe.alive.clone(),
        launcher: launcher.state.clone(),
    };
    (
        Backends {
            capture: Box::new(capture),
            ax: Box::new(ax),
            input: Box::new(input),
            probe: Box::new(probe),
            launcher: Some(Box::new(launcher)),
        },
        handles,
    )
}
