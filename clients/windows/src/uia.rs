//! UI Automation elements to the core's normalized accessibility nodes. Pure:
//! the real backend reads these fields with IUIAutomation (cached properties,
//! a cache request scoped to the target's top-level windows) and hands them
//! here, so the mapping and the privacy rules are tested on any OS.

use std::time::Duration;

use skynet_client_core::backend::AxAction;
use skynet_client_core::privacy::{AxNode, TargetBinding};
use skynet_client_core::protocol::{AxElement, SECURE_FIELD_ELEMENT};

/// UIA_*ControlTypeId values.
pub mod control {
    pub const BUTTON: i32 = 50000;
    pub const CHECK_BOX: i32 = 50002;
    pub const COMBO_BOX: i32 = 50003;
    pub const EDIT: i32 = 50004;
    pub const HYPERLINK: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const LIST_ITEM: i32 = 50007;
    pub const LIST: i32 = 50008;
    pub const MENU: i32 = 50009;
    pub const MENU_ITEM: i32 = 50011;
    pub const RADIO_BUTTON: i32 = 50013;
    pub const SLIDER: i32 = 50015;
    pub const SPINNER: i32 = 50016;
    pub const TAB_ITEM: i32 = 50019;
    pub const TEXT: i32 = 50020;
    pub const TREE: i32 = 50023;
    pub const TREE_ITEM: i32 = 50024;
    pub const DATA_ITEM: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const SPLIT_BUTTON: i32 = 50031;
    pub const WINDOW: i32 = 50032;
    pub const PANE: i32 = 50033;
}

pub fn role(control_type: i32) -> &'static str {
    use control::*;
    match control_type {
        BUTTON | SPLIT_BUTTON => "button",
        EDIT => "field",
        DOCUMENT => "document", // a whole page or document: not a text field for the focus floor
        HYPERLINK => "link",
        TAB_ITEM => "tab",
        MENU_ITEM => "menuitem",
        DATA_ITEM => "cell",
        LIST_ITEM | TREE_ITEM => "row",
        CHECK_BOX => "checkbox",
        RADIO_BUTTON => "radio",
        COMBO_BOX => "combobox",
        SLIDER | SPINNER => "slider",
        TEXT => "text",
        IMAGE => "image",
        WINDOW => "window",
        _ => "group",
    }
}

/// UIA_*PropertyId values the backend's one cache request holds. The value
/// (ValuePattern.Value) is deliberately not cached: it is read afterwards for
/// text fields only, and never for a password field or anything under it.
pub mod property {
    pub const BOUNDING_RECTANGLE: i32 = 30001;
    pub const PROCESS_ID: i32 = 30002;
    pub const CONTROL_TYPE: i32 = 30003;
    pub const NAME: i32 = 30005;
    pub const IS_ENABLED: i32 = 30010;
    pub const AUTOMATION_ID: i32 = 30011;
    pub const HELP_TEXT: i32 = 30013;
    pub const IS_PASSWORD: i32 = 30019;
    pub const NATIVE_WINDOW_HANDLE: i32 = 30020;
    pub const IS_OFFSCREEN: i32 = 30022;
    pub const FRAMEWORK_ID: i32 = 30024;

    pub const CACHED: [i32; 11] = [
        BOUNDING_RECTANGLE,
        PROCESS_ID,
        CONTROL_TYPE,
        NAME,
        IS_ENABLED,
        AUTOMATION_ID,
        HELP_TEXT,
        IS_PASSWORD,
        IS_OFFSCREEN,
        NATIVE_WINDOW_HANDLE,
        FRAMEWORK_ID,
    ];
}

/// Longest field value put in an element table.
pub const MAX_VALUE_CHARS: usize = 200;

/// Is the value of this element read for the table? Text fields and combo
/// boxes only, never a password field, never anything under one.
pub fn reads_value(control_type: i32, is_password: bool, under_password: bool) -> bool {
    !is_password && !under_password && matches!(control_type, control::EDIT | control::COMBO_BOX)
}

/// A field value as the table holds it: at most MAX_VALUE_CHARS characters.
pub fn clip_value(v: &str) -> String {
    v.chars().take(MAX_VALUE_CHARS).collect()
}

/// The control patterns an element supports, asked at act time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Patterns {
    pub invoke: bool,
    pub toggle: bool,
    pub selection_item: bool,
    pub expand_collapse: bool,
    pub value: bool,
    /// LegacyIAccessiblePattern: classic Win32 controls that offer none of
    /// the patterns above still have a default action (from public #75).
    pub default_action: bool,
}

/// The UIA properties the backend caches for each element.
#[derive(Debug, Clone, Default)]
pub struct UiaElement {
    /// Index of the live IUIAutomationElement in the backend's store.
    pub handle: usize,
    pub patterns: Patterns,
    pub control_type: i32,
    pub name: String,
    pub automation_id: String,
    pub help_text: String,
    /// ValuePattern.Value; never read for password fields.
    pub value: Option<String>,
    /// The value was held back ([`Look::Withhold`], [`can_be_seen`]).
    pub unread: bool,
    pub is_enabled: bool,
    /// UIA_IsPasswordPropertyId.
    pub is_password: bool,
    pub process_id: u32,
    /// BoundingRectangle mapped to frame pixels by the backend.
    pub rect: [i64; 4],
    /// The rectangle on the screen of the top-level window it is in, when what
    /// was read with it holds a password field ([`can_be_seen`]).
    pub login: Option<[i64; 4]>,
    /// The live element is a classic edit control of the target
    /// ([`crate::secure::edit_class`]). Known only while an action on it is
    /// planned, never in a read.
    pub classic_edit: bool,
    /// It is this top-level window itself; 0: it is not one.
    pub window: isize,
    /// A dialog, also one inside a web page.
    pub dialog: bool,
    pub children: Vec<UiaElement>,
}

fn non_empty(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_string())
}

/// `start_time` answers the start time of a pid (GetProcessTimes), so each
/// node carries the app instance it belongs to and the core can drop nodes
/// of any other process.
pub fn to_ax(e: &UiaElement, start_time: &dyn Fn(u32) -> Option<u64>) -> AxNode {
    AxNode {
        role: role(e.control_type).to_string(),
        title: non_empty(&e.name),
        label: non_empty(&e.help_text),
        placeholder: None,
        id: non_empty(&e.automation_id),
        value: if e.is_password { None } else { e.value.clone() },
        unread: e.unread && !e.is_password,
        enabled: e.is_enabled,
        secure: e.is_password,
        owner: start_time(e.process_id).map(|start_time| TargetBinding {
            pid: e.process_id,
            start_time,
        }),
        rect: e.rect,
        window: (e.window != 0).then_some(e.window as u64),
        dialog: e.dialog,
        children: if e.is_password {
            Vec::new()
        } else {
            e.children.iter().map(|c| to_ax(c, start_time)).collect()
        },
    }
}

/// A BoundingRectangle (`[left, top, width, height]` in screen pixels) to
/// pixels of the frame that shows `region` (global points; on Windows the
/// client is per-monitor DPI aware, so points are physical pixels) at `frame`.
pub fn frame_rect(screen: [f64; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = frame[0] as f64 / region[2];
    let sy = frame[1] as f64 / region[3];
    [
        ((screen[0] - region[0]) * sx).round() as i64,
        ((screen[1] - region[1]) * sy).round() as i64,
        (screen[2] * sx).round() as i64,
        (screen[3] * sy).round() as i64,
    ]
}

/// The window that what was read from a listed top-level window is in: the
/// root element's `own` (0 when it is no top-level window), else the `listed`
/// one. A Store app is read from its CoreWindow, inside the listed frame.
pub fn read_from(own: isize, listed: isize) -> isize {
    if own != 0 { own } else { listed }
}

/// The live element the session picked from the table: walked with the same
/// rules as the table (other processes and password subtrees skipped), same
/// role and names. The one at exactly that place, enabled or not as `el` says:
/// the session has looked at the window that one is in, and another window of
/// the app can have its like a pixel off, or disabled at the same place. Else
/// the first within a pixel. None when it is gone.
pub fn locate<'a>(
    roots: &'a [UiaElement],
    el: &AxElement,
    start_time: &dyn Fn(u32) -> Option<u64>,
    target: TargetBinding,
) -> Option<&'a UiaElement> {
    fn walk<'a>(
        e: &'a UiaElement,
        el: &AxElement,
        start_time: &dyn Fn(u32) -> Option<u64>,
        target: TargetBinding,
        exact: bool,
    ) -> Option<&'a UiaElement> {
        if e.is_password || start_time(e.process_id) != Some(target.start_time) || e.process_id != target.pid {
            return None;
        }
        let n = to_ax(
            &UiaElement {
                children: Vec::new(),
                ..e.clone()
            },
            start_time,
        );
        let off = if exact { 0 } else { 1 };
        let close = |a: i64, b: i64| (a - b).abs() <= off;
        if n.role == el.role
            && (n.title.as_ref(), n.label.as_ref(), n.id.as_ref())
                == (el.title.as_ref(), el.label.as_ref(), el.id.as_ref())
            && close(n.rect[0], el.x)
            && close(n.rect[1], el.y)
            && close(n.rect[2], el.w)
            && close(n.rect[3], el.h)
            && (!exact || n.enabled == (el.enabled != Some(false)))
        {
            return Some(e);
        }
        e.children.iter().find_map(|c| walk(c, el, start_time, target, exact))
    }
    let first = |exact| roots.iter().find_map(|r| walk(r, el, start_time, target, exact));
    first(true).or_else(|| first(false))
}

/// What the backend does through UI Automation for one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiaAct {
    Invoke,
    Toggle,
    Select,
    Expand,
    /// LegacyIAccessiblePattern.DoDefaultAction: the last press fallback.
    DefaultAction,
    Focus,
    /// ValuePattern.SetValue with the whole new value.
    SetValue(String),
    /// Window messages that add the text at the end of a classic edit.
    EditText(String),
}

impl UiaAct {
    /// `observed.via` for the result.
    pub fn via(&self) -> &'static str {
        match self {
            UiaAct::Invoke | UiaAct::Toggle | UiaAct::Select | UiaAct::Expand | UiaAct::DefaultAction => "ax-press",
            UiaAct::Focus => "ax-focus",
            UiaAct::SetValue(_) => "ax-value",
            UiaAct::EditText(_) => "edit-message",
        }
    }
}

/// The app's answer to "is this a password field", for [`password_now`]: a
/// call that failed is no answer, never "no".
pub fn live_answer<E>(asked: Result<bool, E>) -> Option<bool> {
    asked.ok()
}

/// The answer for a field from the search for a password field inside it and
/// its own IsPassword (`own`), for [`password_now`]. `search`: what was found,
/// if anything, or how the search failed. One that failed is no answer, and
/// the field's own must not stand in for it: a combo box says no for itself
/// with a password field inside.
pub fn field_answer<T, E>(search: Result<Option<T>, E>, own: impl FnOnce() -> Option<bool>) -> Option<bool> {
    match search {
        Ok(Some(_)) => Some(true),
        Ok(None) => own(),
        Err(_) => None,
    }
}

/// Bounds on the searches for password fields inside the fields of one read.
/// A search walks everything inside its field in the app, and one element
/// costs it about as much as it cost to read that element for the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchLimits {
    /// A field with at most this many elements inside is always searched.
    pub small: usize,
    /// The larger ones together may hold this share of the window's elements.
    pub percent: usize,
}

/// An ordinary combo box holds two or three elements; one with its list open,
/// or in a web page, as many as it has choices.
pub const SEARCH_LIMITS: SearchLimits = SearchLimits { small: 25, percent: 10 };

/// How much a read may still do about the fields it comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Time {
    Search,
    /// Too late to start a search, not for the few calls a field with nothing
    /// inside takes.
    Step,
    /// Nothing more is asked for.
    Up,
}

impl Time {
    /// `gone`: how long the read has taken.
    pub fn after(gone: Duration, search_until: Duration, step_until: Duration) -> Time {
        if gone < search_until {
            Time::Search
        } else if gone < step_until {
            Time::Step
        } else {
            Time::Up
        }
    }
}

/// What a read did with the text field an element is inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Above {
    /// There is none.
    NoField,
    /// It was searched and no password field was found, here neither.
    Searched,
    /// It was not searched.
    Withheld,
}

/// What a read does about the value of a text field ([`look`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Search inside it, then ask the value if nothing says password.
    Search,
    /// The same for a combo box with a long list, without a search of the list.
    AroundLists,
    /// Ask the value only if nothing at all is inside it now.
    Alone,
    /// It is not searched, so its value is not asked for.
    Withhold,
}

/// `inside`: how many elements the field holds in the tree that was read.
/// `left`: how many the larger fields still to be searched in this read may
/// hold; counted down here.
///
/// A field inside a searched one is searched again, unless it is large: a
/// field in it can have turned into a password field since. Inside a field
/// that was not searched nothing is: fields nested in each other would each
/// be, and in a window made of more than some 500 child windows the tree that
/// was read leaves out what is inside the later containers while a search
/// does not, so `inside` can be far too low there.
pub fn look(small: usize, left: &mut usize, above: Above, combo_box: bool, inside: usize, time: Time) -> Look {
    match (time, above) {
        (Time::Up, _) => Look::Withhold,
        (Time::Step, _) | (_, Above::Withheld) if inside == 0 => Look::Alone,
        (Time::Step, _) | (_, Above::Withheld) => Look::Withhold,
        (Time::Search, _) if inside <= small => Look::Search,
        (Time::Search, Above::NoField) if inside <= *left => {
            *left -= inside;
            Look::Search
        }
        (Time::Search, _) if combo_box => Look::AroundLists,
        (Time::Search, _) => Look::Withhold,
    }
}

/// Whether a text field, or a text, can be seen, as far as UI Automation
/// tells. A field that cannot is neither read nor typed into, and beside a
/// password field the name of such a text is dropped. It may hold what the screen does
/// not show: a login window's second text box, for "show password", has the
/// password in it while it is hidden.
///
/// A field without a size is nowhere. With a size it can be hidden too
/// (`offscreen`: UI Automation's IsOffscreen), or lie outside its window,
/// which a classic control does not call off-screen. Both are also true of
/// fields that are only scrolled away, so they count in a window that holds
/// a password field only (`login`: the rectangle of the nearest top-level
/// window around it: a dialog is also listed under the window that owns it).
/// Not known here: a field that is transparent, behind something, a pixel in
/// size, or cut off by a part of its window.
pub fn can_be_seen(rect: [i64; 4], offscreen: bool, login: Option<[i64; 4]>) -> bool {
    let apart = |w: [i64; 4]| (0..2).any(|i| rect[i] >= w[i] + w[i + 2] || rect[i] + rect[i + 2] <= w[i]);
    rect[2] > 0 && rect[3] > 0 && !login.is_some_and(|window| offscreen || apart(window))
}

/// Whether an element's name and help text are told. Not those of a text
/// nobody sees (`seen`: [`can_be_seen`]) beside a password field: it may be
/// the password. Gecko reports a text of a page as an edit control named by
/// the text (Firefox 127.0 did, tests/real_apps), so there
/// (`gecko`) the same goes for a field nobody sees; in other apps a field's
/// name is its label, and stays. A button, a link, a row or a cell keeps its
/// name too, in every app: the safety check judges a press by it, and a
/// "Delete" without its name would be pressed unasked. So a hidden copy of
/// the password in one of those is told (a known gap).
pub fn name_told(control_type: i32, seen: bool, beside_password: bool, gecko: bool) -> bool {
    let text = control_type == control::TEXT || (gecko && control_type == control::EDIT);
    seen || !beside_password || !text
}

/// The window rectangle an element is measured against ([`can_be_seen`]):
/// `around`, that of the element it is in, unless the element is a top-level
/// window itself, as a dialog in the tree of its owner. `handle`: its own
/// window, 0 when it has none (all that an app draws itself), `root`: the
/// top-level window that one is in.
pub fn nearest_window(around: Option<[i64; 4]>, handle: isize, root: isize, rect: [i64; 4]) -> Option<[i64; 4]> {
    if handle != 0 && handle == root { around.map(|_| rect) } else { around }
}

/// Whether the element picked from the table is a password field now: it was
/// when the tree was read (`cached`), or its IsPassword, read just before it
/// is acted on (`live`), says so. A field can turn into one after the read
/// (a show/hide toggle); what cannot be read counts as one.
pub fn password_now(cached: bool, live: Option<bool>) -> bool {
    cached || live.unwrap_or(true)
}

/// Whether a field counts as a password field ([`password_now`]), and its
/// value as the table holds it. `value` asks the app for it, and is called
/// only when the field is not one: a password field is never asked.
pub fn checked_value(cached: bool, live: Option<bool>, value: impl FnOnce() -> Option<String>) -> (bool, Option<String>) {
    if password_now(cached, live) {
        return (true, None);
    }
    (false, value().map(|v| clip_value(&v)))
}

/// What is kept of a value that was just asked for, as [`checked_value`] gave
/// it: nothing once the field is a password field `after` the read, or cannot
/// say. UI Automation has no call that checks and reads at once, so a field
/// can turn into one between the two. Asked without an answer too: a field
/// that became one may refuse its value, and must not look like an empty one.
pub fn kept_value(read: (bool, Option<String>), after: impl FnOnce() -> Option<bool>) -> (bool, Option<String>) {
    if !read.0 && password_now(false, after()) {
        return (true, None);
    }
    read
}

/// Pick the pattern for an action, without the pointer. `current` is the
/// field's ValuePattern.Value read just before (never for a password field);
/// typed text is appended to it. `background` is the session mode: in
/// Background mode the client must not steal foreground focus (#747), so
/// actions whose whole point is focusing are refused with a recoverable
/// `background_focus` error the planner can work around (invoke by
/// coordinate, or switch modes). Invoke/SetValue still run: refusing
/// them would break background element work entirely. But SetValue on a
/// classic edit brings the target window to the foreground (seen in every
/// run of the real-desktop test), so in Background such a field gets its
/// text by window messages instead ([`UiaAct::EditText`]); its own text is
/// not read for that.
/// A password field is never acted on by element, confirmed or not
/// ([`SECURE_FIELD_ELEMENT`]).
pub fn plan_act(e: &UiaElement, action: &AxAction, current: Option<&str>, background: bool) -> Result<UiaAct, String> {
    if e.is_password {
        return Err(SECURE_FIELD_ELEMENT.into());
    }
    if background {
        let wants_focus = match action {
            AxAction::Focus => true,
            // Press on a field plans to Focus (below): same refusal.
            AxAction::Press => matches!(role(e.control_type), "field" | "combobox" | "document"),
            AxAction::Insert(_) => false,
        };
        if wants_focus {
            return Err("background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode".into());
        }
    }
    let p = e.patterns;
    let field = matches!(role(e.control_type), "field" | "combobox" | "document");
    Ok(match action {
        AxAction::Focus => UiaAct::Focus,
        AxAction::Press if p.invoke => UiaAct::Invoke,
        AxAction::Press if p.toggle => UiaAct::Toggle,
        AxAction::Press if p.selection_item => UiaAct::Select,
        AxAction::Press if p.expand_collapse => UiaAct::Expand,
        // "press #N" on a text field focuses it (the planner prompt says so).
        AxAction::Press if field => UiaAct::Focus,
        // Only when no modern pattern is there: one action, chosen here, never a try-and-fall-through.
        AxAction::Press if p.default_action => UiaAct::DefaultAction,
        AxAction::Press => return Err("bad_command: element has no press action".into()),
        AxAction::Insert(text) if background && e.classic_edit => UiaAct::EditText(text.clone()),
        AxAction::Insert(text) if p.value => {
            let current = current.ok_or("bad_command: could not read the current field value")?;
            UiaAct::SetValue(format!("{current}{text}"))
        }
        AxAction::Insert(_) => return Err("bad_command: element takes no text".into()),
    })
}

/// `text` as a classic edit takes it in a message: a line break is CR LF
/// there. A one-line field has none, and a zero would end the text early.
/// (The error is one the brain has a hint for: click the field and type there.)
pub fn edit_text(text: &str, multiline: bool) -> Result<String, String> {
    if text.contains('\0') || (!multiline && text.contains(['\r', '\n'])) {
        return Err("bad_command: element takes no text".into());
    }
    Ok(text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n"))
}

/// A classic edit around a text it was sent, by its own counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditCounts {
    pub before: usize,
    pub after: usize,
    /// EM_GETLIMITTEXT.
    pub limit: usize,
    /// It counts UTF-16 units, and CR LF as two: user32's own edit, in a
    /// Unicode window. A rich edit may count CR LF as one, an ANSI one bytes.
    pub plain: bool,
}

/// Whether the field took all of `text` ([`edit_text`]). The app may change
/// what its field gets (upper case, a mask), so how much was taken is told
/// only where nothing else explains the counts: it is full to its limit.
pub fn all_taken(text: &str, counts: EditCounts) -> Result<(), String> {
    let EditCounts { before, after, limit, plain } = counts;
    let units = text.encode_utf16().count();
    let grown = after.saturating_sub(before);
    // Where the control may count otherwise, near its limit a count that fits
    // could also be one that was cut. (`text.len()`: the most bytes it can be.)
    let roomy = limit == 0 || before + text.len() <= limit;
    let taken = if plain {
        grown >= units
    } else {
        (grown >= units && (roomy || text.is_ascii())) || (roomy && grown >= units - text.matches("\r\n").count())
    };
    if taken {
        return Ok(());
    }
    // Characters and units are the same number only without these.
    let countable = plain && units == text.chars().count() && !text.contains('\r');
    if countable && limit > 0 && before + units > limit && after == before.max(limit) {
        return Err(format!("uia: act: the field took only {grown} of {units} characters: it is full"));
    }
    Err("uia: act: the field did not take all of the text (it may be full), or the app changed it".into())
}

/// The windows a list was made of, after a read that got `read` and no answer
/// from `silent`, and whether the new list lacks one of them. Such a window
/// is remembered until it answers.
pub fn listed_windows(before: &[isize], read: Vec<isize>, silent: &[isize]) -> (Vec<isize>, bool) {
    let lost: Vec<isize> = silent.iter().copied().filter(|h| before.contains(h)).collect();
    let lacks = !lost.is_empty();
    (read.into_iter().chain(lost).collect(), lacks)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_window_that_was_listed_is_missed() {
        assert_eq!(super::listed_windows(&[], vec![1, 2], &[]), (vec![1, 2], false));
        assert_eq!(super::listed_windows(&[1], vec![1], &[3]), (vec![1], false), "never read: nothing is lost");
        assert_eq!(super::listed_windows(&[1, 2], vec![1], &[2]), (vec![1, 2], true));
        assert_eq!(super::listed_windows(&[1, 2], vec![1, 2], &[]), (vec![1, 2], false), "it answers again");
        assert_eq!(super::listed_windows(&[1, 2], vec![1], &[]), (vec![1], false), "closed");
    }

    use super::*;
    use skynet_client_core::privacy::{self, element_table};

    #[test]
    fn a_document_is_not_a_text_field() {
        // The brain treats "field" as a text field that keeps focus; a
        // Document is a whole web page or document.
        assert_eq!(role(control::DOCUMENT), "document");
        assert_eq!(role(control::EDIT), "field");
    }

    #[test]
    fn maps_controls_and_never_lists_password_fields_or_other_processes() {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let el = |control_type, name: &str, pid, rect| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: pid,
            rect,
            ..Default::default()
        };
        let mut pw = el(control::EDIT, "Password", 10, [0, 40, 100, 20]);
        pw.is_password = true;
        pw.value = Some("hunter2".into());
        let mut window = el(control::WINDOW, "Sign in", 10, [0, 0, 400, 300]);
        window.children = vec![
            el(control::EDIT, "User", 10, [0, 10, 100, 20]),
            pw,
            el(control::BUTTON, "OK", 10, [0, 80, 50, 20]),
            el(control::BUTTON, "Injected", 11, [0, 120, 50, 20]),
        ];
        let start = |pid: u32| Some(if pid == 10 { 99 } else { 1 });
        let node = to_ax(&window, &start);
        assert_eq!(node.children[1].value, None);
        let (table, _) = element_table(&[node], me, [400, 300]);
        let names: Vec<_> = table
            .iter()
            .map(|e| (e.role.as_str(), e.title.clone().unwrap()))
            .collect();
        assert_eq!(names, vec![("field", "User".to_string()), ("button", "OK".to_string())]);
        assert_eq!(role(control::SPLIT_BUTTON), "button");
        assert_eq!(role(12345), "group");
    }

    #[test]
    fn title_bar_buttons_are_in_the_element_table() {
        // UIA's control view puts a TitleBar (50037) under a classic window
        // with Minimize, Maximize and Close buttons: Background minimizes,
        // maximizes or closes the target with press #N on them.
        let me = TargetBinding { pid: 10, start_time: 99 };
        let el = |control_type, name: &str, rect| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: 10,
            rect,
            ..Default::default()
        };
        let mut bar = el(50037, "", [0, 0, 400, 30]);
        bar.children = vec![
            el(control::BUTTON, "Minimize", [300, 0, 30, 30]),
            el(control::BUTTON, "Maximize", [330, 0, 30, 30]),
            el(control::BUTTON, "Close", [360, 0, 40, 30]),
        ];
        let mut window = el(control::WINDOW, "Untitled - Notepad", [0, 0, 400, 300]);
        window.children = vec![bar, el(control::DOCUMENT, "Text Editor", [0, 30, 400, 270])];
        let (table, _) = element_table(&[to_ax(&window, &|_| Some(99))], me, [400, 300]);
        let buttons: Vec<_> = table
            .iter()
            .filter(|e| e.role == "button")
            .map(|e| e.title.clone().unwrap())
            .collect();
        assert_eq!(buttons, ["Minimize", "Maximize", "Close"]);
        assert_eq!(role(50037), "group", "the bar itself is not listed");
    }

    #[test]
    fn rects_map_into_the_frame() {
        // A 2560-wide region shown in a 1280-wide frame, offset by its origin.
        assert_eq!(
            frame_rect([300.0, 200.0, 100.0, 40.0], [100.0, 100.0, 2560.0, 1600.0], [1280, 800]),
            [100, 50, 50, 20]
        );
        assert_eq!(
            frame_rect([0.0, 0.0, 10.0, 10.0], [0.0, 0.0, 100.0, 100.0], [100, 100]),
            [0, 0, 10, 10]
        );
    }

    fn fixture() -> (UiaElement, TargetBinding) {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let mut field = UiaElement {
            handle: 1,
            control_type: control::EDIT,
            name: "Name".into(),
            is_enabled: true,
            process_id: 10,
            rect: [10, 20, 200, 24],
            ..Default::default()
        };
        field.patterns.value = true;
        let mut button = UiaElement {
            handle: 2,
            control_type: control::BUTTON,
            name: "Press me".into(),
            is_enabled: true,
            process_id: 10,
            rect: [10, 100, 90, 30],
            ..Default::default()
        };
        button.patterns.invoke = true;
        let mut pw = UiaElement {
            handle: 3,
            control_type: control::EDIT,
            name: "Press me".into(),
            is_password: true,
            is_enabled: true,
            process_id: 10,
            rect: [10, 100, 90, 30],
            ..Default::default()
        };
        pw.patterns = Patterns {
            invoke: true,
            value: true,
            ..Default::default()
        };
        let window = UiaElement {
            handle: 0,
            control_type: control::WINDOW,
            name: "Fixture".into(),
            is_enabled: true,
            process_id: 10,
            rect: [0, 0, 400, 300],
            children: vec![pw, field, button],
            ..Default::default()
        };
        (window, me)
    }

    #[test]
    fn locate_finds_the_table_element_and_never_a_password_field() {
        let (window, me) = fixture();
        let start = |pid: u32| (pid == 10).then_some(99);
        let (table, _) = element_table(&[to_ax(&window, &start)], me, [400, 300]);
        let button = table.iter().find(|e| e.role == "button").unwrap();
        // The password field has the same name and rect; it is skipped, the button found.
        assert_eq!(
            locate(std::slice::from_ref(&window), button, &start, me)
                .unwrap()
                .handle,
            2
        );
        let mut moved = button.clone();
        moved.y += 5;
        assert!(locate(std::slice::from_ref(&window), &moved, &start, me).is_none());
        let reused = TargetBinding { pid: 10, start_time: 1 };
        assert!(
            locate(std::slice::from_ref(&window), button, &start, reused).is_none(),
            "pid reused"
        );
    }

    /// A window of the app with an "OK" at `y`.
    fn window_with_ok(window: isize, handle: usize, y: i64) -> UiaElement {
        let part = |control_type, name: &str, rect| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: 10,
            rect,
            ..Default::default()
        };
        UiaElement {
            window,
            children: vec![UiaElement { handle, ..part(control::BUTTON, "OK", [10, y, 40, 20]) }],
            ..part(control::WINDOW, "Orders", [0, 0, 400, 300])
        }
    }

    const ME: TargetBinding = TargetBinding { pid: 10, start_time: 99 };

    /// The table of these windows as the session has it, and where each is.
    fn placed(roots: &[UiaElement]) -> Vec<(AxElement, privacy::Place)> {
        let nodes: Vec<AxNode> = roots.iter().map(|r| to_ax(r, &|_| Some(99))).collect();
        let (table, places, _) = privacy::placed_table(&nodes, ME, [400, 300]);
        table.into_iter().zip(places).collect()
    }

    /// The session has looked which window its element is in: that one is
    /// acted on, not the one in the window in front, a pixel off.
    #[test]
    fn an_element_at_exactly_the_place_is_found_before_one_a_pixel_off() {
        let start = |_: u32| Some(99);
        let ok = |y| placed(&[window_with_ok(1, 7, y)])[0].0.clone();
        for (front, behind) in [(11, 10), (10, 11), (10, 10)] {
            let windows = [window_with_ok(1, 7, front), window_with_ok(2, 8, behind)];
            let found = |y| locate(&windows, &ok(y), &start, ME).map(|e| e.handle);
            assert_eq!(found(front), Some(7), "the first of those at the place");
            assert_eq!(found(behind), Some(if front == behind { 7 } else { 8 }));
        }
        // None is exactly there: the first within a pixel, as an app that moved a little.
        let windows = [window_with_ok(1, 7, 11), window_with_ok(2, 8, 9)];
        assert_eq!(locate(&windows, &ok(10), &start, ME).map(|e| e.handle), Some(7));
        assert!(locate(&windows, &ok(13), &start, ME).is_none());
        // A password field, or another process, that is exactly there is none.
        for hide in [|e: &mut UiaElement| e.is_password = true, |e: &mut UiaElement| e.process_id = 11] {
            let mut windows = [window_with_ok(1, 7, 10), window_with_ok(2, 8, 11)];
            hide(&mut windows[0].children[0]);
            assert_eq!(locate(&windows, &ok(10), &start, ME).map(|e| e.handle), Some(8));
            hide(&mut windows[1].children[0]);
            assert!(locate(&windows, &ok(10), &start, ME).is_none());
        }
    }

    /// The session's table lists what is enabled first.
    #[test]
    fn of_two_at_the_same_place_the_one_that_is_enabled_as_in_the_table_is_found() {
        let mut windows = [window_with_ok(1, 7, 10), window_with_ok(2, 8, 10)];
        windows[0].children[0].is_enabled = false;
        let table = placed(&windows);
        let found = |i: usize| locate(&windows, &table[i].0, &|_| Some(99), ME).map(|e| e.handle);
        assert_eq!((table[0].0.enabled, found(0)), (None, Some(8)));
        assert_eq!((table[1].0.enabled, found(1)), (Some(false), Some(7)));
    }

    #[test]
    fn a_number_is_good_in_the_window_it_was_read_in_only() {
        let place = |own, listed| placed(&[window_with_ok(read_from(own, listed), 7, 10)])[0].1.clone();
        // A Store app: its CoreWindow is no top-level window, the frame is.
        assert_eq!(place(0, 501), place(0, 501), "the same window, read again");
        assert!(!place(0, 501).holds(&place(0, 502), "OK"), "its second window, maximized as well");
        // An ordinary window is the listed one itself.
        assert_eq!(read_from(501, 501), 501);
        assert!(place(501, 501).holds(&place(501, 501), "OK") && !place(501, 501).holds(&place(502, 502), "OK"));
    }

    #[test]
    fn actions_pick_a_pattern_without_the_pointer() {
        let (window, _) = fixture();
        let [pw, field, button] = [&window.children[0], &window.children[1], &window.children[2]];
        assert_eq!(plan_act(button, &AxAction::Press, None, false).unwrap(), UiaAct::Invoke);
        assert_eq!(
            plan_act(button, &AxAction::Focus, None, false).unwrap().via(),
            "ax-focus"
        );
        assert!(plan_act(button, &AxAction::Insert("x".into()), None, false).is_err());
        assert_eq!(plan_act(field, &AxAction::Press, None, false).unwrap(), UiaAct::Focus);
        let insert = AxAction::Insert("lo".into());
        let set = plan_act(field, &insert, Some("hel"), false).unwrap();
        assert_eq!((set.via(), set), ("ax-value", UiaAct::SetValue("hello".into())));
        let empty = plan_act(field, &insert, Some(""), false).unwrap();
        assert_eq!(empty, UiaAct::SetValue("lo".into()));
        assert!(plan_act(field, &insert, None, false).is_err());
        assert!(plan_act(pw, &AxAction::Insert("secret".into()), None, false).is_err());
        assert!(plan_act(pw, &AxAction::Press, None, false).is_err());
        let mut check = UiaElement {
            control_type: control::CHECK_BOX,
            ..Default::default()
        };
        check.patterns.toggle = true;
        assert_eq!(plan_act(&check, &AxAction::Press, None, false).unwrap(), UiaAct::Toggle);
        let text = UiaElement {
            control_type: control::TEXT,
            ..Default::default()
        };
        assert!(plan_act(&text, &AxAction::Press, None, false).is_err());
    }

    #[test]
    fn a_field_that_turned_into_a_password_field_after_the_read_is_one() {
        assert!(!password_now(false, Some(false)));
        assert!(password_now(false, Some(true)), "it became one after the tree was read");
        assert!(password_now(true, Some(false)), "the tree said so");
        assert!(password_now(true, Some(true)));
        assert!(password_now(true, None));
        assert!(password_now(false, None), "unreadable: counts as one");
        // And what `act` does with it: typing by element is refused, nothing is read first.
        let mut field = UiaElement {
            control_type: control::EDIT,
            ..Default::default()
        };
        field.patterns.value = true;
        field.is_password = password_now(field.is_password, Some(true));
        assert!(plan_act(&field, &AxAction::Insert("x".into()), None, false).is_err());
    }

    #[test]
    fn a_search_that_failed_never_reaches_the_fields_own_answer() {
        let answer = field_answer(Err::<Option<()>, _>("failed"), || panic!("the field's own answer was asked"));
        assert_eq!(answer, None);
        assert!(password_now(false, answer), "the value would be read");
        let found = field_answer(Ok::<_, ()>(Some(())), || panic!("asked after one was found"));
        assert_eq!(found, Some(true));
        // Nothing found: the field's own answer, whatever it is.
        for own in [Some(false), Some(true), None] {
            assert_eq!(field_answer(Ok::<Option<()>, ()>(None), || own), own);
        }
    }

    #[test]
    fn a_field_with_too_much_inside_is_not_searched_and_keeps_its_value_back() {
        let mut left = 100;
        let mut plain = |inside| (look(25, &mut left, Above::NoField, false, inside, Time::Search), left);
        assert_eq!(plain(101), (Look::Withhold, 100), "what was not searched costs nothing");
        assert_eq!(plain(60), (Look::Search, 40));
        assert_eq!(plain(41), (Look::Withhold, 40), "more than is left");
        assert_eq!(plain(40), (Look::Search, 0));
        for inside in [0, 2, 25] {
            assert_eq!(plain(inside), (Look::Search, 0), "an ordinary field always is");
        }
        assert_eq!(plain(26), (Look::Withhold, 0));
    }

    #[test]
    fn a_combo_box_with_too_much_inside_is_checked_around_its_list() {
        let mut left = 30;
        assert_eq!(look(25, &mut left, Above::NoField, true, 30, Time::Search), Look::Search);
        for above in [Above::NoField, Above::Searched] {
            assert_eq!(look(25, &mut left, above, true, 26, Time::Search), Look::AroundLists);
        }
        assert_eq!(look(25, &mut left, Above::Withheld, true, 26, Time::Search), Look::Withhold);
        assert_eq!(look(25, &mut left, Above::NoField, true, 26, Time::Step), Look::Withhold);
    }

    #[test]
    fn a_field_inside_a_field_is_searched_again_only_while_that_is_cheap() {
        let mut left = 100;
        for inside in [0, 1, 25] {
            assert_eq!(look(25, &mut left, Above::Searched, false, inside, Time::Search), Look::Search);
        }
        assert_eq!(look(25, &mut left, Above::Searched, false, 26, Time::Search), Look::Withhold);
        assert_eq!(look(25, &mut left, Above::Withheld, false, 0, Time::Search), Look::Alone);
        for inside in [1, 25, 60] {
            assert_eq!(look(25, &mut left, Above::Withheld, false, inside, Time::Search), Look::Withhold);
        }
        assert_eq!(left, 100, "none of it is taken from the larger fields");
    }

    #[test]
    fn late_in_a_read_only_a_field_with_nothing_inside_is_asked_and_later_none() {
        let secs = Duration::from_secs;
        let at = |gone| Time::after(gone, secs(4), secs(6));
        assert_eq!([at(secs(0)), at(Duration::from_millis(3999))], [Time::Search; 2]);
        assert_eq!([at(secs(4)), at(Duration::from_millis(5999))], [Time::Step; 2]);
        assert_eq!([at(secs(6)), at(secs(60))], [Time::Up; 2]);
        for above in [Above::NoField, Above::Searched, Above::Withheld] {
            assert_eq!(look(25, &mut 100, above, false, 0, Time::Step), Look::Alone);
            assert_eq!(look(25, &mut 100, above, false, 1, Time::Step), Look::Withhold);
            assert_eq!(look(25, &mut 100, above, false, 0, Time::Up), Look::Withhold);
        }
    }

    #[test]
    fn a_value_held_back_is_said_to_be_unread_and_a_password_field_is_not_listed_at_all() {
        let me = TargetBinding { pid: 10, start_time: 99 };
        let mut field = UiaElement {
            control_type: control::COMBO_BOX,
            is_enabled: true,
            process_id: 10,
            rect: [0, 0, 40, 20],
            unread: true,
            ..Default::default()
        };
        let table = |e: &UiaElement| element_table(&[to_ax(e, &|_| Some(99))], me, [400, 300]).0;
        assert_eq!(table(&field)[0].unread, Some(true));
        field.unread = false;
        assert_eq!(table(&field)[0].unread, None);
        (field.unread, field.is_password) = (true, true);
        assert!(!to_ax(&field, &|_| Some(99)).unread);
        assert!(table(&field).is_empty());
    }

    #[test]
    fn a_live_check_that_failed_is_no_answer_and_counts_as_a_password_field() {
        assert_eq!(live_answer(Err::<bool, _>("gone")), None);
        assert_eq!(live_answer(Ok::<_, &str>(true)), Some(true));
        assert_eq!(live_answer(Ok::<_, &str>(false)), Some(false));
        let failed = live_answer(Err::<bool, _>("gone"));
        assert_eq!(checked_value(false, failed, || panic!("asked after a failed check")), (true, None));
    }

    #[test]
    fn a_value_is_asked_for_only_when_the_live_check_says_no_password_field() {
        for (cached, live) in [(false, Some(true)), (false, None), (true, Some(false)), (true, Some(true)), (true, None)] {
            let got = checked_value(cached, live, || panic!("asked with cached {cached}, live {live:?}"));
            assert_eq!(got, (true, None));
        }
        assert_eq!(checked_value(false, Some(false), || Some("text".into())), (false, Some("text".into())));
        assert_eq!(checked_value(false, Some(false), || None), (false, None), "no value pattern");
        let (_, long) = checked_value(false, Some(false), || Some("x".repeat(500)));
        assert_eq!(long.unwrap().len(), MAX_VALUE_CHARS);
    }

    #[test]
    fn a_field_that_cannot_be_seen_is_known_by_its_size_and_beside_a_password_field_by_its_place() {
        let window = [100, 100, 400, 300];
        let (inside, partly) = ([110, 110, 50, 20], [480, 390, 50, 20]);
        for rect in [[0, 0, 0, 0], [110, 110, 0, 20], [110, 110, 20, 0], [110, 110, -5, 20]] {
            assert!(!can_be_seen(rect, false, None) && !can_be_seen(rect, false, Some(window)));
        }
        for rect in [inside, partly] {
            assert!(can_be_seen(rect, false, Some(window)));
            assert!(!can_be_seen(rect, true, Some(window)), "hidden, and keeps its size");
            assert!(can_be_seen(rect, true, None), "scrolled away in a window without a password field");
        }
        for rect in [[-9999, 110, 50, 20], [500, 110, 50, 20], [110, 80, 50, 20], [110, 400, 50, 20]] {
            assert!(!can_be_seen(rect, false, Some(window)), "outside: {rect:?}");
            assert!(can_be_seen(rect, false, None));
        }
    }

    /// Firefox 127.0 reported the page's texts as edit controls named by
    /// the text: a hidden copy of the password was listed by that name
    /// (tests/real_apps).
    #[test]
    fn in_firefox_a_field_nobody_sees_beside_a_password_field_loses_its_name_as_a_text_does() {
        for gecko in [false, true] {
            // A text nobody sees beside a password field may be the password.
            assert!(!name_told(control::TEXT, false, true, gecko));
            // Seen, or in a window without a password field, everything keeps its name.
            for control_type in [control::TEXT, control::EDIT, control::BUTTON] {
                assert!(name_told(control_type, true, true, gecko), "{control_type}");
                assert!(name_told(control_type, false, false, gecko), "{control_type}");
            }
            assert!(name_told(control::BUTTON, false, true, gecko), "no text of the page");
        }
        // A field's name is its label in other apps, and stays.
        assert!(name_told(control::EDIT, false, true, false));
        // In Firefox it can be a text of the page.
        assert!(!name_told(control::EDIT, false, true, true));
    }

    #[test]
    fn an_element_is_measured_against_the_top_level_window_around_it() {
        let (window, own) = ([0, 0, 400, 300], [500, 10, 50, 20]);
        assert_eq!(nearest_window(Some(window), 7, 7, own), Some(own), "a dialog");
        assert_eq!(nearest_window(Some(window), 8, 7, own), Some(window), "a control in it");
        assert_eq!(nearest_window(Some(window), 0, 0, own), Some(window), "no window of its own");
        assert!(!can_be_seen(own, false, nearest_window(Some(window), 0, 0, own)), "so it lies outside");
        assert_eq!(nearest_window(None, 7, 7, own), None, "no password field there");
    }

    #[test]
    fn a_value_read_from_a_field_that_is_a_password_field_afterwards_is_dropped() {
        let read = || (false, Some("text".to_string()));
        assert_eq!(kept_value(read(), || Some(true)), (true, None));
        assert_eq!(kept_value(read(), || Some(false)), read());
    }

    #[test]
    fn a_second_check_that_fails_drops_the_value() {
        assert_eq!(kept_value((false, Some("text".into())), || None), (true, None));
    }

    #[test]
    fn a_field_that_refused_its_value_is_checked_again_and_a_password_field_is_not() {
        assert_eq!(kept_value((false, None), || Some(true)), (true, None));
        assert_eq!(kept_value((false, None), || Some(false)), (false, None), "no value pattern");
        assert_eq!(kept_value((true, None), || panic!("asked again")), (true, None));
    }

    #[test]
    fn default_action_is_the_last_press_fallback_and_never_for_passwords() {
        // A classic Win32 control with only LegacyIAccessible: pressable without the pointer.
        let mut legacy = UiaElement {
            control_type: control::BUTTON,
            ..Default::default()
        };
        legacy.patterns.default_action = true;
        let act = plan_act(&legacy, &AxAction::Press, None, false).unwrap();
        assert_eq!((act.via(), act), ("ax-press", UiaAct::DefaultAction));
        // A modern pattern always wins; a text field is still focused, not "pressed".
        legacy.patterns.invoke = true;
        assert_eq!(
            plan_act(&legacy, &AxAction::Press, None, false).unwrap(),
            UiaAct::Invoke
        );
        let mut field = UiaElement {
            control_type: control::EDIT,
            ..Default::default()
        };
        field.patterns.default_action = true;
        assert_eq!(plan_act(&field, &AxAction::Press, None, false).unwrap(), UiaAct::Focus);
        // Never on a password field, and never for typing.
        let mut pw = UiaElement {
            control_type: control::EDIT,
            is_password: true,
            ..Default::default()
        };
        pw.patterns.default_action = true;
        assert!(plan_act(&pw, &AxAction::Press, None, false).is_err());
        let mut other = UiaElement {
            control_type: control::BUTTON,
            ..Default::default()
        };
        other.patterns.default_action = true;
        assert!(plan_act(&other, &AxAction::Insert("x".into()), None, false).is_err());
    }

    #[test]
    fn values_are_read_for_plain_fields_only() {
        assert!(reads_value(control::EDIT, false, false));
        assert!(!reads_value(control::EDIT, true, false), "password field");
        assert!(!reads_value(control::EDIT, false, true), "under a password field");
        assert!(!reads_value(control::BUTTON, false, false));
        assert!(!reads_value(control::DOCUMENT, false, false), "documents can be huge");
        assert_eq!(clip_value(&"x".repeat(500)).len(), MAX_VALUE_CHARS);
        assert!(
            !property::CACHED.contains(&30045),
            "the value is never in the cache request"
        );
    }

    fn edit(classic_edit: bool) -> UiaElement {
        UiaElement {
            control_type: control::EDIT,
            patterns: Patterns { value: true, ..Default::default() },
            classic_edit,
            ..Default::default()
        }
    }

    #[test]
    fn background_types_into_a_classic_edit_by_message() {
        let insert = AxAction::Insert("lo".into());
        let act = plan_act(&edit(true), &insert, None, true).unwrap();
        assert_eq!((act.via(), act), ("edit-message", UiaAct::EditText("lo".into())), "without its text");
    }

    #[test]
    fn drive_and_other_controls_still_set_the_value() {
        let insert = AxAction::Insert("lo".into());
        for (classic, background) in [(true, false), (false, true), (false, false)] {
            let act = plan_act(&edit(classic), &insert, Some("hel"), background).unwrap();
            assert_eq!(act, UiaAct::SetValue("hello".into()));
        }
    }

    #[test]
    fn a_password_field_is_refused_before_any_message() {
        let field = UiaElement { is_password: true, ..edit(true) };
        assert_eq!(plan_act(&field, &AxAction::Insert("x".into()), None, true), Err(SECURE_FIELD_ELEMENT.into()));
    }

    #[test]
    fn a_classic_edit_gets_its_line_breaks_as_it_keeps_them() {
        assert_eq!(edit_text("a\nb\r\nc\rd", true).unwrap(), "a\r\nb\r\nc\r\nd");
        assert_eq!(edit_text("a\tb", false).unwrap(), "a\tb");
        for (text, multiline) in [("a\n", false), ("a\rb", false), ("a\0b", true)] {
            assert_eq!(edit_text(text, multiline), Err("bad_command: element takes no text".into()));
        }
    }

    #[test]
    fn how_much_a_field_took_is_told_only_when_it_is_certain() {
        let counts = |before, after, limit| EditCounts { before, after, limit, plain: true };
        let unsure =
            Err("uia: act: the field did not take all of the text (it may be full), or the app changed it".to_string());
        let only = |n, of| Err(format!("uia: act: the field took only {n} of {of} characters: it is full"));
        assert_eq!(all_taken("abcdefgh", counts(0, 8, 30_000)), Ok(()));
        assert_eq!(all_taken("abcdefgh", counts(0, 10, 30_000)), Ok(()), "a mask added two");
        assert_eq!(all_taken("abcdefgh", counts(0, 5, 5)), only(5, 8));
        assert_eq!(all_taken("abcdefgh", counts(3, 5, 5)), only(2, 8));
        assert_eq!(all_taken("abcdefgh", counts(5, 5, 5)), only(0, 8));
        assert_eq!(all_taken("abcdefgh", counts(9, 9, 5)), only(0, 8), "longer than its limit already");
        // Shorter for another reason: the app changed it.
        assert_eq!(all_taken("abcdefgh", counts(0, 5, 30_000)), unsure);
        assert_eq!(all_taken("abcdefgh", counts(0, 4, 5)), unsure);
        assert_eq!(all_taken("abcdefgh", counts(6, 0, 30_000)), unsure, "it was emptied");
        assert_eq!(all_taken("abcdefgh", counts(0, 5, 0)), unsure);
        // UTF-16: two units for one character; a line break is two.
        let face = "a\u{1F600}b";
        assert_eq!(all_taken(face, counts(0, 4, 30_000)), Ok(()));
        assert_eq!(all_taken(face, counts(0, 3, 3)), unsure);
        assert_eq!(all_taken("a\r\nb", counts(0, 4, 30_000)), Ok(()));
        assert_eq!(all_taken("a\r\nb", counts(0, 3, 3)), unsure);
        // A rich edit may count a line break as one, and its limit otherwise.
        let rich = |after, limit| EditCounts { before: 0, after, limit, plain: false };
        assert_eq!(all_taken("a\r\nb", rich(3, 30_000)), Ok(()));
        assert_eq!(all_taken("a\r\nb", rich(2, 30_000)), unsure);
        assert_eq!(all_taken("abcdefgh", rich(5, 5)), unsure);
        assert_eq!(all_taken("a\r\nb", rich(3, 3)), unsure, "it may count the break as two and be full");
        assert_eq!(all_taken("abc", rich(3, 3)), Ok(()));
        // An ANSI edit counts bytes: three of the four of two characters.
        assert_eq!(all_taken("\u{4e2d}\u{6587}", rich(3, 3)), unsure);
    }

    #[test]
    fn background_refuses_focus_stealing_actions() {
        // #747: in Background mode, Focus and Press-on-a-field (which plans
        // to Focus) would steal the foreground window. Refuse recoverably.
        let button = UiaElement {
            control_type: control::BUTTON,
            patterns: Patterns {
                invoke: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let field = UiaElement {
            control_type: control::EDIT,
            patterns: Patterns {
                value: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let err = plan_act(&button, &AxAction::Focus, None, true).unwrap_err();
        assert!(err.starts_with("background_focus"), "{err}");
        let err = plan_act(&field, &AxAction::Press, None, true).unwrap_err();
        assert!(err.starts_with("background_focus"), "{err}");
        // Invoke and SetValue still run in Background.
        assert_eq!(plan_act(&button, &AxAction::Press, None, true).unwrap(), UiaAct::Invoke);
        assert!(matches!(
            plan_act(&field, &AxAction::Insert("x".into()), Some(""), true).unwrap(),
            UiaAct::SetValue(_)
        ));
        // Drive mode (background=false) keeps Focus.
        assert_eq!(plan_act(&button, &AxAction::Focus, None, false).unwrap(), UiaAct::Focus);
    }
}
