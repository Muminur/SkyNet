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
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use skynet_client_core::backend::{Focused, FrontApp, PointerAt};
use skynet_client_core::privacy::{TargetBinding, listed_role};
use skynet_client_core::protocol::{FOCUS_MOVED, FocusKind, Mode};
use skynet_client_core::safety;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationTextPattern2, IUIAutomationValuePattern,
    TreeScope_Element, UIA_AriaRolePropertyId, UIA_TextPattern2Id, UIA_ValuePatternId,
    UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_FrameworkIdPropertyId,
    UIA_HelpTextPropertyId, UIA_IsDialogPropertyId, UIA_IsPasswordPropertyId, UIA_NamePropertyId,
    UIA_NativeWindowHandlePropertyId, UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_RuntimeIdPropertyId,
};
use windows::Win32::System::Variant::VariantToInt32Array;
use windows::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetPhysicalCursorPos, GetWindow, GetWindowDisplayAffinity,
    GetWindowLongPtrW, IsWindowVisible, WS_EX_DLGMODALFRAME,
};
use windows::core::{AgileReference, BSTR};

use super::{desktop, front, input, probe};
use crate::bounded::{Later, Slots, bounded, later};
use crate::secure::Engine;
use crate::uia::control;
use crate::{apps, keys, secure, uia, winlist};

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

/// Looks at the focus while Drive types a line's text: before each space or
/// other character that presses what has the focus, and every [`LOOK_EVERY`]
/// for the letters between. The app may move it at any time (a dialog inside
/// the window, a password field that takes the focus). Text short enough
/// and without a space is typed as it is, and asks nothing.
pub struct Typing {
    needed: bool,
    secure_ok: bool,
    /// The element `Input::expect_focus` named: that one and no other.
    expected: Option<Focused>,
    /// What had the focus when this part of the text began.
    start: Focused,
    /// That element, to ask it again ([`keeps_keys`]).
    field: Option<Field>,
    looked: Instant,
    /// When the password check of an unknown focus last said "plain".
    plain: Option<Instant>,
    /// The line, its checks too, is over by then ([`keys::LINE_LIMIT`]).
    end: Option<Instant>,
    /// Time the looks took that the pauses have not made up for yet.
    owed: Duration,
}

/// Between two looks at the focus while letters are typed.
const LOOK_EVERY: Duration = Duration::from_millis(250);

impl Typing {
    pub fn new(gaps: &[keys::AfterGap], secure_ok: bool, expected: Option<Focused>) -> Typing {
        let long = gaps.iter().map(|g| g.ms).sum::<u64>() >= LOOK_EVERY.as_millis() as u64;
        Typing {
            needed: long || gaps.iter().any(|g| g.presses),
            secure_ok,
            expected,
            start: Focused::Unknown,
            field: None,
            looked: Instant::now(),
            plain: None,
            end: None,
            owed: Duration::ZERO,
        }
    }

    /// The line ends by `end`, and so do the checks.
    pub fn until(mut self, end: Instant) -> Typing {
        self.end = Some(end);
        self
    }

    /// A part of the text begins (the line, or what follows a Tab or line
    /// break). Refused when a password field took the focus just now.
    pub fn begin(&mut self, stopped: &dyn Fn() -> bool) -> Result<(), String> {
        if !self.needed {
            return Ok(());
        }
        let (focus, field) = in_front_app(stopped, system_focus_kept).unwrap_or((Focused::Unknown, None));
        (self.start, self.field) = match &self.expected {
            Some(e) => (e.clone(), field.filter(|_| focus.same(e))),
            None => (focus, field),
        };
        self.looked = Instant::now();
        self.plain = None;
        if stopped() {
            return Err(safety::STOPPED_BY_USER.into());
        }
        goes_on(&self.start, &self.start, true, self.secure_ok)
    }

    /// Whether the focus is looked at before this character.
    pub fn due(&self, next: &keys::AfterGap) -> bool {
        self.needed && !next.moved && (next.presses || self.looked.elapsed() >= LOOK_EVERY)
    }

    /// Looks at it. An unknown focus at the start (a dialog, a browser's page
    /// as a whole) leaves nothing to compare: then only a password field
    /// counts, and while the focus stays unknown, or is in a row or cell in
    /// Firefox ([`gecko_item`]), the check before the line is made again, which has to say "plain" as it
    /// did then.
    pub fn check(&mut self, stopped: &dyn Fn() -> bool) -> Result<(), String> {
        self.check_by(stopped, &mut || now(None, stopped), &mut |within| input::drive_focus_kind(within, stopped))
    }

    /// [`Typing::check`] with what it asks: `look`, what has the focus, and
    /// `kind`, whether that is a password field, answered within a time.
    fn check_by(
        &mut self,
        stopped: &dyn Fn() -> bool,
        look: &mut dyn FnMut() -> Focused,
        kind: &mut dyn FnMut(Duration) -> FocusKind,
    ) -> Result<(), String> {
        let begun = Instant::now();
        let mut focus = look();
        // Once more when it is unknown: one slow answer stops no text.
        if focus == Focused::Unknown && self.start != Focused::Unknown && !stopped() {
            focus = look();
        }
        // Still unknown says nothing of a password field: Firefox goes on
        // naming its page when one in it took the focus.
        // So with a row or a cell there, which can have a field inside.
        let untold = focus == Focused::Unknown || gecko_item(&focus);
        let blind = !self.secure_ok && untold && (self.start == Focused::Unknown || in_one_place(&self.start, &focus));
        // A search of the whole window in Firefox: made no more often than
        // the focus is looked at while letters are typed, and, as above,
        // once more when it has no answer. Never past the end of the line.
        let end = self.end;
        let mut ask = || {
            let left = end.map_or(input::SEARCH_DEADLINE, |end| end.saturating_duration_since(Instant::now()));
            if left.is_zero() || stopped() { FocusKind::Unknown } else { kind(left.min(input::SEARCH_DEADLINE)) }
        };
        let stands = blind && self.plain.is_some_and(|at| at.elapsed() < LOOK_EVERY);
        let kind = if !blind || stands {
            FocusKind::Plain
        } else {
            Some(ask()).filter(|k| *k != FocusKind::Unknown).unwrap_or_else(ask)
        };
        if !stands {
            self.plain = (blind && kind == FocusKind::Plain).then(Instant::now);
        }
        let kept = is_suggestion(&self.start, &focus)
            && self.field.clone().is_some_and(|f| in_front_app(stopped, move || keeps_keys(&f)) == Some(true));
        if stopped() {
            return Err(safety::STOPPED_BY_USER.into());
        }
        // An answer that stands is as old as it was: the next look is due then.
        if !stands {
            self.looked = Instant::now();
        }
        self.owed += begun.elapsed();
        if kept {
            return Ok(());
        }
        if blind {
            safety::secure_entry(kind, false)?;
        }
        goes_on(&self.start, &focus, self.expected.is_some(), self.secure_ok)
    }

    /// The pause before the next character: shorter for a while after a look,
    /// so that a long text takes about as long as without any.
    pub fn pause(&mut self, planned: Duration) -> Duration {
        let pause = planned.saturating_sub(self.owed).max(planned / 3);
        self.owed = self.owed.saturating_sub(planned - pause);
        pause
    }
}

/// Asks the app in front something, as [`now`] does.
fn in_front_app<T: Send + 'static>(stopped: &dyn Fn() -> bool, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    // SAFETY: a plain read.
    let app = probe::pid_of(unsafe { GetForegroundWindow() });
    bounded(&CHECKS, app, READ_DEADLINE, stopped, work).ok()
}

/// At the end of the id of a row or a cell that Gecko draws.
const IN_GECKO: &str = " gecko";

/// A row or a cell in Firefox, which may be named in place of a field in it.
/// Any other app names the field.
fn gecko_item(focus: &Focused) -> bool {
    matches!(focus, Focused::Element { id, .. } if id.ends_with(IN_GECKO))
}

/// Both are the same element, whatever its name is by now.
fn in_one_place(start: &Focused, focus: &Focused) -> bool {
    match (start, focus) {
        (Focused::Element { id, owner, .. }, Focused::Element { id: id2, owner: owner2, .. }) => (id, owner) == (id2, owner2),
        _ => false,
    }
}

/// The text field typing began in, to be asked from any thread.
type Field = Arc<AgileReference<IUIAutomationElement>>;

/// `focus` is an item of a list, tree or menu in the window of the text field
/// `start`, of the same app: perhaps the suggestion that is highlighted while
/// the keys still go to the field (ARIA's `aria-activedescendant`), perhaps
/// where the focus really went. The field has to say which ([`keeps_keys`]).
fn is_suggestion(start: &Focused, focus: &Focused) -> bool {
    let window = |id: &str| id.split(' ').next().map(str::to_string);
    match (start, focus) {
        (Focused::Element { id, owner, role, .. }, Focused::Element { id: id2, owner: owner2, role: role2, .. }) => {
            owner == owner2
                && window(id) == window(id2)
                && matches!(role.as_str(), "field" | "combobox" | "document" | "terminal")
                && matches!(role2.as_str(), "row" | "menuitem")
        }
        _ => false,
    }
}

/// Whether the field still has the keys as far as it says itself: its
/// HasKeyboardFocus, that its caret is the active one
/// (`IUIAutomationTextPattern2::GetCaretRange`), or that the suggestion is in
/// a list of its own ([`on_its_list`]). No when it cannot be asked.
///
/// Chromium has only the last: its HasKeyboardFocus is `GetFocus() == this`,
/// which is the highlighted suggestion, and it has no TextPattern2
/// (ax_platform_node_win.cc). A list the field controls (`aria-controls`) does
/// not prove that the field has the keys. The risk taken: if the focus really
/// went into that list, the rest of the text selects one of the field's own
/// suggestions. This is for text that is under way only: it never lets a line
/// begin, and never vouches for a Return or a Space of its own.
fn keeps_keys(field: &Field) -> bool {
    let _ = super::init(); // this thread's COM apartment
    let Ok(e) = field.resolve() else { return false };
    if asked_field_has_keys(&e) {
        return true;
    }
    // SAFETY: reads of one element, on a thread of its own with a deadline.
    let (editable, password) = unsafe {
        (
            e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .and_then(|v| v.CurrentIsReadOnly())
                .is_ok_and(|read_only| !read_only.as_bool()),
            e.CurrentIsPassword().map_or(true, |p| p.as_bool()),
        )
    };
    around_focus(&e).is_some_and(|chain| on_its_list(editable, password, chain))
}

/// One step from the focused item up to the list it is in.
#[derive(Debug, Clone, Copy)]
struct Around {
    control_type: i32,
    /// One of what the field says it controls.
    controlled: bool,
}

/// `chain` goes from the focused element outwards (None: it could not be read):
/// a list, tree or menu item in a list, tree or menu that the field controls,
/// with no window between them. And that field takes text and no password.
fn on_its_list(editable: bool, password: bool, chain: impl IntoIterator<Item = Option<Around>>) -> bool {
    use control::*;
    let mut chain = chain.into_iter().take(12);
    if !editable || password || !matches!(chain.next(), Some(Some(Around { control_type: LIST_ITEM | TREE_ITEM | MENU_ITEM, .. }))) {
        return false;
    }
    for step in chain {
        match step {
            None | Some(Around { control_type: WINDOW, .. }) => return false,
            Some(Around { control_type: LIST | TREE | MENU, controlled: true }) => return true,
            Some(_) => {}
        }
    }
    false
}

/// The chain for [`on_its_list`] of what has the focus now, in the app of
/// `field`; None: it controls nothing, or the focus is in another app.
fn around_focus(field: &IUIAutomationElement) -> Option<impl Iterator<Item = Option<Around>>> {
    let uia = input::uia_client()?;
    // SAFETY: questions to this client's and the field's elements.
    let (controlled, item, walker) = unsafe {
        let lists = field.CurrentControllerFor().ok()?;
        let n = lists.Length().ok()?.min(8);
        let lists: Vec<IUIAutomationElement> = (0..n).filter_map(|i| lists.GetElement(i).ok()).collect();
        let item = uia.GetFocusedElement().ok()?;
        if lists.is_empty() || item.CurrentProcessId().ok()? != field.CurrentProcessId().ok()? {
            return None;
        }
        (lists, item, uia.ControlViewWalker().ok()?)
    };
    let mut next = Some(item);
    Some(std::iter::from_fn(move || {
        let e = next.take();
        // SAFETY: as above, and one step up.
        Some(e.and_then(|e| unsafe {
            let same = |l: &IUIAutomationElement| uia.CompareElements(l, &e).is_ok_and(|same| same.as_bool());
            let around = Around { control_type: e.CurrentControlType().ok()?.0, controlled: controlled.iter().any(same) };
            next = walker.GetParentElement(&e).ok();
            Some(around)
        }))
    }))
}

fn asked_field_has_keys(e: &IUIAutomationElement) -> bool {
    // SAFETY: questions to one element, on a thread of its own with a deadline.
    unsafe {
        if e.CurrentHasKeyboardFocus().is_ok_and(|has| has.as_bool()) {
            return true;
        }
        let mut active = Default::default();
        e.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
            .and_then(|p| p.GetCaretRange(&mut active))
            .is_ok()
            && active.as_bool()
    }
}

/// Whether text begun in `start` goes on with `focus` having the focus.
/// `strict`: only in that very element; else also in another text field of the
/// app (one field for each digit of a code; a page that draws its field anew).
/// A cell of a table opens its editor with the first character.
fn goes_on(start: &Focused, focus: &Focused, strict: bool, secure_ok: bool) -> Result<(), String> {
    let text = |role: &str| matches!(role, "field" | "combobox" | "document" | "terminal");
    match (start, focus) {
        (Focused::Element { owner, .. } | Focused::Password { owner }, Focused::Password { owner: owner2 })
            if owner != owner2 =>
        {
            Err(FOCUS_MOVED.into()) // another app's: not what the text was for
        }
        (_, Focused::Password { .. }) if !secure_ok => Err(safety::SECURE_FIELD_KEYS.into()),
        (Focused::Password { .. }, Focused::Password { .. }) | (Focused::Unknown, _) => Ok(()),
        // (Its name may change with what is typed: "Search, 5 results".)
        (Focused::Element { id, owner, role, .. }, Focused::Element { id: id2, owner: owner2, role: role2, .. })
            if owner == owner2 && (id == id2 || (text(role2) && (role == "cell" || (!strict && text(role))))) =>
        {
            Ok(())
        }
        _ => Err(FOCUS_MOVED.into()),
    }
}

/// Drive: the element that has the system's focus, while the same window is
/// in front before and after.
fn system_focus() -> Focused {
    system_focus_kept().0
}

/// [`system_focus`], and that element itself, to be asked again.
fn system_focus_kept() -> (Focused, Option<Field>) {
    let mut found = None;
    let focused = find_system_focus(&mut found);
    let field = found.and_then(|e| AgileReference::new(&e).ok()).map(Arc::new);
    (focused, field)
}

fn find_system_focus(found: &mut Option<IUIAutomationElement>) -> Focused {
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
            *found = unsafe { uia.GetFocusedElementBuildCache(cache) }.ok();
            found.clone()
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
        // (Its own answer, or that of the window it is in. None: not known.)
        let class = e.CachedClassName().ok().map(|c| c.to_string());
        let framework = e.CachedFrameworkId().ok().map(|f| f.to_string());
        let around = Engine::of(&probe::class_name(root), "");
        let engine = Engine::told(class.as_deref(), framework.as_deref(), around)?;
        let role = uia::role(control_type);
        // (In Firefox a text or a picture is no more told from a field in the
        // page than the page is. An item is: it may be the highlighted
        // suggestion of a field ([`is_suggestion`]), and text that begins in
        // one is checked for a password field at every look.)
        let item = matches!(control_type, control::LIST_ITEM | control::TREE_ITEM | control::DATA_ITEM);
        let page = (engine.web && secure::bare_focus(control_type, false))
            || (engine.gecko && !item && !secure::takes_keys(control_type));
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
        // The walk above takes a moment in a slow app: it must have it still.
        if !whole && !uia.GetFocusedElement().and_then(|f| uia.CompareElements(&e, &f)).ok()?.as_bool() {
            return None;
        }
        let r = e.CachedBoundingRectangle().ok()?;
        Some(Focused::Element {
            role: role.into(),
            name: full_name(&text(e.CachedName()), &text(e.CachedHelpText())),
            owner,
            rect: [r.left, r.top, r.right - r.left, r.bottom - r.top].map(f64::from),
            id: format!(
                "{:x} {:?}{}",
                root.0 as isize,
                runtime_id(&e)?,
                if engine.gecko && item { IN_GECKO } else { "" }
            ),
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
    use skynet_client_core::plan::PlannedEvent;

    #[test]
    fn text_goes_on_only_where_it_began() {
        let owner = TargetBinding { pid: 1, start_time: 1 };
        let el = |role: &str, id: &str| Focused::Element { role: role.into(), name: id.into(), owner, rect: [0.0; 4], id: id.into() };
        let (field, password) = (el("field", "1"), Focused::Password { owner });
        let on = |start: &Focused, focus: &Focused, strict, secure_ok| goes_on(start, focus, strict, secure_ok);
        assert!(on(&field, &field, true, false).is_ok());
        assert_eq!(on(&field, &el("field", "2"), true, false), Err(FOCUS_MOVED.into()), "the brain counted on that one");
        assert!(on(&field, &el("field", "2"), false, false).is_ok(), "the next digit of a code");
        for elsewhere in [el("button", "3"), Focused::Unknown] {
            assert_eq!(on(&field, &elsewhere, false, false), Err(FOCUS_MOVED.into()), "{elsewhere:?}");
        }
        assert_eq!(on(&field, &password, false, false), Err(safety::SECURE_FIELD_KEYS.into()));
        assert!(on(&password, &password, false, true).is_ok(), "the person said yes to it");
        assert_eq!(on(&password, &password, true, false), Err(safety::SECURE_FIELD_KEYS.into()), "nobody did");
        assert!(on(&password, &field, false, true).is_err());
        let others = Focused::Password { owner: TargetBinding { pid: 2, start_time: 2 } };
        assert_eq!(on(&field, &others, false, false), Err(FOCUS_MOVED.into()), "another app's is not asked about");
        // A table's cell opens its editor; an unknown start compares nothing but passwords.
        assert!(on(&el("cell", "B2"), &field, true, false).is_ok() && on(&el("cell", "B2"), &el("button", "3"), true, false).is_err());
        assert!(on(&Focused::Unknown, &field, false, false).is_ok() && on(&Focused::Unknown, &Focused::Unknown, false, false).is_ok());
        assert_eq!(on(&Focused::Unknown, &password, false, false), Err(safety::SECURE_FIELD_KEYS.into()));
    }

    /// Text begun on a page as a whole (an unknown focus that the check
    /// before the line called plain): Firefox goes on naming the page when a
    /// password field took the focus, so "still unknown" is no answer.
    #[test]
    fn a_focus_that_stays_unknown_is_checked_for_a_password_field_at_every_look() {
        let owner = TargetBinding { pid: 1, start_time: 1 };
        let field = Focused::Element { role: "field".into(), name: "x".into(), owner, rect: [0.0; 4], id: "1".into() };
        // (Whether the check was asked, and what came of the look.)
        let look = |start: &Focused, focus: &Focused, kind: FocusKind, secure_ok: bool| {
            let mut t = Typing::new(&[], secure_ok, None);
            t.start = start.clone();
            let mut asked = 0;
            let r = t.check_by(&|| false, &mut || focus.clone(), &mut |_| {
                asked += 1;
                kind
            });
            (asked, r)
        };
        let unknown = Focused::Unknown;
        assert_eq!(look(&unknown, &unknown, FocusKind::Plain, false), (1, Ok(())), "still an ordinary page");
        assert_eq!(look(&unknown, &unknown, FocusKind::Password, false), (1, Err(safety::SECURE_FIELD_KEYS.into())));
        let unchecked = || Err(safety::SECURE_FIELD_UNCHECKED.to_string());
        assert_eq!(look(&unknown, &unknown, FocusKind::Unknown, false), (2, unchecked()), "asked once more");
        // The person said yes to this line, whatever has the focus.
        for kind in [FocusKind::Plain, FocusKind::Password, FocusKind::Unknown] {
            assert_eq!(look(&unknown, &unknown, kind, true), (0, Ok(())), "{kind:?}");
        }
        // A row or a cell can have a password field inside, which Firefox
        // may not name. Another one is another place.
        for role in ["row", "cell"] {
            let item = |id: &str| Focused::Element { role: role.into(), name: "x".into(), owner, rect: [0.0; 4], id: id.into() };
            let (one, two) = (item(&format!("1{IN_GECKO}")), item(&format!("2{IN_GECKO}")));
            // (The page had the focus before, or this one.)
            for start in [&unknown, &one] {
                assert_eq!(look(start, &one, FocusKind::Plain, false), (1, Ok(())), "{role}");
                assert_eq!(look(start, &one, FocusKind::Password, false), (1, Err(safety::SECURE_FIELD_KEYS.into())), "{role}");
                assert_eq!(look(start, &one, FocusKind::Unknown, false), (2, unchecked()), "{role}");
                assert_eq!(look(start, &one, FocusKind::Unknown, true), (0, Ok(())), "{role}: the person said yes");
            }
            assert_eq!(look(&one, &two, FocusKind::Plain, false).1, Err(FOCUS_MOVED.into()), "{role}");
            // Any other app names the field in it: a table whose app is slow
            // to answer stops no text.
            assert_eq!(look(&item("1"), &item("1"), FocusKind::Unknown, false), (0, Ok(())), "{role}");
        }
        // Any other focus that is told needs no second question.
        assert_eq!(look(&unknown, &field, FocusKind::Password, false), (0, Ok(())));
        assert_eq!(look(&field, &field, FocusKind::Password, false), (0, Ok(())));
        assert_eq!(look(&field, &unknown, FocusKind::Plain, false), (0, Err(FOCUS_MOVED.into())));
        // A stop during the check is a stop, and no refusal.
        let stop = std::cell::Cell::new(false);
        let mut t = Typing::new(&[], false, None);
        let r = t.check_by(&|| stop.get(), &mut || Focused::Unknown, &mut |_| {
            assert!(!stop.get(), "asked after the stop");
            stop.set(true);
            FocusKind::Unknown
        });
        assert_eq!(r, Err(safety::STOPPED_BY_USER.into()));
    }

    /// The check of an unknown focus may search the whole window: one slow
    /// answer stops no text, a page is searched no more often than letters
    /// are looked after, and the line still ends in time.
    #[test]
    fn the_password_checks_of_an_unknown_focus_stop_no_text_and_outlast_no_line() {
        let run = |t: &mut Typing, answers: &[FocusKind]| {
            let mut left = Vec::new();
            let mut answers = answers.iter();
            let r = t.check_by(&|| false, &mut || Focused::Unknown, &mut |within| {
                left.push(within);
                *answers.next().expect("asked too often")
            });
            (left, r)
        };
        use FocusKind::{Password, Plain, Unknown};
        let mut t = Typing::new(&[], false, None);
        let (asked, r) = run(&mut t, &[Unknown, Plain]);
        assert_eq!((asked.len(), r), (2, Ok(())), "one slow answer stops no text");
        // At the next space, moments later: that answer still stands.
        assert_eq!(run(&mut t, &[]), (vec![], Ok(())));
        std::thread::sleep(LOOK_EVERY);
        let (asked, r) = run(&mut t, &[Password]);
        assert_eq!((asked.len(), r), (1, Err(safety::SECURE_FIELD_KEYS.into())), "no longer than that");
        assert_eq!(run(&mut t, &[Password]).0.len(), 1, "and only \"plain\" stands");
        // A space uses the answer of a moment ago (say 240 ms), and the focus
        // moves 5 ms later: the letters after it are looked after in time.
        let mut t = Typing::new(&[], false, None);
        t.needed = true;
        let letter = keys::AfterGap { presses: false, moved: false, typed: 0, ms: 15 };
        assert_eq!(run(&mut t, &[Plain]).0.len(), 1);
        let ago = Duration::from_millis(150);
        (t.looked, t.plain) = (t.looked - ago, t.plain.map(|at| at - ago));
        assert_eq!(run(&mut t, &[]), (vec![], Ok(())), "the space: that answer stands");
        std::thread::sleep(LOOK_EVERY - ago);
        assert!(t.due(&letter), "250 ms after the last answer, not after the space");
        assert_eq!(run(&mut t, &[Password]).0.len(), 1, "and asked");
        // Near the end of the line: no more time than is left, and none past it.
        let mut t = Typing::new(&[], false, None).until(Instant::now() + Duration::from_millis(400));
        let (asked, _) = run(&mut t, &[Plain]);
        assert!(asked[0] <= Duration::from_millis(400), "{asked:?}");
        let mut t = Typing::new(&[], false, None).until(Instant::now());
        assert_eq!(run(&mut t, &[]), (vec![], Err(safety::SECURE_FIELD_UNCHECKED.into())));
    }

    #[test]
    fn the_pauses_make_up_for_the_looks() {
        let ms = Duration::from_millis;
        let mut t = Typing::new(&[], false, None);
        assert_eq!(t.pause(ms(15)), ms(15));
        t.owed = ms(24);
        assert_eq!([t.pause(ms(15)), t.pause(ms(15)), t.pause(ms(15)), t.pause(ms(15))], [ms(5), ms(5), ms(11), ms(15)], "never none");
    }

    /// Only an item of a list, tree or menu in the field's own window leads to
    /// the question whether the field still has the keys; without that, it
    /// stops the text like anything else.
    #[test]
    fn only_a_suggestion_in_the_same_window_is_asked_about() {
        let owner = TargetBinding { pid: 1, start_time: 1 };
        let el = |role: &str, id: &str| Focused::Element { role: role.into(), name: "x".into(), owner, rect: [0.0; 4], id: id.into() };
        let field = el("field", "a1 [42, 1]");
        for role in ["row", "menuitem"] {
            assert!(is_suggestion(&field, &el(role, "a1 [42, 2]")), "{role}");
            assert!(!is_suggestion(&field, &el(role, "b2 [42, 2]")), "{role}: another window");
            assert!(!is_suggestion(&el("button", "a1 [42, 1]"), &el(role, "a1 [42, 2]")), "{role}: not from a text field");
            assert!(goes_on(&field, &el(role, "a1 [42, 2]"), false, false).is_err(), "{role}: unless the field says so");
        }
        for role in ["button", "link", "cell", "checkbox", "field"] {
            assert!(!is_suggestion(&field, &el(role, "a1 [42, 2]")), "{role}");
        }
        for focus in [Focused::Unknown, Focused::Password { owner }] {
            assert!(!is_suggestion(&field, &focus), "{focus:?}");
        }
        let other = Focused::Element { role: "row".into(), name: "x".into(), owner: TargetBinding { pid: 2, start_time: 1 }, rect: [0.0; 4], id: "a1 [42, 2]".into() };
        assert!(!is_suggestion(&field, &other), "another app");
    }

    /// A page's `aria-controls`: the highlighted item counts only in a list the
    /// field controls.
    #[test]
    fn a_suggestion_counts_only_in_a_list_the_field_controls() {
        use control::*;
        let own = |control_type| Some(Around { control_type, controlled: true });
        let step = |control_type| Some(Around { control_type, controlled: false });
        for (item, list) in [(LIST_ITEM, LIST), (TREE_ITEM, TREE), (MENU_ITEM, MENU)] {
            assert!(on_its_list(true, false, [step(item), own(list)]), "{item}");
            assert!(on_its_list(true, false, [step(item), step(PANE), step(list), own(list), None]), "{item}: in a group of its list");
            assert!(!on_its_list(true, false, [step(item), step(list), step(PANE), step(WINDOW)]), "{item}: the page does not say so");
            assert!(!on_its_list(true, false, [step(item), None, own(list)]), "{item}: a step could not be read");
            assert!(!on_its_list(true, false, [step(item), step(WINDOW), own(list)]), "{item}: another window");
        }
        let good = || [step(LIST_ITEM), own(LIST)];
        assert!(!on_its_list(false, false, good()), "a field that takes no text");
        assert!(!on_its_list(true, true, good()), "a password field");
        // Nothing but an item, and nothing but a list around it.
        for other in [BUTTON, EDIT, LIST, DATA_ITEM, HYPERLINK] {
            assert!(!on_its_list(true, false, [step(other), own(LIST)]), "{other}");
        }
        assert!(!on_its_list(true, false, [own(LIST_ITEM), own(PANE)]), "it controls a part of the page");
        assert!(!on_its_list(true, false, []) && !on_its_list(true, false, [None, own(LIST)]) && !on_its_list(true, false, [step(LIST_ITEM)]));
        assert!(!on_its_list(true, false, [step(LIST_ITEM)].into_iter().chain([step(PANE); 20]).chain([own(LIST)])), "too deep to tell");
    }

    #[test]
    fn short_text_without_a_space_asks_nothing() {
        let needed = |text: &str| Typing::new(&keys::after_gaps(&[PlannedEvent::Unicode { text: text.into() }]), false, None).needed;
        assert!(!needed("a") && !needed("hello") && !needed(" a"));
        assert!(needed("a b") && needed("a\n") && needed("a-long-word-of-many-letters"));
    }

    #[test]
    fn a_name_goes_with_its_help_text() {
        assert_eq!(full_name(" Save ", ""), "Save");
        assert_eq!(full_name("", "Delete item"), "Delete item");
        assert_eq!(full_name("\u{e74d}", "Delete item"), "\u{e74d} (Delete item)");
        assert_eq!(full_name("Save as", "Save"), "Save as");
        assert_eq!(full_name(&"n".repeat(500), "Delete").len(), 509, "never cut: too long is not told at all");
    }
}
