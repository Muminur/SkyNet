//! AT-SPI accessibles to the core's normalized nodes, and the walk over one
//! application's tree.
//!
//! The walk is pure over [`Source`]: the real source talks D-Bus
//! (`atspi_dbus`, Linux only), tests use a scripted one. Rules it keeps:
//!
//! - Only the application whose D-Bus connection pid is the bound target
//!   (and whose /proc start time matches) is walked. Other applications'
//!   trees are never read: for them only the pid of the connection is asked.
//! - Password text is never read: no Text call is made on it, and nothing
//!   under it is walked or listed.
//! - Hidden subtrees (no SHOWING state) are skipped, and the walk is capped.
//! - The whole walk has one deadline ([`WALK_DEADLINE`]) and ends at the first
//!   call the app does not answer in time, or at the user's stop: an app that
//!   hangs never holds the client, or its stop key, for long. What was read
//!   until then is used, and the table says there is more (`truncated`).

use std::collections::HashMap;
use std::time::Duration;

use skynet_client_core::privacy::{AxNode, ProcessProbe, TargetBinding, listed_role};
use skynet_client_core::protocol::{AxElement, SECURE_FIELD_ELEMENT};
use skynet_client_core::safety::{STOPPED_BY_USER, StopFlag};

/// AT-SPI role name (Accessible.GetRoleName) to a normalized role. The second
/// value is true for protected text, which is never listed.
pub fn role(name: &str) -> (&'static str, bool) {
    match name {
        "password text" => ("field", true),
        "push button" | "toggle button" | "button" => ("button", false),
        "text" | "entry" | "editbar" => ("field", false),
        "terminal" => ("terminal", false), // not a text field for the focus floor: Return runs a command
        "link" => ("link", false),
        "page tab" => ("tab", false),
        "menu item" | "check menu item" | "radio menu item" => ("menuitem", false),
        "table cell" => ("cell", false),
        "list item" | "table row" | "tree item" => ("row", false),
        "check box" => ("checkbox", false),
        "radio button" => ("radio", false),
        "combo box" => ("combobox", false),
        "slider" | "spin button" => ("slider", false),
        "label" | "static" | "paragraph" | "heading" | "caption" => ("text", false),
        "image" | "icon" => ("image", false),
        "frame" | "window" | "dialog" => ("window", false),
        _ => ("group", false),
    }
}

/// ATSPI_ROLE_PASSWORD_TEXT in AtspiRole (the numeric role, checked as well
/// as the name so a translated role name can not hide a password field).
pub const ROLE_PASSWORD_TEXT: u32 = 40;

/// AtspiStateType bits used here.
pub mod state {
    pub const ENABLED: u32 = 8;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const VISIBLE: u32 = 30;
}

/// Whether `bit` is set in an AT-SPI state set (`au`, 32 states per word).
pub fn has_state(states: &[u32], bit: u32) -> bool {
    states
        .get((bit / 32) as usize)
        .is_some_and(|w| w & (1 << (bit % 32)) != 0)
}

#[derive(Debug, Clone, Default)]
pub struct Accessible {
    pub role_name: String,
    pub name: String,
    pub description: String,
    /// Text interface contents; never read for protected text.
    pub text: Option<String>,
    /// A text field the app gave no text for in time.
    pub unread: bool,
    /// STATE_ENABLED / STATE_SENSITIVE.
    pub enabled: bool,
    /// Component.GetExtents mapped to frame pixels by the backend.
    pub rect: [i64; 4],
    /// It is a window or a dialog: which one ([`window_id`]).
    pub window: Option<u64>,
    pub children: Vec<Accessible>,
}

/// Every accessible of one application shares its process, so the backend
/// passes the application's binding (D-Bus connection pid plus /proc start
/// time); the tree of any other application is never walked.
pub fn to_ax(a: &Accessible, app: TargetBinding) -> AxNode {
    let (role, secure) = role(&a.role_name);
    AxNode {
        role: role.to_string(),
        title: some(&a.name),
        label: some(&a.description),
        placeholder: None,
        id: None,
        value: if secure { None } else { a.text.clone() },
        unread: a.unread && !secure,
        enabled: a.enabled,
        secure,
        owner: Some(app),
        rect: a.rect,
        window: a.window,
        dialog: is_dialog(&a.role_name),
        children: if secure {
            Vec::new()
        } else {
            a.children.iter().map(|c| to_ax(c, app)).collect()
        },
    }
}

/// Whether a button in it does what its title and text say.
fn is_dialog(role_name: &str) -> bool {
    matches!(role_name, "dialog" | "alert" | "file chooser" | "color chooser" | "font chooser")
}

/// One object told from another, while the app has it.
fn window_id(obj: &ObjRef) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    obj.hash(&mut h);
    h.finish()
}

fn some(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_string())
}

// ------------------------------------------------------------------ the walk

/// An accessible object: D-Bus unique name of its application plus object path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub bus: String,
    pub path: String,
}

/// What one Accessible call batch returns for a node.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeInfo {
    pub role: u32,
    pub role_name: String,
    pub name: String,
    pub description: String,
    /// Why its name could not be read. Every object has one, if an empty one.
    pub name_lost: Option<String>,
    /// Why its description could not be read; None also when it has none.
    pub description_lost: Option<String>,
    pub states: Vec<u32>,
    pub interfaces: Vec<String>,
    /// Component.GetExtents in screen coordinates, when it has Component.
    pub extents: Option<[i32; 4]>,
}

impl NodeInfo {
    pub fn secure(&self) -> bool {
        self.role == ROLE_PASSWORD_TEXT || role(&self.role_name).1
    }
    pub fn has(&self, iface: &str) -> bool {
        self.interfaces
            .iter()
            .any(|i| i == iface || i.rsplit('.').next() == Some(iface))
    }
}

/// The error of a call the app did not answer in time, or that was not made
/// because the time of the walk was over. Any other error is the object's own
/// (it is gone, say), and the walk goes on.
pub const NO_ANSWER: &str = "at-spi: the app did not answer in time";
/// The error of a call whose answer the bus passed on and zbus finds invalid.
/// The object may well have what was asked for.
pub const UNREADABLE: &str = "at-spi: the app's answer could not be read";
/// How the error of a call begins when the object does not have what was asked
/// for, so nothing was done either. Any other "no" of the app proves neither.
pub const LACKS: &str = "at-spi: not there: ";
/// The error of a call to an object, or an app, that is gone: the brain looks again.
pub const GONE: &str = "stale_target";
/// The error of a read that got nothing out of the app.
pub const NO_TREE: &str = "at-spi: the app did not answer in time, so its elements could not be read";
/// "uia: act:" is what the brain knows as an action that may have happened,
/// on every system (`Accessibility::watch_stop`).
pub const MAYBE_ACTED: &str = "uia: act: the app did not answer in time; the action may or may not have taken effect";
pub const TEXT_CUT: &str = "uia: act: the field did not take all of the text";

/// The error of an action whose call failed with `why`. An app that answers
/// with an error of its own may have acted before it failed.
pub fn act_error(why: String) -> String {
    if why.starts_with("at-spi: ") && !why.starts_with(LACKS) { MAYBE_ACTED.into() } else { why }
}

/// How a toolkit counts the length of the text in EditableText.InsertText.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextUnits {
    /// AT-SPI's own definition of the length, as GTK and everything built on
    /// ATK (Firefox, LibreOffice) take it. Offsets are characters.
    Bytes,
    /// Qt cuts or pads its UTF-16 string to the length (`text.resize(length)`
    /// in atspiadaptor.cpp, 5.15 to 6.8 and later): a byte count would add
    /// garbage after accented text. Its offsets are UTF-16 units too.
    Utf16,
}

impl TextUnits {
    /// By the application's ToolkitName.
    pub fn of(toolkit: &str) -> TextUnits {
        if toolkit.eq_ignore_ascii_case("qt") { TextUnits::Utf16 } else { TextUnits::Bytes }
    }
    /// The `length` of InsertText for all of `text`.
    pub fn length(self, text: &str) -> i32 {
        let n = match self {
            TextUnits::Bytes => text.len(),
            TextUnits::Utf16 => text.encode_utf16().count(),
        };
        n.try_into().unwrap_or(i32::MAX)
    }
    /// How far `text` moves an offset.
    pub fn offsets(self, text: &str) -> i32 {
        let n = match self {
            TextUnits::Bytes => text.chars().count(),
            TextUnits::Utf16 => text.encode_utf16().count(),
        };
        n.try_into().unwrap_or(i32::MAX)
    }
}

/// Whether the field took all of `text`, from the text read back where it was
/// put (`back`) and how much longer the field got (`grew`, in offsets; the
/// text is `wanted` long). A field may change what it takes (capitals, spaces
/// in a card number), so only text that is missing counts.
pub fn took_all(text: &str, wanted: i32, back: &str, grew: i32) -> bool {
    (back.starts_with(text) && grew > 0) || grew >= wanted
}

/// What reading the text back says about an insert: Ok(true) when the field
/// took it all, or does not tell its text; Ok(false) when some is missing (it
/// may still come). An answer that did not come tells neither, and one that
/// cannot be read ([`UNREADABLE`]) only when the length does not tell it.
/// `count`: the field's length now, `before` it was.
pub fn read_back(
    text: &str,
    wanted: i32,
    back: Result<String, String>,
    before: i32,
    count: Result<i32, String>,
) -> Result<bool, String> {
    for why in [back.as_ref().err(), count.as_ref().err()].into_iter().flatten() {
        if why == NO_ANSWER {
            return Err(MAYBE_ACTED.into());
        }
    }
    let unread = |why: &String| why == UNREADABLE;
    let grew = match count {
        Ok(count) => count - before,
        Err(why) if unread(&why) => return Err(why),
        Err(_) => return Ok(true),
    };
    match back {
        Err(why) if unread(&why) && grew < wanted => Err(why),
        back => Ok(took_all(text, wanted, &back.unwrap_or_default(), grew)),
    }
}

/// The default for what the object does not have; an app that does not answer
/// stays an error.
pub fn optional<T: Default>(r: Result<T, String>) -> Result<T, String> {
    match r {
        Err(why) if why != NO_ANSWER => Ok(T::default()),
        r => r,
    }
}

/// The toolkit's name, which only says how it counts a text: an app that
/// refuses it, in whatever words, counts as AT-SPI has it.
fn toolkit_name(r: Result<String, String>) -> Result<String, String> {
    match r {
        Err(why) if why == UNREADABLE => Err(why),
        r => optional(r),
    }
}

/// [`optional`] for where a text goes: the default only when the object says
/// that it lacks it. Qt then says UnknownProperty or UnknownInterface, GTK 4
/// InvalidArgs or UnknownMethod (the latter also for an object that is gone).
/// ATK's bridge (GTK 3, Firefox, Java) says UnknownProperty, and Failed only for
/// an object without the Text interface, which `insert` does not ask. A caret
/// that merely failed to come may be anywhere, so nothing is typed then.
fn known<T: Default>(r: Result<T, String>) -> Result<T, String> {
    match r {
        Err(why) if why.starts_with(LACKS) => Ok(T::default()),
        r => r,
    }
}

/// A word of an object, and why it is lost when it is. An app that does not
/// answer in time stays an error.
pub fn word(r: Result<String, String>) -> Result<(String, Option<String>), String> {
    match r {
        Ok(word) => Ok((word, None)),
        Err(why) if why == NO_ANSWER => Err(why),
        Err(why) => Ok((String::new(), Some(why))),
    }
}

/// Inserted text is read back this often, this long apart: an app may take a
/// moment to show it.
const READ_BACK: (u32, Duration) = (5, Duration::from_millis(50));

/// `answer`, unless the user stopped the agent while the app gave it: a slow
/// app must not be acted on after the stop.
fn unless_stopped<T>(stop: &StopFlag, answer: Result<T, String>) -> Result<T, String> {
    if stop.raised() { Err(STOPPED_BY_USER.into()) } else { answer }
}

/// Do the first action named in `preferred`. An element with none of them is
/// refused: the first action of an unknown element could do anything (delete,
/// expand, open a menu).
pub fn press(src: &mut dyn Source, o: &ObjRef, preferred: &[&str], stop: &StopFlag) -> Result<(), String> {
    let actions = unless_stopped(stop, src.actions(o))?;
    if actions.is_empty() {
        return Err("bad_command: the element has no action".into());
    }
    let index = preferred
        .iter()
        .find_map(|p| actions.iter().position(|a| a.to_lowercase() == *p))
        .ok_or("bad_command: the element has no press action (click, press, activate, toggle, jump or open)")?;
    if src.do_action(o, index as i32).map_err(act_error)? {
        Ok(())
    } else {
        Err("bad_command: the action was refused".into())
    }
}

/// Insert `text` at the caret (the end when there is none, the start of a field
/// that tells neither the caret nor its length) and read it back:
/// an error when the field did not take all of it. `has_text`: the object has
/// the Text interface ([`Listed`]). One without it is not asked for what it
/// lacks: ATK's bridge would answer that with a mere Failed.
pub fn insert(src: &mut dyn Source, o: &ObjRef, has_text: bool, text: &str, stop: &StopFlag) -> Result<(), String> {
    // An app that does not answer now gets nothing: a default in place of its
    // answer could put the text in the wrong place, or garbage after it.
    let (caret, before) = if has_text {
        let caret = unless_stopped(stop, known(src.caret(o).map(Some)))?;
        (caret, unless_stopped(stop, known(src.text_length(o).map(Some)))?)
    } else {
        (None, None)
    };
    let position = caret.filter(|c| *c >= 0).or(before).unwrap_or(0);
    let units = TextUnits::of(&unless_stopped(stop, toolkit_name(src.toolkit(o)))?);
    // The field may have become a password field since the tree was read:
    // nothing goes into one, and its text is never read back.
    let now = NodeInfo {
        role: unless_stopped(stop, src.role(o))?,
        role_name: unless_stopped(stop, src.role_name(o))?,
        ..Default::default()
    };
    if now.secure() {
        return Err(SECURE_FIELD_ELEMENT.into());
    }
    let taken = src.insert_text(o, position, text, units.length(text)).map_err(|why| {
        // (The Rust brain knows this one, and tries another way; for the Python
        // brain it ends the task.)
        if why.starts_with(LACKS) { "bad_command: element takes no text".into() } else { act_error(why) }
    });
    if !taken? {
        return Err("bad_command: the field refused the text".into());
    }
    // A field that does not tell its text can not be checked.
    let Some(before) = before else { return Ok(()) };
    let wanted = units.offsets(text);
    let mut unread = false;
    for _ in 0..READ_BACK.0 {
        let back = src.text_between(o, position, position.saturating_add(wanted));
        let count = src.text_length(o);
        match read_back(text, wanted, back, before, count) {
            Ok(true) => return Ok(()),
            Ok(false) => unread = false,
            Err(why) if why == UNREADABLE => unread = true, // the next answer may be fine
            Err(why) => return Err(why),
        }
        std::thread::sleep(READ_BACK.1);
    }
    Err(if unread { MAYBE_ACTED } else { TEXT_CUT }.into())
}

/// The D-Bus side of AT-SPI. The walk calls `text` only for nodes that are
/// not password text. A call that is not answered in time fails with
/// [`NO_ANSWER`].
pub trait Source {
    /// From now on no call begins once `within` is over or `stop` is raised
    /// (it fails with [`NO_ANSWER`] at once), and none waits much longer;
    /// None: no such bound any more.
    fn bound(&mut self, _within: Option<(Duration, StopFlag)>) {}
    /// Applications registered with the AT-SPI registry (their root objects).
    fn apps(&mut self) -> Result<Vec<ObjRef>, String>;
    /// Unix pid of the D-Bus connection that owns `bus`.
    fn pid(&mut self, bus: &str) -> Option<u32>;
    fn info(&mut self, obj: &ObjRef) -> Result<NodeInfo, String>;
    fn children(&mut self, obj: &ObjRef) -> Result<Vec<ObjRef>, String>;
    /// Text interface contents, at most `max` characters.
    fn text(&mut self, obj: &ObjRef, max: i32) -> Result<String, String>;
    /// Application name (the root accessible's Name), for `--private`.
    fn app_name(&mut self, app: &ObjRef) -> Option<String> {
        self.info(app).ok().map(|i| i.name)
    }
    /// The names of the element's actions, in order. For [`press`].
    fn actions(&mut self, obj: &ObjRef) -> Result<Vec<String>, String>;
    /// Action.DoAction: whether the app did it.
    fn do_action(&mut self, obj: &ObjRef, index: i32) -> Result<bool, String>;
    fn grab_focus(&mut self, obj: &ObjRef) -> Result<(), String>;
    /// The caret's offset; below 0 when there is none. This and the rest: for
    /// [`insert`].
    fn caret(&mut self, obj: &ObjRef) -> Result<i32, String>;
    fn text_length(&mut self, obj: &ObjRef) -> Result<i32, String>;
    /// The ToolkitName of the object's application.
    fn toolkit(&mut self, obj: &ObjRef) -> Result<String, String>;
    fn role(&mut self, obj: &ObjRef) -> Result<u32, String>;
    fn role_name(&mut self, obj: &ObjRef) -> Result<String, String>;
    /// EditableText.InsertText: whether the field took it.
    fn insert_text(&mut self, obj: &ObjRef, at: i32, text: &str, length: i32) -> Result<bool, String>;
    fn text_between(&mut self, obj: &ObjRef, from: i32, to: i32) -> Result<String, String>;
}

pub const MAX_NODES: usize = 3000;
pub const MAX_DEPTH: usize = 48;
pub const MAX_TEXT: i32 = 500;
/// How long one read of the app's elements may take.
pub const WALK_DEADLINE: Duration = Duration::from_secs(2);
/// Actions tried in order for `press #N`.
pub const PRESS_ACTIONS: [&str; 6] = ["click", "press", "activate", "toggle", "jump", "open"];

/// One listed element and the object it came from (for acting on it).
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub role: String,
    pub title: Option<String>,
    pub label: Option<String>,
    pub rect: [i64; 4],
    pub enabled: bool,
    /// It has the Text interface, so a caret and a length.
    pub has_text: bool,
    pub obj: ObjRef,
}

/// Screen extents to pixels of a frame that shows `region` at `frame` size.
pub fn to_frame(e: [i32; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = frame[0] as f64 / region[2];
    let sy = frame[1] as f64 / region[3];
    [
        ((e[0] as f64 - region[0]) * sx).round() as i64,
        ((e[1] as f64 - region[1]) * sy).round() as i64,
        (e[2] as f64 * sx).round() as i64,
        (e[3] as f64 * sy).round() as i64,
    ]
}

/// The bound target's application roots: only connections whose pid is the
/// target and whose process start time still matches.
pub fn target_apps(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
) -> Result<Vec<ObjRef>, String> {
    let mut out = Vec::new();
    for app in src.apps()? {
        if src.pid(&app.bus) == Some(target.pid) && probe.start_time(target.pid) == Some(target.start_time) {
            out.push(app);
        }
    }
    Ok(out)
}

/// When a walk must end, whatever is left of the tree.
pub struct Until<'a> {
    pub deadline: Duration,
    /// The time since the walk began; a test sets its own.
    pub elapsed: &'a dyn Fn() -> Duration,
    pub stop: &'a StopFlag,
}

/// What one walk read.
#[derive(Debug, Default)]
pub struct Read {
    pub roots: Vec<AxNode>,
    /// The objects behind every listable node.
    pub listed: Vec<Listed>,
    /// Elements were left out: past [`MAX_NODES`] or [`MAX_DEPTH`], or the app
    /// did not answer in time or not readably (`Accessibility::cut`).
    pub cut: bool,
    /// A window is not in it (`Accessibility::missed_window`).
    pub missed_window: bool,
}

struct Walk<'a> {
    src: &'a mut dyn Source,
    target: TargetBinding,
    probe: &'a dyn ProcessProbe,
    /// Every bus name met so far, and whether it is the target's.
    buses: HashMap<String, bool>,
    region: [f64; 4],
    frame: [u32; 2],
    nodes: usize,
    listed: Vec<Listed>,
    until: &'a Until<'a>,
    /// Nothing more is asked of the app: it did not answer, or time is up.
    over: bool,
    cut: bool,
    missed_window: bool,
    /// How many elements were left out since their words are not known.
    lost: u32,
}

impl Walk<'_> {
    /// Whether the walk ends here, with the rest of the tree left out.
    fn ends(&mut self) -> bool {
        self.over |= self.until.stop.raised() || (self.until.elapsed)() >= self.until.deadline;
        let ends = self.over || self.nodes >= MAX_NODES;
        self.cut |= ends;
        ends
    }

    /// The answer to one call. The first the app does not give in time ends the walk.
    fn answer<T>(&mut self, r: Result<T, String>) -> Option<T> {
        if r.as_ref().is_err_and(|why| why == NO_ANSWER) {
            self.over = true;
            self.cut = true;
        }
        r.ok()
    }

    /// A child can live on another connection (an embedded plug, a
    /// misbehaving toolkit): it is walked only when that connection's pid
    /// is the target too.
    fn owned_by_target(&mut self, bus: &str) -> bool {
        if let Some(ok) = self.buses.get(bus) {
            return *ok;
        }
        let ok = self.src.pid(bus) == Some(self.target.pid)
            && self.probe.start_time(self.target.pid) == Some(self.target.start_time);
        self.buses.insert(bus.to_string(), ok);
        ok
    }

    fn node(&mut self, obj: &ObjRef, depth: usize) -> Option<Accessible> {
        if depth > MAX_DEPTH {
            self.cut = true;
            return None;
        }
        if self.ends() {
            self.missed_window |= depth <= 1;
            return None;
        }
        self.nodes += 1;
        let info = self.src.info(obj);
        if info.as_ref().is_err_and(|why| why != GONE) {
            self.lost(depth == 1); // it may have been a window with a "Delete" in it
        }
        let info = self.answer(info)?;
        // The application root has no SHOWING state; below it, hidden
        // subtrees (other tabs, closed menus) are skipped.
        if depth > 0 && !has_state(&info.states, state::SHOWING) {
            return None;
        }
        let secure = info.secure();
        let rect = info
            .extents
            .map(|e| to_frame(e, self.region, self.frame))
            .unwrap_or([0, 0, 0, 0]);
        let role_name = if secure {
            "password text".to_string()
        } else {
            info.role_name.clone()
        };
        let (norm, _) = role(&role_name);
        // (An "alert" in a page is no window, but a part of what is around it.)
        let window = norm == "window" || (depth == 1 && is_dialog(&role_name));
        // The brain checks the words of an element ("Delete") and of the dialog
        // around it before a press. One whose words are lost is left out with
        // all that is in it, not listed as if it had none. A mere container
        // whose app plainly refuses its name counts as nameless. Not the whole
        // read fails: one bad answer would take every element away.
        let dialog = is_dialog(&role_name);
        let judged = window || dialog || listed_role(norm);
        let mut lost = [&info.name_lost, &info.description_lost].into_iter().flatten();
        if depth > 0 && !secure && lost.any(|why| judged || why == UNREADABLE) {
            self.lost(window || dialog || depth == 1);
            return None;
        }
        // Password text: no Text call, no children, never listed.
        let has_text = !secure && matches!(norm, "field" | "terminal") && info.has("Text");
        let text = if has_text {
            let text = self.src.text(obj, MAX_TEXT);
            self.answer(text)
        } else {
            None
        };
        let enabled = has_state(&info.states, state::ENABLED) || has_state(&info.states, state::SENSITIVE);
        let mut a = Accessible {
            window: window.then(|| window_id(obj)),
            role_name,
            name: info.name.clone(),
            description: info.description.clone(),
            unread: has_text && text.is_none(),
            text,
            enabled,
            rect,
            children: Vec::new(),
        };
        if secure {
            return Some(a);
        }
        let before = (self.listed.len(), self.lost);
        self.listed.push(Listed {
            role: norm.to_string(),
            title: some(&a.name),
            label: some(&a.description),
            rect,
            enabled,
            has_text: info.has("Text"),
            obj: obj.clone(),
        });
        // The windows of the application that the walk does not come to.
        let missed = depth == 0;
        if self.ends() {
            self.missed_window |= missed;
            return Some(a);
        }
        let children = self.src.children(obj);
        self.cut |= children.is_err();
        self.missed_window |= missed && children.is_err();
        for child in self.answer(children).unwrap_or_default() {
            if self.ends() {
                self.missed_window |= missed;
                break;
            }
            if child.bus != obj.bus && !self.owned_by_target(&child.bus) {
                continue;
            }
            if let Some(c) = self.node(&child, depth + 1) {
                a.children.push(c);
            }
        }
        if dialog && self.lost > before.1 {
            // What it lost may be the sentence that says what its "OK" does.
            self.listed.truncate(before.0);
            self.lost(true);
            return None;
        }
        Some(a)
    }

    /// Something was left out since its words are not known.
    fn lost(&mut self, window: bool) {
        self.cut = true;
        self.lost += 1;
        self.missed_window |= window;
    }
}

/// Walk the target's applications into nodes (rects in frame pixels). An error
/// when the user stopped it, or the app gave nothing at all in time: that is
/// not an app without elements.
pub fn read_tree(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
    region: [f64; 4],
    frame: [u32; 2],
    until: &Until,
) -> Result<Read, String> {
    if until.stop.raised() {
        return Err(STOPPED_BY_USER.into());
    }
    src.bound(Some((until.deadline, until.stop.clone())));
    let read = walk(src, target, probe, region, frame, until);
    src.bound(None);
    if until.stop.raised() {
        return Err(STOPPED_BY_USER.into());
    }
    read
}

fn walk(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
    region: [f64; 4],
    frame: [u32; 2],
    until: &Until,
) -> Result<Read, String> {
    let apps = target_apps(src, target, probe)?;
    let buses = apps.iter().map(|a| (a.bus.clone(), true)).collect();
    let mut w = Walk {
        src,
        target,
        probe,
        buses,
        region,
        frame,
        nodes: 0,
        listed: Vec::new(),
        until,
        over: false,
        cut: false,
        missed_window: false,
        lost: 0,
    };
    let mut roots = Vec::new();
    for app in &apps {
        if let Some(a) = w.node(app, 0) {
            roots.push(to_ax(&a, target));
        }
    }
    // Also when the time ran out before the target's applications were known.
    w.ends();
    // Nothing but the application itself: that is no app without elements.
    if w.cut && w.listed.len() <= roots.len() {
        return Err(if w.over { NO_TREE } else { UNREADABLE }.into());
    }
    Ok(Read {
        roots,
        listed: w.listed,
        cut: w.cut,
        missed_window: w.missed_window,
    })
}

/// The listed object an element of the table refers to: same role, title, label
/// and rect as the last walk saw, and enabled or not as it was. Another window
/// of the app can have its like at the same place, disabled behind a dialog.
/// (The table has no id here: AT-SPI's walk reads none.)
pub fn find<'a>(listed: &'a [Listed], el: &AxElement) -> Option<&'a Listed> {
    listed.iter().find(|l| {
        l.role == el.role
            && (&l.title, &l.label) == (&el.title, &el.label)
            && l.rect == [el.x, el.y, el.w, el.h]
            && l.enabled == (el.enabled != Some(false))
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use skynet_client_core::privacy::element_table;
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::rc::Rc;

    #[test]
    fn a_terminal_is_not_a_text_field() {
        // The brain treats "field" as a text field that keeps focus; Return
        // in a terminal runs a command, so it gets its own role.
        assert_eq!(role("terminal"), ("terminal", false));
        assert_eq!(role("entry"), ("field", false));
    }

    #[test]
    fn protected_text_is_never_listed() {
        let app = TargetBinding { pid: 3, start_time: 4 };
        let acc = |role: &str, name: &str, rect| Accessible {
            role_name: role.into(),
            name: name.into(),
            enabled: true,
            rect,
            ..Default::default()
        };
        let mut pw = acc("password text", "Password", [0, 30, 100, 20]);
        pw.text = Some("secret".into());
        let mut win = acc("frame", "Login", [0, 0, 300, 200]);
        win.children = vec![
            acc("entry", "User", [0, 0, 100, 20]),
            pw,
            acc("push button", "Log in", [0, 60, 80, 20]),
        ];
        let node = to_ax(&win, app);
        assert!(node.children[1].secure && node.children[1].value.is_none());
        let (table, _) = element_table(&[node], app, [300, 200]);
        let names: Vec<_> = table.iter().map(|e| e.title.clone().unwrap()).collect();
        assert_eq!(names, ["User", "Log in"]);
        assert_eq!(role("spin button"), ("slider", false));
        assert_eq!(role("unknown thing"), ("group", false));
    }

    #[test]
    fn a_dialog_is_told_from_an_ordinary_window() {
        let app = TargetBinding { pid: 3, start_time: 4 };
        for (role_name, dialog) in [("dialog", true), ("alert", true), ("file chooser", true), ("frame", false), ("panel", false)] {
            assert_eq!(to_ax(&Accessible { role_name: role_name.into(), ..Default::default() }, app).dialog, dialog, "{role_name}");
        }
        let at = |path: &str| window_id(&ObjRef { bus: ":1.2".into(), path: path.into() });
        assert_eq!(at("/a/1"), at("/a/1"));
        assert_ne!(at("/a/1"), at("/a/2"));
    }

    /// A scripted AT-SPI bus: two applications, one of them the target.
    #[derive(Default)]
    pub struct FakeBus {
        pub pids: HashMap<String, u32>,
        pub nodes: HashMap<ObjRef, (NodeInfo, Vec<ObjRef>, Option<String>)>,
        pub text_reads: Vec<ObjRef>,
        pub info_reads: Vec<ObjRef>,
        pub acted: Vec<(String, ObjRef)>,
        /// The app answers these objects never, and the walk's clock.
        pub hung: Vec<ObjRef>,
        pub clock: Rc<Cell<Duration>>,
        /// What one answer takes.
        pub slow: Duration,
        /// How many calls the app got (`info`, `children` and `text`).
        pub calls: usize,
        /// Raised at that call, as a person who presses Esc twice meanwhile.
        pub stop_at: Option<(usize, StopFlag)>,
        /// The answer to that call cannot be read.
        pub garbled_at: Option<usize>,
        /// Nor those from that call on.
        pub garbled_from: Option<usize>,
        /// InsertText fails with this.
        pub takes_no_text: Option<String>,
    }

    pub fn obj(bus: &str, path: &str) -> ObjRef {
        ObjRef {
            bus: bus.into(),
            path: path.into(),
        }
    }

    pub fn showing() -> Vec<u32> {
        vec![
            (1 << state::ENABLED) | (1 << state::SENSITIVE) | (1 << state::SHOWING) | (1 << state::VISIBLE),
            0,
        ]
    }

    impl FakeBus {
        /// One call to the app: its time passes, and a hung object costs a timeout.
        fn call(&mut self, o: &ObjRef) -> Result<(), String> {
            self.calls += 1;
            if let Some((at, stop)) = &self.stop_at
                && *at == self.calls
            {
                stop.raise();
            }
            let hung = self.hung.contains(o);
            let took = if hung { Duration::from_secs(1) } else { self.slow };
            self.clock.set(self.clock.get() + took);
            if self.garbled_at == Some(self.calls) || self.garbled_from.is_some_and(|from| self.calls >= from) {
                return Err(UNREADABLE.into());
            }
            if hung { Err(NO_ANSWER.into()) } else { Ok(()) }
        }

        #[allow(clippy::too_many_arguments)]
        pub fn add(
            &mut self,
            o: ObjRef,
            role_name: &str,
            role: u32,
            name: &str,
            ext: [i32; 4],
            kids: Vec<ObjRef>,
            text: Option<&str>,
        ) {
            let mut interfaces = vec![
                "org.a11y.atspi.Accessible".to_string(),
                "org.a11y.atspi.Component".to_string(),
            ];
            if text.is_some() {
                interfaces.push("org.a11y.atspi.Text".into());
                interfaces.push("org.a11y.atspi.EditableText".into());
            }
            let info = NodeInfo {
                role,
                role_name: role_name.into(),
                name: name.into(),
                description: String::new(),
                name_lost: None,
                description_lost: None,
                states: if role_name == "application" {
                    vec![0, 0]
                } else {
                    showing()
                },
                interfaces,
                extents: Some(ext),
            };
            self.nodes.insert(o, (info, kids, text.map(str::to_string)));
        }

        /// Target app `:1.5` (pid 10): window > [Name entry, password, Go button, hidden panel > secret button,
        /// a plug embedded from the other app, a plug on the target's second connection `:1.7`].
        /// Other app `:1.9` (pid 20): one button.
        pub fn fixture() -> FakeBus {
            let mut b = FakeBus::default();
            b.pids.insert(":1.5".into(), 10);
            b.pids.insert(":1.7".into(), 10);
            b.pids.insert(":1.9".into(), 20);
            let root = "/org/a11y/atspi/accessible/root";
            b.add(
                obj(":1.5", root),
                "application",
                75,
                "gtk_fixture",
                [0, 0, 0, 0],
                vec![obj(":1.5", "/w")],
                None,
            );
            b.add(
                obj(":1.5", "/w"),
                "frame",
                23,
                "SkyNet Fixture",
                [100, 100, 400, 300],
                vec![
                    obj(":1.5", "/name"),
                    obj(":1.5", "/pw"),
                    obj(":1.5", "/go"),
                    obj(":1.5", "/hidden"),
                    obj(":1.9", "/b"),
                    obj(":1.7", "/plug"),
                ],
                None,
            );
            b.add(
                obj(":1.7", "/plug"),
                "push button",
                43,
                "Plug",
                [110, 210, 80, 30],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/name"),
                "text",
                61,
                "Name",
                [110, 110, 200, 24],
                vec![],
                Some("Ada"),
            );
            b.add(
                obj(":1.5", "/pw"),
                "password text",
                ROLE_PASSWORD_TEXT,
                "Password",
                [110, 140, 200, 24],
                vec![obj(":1.5", "/pw/inner")],
                Some("hunter2"),
            );
            b.add(
                obj(":1.5", "/pw/inner"),
                "label",
                29,
                "inner",
                [110, 140, 10, 10],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/go"),
                "push button",
                43,
                "Go",
                [110, 170, 80, 30],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/hidden"),
                "panel",
                39,
                "Hidden",
                [0, 0, 10, 10],
                vec![obj(":1.5", "/secret")],
                None,
            );
            b.nodes.get_mut(&obj(":1.5", "/hidden")).unwrap().0.states = vec![1 << state::ENABLED, 0];
            b.add(
                obj(":1.5", "/secret"),
                "push button",
                43,
                "Secret",
                [0, 0, 10, 10],
                vec![],
                None,
            );
            b.add(
                obj(":1.9", root),
                "application",
                75,
                "other",
                [0, 0, 0, 0],
                vec![obj(":1.9", "/b")],
                None,
            );
            b.add(
                obj(":1.9", "/b"),
                "push button",
                43,
                "Other app",
                [0, 0, 50, 20],
                vec![],
                None,
            );
            b
        }
    }

    impl Source for FakeBus {
        fn apps(&mut self) -> Result<Vec<ObjRef>, String> {
            let root = "/org/a11y/atspi/accessible/root";
            let mut apps: Vec<ObjRef> = self
                .pids
                .keys()
                .map(|b| obj(b, root))
                .filter(|o| self.nodes.contains_key(o))
                .collect();
            apps.sort_by(|a, b| a.bus.cmp(&b.bus));
            Ok(apps)
        }
        fn pid(&mut self, bus: &str) -> Option<u32> {
            self.pids.get(bus).copied()
        }
        fn info(&mut self, o: &ObjRef) -> Result<NodeInfo, String> {
            self.info_reads.push(o.clone());
            self.call(o)?;
            self.nodes.get(o).map(|n| n.0.clone()).ok_or(GONE.into())
        }
        fn children(&mut self, o: &ObjRef) -> Result<Vec<ObjRef>, String> {
            self.call(o)?;
            self.nodes.get(o).map(|n| n.1.clone()).ok_or(GONE.into())
        }
        fn text(&mut self, o: &ObjRef, _max: i32) -> Result<String, String> {
            self.text_reads.push(o.clone());
            self.call(o)?;
            self.nodes.get(o).and_then(|n| n.2.clone()).ok_or("no text".into())
        }
        fn actions(&mut self, o: &ObjRef) -> Result<Vec<String>, String> {
            self.call(o)?;
            Ok(vec!["Delete".into(), "Click".into()])
        }
        fn do_action(&mut self, o: &ObjRef, index: i32) -> Result<bool, String> {
            self.call(o)?;
            assert_eq!(index, 1, "never an action that is not a press");
            self.acted.push(("press".into(), o.clone()));
            Ok(true)
        }
        fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
            self.acted.push(("focus".into(), o.clone()));
            Ok(())
        }
        fn caret(&mut self, o: &ObjRef) -> Result<i32, String> {
            self.call(o)?;
            Ok(-1)
        }
        fn text_length(&mut self, o: &ObjRef) -> Result<i32, String> {
            self.text(o, 0).map(|t| t.chars().count() as i32)
        }
        fn toolkit(&mut self, o: &ObjRef) -> Result<String, String> {
            self.call(o)?;
            Ok("gtk".into())
        }
        fn role(&mut self, o: &ObjRef) -> Result<u32, String> {
            self.info(o).map(|i| i.role)
        }
        fn role_name(&mut self, o: &ObjRef) -> Result<String, String> {
            self.info(o).map(|i| i.role_name)
        }
        fn insert_text(&mut self, o: &ObjRef, at: i32, text: &str, length: i32) -> Result<bool, String> {
            self.call(o)?;
            if let Some(why) = &self.takes_no_text {
                return Err(why.clone());
            }
            assert_eq!(length as usize, text.len());
            let field = self.nodes.get_mut(o).unwrap().2.as_mut().unwrap();
            assert_eq!(at as usize, field.chars().count(), "at the end: there is no caret");
            field.push_str(text);
            self.acted.push((format!("insert {text}"), o.clone()));
            Ok(true)
        }
        fn text_between(&mut self, o: &ObjRef, from: i32, to: i32) -> Result<String, String> {
            let text = self.text(o, 0)?;
            Ok(text.chars().skip(from as usize).take((to - from) as usize).collect())
        }
    }

    pub struct Alive(pub HashMap<u32, u64>);
    impl ProcessProbe for Alive {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.0.get(&pid).copied()
        }
    }

    #[test]
    fn walks_only_the_target_and_never_reads_password_text() {
        let mut bus = FakeBus::fixture();
        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7), (20, 9)]));
        // Frame shows global [100,100,400,300] at 800x600 (scale 2).
        let all = read(&mut bus, target, &probe, [100.0, 100.0, 400.0, 300.0], [800, 600]).unwrap();
        let (roots, listed) = (all.roots, all.listed);
        assert!(!all.cut, "all of it was read");
        assert!(
            bus.info_reads.iter().all(|o| o.bus != ":1.9"),
            "the other app's objects are never read, even embedded"
        );
        assert!(
            bus.info_reads.contains(&obj(":1.7", "/plug")),
            "the target's own second connection is read"
        );
        assert_eq!(
            bus.text_reads,
            vec![obj(":1.5", "/name")],
            "password text is never read"
        );
        assert!(
            !bus.info_reads.contains(&obj(":1.5", "/pw/inner")),
            "nothing under a password field is walked"
        );
        assert!(
            !bus.info_reads.contains(&obj(":1.5", "/secret")),
            "hidden subtrees are skipped"
        );
        let (table, _) = skynet_client_core::privacy::element_table(&roots, target, [800, 600]);
        let rows: Vec<_> = table
            .iter()
            .map(|e| {
                (
                    e.role.as_str(),
                    e.title.clone().unwrap(),
                    e.value.clone(),
                    [e.x, e.y, e.w, e.h],
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                ("field", "Name".to_string(), Some("Ada".to_string()), [20, 20, 400, 48]),
                ("button", "Go".to_string(), None, [20, 140, 160, 60]),
                ("button", "Plug".to_string(), None, [20, 220, 160, 60]),
            ]
        );
        let go = table.iter().find(|e| e.title.as_deref() == Some("Go")).unwrap();
        assert_eq!(find(&listed, go).unwrap().obj, obj(":1.5", "/go"));
        let password = AxElement { role: "field".into(), title: Some("Password".into()), x: 20, y: 80, w: 400, h: 48, ..go.clone() };
        assert!(find(&listed, &password).is_none());
        let disabled = AxElement { enabled: Some(false), ..go.clone() };
        assert!(find(&listed, &disabled).is_none(), "not the one that was meant");

        // A reused pid (other start time) reads nothing at all.
        let mut bus = FakeBus::fixture();
        let reused = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let all = read(&mut bus, reused, &probe, [0.0, 0.0, 10.0, 10.0], [10, 10]).unwrap();
        assert!(all.roots.is_empty() && all.listed.is_empty() && bus.info_reads.is_empty());
    }

    /// [`read_tree`] on the fake bus's clock.
    fn read(
        bus: &mut FakeBus,
        target: TargetBinding,
        probe: &dyn ProcessProbe,
        region: [f64; 4],
        frame: [u32; 2],
    ) -> Result<Read, String> {
        let (clock, began) = (bus.clock.clone(), bus.clock.get());
        let stop = bus.stop_at.as_ref().map(|(_, s)| s.clone()).unwrap_or_default();
        let until = Until {
            deadline: WALK_DEADLINE,
            elapsed: &|| clock.get() - began,
            stop: &stop,
        };
        read_tree(bus, target, probe, region, frame, &until)
    }

    const TARGET: TargetBinding = TargetBinding { pid: 10, start_time: 7 };

    /// The fixture window with 500 more buttons after its own elements.
    fn big() -> (FakeBus, Alive) {
        let mut bus = FakeBus::fixture();
        for i in 0..500 {
            let o = obj(":1.5", &format!("/b{i}"));
            bus.add(o.clone(), "push button", 43, &format!("B{i}"), [0, i, 9, 1], vec![], None);
            bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap().1.push(o);
        }
        (bus, Alive(HashMap::from([(10, 7)])))
    }

    fn read_all(bus: &mut FakeBus, probe: &Alive) -> Result<Read, String> {
        read(bus, TARGET, probe, [0.0, 0.0, 800.0, 600.0], [800, 600])
    }

    #[test]
    fn a_slow_app_gives_what_it_answered_within_the_deadline() {
        let (mut bus, probe) = big();
        bus.slow = Duration::from_millis(100);
        let got = read_all(&mut bus, &probe).unwrap();
        assert!(got.cut, "the table says there is more");
        assert!(got.listed.iter().any(|l| l.title.as_deref() == Some("Go")));
        let took = bus.clock.get();
        assert!(
            took >= WALK_DEADLINE && took <= WALK_DEADLINE + bus.slow,
            "one call past the deadline at most: {took:?}"
        );
        // An app that answers is read to its end.
        let (mut bus, probe) = big();
        bus.slow = Duration::from_micros(100);
        let got = read_all(&mut bus, &probe).unwrap();
        assert!(!got.cut && got.listed.len() > 500);
    }

    #[test]
    fn the_first_call_an_app_does_not_answer_ends_the_walk() {
        // The app hangs in the middle: each sibling left would cost a timeout.
        let (mut bus, probe) = big();
        bus.hung = (0..500).map(|i| obj(":1.5", &format!("/b{i}"))).collect();
        let got = read_all(&mut bus, &probe).unwrap();
        assert!(got.cut);
        assert_eq!(bus.clock.get(), Duration::from_secs(1), "one timeout, not 500");
        assert!(got.listed.iter().any(|l| l.title.as_deref() == Some("Go")), "what was read is kept");

        // Nothing but the empty root: the read failed, the app is not empty.
        for hung in ["/org/a11y/atspi/accessible/root", "/w"] {
            let (mut bus, probe) = big();
            bus.hung = vec![obj(":1.5", hung)];
            assert_eq!(read_all(&mut bus, &probe).unwrap_err(), NO_TREE, "{hung}");
            assert_eq!(bus.clock.get(), Duration::from_secs(1));
        }
    }

    #[test]
    fn a_field_whose_text_did_not_come_says_so() {
        let (mut bus, probe) = big();
        bus.nodes.get_mut(&obj(":1.5", "/name")).unwrap().2 = None;
        let got = read_all(&mut bus, &probe).unwrap();
        let (table, _) = element_table(&got.roots, TARGET, [800, 600]);
        let name = table.iter().find(|e| e.title.as_deref() == Some("Name")).unwrap();
        assert_eq!((name.value.as_ref(), name.unread), (None, Some(true)));
    }

    #[test]
    fn an_object_that_is_gone_does_not_end_the_walk() {
        let (mut bus, probe) = big();
        bus.nodes.remove(&obj(":1.5", "/name"));
        let got = read_all(&mut bus, &probe).unwrap();
        assert!(!got.cut && got.listed.len() > 500);
    }

    #[test]
    fn a_tree_past_the_limits_is_cut() {
        let (mut bus, probe) = big();
        for i in 0..MAX_NODES {
            let o = obj(":1.5", &format!("/c{i}"));
            bus.add(o.clone(), "push button", 43, "C", [0, 0, 9, 9], vec![], None);
            bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap().1.push(o);
        }
        assert!(read_all(&mut bus, &probe).unwrap().cut);
        // A window that is its own child: the depth ends it.
        let (mut bus, probe) = big();
        bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap().1 = vec![obj(":1.5", "/w")];
        assert!(read_all(&mut bus, &probe).unwrap().cut);
    }

    #[test]
    fn a_stop_ends_the_walk_at_once() {
        let (mut bus, probe) = big();
        bus.stop_at = Some((10, StopFlag::default()));
        assert_eq!(read_all(&mut bus, &probe).unwrap_err(), STOPPED_BY_USER);
        assert_eq!(bus.calls, 10, "nothing is asked after the stop");
        // Raised before: the app is not asked at all.
        assert_eq!(read_all(&mut bus, &probe).unwrap_err(), STOPPED_BY_USER);
        assert_eq!(bus.calls, 10);
    }

    #[test]
    fn inserted_text_is_measured_as_the_toolkit_counts() {
        let text = "Ádá € 😀";
        assert_eq!(text.chars().count(), 7);
        let gtk = TextUnits::of("gtk");
        assert_eq!((gtk.length(text), gtk.offsets(text)), (14, 7), "bytes, and characters for offsets");
        let qt = TextUnits::of("Qt");
        assert_eq!((qt.length(text), qt.offsets(text)), (8, 8), "UTF-16 units");
        assert_eq!(TextUnits::of(""), TextUnits::Bytes, "AT-SPI's definition unless known otherwise");
        for units in [gtk, qt] {
            assert_eq!((units.length("Ada"), units.length("")), (3, 0));
        }
    }

    #[test]
    fn a_stop_while_the_app_still_answers_keeps_the_action_from_happening() {
        let (go, name) = (obj(":1.5", "/go"), obj(":1.5", "/name"));
        // What is asked before the action itself: the actions; the caret, the
        // length, the toolkit and the two roles.
        for (at, stopped) in [(1, true), (2, false)] {
            let mut bus = FakeBus::fixture();
            let stop = StopFlag::default();
            bus.stop_at = Some((at, stop.clone()));
            let pressed = press(&mut bus, &go, &PRESS_ACTIONS, &stop);
            assert_eq!(pressed, if stopped { Err(STOPPED_BY_USER.into()) } else { Ok(()) });
            assert_eq!(bus.acted.is_empty(), stopped, "stopped during call {at}");
        }
        for at in 1..=6 {
            let mut bus = FakeBus::fixture();
            let stop = StopFlag::default();
            bus.stop_at = Some((at, stop.clone()));
            let inserted = insert(&mut bus, &name, true, "Łucja", &stop);
            if at <= 5 {
                assert_eq!(inserted, Err(STOPPED_BY_USER.into()), "stopped during call {at}");
                assert_eq!((bus.acted.len(), bus.calls), (0, at), "and nothing more is asked");
            } else {
                assert_eq!(inserted, Ok(()), "the text was on its way already");
            }
        }
    }

    /// The caret, the length, the toolkit and the two roles: a default in
    /// place of one would put the text elsewhere, or garbage after it, or
    /// miss a password field.
    #[test]
    fn nothing_is_typed_after_an_answer_that_cannot_be_read() {
        for at in 1..=5 {
            let mut bus = FakeBus::fixture();
            bus.garbled_at = Some(at);
            let inserted = insert(&mut bus, &obj(":1.5", "/name"), true, "x", &StopFlag::default());
            assert_eq!(inserted, Err(UNREADABLE.into()), "call {at}");
            assert!(bus.acted.is_empty(), "call {at}");
        }
        assert_eq!(act_error(UNREADABLE.into()), MAYBE_ACTED, "the action itself may have happened");
    }

    /// The text is in: what cannot be read then is asked for again, and only
    /// when no answer ever can be is it left open whether it is.
    #[test]
    fn an_unreadable_answer_after_the_text_went_in_is_asked_for_again() {
        let name = obj(":1.5", "/name");
        let type_x = |change: &dyn Fn(&mut FakeBus)| {
            let mut bus = FakeBus::fixture();
            change(&mut bus);
            let typed = insert(&mut bus, &name, true, "x", &StopFlag::default());
            assert_eq!(bus.acted.len(), 1, "it goes in once");
            (typed, bus.calls)
        };
        // Five questions, the text itself, then its place and the length.
        assert_eq!(type_x(&|_| ()), (Ok(()), 8));
        assert_eq!(type_x(&|b| b.garbled_at = Some(7)), (Ok(()), 8), "the length proves it");
        assert_eq!(type_x(&|b| b.garbled_at = Some(8)), (Ok(()), 10), "asked for once more");
        let (typed, calls) = type_x(&|b| b.garbled_from = Some(7));
        assert_eq!((typed, calls), (Err(MAYBE_ACTED.into()), 6 + 2 * READ_BACK.0 as usize));
    }

    #[test]
    fn an_app_that_has_no_way_to_insert_text_says_so_to_the_brain() {
        for (why, said) in [
            (format!("{LACKS}org.freedesktop.DBus.Error.UnknownMethod: x"), "bad_command: element takes no text"),
            ("at-spi: org.freedesktop.DBus.Error.Failed: x".into(), MAYBE_ACTED),
            (GONE.into(), GONE),
        ] {
            let mut bus = FakeBus::fixture();
            bus.takes_no_text = Some(why);
            let typed = insert(&mut bus, &obj(":1.5", "/name"), true, "x", &StopFlag::default());
            assert_eq!(typed, Err(said.into()));
        }
    }

    #[test]
    fn nothing_is_typed_into_a_password_field_or_an_app_that_hangs() {
        let mut bus = FakeBus::fixture();
        let stop = StopFlag::default();
        let e = insert(&mut bus, &obj(":1.5", "/pw"), true, "x", &stop).unwrap_err();
        assert_eq!(e, SECURE_FIELD_ELEMENT);
        bus.hung = vec![obj(":1.5", "/name")];
        let e = insert(&mut bus, &obj(":1.5", "/name"), true, "x", &stop).unwrap_err();
        assert_eq!(e, NO_ANSWER, "not one that may have acted");
        assert!(bus.acted.is_empty());
    }

    /// Whichever answer cannot be read, no element is listed without its name,
    /// and whoever reads the list knows that something is missing in it.
    #[test]
    fn an_element_whose_name_cannot_be_read_is_left_out_and_not_nameless() {
        let alive = Alive(HashMap::from([(10, 7)]));
        let titles = |garbled_at| {
            let mut bus = FakeBus::fixture();
            bus.garbled_at = garbled_at;
            let read = read(&mut bus, TARGET, &alive, [100.0, 100.0, 400.0, 300.0], [400, 300]);
            (read.map(|r| (r.listed.iter().map(|l| l.title.clone()).collect::<Vec<_>>(), r.cut)), bus.calls)
        };
        let (whole, calls) = titles(None);
        let (whole, cut) = whole.unwrap();
        assert!(!cut && whole.contains(&Some("Go".into())), "{whole:?}");
        let (mut left_out, mut failed) = (0, 0);
        for at in 1..=calls {
            match titles(Some(at)).0 {
                // The application or its only window: nothing is left to list.
                Err(why) => {
                    assert_eq!(why, UNREADABLE, "call {at}");
                    failed += 1;
                }
                Ok((some, cut)) => {
                    assert!(some.iter().all(Option::is_some), "call {at}: {some:?}");
                    assert!(cut || some == whole, "call {at}: {some:?}");
                    left_out += usize::from(some.len() < whole.len());
                }
            }
        }
        assert!(left_out >= 3 && failed >= 2, "{left_out} {failed}");
        assert_eq!(word(Ok(String::new())), Ok((String::new(), None)));
        assert_eq!(word(Err("no".into())), Ok((String::new(), Some("no".into()))));
        assert_eq!(word(Err(NO_ANSWER.into())), Err(NO_ANSWER.into()), "it ends the walk");
    }

    #[test]
    fn what_is_in_a_container_without_a_name_stays_and_in_such_a_dialog_goes() {
        let (no, unread) = ("at-spi: org.freedesktop.DBus.Error.Failed: x", UNREADABLE);
        // The role of the parent of an OK button beside the window's own
        // elements, and why its name and its description are lost.
        for (role_name, name_lost, description_lost, stays, missed) in [
            ("panel", None, None, true, false),
            ("panel", Some(no), None, true, false),
            ("panel", None, Some(no), true, false),
            ("panel", Some(unread), None, false, false),
            ("panel", None, Some(unread), false, false),
            ("push button", Some(no), None, false, false),
            ("push button", None, Some(no), false, false),
            ("dialog", None, None, true, false),
            ("dialog", Some(no), None, false, true),
            ("dialog", Some(unread), None, false, true),
            // Inside the window: no window of its own, but the words around OK.
            ("alert", None, None, true, false),
            ("alert", Some(no), None, false, true),
        ] {
            let mut bus = FakeBus::fixture();
            bus.add(obj(":1.5", "/ok"), "push button", 43, "OK", [120, 220, 30, 20], vec![], None);
            bus.add(obj(":1.5", "/around"), role_name, 0, "", [110, 200, 90, 60], vec![obj(":1.5", "/ok")], None);
            let around = &mut bus.nodes.get_mut(&obj(":1.5", "/around")).unwrap().0;
            (around.name_lost, around.description_lost) = (name_lost.map(String::from), description_lost.map(String::from));
            // A dialog is a window of the application, beside the other.
            let parent = if role_name == "dialog" { obj(":1.5", "/org/a11y/atspi/accessible/root") } else { obj(":1.5", "/w") };
            bus.nodes.get_mut(&parent).unwrap().1.push(obj(":1.5", "/around"));
            let alive = Alive(HashMap::from([(10, 7)]));
            let read = read(&mut bus, TARGET, &alive, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
            let has = |name: &str| read.listed.iter().any(|l| l.title.as_deref() == Some(name));
            let case = format!("{role_name} {name_lost:?} {description_lost:?}");
            assert!(has("Go"), "{case}");
            assert_eq!((has("OK"), read.cut, read.missed_window), (stays, !stays, missed), "{case}");
        }
        // Nothing at all came about a window.
        let mut bus = FakeBus::fixture();
        bus.garbled_at = Some(3);
        bus.nodes.get_mut(&obj(":1.5", "/org/a11y/atspi/accessible/root")).unwrap().1.push(obj(":1.5", "/go"));
        let alive = Alive(HashMap::from([(10, 7)]));
        let read = read(&mut bus, TARGET, &alive, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
        assert!(read.cut && read.missed_window);
    }

    /// "Delete all files?" above an OK: a dialog that lost a sentence is left out.
    #[test]
    fn a_dialog_goes_with_the_words_that_are_lost_in_it() {
        for (lost, stays) in [(None, true), (Some("at-spi: org.freedesktop.DBus.Error.Failed: x"), false), (Some(UNREADABLE), false)] {
            let mut bus = FakeBus::fixture();
            bus.add(obj(":1.5", "/ok"), "push button", 43, "OK", [120, 220, 30, 20], vec![], None);
            bus.add(obj(":1.5", "/says"), "label", 29, "Delete all files?", [120, 205, 60, 10], vec![], None);
            let inside = vec![obj(":1.5", "/ok"), obj(":1.5", "/says")];
            bus.add(obj(":1.5", "/ask"), "dialog", 16, "Confirm", [110, 200, 90, 60], inside, None);
            bus.nodes.get_mut(&obj(":1.5", "/org/a11y/atspi/accessible/root")).unwrap().1.push(obj(":1.5", "/ask"));
            bus.nodes.get_mut(&obj(":1.5", "/says")).unwrap().0.name_lost = lost.map(String::from);
            let alive = Alive(HashMap::from([(10, 7)]));
            let read = read(&mut bus, TARGET, &alive, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
            let has = |name: &str| read.listed.iter().any(|l| l.title.as_deref() == Some(name));
            assert!(has("Go"), "the other window stays");
            assert_eq!((has("OK"), has("Confirm"), read.missed_window), (stays, stays, !stays), "{lost:?}");
        }
    }

    /// The walk ended in the first window: the second was not looked at.
    #[test]
    fn a_window_the_walk_did_not_come_to_is_missed() {
        let mut bus = FakeBus::fixture();
        bus.add(obj(":1.5", "/ask"), "dialog", 16, "Delete?", [110, 200, 90, 60], vec![], None);
        bus.nodes.get_mut(&obj(":1.5", "/org/a11y/atspi/accessible/root")).unwrap().1.push(obj(":1.5", "/ask"));
        let alive = Alive(HashMap::from([(10, 7)]));
        let mut look = |hung: Vec<ObjRef>| {
            bus.hung = hung;
            let read = read(&mut bus, TARGET, &alive, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
            (read.cut, read.missed_window)
        };
        assert_eq!(look(vec![]), (false, false));
        assert_eq!(look(vec![obj(":1.5", "/name")]), (true, true));
    }

    #[test]
    fn text_that_is_missing_from_the_field_is_noticed() {
        assert!(took_all("Ádá €", 5, "Ádá € and more", 5));
        assert!(!took_all("Ádá €", 5, "Ádá", 3), "the end was lost");
        assert!(!took_all("Ádá €", 5, "", 0));
        assert!(!took_all("12345", 5, "12345", 0), "that text was there before");
        let none = || Err("no such range".to_string());
        assert_eq!(read_back("Ádá", 3, none(), 4, Ok(7)), Ok(true), "the length tells");
        assert_eq!(read_back("Ádá", 3, none(), 4, Ok(6)), Ok(false));
        assert_eq!(read_back("Ádá", 3, none(), 4, Err("no Text".into())), Ok(true), "it cannot be checked");
        let hung = || NO_ANSWER.to_string();
        assert_eq!(read_back("Ádá", 3, Err(hung()), 4, Ok(7)), Err(MAYBE_ACTED.into()));
        assert_eq!(read_back("Ádá", 3, Ok("Ádá".into()), 4, Err(hung())), Err(MAYBE_ACTED.into()));
        let garbled = || UNREADABLE.to_string();
        assert_eq!(read_back("Ádá", 3, Err(garbled()), 4, Ok(7)), Ok(true), "the length proves it");
        assert_eq!(read_back("Ádá", 3, Err(garbled()), 4, Ok(6)), Err(garbled()));
        assert_eq!(read_back("Ádá", 3, Ok("Ádá".into()), 4, Err(garbled())), Err(garbled()));
        assert!(took_all("ada", 3, "ADA", 3), "a field that writes capitals took it");
        assert!(took_all("12345", 5, "1234 5", 6), "or one that adds spaces");
        assert_eq!(act_error(NO_ANSWER.into()), MAYBE_ACTED);
        assert_eq!(act_error("bad_command: x".into()), "bad_command: x");
        assert_eq!(act_error("at-spi: org.freedesktop.DBus.Error.Failed: x".into()), MAYBE_ACTED, "it may have begun");
        assert_eq!(act_error(format!("{LACKS}no such method")), format!("{LACKS}no such method"));
        assert_eq!(act_error(GONE.into()), GONE);
    }

    #[test]
    fn states_and_mapping() {
        assert!(has_state(&showing(), state::SHOWING));
        assert!(!has_state(&[0, 0], state::ENABLED));
        assert!(!has_state(&[], state::ENABLED));
        assert!(has_state(&[0, 1], 32));
        assert_eq!(
            to_frame([150, 150, 10, 10], [100.0, 100.0, 200.0, 200.0], [400, 400]),
            [100, 100, 20, 20]
        );
        let info = NodeInfo {
            role: ROLE_PASSWORD_TEXT,
            role_name: "Passworttext".into(),
            ..Default::default()
        };
        assert!(info.secure(), "the numeric role wins over a translated name");
    }
}
