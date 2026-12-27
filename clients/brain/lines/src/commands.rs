//! The line grammar: one command per line, parsed as soon as its newline
//! arrives. Port of `skynet/commands.py` (parse_line, LineParser, the
//! 0-1000 grid), output for output: the same Command or Rejected, the same
//! canonical line, the same reason text (`tests/parity.rs`).
//!
//! Args stay a JSON map, as in Python's `Command.args`, so the brain's later
//! phases and the parity fixture read them the same way.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use skynet_pycompat::pattern::Flags;
use skynet_pycompat::re::{PyRe, group};
use skynet_pycompat::text::{self, is_printable, len, lower, prefix, repr, round, rstrip, strip, suffix};
use serde_json::{Map, Value, json};

use crate::draw;
use crate::keys::{ALIASES, is_key, is_modifier, normalize_key, parse_combo};
use crate::links::link_error;

pub const VERBS: &[&str] = &[
    "move", "click", "double", "drag", "scroll", "type", "press", "hold", "release", "wait", "inspect", "say", "done",
    "task", "note", "point", "focus", "open", "ink", "copy",
];
pub const VERB_ALIASES: &[(&str, &str)] = &[
    ("doubleclick", "double"),
    ("double_click", "double"),
    ("dblclick", "double"),
    ("rightclick", "click"),
    ("right_click", "click"),
    ("mouse_move", "move"),
    ("hover", "move"),
    ("key", "press"),
    ("hotkey", "press"),
    ("keypress", "press"),
    ("sleep", "wait"),
    ("finish", "done"),
    ("write", "type"),
];
pub const ELEMENT_VERBS: &[&str] = &["el_press", "el_type", "el_focus"];
pub const POINTER: &[&str] = &["move", "click", "double", "drag", "scroll", "inspect"];
pub const RECT_VERBS: &[&str] = &["inspect", "highlight", "copy"];
pub const STRING_VERBS: &[&str] = &["type", "say", "done", "note", "point", "open"];
pub const MAX_WAIT_MS: i64 = 10_000;
pub const MIN_COPY_PX: i64 = 8;
pub const MAX_TYPE_CHARS: usize = 2_000;
pub const MAX_POINT_CHARS: usize = 200;
pub const MAX_OPEN_CHARS: usize = 200;
pub const MAX_LABEL_CHARS: usize = 120;
pub const MAX_ELEMENT_ID: i64 = 100_000;
pub const GRID: i64 = 1000;
pub const NAME_KEYS: &[&str] = &["title", "label", "placeholder", "help", "id"];

/// Every verb the parser knows, drawing verbs included.
pub fn is_verb(v: &str) -> bool {
    VERBS.contains(&v) || draw::is_draw_verb(v)
}

/// `VERB_ALIASES`: the command aliases, then the drawing aliases (`rect` ...).
pub fn alias(v: &str) -> String {
    VERB_ALIASES
        .iter()
        .find(|(a, _)| *a == v)
        .map_or_else(|| draw::alias(v), |(_, b)| b.to_string())
}

pub fn is_coord_verb(v: &str) -> bool {
    POINTER.contains(&v) || ["point_at", "circle", "arrow", "highlight", "copy"].contains(&v)
}

/// The element table the model was shown this turn: `table` is its id
/// (null for a plain map), `items` the elements by number.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Elements {
    pub table: Value,
    pub items: BTreeMap<i64, Value>,
}

impl Elements {
    pub fn get(&self, n: i64) -> Option<&Value> {
        self.items.get(&n)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub verb: String,
    pub args: Map<String, Value>,
    pub raw: String,
    pub index: i64,
    /// The line as the model wrote it, when `raw` was rewritten.
    pub source: Option<String>,
}

impl Command {
    pub fn new(verb: &str, args: Map<String, Value>, raw: &str, index: i64) -> Command {
        Command {
            verb: verb.into(),
            args,
            raw: raw.into(),
            index,
            source: None,
        }
    }

    pub fn as_written(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.raw)
    }

    pub fn int(&self, k: &str) -> i64 {
        self.args.get(k).and_then(Value::as_i64).unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rejected {
    pub raw: String,
    pub reason: String,
    pub index: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    Command(Command),
    Rejected(Rejected),
}

impl Parsed {
    /// The shape the parity fixture uses for Python's result.
    pub fn to_json(&self) -> Value {
        match self {
            Parsed::Command(c) => json!({
                "verb": c.verb, "args": Value::Object(c.args.clone()), "raw": c.raw,
                "index": c.index, "source": c.source,
            }),
            Parsed::Rejected(r) => json!({"rejected": true, "raw": r.raw, "reason": r.reason, "index": r.index}),
        }
    }
}

pub(crate) fn rejected(raw: &str, reason: impl Into<String>, index: i64) -> Option<Parsed> {
    Some(Parsed::Rejected(Rejected {
        raw: raw.into(),
        reason: reason.into(),
        index,
    }))
}

macro_rules! args {
    ($($k:expr => $v:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut m = Map::new();
        $(m.insert($k.to_string(), json!($v));)*
        m
    }};
}
pub(crate) use args;

pub(crate) struct Res {
    pub prefix: PyRe,
    pub call: PyRe,
    pub verb: PyRe,
    pub num: PyRe,
    pub element: PyRe,
    pub point: PyRe,
    pub sep: PyRe,
    pub click_count: PyRe,
    pub task_id: PyRe,
    pub fence_tag: PyRe,
    pub longer_word: PyRe,
    pub two_word_click: PyRe,
    pub list_item: PyRe,
    pub two_word_page: PyRe,
    pub page_key: PyRe,
    pub spaced_call: PyRe,
    pub coordinate: PyRe,
    pub any_item: PyRe,
    pub phrase: PyRe,
    pub quoted_start: PyRe,
}

const NUM: &str = r"-?\d+(?:\.\d+)?";

pub(crate) fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| {
        let dotall = Flags {
            dotall: true,
            ..Flags::default()
        };
        let any_case = Flags {
            ignore_case: true,
            ..Flags::default()
        };
        Res {
            prefix: PyRe::plain(r"^\s*(?:[-*•>]+\s*|\d+[.)]\s+|`+)?"),
            call: PyRe::plain(r"^([A-Za-z_]+)\((.*)\)\s*;?$"),
            verb: PyRe::plain(r"([A-Za-z_]+)\b(.*)$"),
            num: PyRe::plain(NUM),
            element: PyRe::new(r"#(\d{1,6})\b(.*)$", dotall),
            point: PyRe::new(&format!(r"({NUM})[\s,]+({NUM})(.*)$"), dotall),
            sep: PyRe::plain(r"[\s,]+"),
            click_count: PyRe::plain(r"x[1-3]"),
            task_id: PyRe::plain(r"[0-9]{1,18}"),
            fence_tag: PyRe::plain(r"[A-Za-z0-9_-]+"),
            longer_word: PyRe::plain(r"-[A-Za-z]|'s\b"),
            two_word_click: PyRe::new(r"^(double|right)[- ]click\b", any_case),
            list_item: PyRe::plain(r"\s*(?:[-*•]+|\d+[.)])\s+[A-Z]"),
            two_word_page: PyRe::new(r"((?:[^\s+]+\s*\+\s*)*)page\s+(up|down)", any_case),
            page_key: PyRe::new(r"\bpage\s+(?:up|down)\b", any_case),
            spaced_call: PyRe::new(
                r"^((?:(?:double|right)[- ])?(?:\w*click|move|hover|drag|scroll|double))\s+\(([\d\s.,-]+)\)\s*;?$",
                any_case,
            ),
            coordinate: PyRe::plain(r"\d+(?:\.\d+)?"),
            any_item: PyRe::plain(r"\s*(?:[-*•]+|\d+[.)])\s+\S"),
            phrase: PyRe::new(r"(?:move\s+(?:on|ahead|along)|double\s+check)\b", any_case),
            quoted_start: PyRe::new(r#"("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')(.*)$"#, dotall),
        }
    })
}

/// Double-quoted, with the escapes `unquote` (and the Swift parser) read.
pub fn quote(text: &str) -> String {
    let s = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("\"{s}\"")
}

fn quoted(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    c.len() >= 2 && (c[0] == '"' || c[0] == '\'') && c[c.len() - 1] == c[0]
}

/// `_unquote`: strip, then drop matching quotes and read the escapes.
pub fn unquote(text: &str) -> String {
    let s = strip(text);
    if !quoted(s) {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let inner = &chars[1..chars.len() - 1];
    let mut out = String::new();
    let mut i = 0;
    while i < inner.len() {
        let ch = inner[i];
        if ch == '\\' && i + 1 < inner.len() {
            match inner[i + 1] {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                '\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
            i += 2;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// True when `text` opens a quote that never closes (a cut-off line).
fn unterminated_quote(text: &str) -> bool {
    let s: Vec<char> = strip(text).chars().collect();
    if s.is_empty() || !(s[0] == '"' || s[0] == '\'') {
        return false;
    }
    let mut i = 1;
    while i < s.len() {
        if s[i] == '\\' {
            i += 2;
            continue;
        }
        if s[i] == s[0] {
            return false;
        }
        i += 1;
    }
    true
}

fn clean(line: &str) -> String {
    let s: String = line
        .chars()
        .map(|c| match c {
            '“' | '”' | '„' => '"',
            '‘' | '’' => '\'',
            c => c,
        })
        .collect();
    let r = res();
    let s = strip(&s).to_string();
    let s = r.prefix.sub(&s, 1, |_| String::new());
    let s = strip(s.trim_end_matches('`')).to_string();
    // click(10, 20) / click 10,20 -> click 10 20
    let s = r.call.sub(&s, 0, |c| format!("{} {}", group(c, 1), group(c, 2)));
    // click (10, 20) -> click 10, 20
    let s = r.spaced_call.sub(&s, 0, |c| format!("{} {}", group(c, 1), group(c, 2)));
    // double-click 10 20 / right click 10 20 -> doubleclick 10 20
    r.two_word_click.sub(&s, 0, |c| format!("{}click", group(c, 1)))
}

/// A number token: `float()` then `round()`, within a 32-bit int, or None.
pub(crate) fn number(t: &str) -> Option<i64> {
    if !res().num.is_full(t) {
        return None;
    }
    let v = text::float(t)?;
    if !(-(2f64.powi(31))..=2f64.powi(31) - 1.0).contains(&v) {
        return None;
    }
    Some(round(v))
}

fn nums(tokens: &[&str], n: usize) -> Option<Vec<i64>> {
    if tokens.len() < n {
        return None;
    }
    tokens[..n].iter().map(|t| number(t)).collect()
}

fn starts_with_num(s: &str) -> bool {
    res().num.match_(s).is_some()
}

/// An optional quoted label after a point: "" when absent, None when the
/// tail is not one short quoted string.
fn label(tail: &str) -> Option<String> {
    let mut tail = strip(tail);
    if let Some(t) = tail.strip_prefix(':') {
        tail = strip(t);
    }
    if tail.is_empty() {
        return Some(String::new());
    }
    if !quoted(tail) {
        return None;
    }
    let text = text::squash(&unquote(tail));
    if len(&text) > MAX_LABEL_CHARS || !is_printable(&text) {
        return None;
    }
    Some(text)
}

/// The element's visible name: title, label, placeholder, help, then id.
pub fn element_name(el: &Value) -> String {
    for k in NAME_KEYS {
        if let Some(Value::String(v)) = el.get(*k) {
            let v = strip(v);
            if !v.is_empty() {
                return v.to_string();
            }
        }
    }
    String::new()
}

fn first_upper(word: &str) -> bool {
    word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

/// `_lost`: a line that does not parse was a command whatever else it says: a
/// pointer line with two numbers ("Click at 100, 200."), or a key line that
/// names a key ("Press Ctrl+S now.", "Press the Enter key."), or a line whose
/// argument is quoted (`Click: "Save".`, `Type "a" into the field`), unless the
/// quoted name goes on as a sentence (`Click "Save" to finish`).
fn lost(verb_word: &str, after: &str) -> bool {
    let r = res();
    let verb = alias(&verb_word.to_ascii_lowercase());
    if !["press", "hold", "release"].contains(&verb.as_str()) && r.longer_word.match_(after).is_some() {
        return false; // "Click-through", but "Press-and-hold Shift" names a key
    }
    let text_verb = verb == "type" || verb == "open";
    if (text_verb || ["click", "double", "move", "drag", "scroll", "press", "hold", "release", "focus"].contains(&verb.as_str()))
        && let Some(q) = r.quoted_start.match_(after.trim_start_matches([' ', ':', '(']))
        && (text_verb || !group(&q, 2).chars().any(char::is_alphanumeric))
    {
        return true;
    }
    if ["click", "double", "move", "drag", "scroll"].contains(&verb.as_str()) {
        let mut numbers = 0;
        r.coordinate.sub(after, 0, |_| {
            numbers += 1;
            String::new()
        });
        return numbers > 1;
    }
    if !["press", "hold", "release"].contains(&verb.as_str()) {
        return false;
    }
    let named = |k: &str| is_key(k) || ALIASES.iter().any(|(a, _)| *a == k);
    let first = after.split('+').next().unwrap_or_default();
    if named(&lower(strip(first).trim_end_matches(['.', '!', '?']))) || r.page_key.is_search(after) {
        return true;
    }
    after
        .split(|c: char| text::is_space(c) || "+.,!?:;\"'()".contains(c))
        .map(lower)
        .any(|w| len(&w) > 1 && (named(&w) || w == "mouse"))
}

/// The verbs of a list's steps that act on the screen (`STEP_VERBS`).
const STEP_VERBS: &[&str] = &[
    "click", "double", "drag", "type", "press", "hold", "scroll", "open", "move", "el_press", "el_type", "el_focus",
];
const EARLIER_STEP: &str =
    "an earlier step of this list is not a command, so it did not run; write one command per line, no numbering";

/// `_drops_a_step`: a capitalised list item that starts with an acting verb and
/// was taken for prose ("1. Open Chrome"), not a phrase ("- Double-check the
/// total").
fn drops_a_step(line: &str) -> bool {
    let r = res();
    let s = clean(line);
    let Some(m) = r.verb.match_(&s) else { return false };
    let verb = alias(&group(&m, 1).to_ascii_lowercase());
    r.list_item.match_(line).is_some()
        && (STEP_VERBS.contains(&verb.as_str()) || verb == "focus")
        && r.longer_word.match_(group(&m, 2)).is_none()
        && r.phrase.match_(group(&m, 0)).is_none()
}

/// `_sentence`: a line that starts with a verb and does not parse is clearly a
/// sentence of the reply, not a command line that was lost: a list item ("1.
/// Open Chrome", `item`) or a sentence with its full stop ("Click the
/// button.") that starts with a capital, a heading ("Click:"), a quoted name in
/// a sentence (`Click "Save" to finish`), or a phrase ("move on to the next
/// step", "Double-check the total"). Never when a number or `#N` follows, or
/// when it names a key or two numbers (`lost`): that was a command.
fn sentence(item: bool, verb_word: &str, after: &str) -> bool {
    let r = res();
    let rest = strip(after);
    if lost(verb_word, after) {
        return false;
    }
    if r.longer_word.match_(after).is_some() {
        return true;
    }
    if r.phrase.match_(&format!("{verb_word}{after}")).is_some() || rstrip(after) == ":" {
        return true;
    }
    if !first_upper(verb_word)
        || rest.starts_with(|c: char| matches!(c, '-' | '#') || c.is_ascii_digit())
        || unterminated_quote(rest)
    {
        return false;
    }
    let verb = alias(&verb_word.to_ascii_lowercase());
    if r.quoted_start.match_(rest).is_some() {
        return true;
    }
    if item {
        return true;
    }
    if ["press", "hold", "release"].contains(&verb.as_str()) && rest.split('+').all(|part| text::split(part).len() < 2) {
        return false; // `Press Ctrl+?`: a key, not the end of a sentence
    }
    rest.ends_with(['.', '!', '?'])
}

/// `_prose`: `sentence`, or any capitalised line of several words ("Move the
/// mouse to the button"), for the verbs whose arguments are places or quoted
/// text. The planner does not run the lines after a rejected command: they
/// were written for a screen that it was to change (`lost_verb` there).
fn prose(item: bool, verb_word: &str, after: &str) -> bool {
    let rest = strip(after);
    sentence(item, verb_word, after)
        || !lost(verb_word, after)
            && first_upper(verb_word)
            && text::split(rest).len() > 1
            && !rest.starts_with(|c: char| matches!(c, '-' | '#' | '"' | '\'') || c.is_ascii_digit())
}

#[allow(clippy::too_many_arguments)]
fn element_line(
    verb: &str,
    verb_raw: &str,
    verb_word: &str,
    rest: &str,
    raw: &str,
    index: i64,
    elements: Option<&Elements>,
    item: bool,
) -> Option<Parsed> {
    let bad = |reason: String| rejected(raw, reason, index);
    let Some(m) = res().element.match_(rest) else {
        return if prose(item, verb_word, rest) {
            None
        } else {
            bad(format!("{verb} needs #N (an element id from the table)"))
        };
    };
    let n = text::int(group(&m, 1))?;
    let tail = strip(group(&m, 2));
    if !(1..=MAX_ELEMENT_ID).contains(&n) {
        return bad(format!("no element #{n} in the table"));
    }
    let mut text_arg = None;
    let mut point_label = None;
    let kind;
    if verb == "point" {
        match label(tail) {
            Some(l) => point_label = Some(l),
            None => return bad("point #N takes an optional quoted label: point #N \"label\"".into()),
        }
        kind = "el_point";
    } else if verb == "press" || verb == "click" {
        if verb_raw == "rightclick" || verb_raw == "right_click" || !tail.is_empty() {
            return bad("press #N takes no options; use coordinates for right or multiple clicks".into());
        }
        kind = "el_press";
    } else if verb == "focus" {
        if !tail.is_empty() {
            return bad("focus #N takes no options".into());
        }
        kind = "el_focus";
    } else {
        let mut tail = tail;
        if let Some(t) = tail.strip_prefix(':') {
            tail = strip(t);
        }
        if !quoted(tail) {
            return bad("type #N needs quoted text: type #N \"text\"".into());
        }
        let t = unquote(tail);
        if t.is_empty() {
            return bad("type needs text".into());
        }
        if len(&t) > MAX_TYPE_CHARS {
            return bad(format!("type text longer than {MAX_TYPE_CHARS} chars"));
        }
        text_arg = Some(t);
        kind = "el_type";
    }
    let Some(elements) = elements else {
        return bad("no element table this turn; use coordinates".into());
    };
    let el = match elements.get(n) {
        Some(el @ Value::Object(_)) => el.clone(),
        _ => return bad(format!("no element #{n} in the table")),
    };
    if kind != "el_focus" && kind != "el_point" && el.get("enabled") == Some(&Value::Bool(false)) {
        return bad(format!("element #{n} is disabled"));
    }
    let mut a = args! {"el" => n, "element" => el.clone(), "table" => elements.table.clone()};
    let line = if kind == "el_point" {
        let l = point_label.unwrap_or_default();
        let shown = if l.is_empty() {
            prefix(&element_name(&el), MAX_LABEL_CHARS).to_string()
        } else {
            l.clone()
        };
        a.insert("label".into(), json!(shown));
        format!("point #{n}")
            + &if l.is_empty() {
                String::new()
            } else {
                format!(" {}", quote(&l))
            }
    } else if let Some(t) = text_arg {
        let line = format!("type #{n} {}", quote(&t));
        a.insert("text".into(), json!(t));
        line
    } else {
        format!("{} #{n}", if kind == "el_focus" { "focus" } else { "press" })
    };
    let mut cmd = Command::new(kind, a, &line, index);
    if raw != line {
        cmd.source = Some(raw.into());
    }
    Some(Parsed::Command(cmd))
}

/// The screenshot bounds a point must fall in (None: any non-negative point).
#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub width: Option<i64>,
    pub height: Option<i64>,
}

impl Bounds {
    pub fn contains(&self, x: i64, y: i64) -> bool {
        match (self.width, self.height) {
            (Some(w), Some(h)) => 0 <= x && x < w && 0 <= y && y < h,
            _ => x >= 0 && y >= 0,
        }
    }
}

/// Parse one line: None for blank lines and prose. `elements`: the table
/// the model was shown this turn; without it element lines are rejected.
/// `windows_keys`: the brain reads key names as on Windows.
pub fn parse_line(
    line: &str,
    width: Option<i64>,
    height: Option<i64>,
    index: i64,
    elements: Option<&Elements>,
    windows_keys: bool,
) -> Option<Parsed> {
    let r = res();
    let s = clean(line);
    if s.is_empty() || s.starts_with('#') || s.starts_with("//") {
        return None;
    }
    let m = r.verb.match_(&s)?;
    let verb_word = group(&m, 1).to_string();
    let verb_raw = verb_word.to_ascii_lowercase();
    let mut verb = alias(&verb_raw);
    let after = group(&m, 2);
    let mut rest = strip(after).to_string();
    if !VERBS.contains(&verb.as_str()) && !draw::is_draw_verb(&verb) {
        return None;
    }
    let raw = s.as_str();
    let item = r.list_item.match_(line).is_some();
    let refuse = |reason: String| rejected(raw, reason, index);
    // The line does not parse: rejected, unless it is a sentence.
    let bad = |reason: String| {
        if lost(&verb_word, after) {
            // `Press Ctrl + Foo now`, `Click at 100, 200.`: written as a command,
            // so that the planner counts it as lost whatever its capital says.
            return rejected(&format!("{verb_raw}{after}"), reason, index);
        }
        if sentence(item, &verb_word, after) { None } else { refuse(reason) }
    };
    let bounds = Bounds { width, height };

    if verb == "ink" {
        let sub = r.verb.match_(&rest);
        let sub_verb = match &sub {
            Some(c) => draw::alias(&lower(group(c, 1))),
            None => String::new(),
        };
        if !draw::is_draw_verb(&sub_verb) {
            return if first_upper(&verb_word) {
                None
            } else {
                bad("ink needs a shape: box, circle, arrow, line, pen, clear...".into())
            };
        }
        let new_rest = strip(group(sub.as_ref().unwrap(), 2)).to_string();
        verb = sub_verb;
        rest = new_rest;
    }

    if verb == "focus" || (["press", "click", "type", "point"].contains(&verb.as_str()) && rest.starts_with('#')) {
        return element_line(&verb, &verb_raw, &verb_word, &rest, raw, index, elements, item);
    }

    if verb == "point" && starts_with_num(&rest) {
        let pm = r.point.match_(&rest);
        let xy = pm.as_ref().and_then(|c| nums(&[group(c, 1), group(c, 2)], 2));
        let Some(xy) = xy else {
            return bad("point needs X Y: point X Y \"label\"".into());
        };
        if !bounds.contains(xy[0], xy[1]) {
            return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
        }
        let Some(l) = label(group(pm.as_ref().unwrap(), 3)) else {
            return bad("point X Y takes an optional quoted label: point X Y \"label\"".into());
        };
        return Some(Parsed::Command(Command::new(
            "point_at",
            args! {"x" => xy[0], "y" => xy[1], "label" => l},
            raw,
            index,
        )));
    }

    if draw::is_draw_verb(&verb) {
        return draw::parse(&verb, &verb_word, &rest, raw, index, bounds, elements);
    }

    if STRING_VERBS.contains(&verb.as_str()) {
        if (verb == "type" || verb == "open")
            && let Some(t) = rest.strip_prefix(':').map(strip)
            && r.quoted_start.match_(t).is_some()
        {
            rest = t.to_string(); // `Type: "x"` is a command, like `type: "x"`
        }
        let is_quoted = quoted(&rest);
        if !is_quoted && first_upper(&verb_word) {
            if (verb == "type" || verb == "open") && !prose(item, &verb_word, after) {
                // `Open Safari`: the lines after it were written for Safari.
                return bad(format!("{verb} needs quoted text: {verb} \"text\""));
            }
            return None; // "Type the query into..." is prose, not a command
        }
        if let Some(t) = rest.strip_prefix(':') {
            rest = strip(t).to_string();
        }
        if unterminated_quote(&rest) {
            return refuse("unterminated quoted string".into());
        }
        let t = unquote(&rest);
        if verb == "type" && t.is_empty() {
            return refuse("type needs text".into());
        }
        if verb == "type" && len(&t) > MAX_TYPE_CHARS {
            return refuse(format!("type text longer than {MAX_TYPE_CHARS} chars"));
        }
        if verb == "point" && !(!strip(&t).is_empty() && len(&t) <= MAX_POINT_CHARS && is_printable(&t)) {
            return refuse(format!(
                "point needs one short instruction (1-{MAX_POINT_CHARS} printable chars)"
            ));
        }
        if verb == "open" {
            if !(!strip(&t).is_empty() && len(&t) <= MAX_OPEN_CHARS && is_printable(&t)) {
                return refuse(format!(
                    "open needs an app, folder or link (1-{MAX_OPEN_CHARS} printable chars)"
                ));
            }
            if let Some(error) = link_error(&t) {
                return refuse(error.to_string());
            }
        }
        return Some(Parsed::Command(Command::new(&verb, args! {"text" => t}, raw, index)));
    }

    let tokens: Vec<&str> = r.sep.split(&rest).into_iter().filter(|t| !t.is_empty()).collect();
    let rewritten = |verb: &str, a: Map<String, Value>, line: String| {
        let mut c = Command::new(verb, a, &line, index);
        c.source = (line != s).then(|| s.clone());
        Some(Parsed::Command(c))
    };
    let cmd = |verb: &str, a: Map<String, Value>| Some(Parsed::Command(Command::new(verb, a, raw, index)));

    match verb.as_str() {
        "move" | "double" => {
            let Some(xy) = nums(&tokens, 2) else {
                return if prose(item, &verb_word, after) { None } else { bad(format!("{verb} needs X Y")) };
            };
            if !bounds.contains(xy[0], xy[1]) {
                return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
            }
            cmd(&verb, args! {"x" => xy[0], "y" => xy[1]})
        }
        "click" => {
            let Some(xy) = nums(&tokens, 2) else {
                return if prose(item, &verb_word, after) { None } else { bad("click needs X Y".into()) };
            };
            if !bounds.contains(xy[0], xy[1]) {
                return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
            }
            let mut button = if verb_raw == "rightclick" || verb_raw == "right_click" {
                "right".to_string()
            } else {
                "left".to_string()
            };
            let mut count = 1;
            for t in &tokens[2..] {
                let tl = lower(t);
                if ["left", "right", "middle"].contains(&tl.as_str()) {
                    button = tl;
                } else if r.click_count.is_full(&tl) {
                    count = text::int(suffix(&tl, 1)).unwrap_or(0);
                } else {
                    return bad(format!("unknown click option {}", repr(t)));
                }
            }
            if !(1..=3).contains(&count) {
                return bad("click count must be 1-3".into());
            }
            cmd(
                "click",
                args! {"x" => xy[0], "y" => xy[1], "button" => button, "count" => count},
            )
        }
        "drag" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("drag needs X1 Y1 X2 Y2".into());
            };
            if !(bounds.contains(v[0], v[1]) && bounds.contains(v[2], v[3])) {
                return bad("drag point outside screenshot".into());
            }
            cmd("drag", args! {"x1" => v[0], "y1" => v[1], "x2" => v[2], "y2" => v[3]})
        }
        "scroll" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("scroll needs X Y DX DY".into());
            };
            if !bounds.contains(v[0], v[1]) {
                return bad("scroll point outside screenshot".into());
            }
            cmd("scroll", args! {"x" => v[0], "y" => v[1], "dx" => v[2], "dy" => v[3]})
        }
        "inspect" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("inspect needs X Y W H".into());
            };
            if v[2] <= 0 || v[3] <= 0 {
                return bad("inspect needs positive W H".into());
            }
            cmd("inspect", args! {"x" => v[0], "y" => v[1], "w" => v[2], "h" => v[3]})
        }
        "copy" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("copy needs X Y W H".into());
            };
            if v[2] < MIN_COPY_PX || v[3] < MIN_COPY_PX {
                return bad(format!("copy needs W and H of at least {MIN_COPY_PX}"));
            }
            if !bounds.contains(v[0], v[1]) {
                return bad("copy region starts outside screenshot".into());
            }
            cmd("copy", args! {"x" => v[0], "y" => v[1], "w" => v[2], "h" => v[3]})
        }
        "press" => {
            if tokens.is_empty() {
                return bad("press needs KEY[+KEY]".into());
            }
            // `press ctrl+Page Down`: one key written as two words.
            let page = r.two_word_page.fullmatch(&rest);
            let keys = page.as_ref().map(|c| format!("{}page{}", group(c, 1), lower(group(c, 2))));
            let combo = match keys.as_deref().unwrap_or(&rest) {
                k if k.contains('+') => parse_combo(&k.replace(' ', ""), windows_keys),
                k if keys.is_some() => parse_combo(k, windows_keys),
                _ => parse_combo(tokens[0], windows_keys),
            };
            match (combo, keys) {
                (Some(combo), Some(keys)) => rewritten("press", args! {"keys" => combo}, format!("press {keys}")),
                (Some(combo), None) => cmd("press", args! {"keys" => combo}),
                (None, keys) => {
                    let shown = keys.unwrap_or_else(|| rest.clone());
                    let reason = format!("unknown key in {}", repr(&shown));
                    let parts: Vec<&str> = shown.split('+').collect();
                    if parts.len() > 1
                        && parts.iter().all(|part| text::split(part).len() < 2)
                        && !sentence(item, &verb_word, after)
                    {
                        return rejected(&format!("{verb_raw}{after}"), reason, index); // `Press Foo + Bar`
                    }
                    bad(reason)
                }
            }
        }
        "hold" | "release" => {
            if tokens.is_empty() {
                return bad(format!("{verb} needs KEY"));
            }
            if lower(tokens[0]) == "mouse" {
                let button = tokens.get(1).map_or("left".to_string(), |b| lower(b));
                if !["left", "right", "middle"].contains(&button.as_str()) {
                    return bad(format!("unknown mouse button {}", repr(tokens[1])));
                }
                return cmd(&verb, args! {"key" => "mouse", "button" => button, "modifier" => false});
            }
            if let Some(page) = r.two_word_page.fullmatch(&rest)
                && group(&page, 1).is_empty()
            {
                let key = format!("page{}", lower(group(&page, 2)));
                let line = format!("{verb} {key}");
                return rewritten(&verb, args! {"key" => key, "modifier" => false}, line);
            }
            match normalize_key(tokens[0], windows_keys) {
                Some(key) => {
                    let m = is_modifier(&key);
                    cmd(&verb, args! {"key" => key, "modifier" => m})
                }
                None if verb == "release" && lower(tokens[0]) == "all" => cmd("release", args! {"key" => "all"}),
                None => bad(format!("unknown key {}", repr(tokens[0]))),
            }
        }
        "wait" => {
            let Some(v) = nums(&tokens, 1) else {
                return bad("wait needs MS".into());
            };
            if !(0..=MAX_WAIT_MS).contains(&v[0]) {
                return bad(format!("wait must be 0-{MAX_WAIT_MS} ms"));
            }
            cmd("wait", args! {"ms" => v[0]})
        }
        "task" => {
            let (sub, tail) = rest.split_once(' ').unwrap_or((rest.as_str(), ""));
            let sub = lower(sub);
            if sub == "add" {
                if unterminated_quote(tail) {
                    return bad("unterminated quoted string".into());
                }
                let t = unquote(tail);
                if t.is_empty() {
                    return bad("task add needs text".into());
                }
                return cmd("task", args! {"op" => "add", "text" => t});
            }
            if sub == "activate" || sub == "done" {
                let tid = strip(tail).trim_matches('"');
                if !r.task_id.is_full(tid) {
                    return bad(format!("task {sub} needs a numeric ID"));
                }
                return cmd("task", args! {"op" => sub, "id" => text::int(tid)?});
            }
            bad("task needs add|activate|done".into())
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ coordinates

pub const PIXELS: &str = "pixels";
pub const NORM1000: &str = "norm1000";

/// 0-1000 grid -> [0, size - 1] pixels (same rule as Gemini computer use).
pub fn grid_to_px(value: i64, size: i64) -> i64 {
    let v = value.clamp(0, GRID - 1);
    ((v as f64 / GRID as f64 * size as f64) as i64).min(size - 1).max(0)
}

/// A width or height on the grid -> pixels, at least 1.
pub fn grid_len_to_px(value: i64, size: i64) -> i64 {
    round(value.clamp(0, GRID) as f64 / GRID as f64 * size as f64).max(1)
}

/// Canonical line for a pointer command (used after a coordinate change).
pub fn format_command(cmd: &Command) -> String {
    if draw::is_any_draw_verb(&cmd.verb) {
        return draw::format_line(cmd);
    }
    let a = |k: &str| cmd.int(k);
    match cmd.verb.as_str() {
        "move" | "double" => format!("{} {} {}", cmd.verb, a("x"), a("y")),
        "click" => {
            let button = cmd.args.get("button").and_then(Value::as_str).unwrap_or("");
            let count = a("count");
            let tail = format!(" {button}") + &if count > 1 { format!(" x{count}") } else { String::new() };
            format!("click {} {}{tail}", a("x"), a("y"))
        }
        "drag" => format!("drag {} {} {} {}", a("x1"), a("y1"), a("x2"), a("y2")),
        "scroll" => format!("scroll {} {} {} {}", a("x"), a("y"), a("dx"), a("dy")),
        v if RECT_VERBS.contains(&v) => format!("{v} {} {} {} {}", a("x"), a("y"), a("w"), a("h")),
        "point_at" => {
            let l = cmd.args.get("label").and_then(Value::as_str).unwrap_or("");
            format!("point {} {}", a("x"), a("y"))
                + &if l.is_empty() {
                    String::new()
                } else {
                    format!(" {}", quote(l))
                }
        }
        _ => cmd.raw.clone(),
    }
}

/// A command written on the 0-1000 grid, in frame pixels.
pub fn grid_to_frame(cmd: Command, width: i64, height: i64) -> Parsed {
    if draw::is_any_draw_verb(&cmd.verb) {
        return draw::to_frame(cmd, width, height);
    }
    if !is_coord_verb(&cmd.verb) {
        return Parsed::Command(cmd);
    }
    let mut a = cmd.args.clone();
    for (kx, ky) in [("x", "y"), ("x1", "y1"), ("x2", "y2")] {
        if let (Some(x), Some(y)) = (a.get(kx).and_then(Value::as_i64), a.get(ky).and_then(Value::as_i64)) {
            a.insert(kx.into(), json!(grid_to_px(x, width)));
            a.insert(ky.into(), json!(grid_to_px(y, height)));
        }
    }
    if RECT_VERBS.contains(&cmd.verb.as_str()) {
        let w = a.get("w").and_then(Value::as_i64).unwrap_or(0);
        let h = a.get("h").and_then(Value::as_i64).unwrap_or(0);
        a.insert("w".into(), json!(grid_len_to_px(w, width)));
        a.insert("h".into(), json!(grid_len_to_px(h, height)));
    }
    let mut out = Command::new(&cmd.verb, a, &cmd.raw, cmd.index);
    out.source = Some(cmd.raw.clone());
    out.raw = format_command(&out);
    Parsed::Command(out)
}

/// Feed streamed text; get complete, validated commands back immediately.
#[derive(Debug, Clone)]
pub struct LineParser {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub buffer: String,
    pub count: i64,
    pub in_fence: bool,
    pub prose: Vec<String>,
    pub space: String,
    pub elements: Option<Elements>,
    pub windows_keys: bool,
    /// An item of the reply's list that reads like a command was taken for
    /// prose (`drops_a_step`).
    pub dropped_item: bool,
}

impl LineParser {
    pub fn new(
        width: Option<i64>,
        height: Option<i64>,
        space: &str,
        elements: Option<Elements>,
        windows_keys: bool,
    ) -> Result<LineParser, String> {
        if space != PIXELS && space != NORM1000 {
            return Err(format!(
                "unknown coordinate space {}; use one of ('pixels', 'norm1000')",
                repr(space)
            ));
        }
        if space == NORM1000 && !matches!((width, height), (Some(w), Some(h)) if w > 0 && h > 0) {
            let show = |v: Option<i64>| v.map_or("None".to_string(), |v| v.to_string());
            return Err(format!(
                "norm1000 needs the frame width and height, got {}x{}",
                show(width),
                show(height)
            ));
        }
        Ok(LineParser {
            width,
            height,
            buffer: String::new(),
            count: 0,
            in_fence: false,
            prose: vec![],
            space: space.into(),
            elements,
            windows_keys,
            dropped_item: false,
        })
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<Parsed> {
        self.buffer.push_str(chunk);
        let mut out = vec![];
        while let Some(i) = self.buffer.find('\n') {
            let line = self.buffer[..i].to_string();
            self.buffer = self.buffer[i + 1..].to_string();
            out.extend(self.line(&line));
        }
        out
    }

    pub fn flush(&mut self) -> Vec<Parsed> {
        let line = std::mem::take(&mut self.buffer);
        if strip(&line).is_empty() {
            vec![]
        } else {
            self.line(&line)
        }
    }

    fn line(&mut self, line: &str) -> Vec<Parsed> {
        let stripped = strip(line).to_string();
        let mut line = line.to_string();
        if stripped.starts_with("```") {
            self.in_fence = !self.in_fence;
            let rest = strip(stripped.trim_start_matches('`')).to_string();
            // ```text -> language tag, ignore; ```click 1 2``` -> command
            if rest.is_empty() || res().fence_tag.is_full(&rest) && !is_verb(&lower(&rest)) {
                return vec![];
            }
            line = rest;
        }
        let p = if self.space == NORM1000 {
            let p = parse_line(
                &line,
                Some(GRID + 1),
                Some(GRID + 1),
                self.count,
                self.elements.as_ref(),
                self.windows_keys,
            );
            match p {
                Some(Parsed::Command(c)) => Some(grid_to_frame(c, self.width.unwrap(), self.height.unwrap())),
                other => other,
            }
        } else {
            parse_line(
                &line,
                self.width,
                self.height,
                self.count,
                self.elements.as_ref(),
                self.windows_keys,
            )
        };
        match p {
            None => {
                self.dropped_item |= drops_a_step(&line);
                if !stripped.is_empty() {
                    self.prose.push(stripped);
                }
                vec![]
            }
            Some(p) => {
                self.count += 1;
                if self.dropped_item
                    && let Parsed::Command(c) = &p
                    && STEP_VERBS.contains(&c.verb.as_str())
                    && res().any_item.match_(&line).is_some()
                {
                    // `1. Open Chrome`, `2. Type "x"`, `3. Press Enter`: the first did
                    // not run, so the next steps of the list would act somewhere else.
                    let said = c.as_written();
                    let raw = format!("{}{}", said[..1].to_ascii_lowercase(), &said[1..]);
                    return rejected(&raw, EARLIER_STEP, c.index).into_iter().collect();
                }
                vec![p]
            }
        }
    }
}
