//! Resolve a spoken target ("the search field", "the second result") to a
//! point (`live/resolve.py`).
//!
//! Order, cheapest first:
//! 1. the one element of the accessibility tree that goes by exactly that name
//!    (`ax.query`: no model, a few ms);
//! 2. a choice question over the numbered AX list (the decider, text only);
//! 3. a grounding model on the newest frame (`grounder` in the config).
//!
//! The Live model never sends raw coordinates it is unsure of: it names the
//! target and this module finds it. What none of them is sure of is not
//! clicked: the model gets what it could be (`Look::Unsure`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use skynet_lines::commands::{GRID, POINTER, Parsed, grid_to_frame, parse_line};
use serde_json::{Map, Value};

use crate::decider::{Decider, Kind, Question};
use crate::frames::Frame;
use crate::provider::{Image, Message, Provider, Request};
use crate::session::Session;

pub type Candidate = Map<String, Value>;

/// What the roles of the three clients are to the matcher (AX names from
/// macOS, the others from `uia.rs` and `atspi.rs`). Any other role is no
/// target of its own (a group, a window, a document): "".
fn kind_of(role: &str) -> &'static str {
    match role {
        "AXTextField" | "AXTextArea" | "AXSearchField" | "field" => "field",
        "AXComboBox" | "combobox" => "combobox",
        "AXButton" | "button" => "button",
        "AXMenuButton" | "AXPopUpButton" => "menubutton",
        "AXLink" | "link" => "link",
        "AXCheckBox" | "checkbox" => "checkbox",
        "AXRadioButton" | "radio" => "radio",
        "AXTab" | "tab" => "tab",
        "AXMenuItem" | "AXMenuBarItem" | "menuitem" => "menuitem",
        "AXSlider" | "slider" => "slider",
        "AXRow" | "row" => "row",
        "AXCell" | "cell" => "cell",
        "AXDisclosureTriangle" => "disclosure",
        "AXImage" | "image" => "image",
        "AXStaticText" | "text" => "text",
        _ => "",
    }
}

const FIELDS: &[&str] = &["field", "combobox"];
/// Before the rows, cells and pictures they sit in or hold.
const CONTROLS: &[&str] =
    &["field", "combobox", "button", "menubutton", "link", "checkbox", "radio", "tab", "menuitem", "slider"];
const ROWS: &[&str] = &["row", "cell"];
/// The buttons of a title bar are not what "the first button" means. (By name,
/// or by the id Windows gives them in any language.)
const CAPTIONS: &[&str] = &[
    "minimize", "minimise", "maximize", "maximise", "minimize restore", "maximize restore", "restore", "restore down",
    "close", "zoom", "full screen", "help", "context help", "system",
];
/// "The second result", "the third item", "the last one": of the list there is.
const THINGS: &[&str] = &["result", "item", "one"];
/// What else those words can mean, when the screen has it beside the list.
const PICKS: &[&str] = &["image", "radio", "checkbox"];
/// The first word of a link that is no result, but leads to more of them.
const PAGERS: &[&str] = &["more", "next", "previous", "show", "load", "see"];
/// Lined up: this close at the top or at the left, in frame pixels.
const ALIGNED: f64 = 4.0;
/// A client sends at most this many elements (`privacy.rs`; LiveSupport.swift)
/// and does not say whether there were more: nothing is counted in a list that
/// full.
const CUT_AT: [usize; 2] = [150, 300];
const STOP: &[&str] = &[
    "the", "a", "an", "on", "in", "of", "to", "at", "for", "please", "that", "this", "it", "one", "item", "element",
    "named", "called", "labeled", "with", "list", "page", "screen", "window", "click", "open", "press", "tap",
];

/// Around a name: "click the Save button on the page, please".
const LEAD: &[&str] = &["click", "press", "tap", "open", "please", "the", "a", "an", "this", "that", "on", "to"];
const NAMED: &[&str] = &["named", "called", "labeled", "labelled"];
const ARTICLES: &[&str] = &["the", "a", "an", "this", "that", "please", "text"];
const PLACES: &[&str] = &["page", "screen", "window", "list"];
/// Characters outside ASCII that end a word, as inclusive ranges: spaces,
/// punctuation, arrows, icons and emoji. Everything else there belongs to a
/// word, whatever its script (`live/resolve.py` has the same table).
const NOT_WORD: &[(u32, u32)] = &[
    (0x80, 0xA9), (0xAB, 0xB4), (0xB6, 0xB9), (0xBB, 0xBF), (0xD7, 0xD7), (0xF7, 0xF7),
    (0x60C, 0x60C), (0x61B, 0x61F), (0x964, 0x965), (0x2000, 0x2BFF), (0x2E00, 0x2E7F),
    (0x3000, 0x3004), (0x3008, 0x3020), (0x3030, 0x3030), (0xE000, 0xF8FF), (0xFE00, 0xFE6F),
    (0xFF00, 0xFF0F), (0xFF1A, 0xFF20), (0xFF3B, 0xFF40), (0xFF5B, 0xFF65), (0x1F000, 0x1FAFF),
];
/// Signs that can be all there is to a name ("+", "×"): words of their own.
const SIGNS: &str = "+&#@%$*=<>|~^×÷−←↑→↓✕✖✓✔";
/// How many elements a description could mean are told to the model.
const MAX_OPTIONS: usize = 8;

fn ordinal(w: &str) -> Option<i64> {
    Some(match w {
        "first" | "1st" => 1,
        "second" | "2nd" => 2,
        "third" | "3rd" => 3,
        "fourth" | "4th" => 4,
        "fifth" | "5th" => 5,
        "sixth" | "6th" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        "last" => -1,
        _ => return None,
    })
}

fn role_words(w: &str) -> Option<&'static [&'static str]> {
    Some(match w {
        "field" | "box" | "input" | "textbox" | "searchbox" | "bar" => FIELDS,
        "button" => &["button", "menubutton"],
        "link" => &["link"],
        "checkbox" => &["checkbox"],
        "radio" => &["radio"],
        "tab" => &["tab", "radio"],
        "menu" => &["menuitem", "menubutton"],
        "row" => ROWS,
        _ => return None,
    })
}

fn in_word(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_lowercase() || c.is_ascii_digit();
    }
    let n = c as u32;
    !NOT_WORD.iter().any(|&(a, b)| a <= n && n <= b)
}

/// The words of any script and the signs, lower case, a plural `s` dropped
/// (`words`).
pub fn words(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    for c in text.to_lowercase().chars().chain(std::iter::once(' ')) {
        if in_word(c) {
            cur.push(c);
            continue;
        }
        if !cur.is_empty() {
            let mut w = std::mem::take(&mut cur);
            if w.is_ascii() && w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") {
                w.pop();
            }
            out.push(w);
        }
        if SIGNS.contains(c) {
            out.push(c.to_string());
        }
    }
    out
}

/// Python's `str(v or "")` for the values a candidate holds.
fn text_of(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(true)) => "True".into(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Python's `bool(v)`.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn num(c: &Candidate, k: &str, default: f64) -> f64 {
    c.get(k).and_then(Value::as_f64).unwrap_or(default)
}

fn role(c: &Candidate) -> String {
    c.get("role").and_then(Value::as_str).unwrap_or_default().to_string()
}

/// What its role is, whatever the system ("": no target of its own).
fn kind(c: &Candidate) -> &'static str {
    kind_of(c.get("role").and_then(Value::as_str).unwrap_or_default())
}

pub fn disabled(c: &Candidate) -> bool {
    c.get("enabled") == Some(&Value::Bool(false))
}

pub fn candidate_text(c: &Candidate) -> String {
    ["title", "label", "placeholder", "id", "value"].iter().map(|k| text_of(c.get(*k))).collect::<Vec<_>>().join(" ")
}

/// `AXButton 'Search'`.
pub fn describe(c: &Candidate) -> String {
    let name = ["title", "label", "placeholder", "id"]
        .iter()
        .map(|k| text_of(c.get(*k)))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    format!("{}{}", format!("{} '{name}'", role(c)).trim(), if disabled(c) { " (disabled)" } else { "" })
}

/// What `look` made of a description: indexes into the candidates.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Match {
    pub found: Option<usize>,
    pub score: f64,
    /// What else it could be, in reading order.
    pub options: Vec<usize>,
    /// The options all go by exactly this name.
    pub tie: bool,
}

type Roles = BTreeSet<&'static str>;
type Rect = (f64, f64, f64, f64);

fn usable(c: &Candidate) -> bool {
    num(c, "w", 1.0) > 0.0 && num(c, "h", 1.0) > 0.0
}

fn rect(c: &Candidate) -> Rect {
    (num(c, "x", 0.0), num(c, "y", 0.0), num(c, "w", 1.0), num(c, "h", 1.0))
}

/// Reading order: rows of 8 px, then left to right.
fn by_place(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    let key = |c: &Candidate| (py_round(num(c, "y", 0.0) / 8.0), num(c, "x", 0.0));
    key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal)
}

/// The kinds these role words mean together; None: there are none. Two can be
/// one ("the radio button" is no push button; Windows and Linux call a menu
/// button a button). Any others side by side mean what
/// both do ("menu button"), which can be nothing.
fn meant(run: &[&str]) -> Option<Roles> {
    let sets: Vec<Roles> = run.iter().filter_map(|w| role_words(w)).map(|r| r.iter().copied().collect()).collect();
    match run {
        ["radio", "button"] => Some(["radio"].into()),
        ["tab", "button"] => role_words("tab").map(|r| r.iter().copied().collect()),
        ["menu", "button"] => role_words("button").map(|r| r.iter().copied().collect()),
        _ => sets.into_iter().reduce(|a, b| &a & &b),
    }
}

/// The names a description may mean, the fullest first: (words left out, the
/// name, the kinds those meant). "the Save button" is a control named "the Save
/// button", or a button named "Save".
fn variants(toks: &[String]) -> Vec<(usize, Vec<String>, Option<Roles>)> {
    let mut fronts = vec![(0, vec![])];
    let mut roles: Vec<&str> = vec![];
    for (i, t) in toks.iter().enumerate() {
        if role_words(t).is_some() {
            roles.push(t);
        } else if !LEAD.contains(&t.as_str()) && !NAMED.contains(&t.as_str()) {
            break;
        }
        fronts.push((i + 1, roles.clone()));
    }
    let mut backs = vec![(toks.len(), vec![])];
    let (mut n, mut roles) = (toks.len(), vec![]);
    while n > 0 {
        let at = |i: usize| toks[i].as_str();
        if role_words(at(n - 1)).is_some() {
            roles.insert(0, at(n - 1));
            n -= 1;
        } else if ["please", "element", "item"].contains(&at(n - 1)) {
            n -= 1;
        } else if n > 3
            && PLACES.contains(&at(n - 1))
            && ["the", "this"].contains(&at(n - 2))
            && ["on", "in"].contains(&at(n - 3))
        {
            n -= 3;
        } else {
            break;
        }
        backs.push((n, roles.clone()));
    }
    let mut out = vec![];
    for (a, ra) in &fronts {
        for (b, rb) in backs.iter().filter(|(b, _)| a < b) {
            out.push((a + toks.len() - b, toks[*a..*b].to_vec(), meant(&[&ra[..], &rb[..]].concat())));
        }
    }
    out.sort_by_key(|v| v.0);
    out
}

/// Without the mark of a required field ("Last name *").
fn bare(mut name: Vec<String>) -> Vec<String> {
    while name.len() > 1 && name.last().is_some_and(|w| w == "*") {
        name.pop();
    }
    name
}

fn names(c: &Candidate) -> Vec<Vec<String>> {
    let value = if kind(c) == "text" { Some("value") } else { None };
    let given = ["title", "label", "placeholder"].into_iter().chain(value).map(|k| text_of(c.get(k)));
    given.filter(|s| !s.is_empty()).map(|s| bare(words(&s))).collect()
}

/// What sits in an open menu, popover, sheet or dialog comes first: it is on
/// top, and the same name behind it may be covered. Then controls, before
/// plain text and what cannot be clicked.
fn on_top(some: Vec<usize>, cands: &[Candidate]) -> Vec<usize> {
    let first = |some: Vec<usize>, which: &dyn Fn(&Candidate) -> bool| {
        let hits: Vec<usize> = some.iter().copied().filter(|&i| which(&cands[i])).collect();
        if hits.is_empty() { some } else { hits }
    };
    let some = first(some, &|c| c.get("layer").is_some_and(truthy));
    first(some, &|c| !["", "text"].contains(&kind(c)))
}

/// The point is on this element.
pub fn covers(c: &Candidate, x: f64, y: f64) -> bool {
    let (cx, cy, w, h) = rect(c);
    cx <= x && x < cx + w && cy <= y && y < cy + h
}

fn holds(a: &Candidate, b: &Candidate) -> bool {
    let (x, y, w, h) = rect(b);
    covers(a, x + w / 2.0, y + h / 2.0)
}

/// All of `a` is in `b`, on the same layer.
fn inside(a: &Candidate, b: &Candidate) -> bool {
    let ((ax, ay, aw, ah), (bx, by, bw, bh)) = (rect(a), rect(b));
    let within = bx - 2.0 <= ax && by - 2.0 <= ay && ax + aw <= bx + bw + 2.0 && ay + ah <= by + bh + 2.0;
    within && ["layer", "dialog"].iter().all(|k| a.get(*k) == b.get(*k))
}

/// On a layer that lies over the window. (A dialog can lie behind another.)
fn open(c: &Candidate) -> bool {
    c.get("layer").is_some_and(|l| truthy(l) && l != "dialog")
}

/// What an open menu has over the element `c` at this point (its index). A menu
/// item counts on every system: Windows and Linux do not tell a `layer`.
pub fn over(c: &Candidate, cands: &[Candidate], x: i64, y: i64) -> Option<usize> {
    let (px, py) = (x as f64, y as f64);
    let covers_it = |o: &Candidate| {
        let same = kind(o) == kind(c);
        if std::ptr::eq(o, c) || !usable(o) || kind(o).is_empty() || !covers(o, px, py) {
            return false;
        }
        if kind(o) != "menuitem" && (!open(o) || o.get("layer") == c.get("layer")) {
            return false;
        }
        if same && !covers(c, px, py) {
            return false; // beside it in the menu
        }
        if inside(o, c) && CONTROLS.contains(&kind(c)) {
            return false; // a part of it, which `Resolver::found` tells
        }
        // The same, or the text of the item.
        !((inside(o, c) || inside(c, o)) && (same || (!names(c).is_empty() && names(o) == names(c))))
    };
    (0..cands.len()).filter(|&i| covers_it(&cands[i])).min_by(|&a, &b| inner(&cands[a], &cands[b]))
}

/// The control before what it sits in, and the smaller before the larger.
fn inner(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    let key = |c: &Candidate| {
        let (_, _, w, h) = rect(c);
        (!CONTROLS.contains(&kind(c)), w * h)
    };
    key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal)
}

/// The element a click at this point is for: one of an open menu before what it
/// covers. (A dialog can lie behind another window.)
fn smallest_at(cands: &[Candidate], x: i64, y: i64) -> Option<&Candidate> {
    let there: Vec<&Candidate> =
        cands.iter().filter(|c| usable(c) && !kind(c).is_empty() && covers(c, x as f64, y as f64)).collect();
    let on_top = there.iter().any(|c| open(c));
    there.into_iter().filter(|c| !on_top || open(c)).min_by(|a, b| inner(a, b))
}

/// The one control all of these are (a link in a cell of the same name).
fn one_control(some: &[usize], cands: &[Candidate]) -> Option<usize> {
    let best = *some.iter().min_by(|&&a, &&b| inner(&cands[a], &cands[b]))?;
    some.iter().all(|&i| i == best || holds(&cands[i], &cands[best])).then_some(best)
}

/// Each control once, without the cells and rows of the same name round it.
fn apart(some: Vec<usize>, cands: &[Candidate]) -> Vec<usize> {
    let round = |i: usize, j: usize| j != i && holds(&cands[i], &cands[j]) && inner(&cands[j], &cands[i]).is_lt();
    some.iter().copied().filter(|&i| !some.iter().any(|&j| round(i, j))).collect()
}

/// A button of a title bar, or named like one.
fn caption(c: &Candidate) -> bool {
    if kind(c) != "button" {
        return false;
    }
    let mut all = names(c);
    all.push(words(&text_of(c.get("id"))));
    all.into_iter().any(|n| {
        let name: Vec<String> = n.into_iter().filter(|w| w != "button").collect();
        CAPTIONS.contains(&name.join(" ").as_str())
    })
}

/// What looks like the buttons of a title bar, whatever they are called: small,
/// edge to edge, in the top right corner of all there is.
fn bar(cands: &[Candidate]) -> Vec<usize> {
    let top = cands.iter().map(|c| rect(c).1).fold(f64::MAX, f64::min);
    let mut end = cands.iter().map(|c| rect(c).0 + rect(c).2).fold(f64::MIN, f64::max);
    let mut high: Vec<usize> =
        (0..cands.len()).filter(|&i| kind(&cands[i]) == "button" && rect(&cands[i]).1 <= top + 2.0 * ALIGNED).collect();
    high.sort_by(|&a, &b| rect(&cands[b]).0.total_cmp(&rect(&cands[a]).0));
    let mut run = vec![];
    for i in high {
        let (x, _, w, h) = rect(&cands[i]);
        if w > 2.0 * h || end - x - w > (if run.is_empty() { 3.0 * ALIGNED } else { 2.0 }) {
            break;
        }
        run.push(i);
        end = x;
    }
    if (2..=4).contains(&run.len()) { run } else { vec![] }
}

/// These in order when they are one clear group: of one kind, lined up in one
/// column or one row (`down`: a column only), with fairly even gaps. Else
/// nothing.
fn line(some: &[usize], cands: &[Candidate], down: bool) -> Vec<usize> {
    let same = |f: &dyn Fn(&Candidate) -> String| some.windows(2).all(|w| f(&cands[w[0]]) == f(&cands[w[1]]));
    if some.len() < 2 || !same(&|c| kind(c).into()) || !same(&|c| text_of(c.get("dialog"))) {
        return vec![];
    }
    // Where it is across the line, where along it, and how long it is there.
    let place = |i: usize, column: bool| {
        let (x, y, w, h) = rect(&cands[i]);
        if column { (x, y, h) } else { (y, x, w) }
    };
    let spread = |v: &[f64]| v.iter().copied().fold(f64::MIN, f64::max) - v.iter().copied().fold(f64::MAX, f64::min);
    let rows = ROWS.contains(&kind(&cands[some[0]]));
    let ways: &[bool] = if rows || down { &[true] } else { &[true, false] };
    for &column in ways {
        if spread(&some.iter().map(|&i| place(i, column).0).collect::<Vec<_>>()) > ALIGNED {
            continue;
        }
        let mut line = some.to_vec();
        line.sort_by(|&a, &b| place(a, column).1.total_cmp(&place(b, column).1));
        let gaps: Vec<f64> = line
            .windows(2)
            .map(|w| {
                let ((_, a, long), (_, b, _)) = (place(w[0], column), place(w[1], column));
                b - a - long
            })
            .collect();
        let least = gaps.iter().copied().fold(f64::MAX, f64::min);
        let large = gaps.iter().copied().fold(f64::MIN, f64::max);
        let small = least.max(0.0);
        if least < -2.0 || large - small > ALIGNED.max(small / 10.0) {
            continue;
        }
        // Two have but one gap: not across half the window.
        let high = some.iter().map(|&i| rect(&cands[i]).3).fold(f64::MIN, f64::max);
        if line.len() == 2 && large > 3.0 * high {
            continue;
        }
        // The rows of one list are equally wide.
        if rows && spread(&some.iter().map(|&i| rect(&cands[i]).2).collect::<Vec<_>>()) > 2.0 * ALIGNED {
            continue;
        }
        return line;
    }
    vec![]
}

/// The one an ordinal means, when these are one clear group (`line`).
fn counted(ord: i64, some: Vec<usize>, cands: &[Candidate], down: bool) -> Option<usize> {
    let mut some = apart(on_top(some, cands), cands);
    // A row of nothing but the buttons of a title bar, above all the others.
    let y = |i: usize| rect(&cands[i]).1;
    let others = some.iter().copied().filter(|&i| !caption(&cands[i])).map(y).reduce(f64::min);
    some.retain(|&i| !(caption(&cands[i]) && others.is_some_and(|o| y(i) < o - ALIGNED)));
    let of = line(&some, cands, down);
    let i = if ord == -1 { *of.last()? } else { *of.get((ord - 1) as usize)? };
    if caption(&cands[of[0]]) || caption(&cands[i]) {
        return None; // a title bar begins no list, and nobody asks for its buttons so
    }
    let bar = bar(cands);
    (!of.iter().any(|i| bar.contains(i))).then_some(i)
}

/// Not the cells in the rows; other cells are of another list: nothing.
fn rows_only(some: Vec<usize>, cands: &[Candidate]) -> Vec<usize> {
    let kinds: Roles = some.iter().map(|&i| kind(&cands[i])).collect();
    if kinds != ROWS.iter().copied().collect() {
        return some;
    }
    let (lines, cells): (Vec<usize>, Vec<usize>) = some.into_iter().partition(|&i| kind(&cands[i]) == "row");
    let loose = cells.iter().any(|&c| !lines.iter().any(|&r| holds(&cands[r], &cands[c])));
    if loose { vec![] } else { lines }
}

/// The rows on the screen, or its links when it has no rows; both, when there
/// are links beside the rows (which is no clear list). Nothing with a menu open:
/// its items are meant (Windows and Linux do not tell a `layer`).
fn the_list(some: &[usize], cands: &[Candidate]) -> Vec<usize> {
    let items: Vec<Rect> = some.iter().filter(|&&i| kind(&cands[i]) == "menuitem").map(|&i| rect(&cands[i])).collect();
    let below = items.iter().any(|a| items.iter().any(|b| (a.0 - b.0).abs() <= ALIGNED && b.1 - a.1 > ALIGNED));
    if below || some.iter().any(|&i| open(&cands[i])) {
        return vec![];
    }
    let rows: Vec<usize> = some.iter().copied().filter(|&i| ROWS.contains(&kind(&cands[i]))).collect();
    let any = !rows.is_empty();
    let mut out = rows_only(rows, cands);
    if any && out.is_empty() {
        return out;
    }
    let in_row = |i: usize| out.iter().any(|&r| holds(&cands[r], &cands[i]));
    let links: Vec<usize> = some.iter().copied().filter(|&i| kind(&cands[i]) == "link" && !in_row(i)).collect();
    out.extend(links);
    out
}

/// A whole word of it (of scripts without spaces, a part).
fn whole(w: &str, names: &BTreeSet<String>) -> bool {
    names.contains(w) || (!w.is_ascii() && names.iter().any(|x| x.contains(w)))
}

fn hits(w: &str, names: &BTreeSet<String>) -> bool {
    names.iter().any(|x| {
        let (n, m) = (w.chars().count(), x.chars().count());
        let (short, long, len) = if n <= m { (w, x.as_str(), n) } else { (x.as_str(), w, m) };
        // No spaces between the words of some scripts.
        x == w || if short.is_ascii() { len > 2 && long.starts_with(short) } else { len > 1 && long.contains(short) }
    })
}

/// Which candidate a description means. Only one that goes by exactly that
/// name is found, or one counted out of one clear group ("second result"). The rest
/// (several of that name, names that only share words with it) are options.
pub fn look(target: &str, cands: &[Candidate]) -> Match {
    let toks = bare(words(target));
    let usable: Vec<usize> = (0..cands.len()).filter(|&i| usable(&cands[i])).collect();
    let named: BTreeMap<usize, Vec<Vec<String>>> = usable.iter().map(|&i| (i, names(&cands[i]))).collect();
    let has_role = |i: usize, roles: &Roles| roles.contains(kind(&cands[i]));
    let exact = |toks: &[String]| -> Vec<usize> {
        let all = variants(toks);
        for same in all.chunk_by(|a, b| a.0 == b.0) {
            let goes_by = |i: usize| same.iter().any(|(_, name, roles)| named[&i].contains(name) && roles.as_ref().is_none_or(|r| has_role(i, r)));
            let hits: Vec<usize> = usable.iter().copied().filter(|&i| goes_by(i)).collect();
            if !hits.is_empty() {
                return hits;
            }
        }
        vec![]
    };
    let options = |some: &[usize]| -> Vec<usize> {
        let mut some: Vec<usize> = some.iter().copied().take(MAX_OPTIONS).collect();
        some.sort_by(|&a, &b| by_place(&cands[a], &cands[b]));
        some
    };

    // The options round the place that was asked for.
    let near = |some: &[usize], ord: i64| -> Vec<usize> {
        let mut some = some.to_vec();
        some.sort_by(|&a, &b| by_place(&cands[a], &cands[b]));
        let last = some.len().saturating_sub(MAX_OPTIONS);
        let start = if ord == -1 { last } else { last.min((ord as usize - 1).saturating_sub(MAX_OPTIONS / 2)) };
        some.into_iter().skip(start).take(MAX_OPTIONS).collect()
    };

    let hit = on_top(exact(&toks), cands);
    if !hit.is_empty() {
        return match one_control(&hit, cands) {
            Some(i) => Match { found: Some(i), score: 1.0, ..Match::default() },
            None => Match { options: options(&hit), tie: true, ..Match::default() },
        };
    }

    // ("Last name" is a name, whatever else is there.)
    let counts = |i: usize| ordinal(&toks[i]).filter(|_| toks.get(i + 1).is_none_or(|t| t != "name"));
    let places: Vec<(usize, i64)> = (0..toks.len()).filter_map(|i| Some((i, counts(i)?))).collect();
    // ("The second to last", "the first item on the second page": not one place.)
    let ord = if places.len() == 1 { places.first().copied() } else { None };
    let at_role: Vec<usize> = (0..toks.len()).filter(|&i| role_words(&toks[i]).is_some()).collect();
    // One kind is meant, not one inside another ("the button in the second row").
    let simple = at_role.is_empty() || at_role[at_role.len() - 1] - at_role[0] == at_role.len() - 1;
    let roles = meant(&at_role.iter().map(|&i| toks[i].as_str()).collect::<Vec<_>>());
    let named_roles = roles.is_some();
    let roles = roles.unwrap_or_default();
    let field = |t: Option<&String>| t.and_then(|t| role_words(t)).is_some_and(|r| r == FIELDS);
    let content: Vec<&String> = toks
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            !STOP.contains(&t.as_str()) && ordinal(t).is_none() && role_words(t).is_none() && !(*t == "text" && field(toks.get(i + 1)))
        })
        .map(|(_, t)| t)
        .collect();
    let cover: BTreeMap<usize, f64> = usable
        .iter()
        .map(|&i| {
            let c = if content.is_empty() {
                if has_role(i, &roles) { 1.0 } else { 0.0 }
            } else {
                let have: BTreeSet<String> = words(&candidate_text(&cands[i])).into_iter().collect();
                content.iter().filter(|w| hits(w, &have)).count() as f64 / content.len() as f64
            };
            (i, c)
        })
        .collect();
    if let Some((n, ord)) = ord {
        let mut rest = toks.clone();
        rest.remove(n);
        let mut rest = exact(&rest);
        let some = apart(on_top(rest.clone(), cands), cands).len();
        if some < 2 && !simple {
            rest.clear();
        } else if some < 2 {
            // No two of one name: controls of one role ("second button"), or the
            // rows of a list and what is named like them but for a number.
            if content.is_empty() {
                rest = usable.iter().copied().filter(|&i| has_role(i, &roles)).collect();
                let tabs = |i: &usize| kind(&cands[*i]) == "tab";
                if roles.contains("tab") && rest.iter().any(tabs) {
                    rest.retain(tabs); // macOS alone calls its tabs radio buttons
                }
            } else {
                let has_all = |i: usize| {
                    let have: BTreeSet<String> = words(&candidate_text(&cands[i])).into_iter().collect();
                    content.iter().all(|w| whole(w, &have))
                };
                let of_kind = |i: usize| !["", "text"].contains(&kind(&cands[i])) && (!named_roles || has_role(i, &roles));
                rest = usable.iter().copied().filter(|&i| of_kind(i) && has_all(i)).collect();
                let no_number = |i: &usize| -> Vec<String> {
                    let name = named[i].first().cloned().unwrap_or_default();
                    name.into_iter().filter(|w| !w.chars().all(|c| c.is_ascii_digit())).collect()
                };
                let alike: BTreeSet<Vec<String>> = rest.iter().map(no_number).collect();
                if alike.len() > 1 && !rest.iter().all(|&i| ROWS.contains(&kind(&cands[i]))) {
                    rest.clear();
                }
            }
            rest = rows_only(rest, cands);
        }
        let full = CUT_AT.contains(&cands.len());
        let mut found = if full { None } else { counted(ord, rest.clone(), cands, false) };
        let thing = |t: &String| THINGS.contains(&t.as_str());
        if found.is_none() && at_role.is_empty() && toks.iter().any(thing) && content.iter().all(|t| thing(t)) {
            let some = the_list(&usable, cands);
            // What else could be meant, beside the list.
            let one = toks.iter().any(|t| t == "one");
            let pick = |k: &str| PICKS.contains(&k) || (one && CONTROLS.contains(&k) && !["link", "menuitem"].contains(&k));
            let loose = |i: usize| !some.iter().any(|&r| holds(&cands[r], &cands[i]));
            let beside = usable.iter().filter(|&&i| pick(kind(&cands[i])) && loose(i)).count();
            if beside < 2 && !full {
                found = counted(ord, some.clone(), cands, true);
            }
            found = found.filter(|i| !named[i].iter().any(|n| n.first().is_some_and(|w| PAGERS.contains(&w.as_str()))));
            if found.is_none() && !some.is_empty() {
                return Match { options: near(&some, ord), ..Match::default() };
            }
        }
        if found.is_some() {
            return Match { found, score: 0.9, ..Match::default() };
        }
        if rest.len() > 1 {
            return Match { options: near(&rest, ord), ..Match::default() };
        }
    } else if content.is_empty() && named_roles {
        let pool = on_top(usable.iter().copied().filter(|i| cover[i] > 0.0).collect(), cands);
        let plain = toks.iter().all(|t| role_words(t).is_some() || ARTICLES.contains(&t.as_str()));
        if pool.len() == 1 && plain && simple {
            return Match { found: Some(pool[0]), score: 0.9, ..Match::default() };
        }
        return Match { options: options(&pool), ..Match::default() };
    }
    let weight = |i: usize| {
        let s = if named_roles && !has_role(i, &roles) { cover[&i] * 0.5 } else { cover[&i] };
        match kind(&cands[i]) {
            "text" => s * 0.8,
            "" => s * 0.6,
            _ => s,
        }
    };
    let mut some: Vec<usize> = usable.iter().copied().filter(|i| cover[i] >= 0.5).collect();
    some.sort_by(|&a, &b| weight(b).partial_cmp(&weight(a)).unwrap_or(std::cmp::Ordering::Equal));
    Match { options: options(&some), ..Match::default() }
}

/// Python's `round(x)`: halves to even.
fn py_round(x: f64) -> i64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { (r - x.signum()) as i64 } else { r as i64 }
}

/// The candidate a description surely means (`look`): (its index, score).
pub fn match_ax(target: &str, candidates: &[Candidate]) -> Option<(usize, f64)> {
    let m = look(target, candidates);
    m.found.map(|i| (i, m.score))
}

/// What a lookup found: the point in frame pixels.
#[derive(Debug, Clone)]
pub struct Found {
    pub x: i64,
    pub y: i64,
    pub label: String,
    /// `ax`, `ax+choice` or `grounder:<spec>`.
    pub via: String,
    pub ms: f64,
    pub score: f64,
    pub role: String,
    /// The frame that showed it there. None: the element tree said so this
    /// moment, whatever the newest frame shows.
    pub frame: Option<Frame>,
    /// As the client sent it.
    pub element: Option<Candidate>,
    /// The description, when `label` is not exactly that.
    pub asked: String,
    /// What an open menu has over this point: a click is for that.
    pub over: Option<Box<Found>>,
    /// The agent's count of actions then (`LiveAgent::acts`).
    pub acts: u64,
}

/// What Live meant by the point (x, y) of a line, for the safety gate.
#[derive(Debug, Clone)]
pub struct Aim {
    pub x: i64,
    pub y: i64,
    pub element: Option<Candidate>,
    /// The model's words for it, when the element is not named exactly so.
    pub asked: String,
}

/// What the safety gate cannot see in the pixel lines of a Live call.
#[derive(Debug, Clone, Default)]
pub struct LiveAct {
    /// The person's own last words.
    pub task: String,
    pub aims: Vec<Aim>,
    /// The picture the points are from; None: the newest.
    pub frame: Option<Frame>,
    /// What this Live did before, with the outcomes (`Session::live_act`).
    pub recent: Vec<String>,
    /// Another line of the same call follows.
    pub more: bool,
}

/// What a lookup made of a description.
#[derive(Debug, Clone)]
pub enum Look {
    Found(Box<Found>),
    /// Nothing on screen is surely the target: what it could be, in reading
    /// order. Whoever asked decides; nothing is clicked.
    Unsure(Vec<Found>),
    Nothing,
}

/// A vision model asked for one `click X Y` line on the newest frame.
pub struct Grounder {
    pub name: String,
    provider: Box<dyn Provider>,
}

impl Grounder {
    pub fn new(spec: &str, cfg: &crate::Config) -> Result<Grounder, String> {
        Ok(Grounder { name: spec.to_string(), provider: crate::provider::get_provider(spec, cfg)? })
    }

    pub fn locate(&mut self, target: &str, frame: &Frame) -> Option<(i64, i64)> {
        let grid = self.provider.coordinate_space() == crate::prompt::NORM1000;
        let units = if grid {
            format!("on a 0-{GRID} grid (0 0 top-left, {GRID} {GRID} bottom-right)")
        } else {
            format!("in screenshot pixels (the screenshot is {}x{})", frame.width, frame.height)
        };
        let prompt = format!(
            "Click the center of: {target}.\nReply with exactly one line `click X Y` {units}, or `say \"not found\"` \
             if it is not visible."
        );
        let req = Request {
            messages: vec![
                Message::new("system", "You are a GUI grounding model. Output one command line only."),
                Message::new("user", &prompt),
            ],
            images: vec![Image { jpeg: frame.jpeg.clone(), width: frame.width, height: frame.height }],
            max_tokens: 200,
            timeout: Some(Duration::from_secs(15)),
        };
        let mut text = String::new();
        for d in self.provider.stream(&req).ok()? {
            text.push_str(&d.ok()?.text);
        }
        if self.provider.cut().is_some() {
            // `click 640 35` may be the start of `click 640 352`.
            text.truncate(text.rfind('\n').map_or(0, |i| i + 1));
        }
        let (w, h) = (frame.width as i64, frame.height as i64);
        for line in text.lines() {
            let p = if grid {
                match parse_line(line, Some(GRID + 1), Some(GRID + 1), 0, None, cfg!(windows)) {
                    Some(Parsed::Command(c)) => Some(grid_to_frame(c, w, h)),
                    other => other,
                }
            } else {
                parse_line(line, Some(w), Some(h), 0, None, cfg!(windows))
            };
            if let Some(Parsed::Command(c)) = p
                && POINTER.contains(&c.verb.as_str())
                && let (Some(x), Some(y)) = (c.args.get("x").and_then(Value::as_f64), c.args.get("y").and_then(Value::as_f64))
            {
                return Some((x as i64, y as i64));
            }
        }
        None
    }
}

const AX_POLL: Duration = Duration::from_millis(250);

/// Tiers: the exact name in the AX tree -> a choice question over the numbered
/// AX list -> the pixel grounder on the frame.
pub struct Resolver {
    pub s: Arc<Session>,
    /// The client answers `ax.query`.
    pub ax: bool,
    /// Element tables the client pushes (Private mode): a matching push wakes a fresh query.
    pub elements: bool,
    pub grounder: Option<Mutex<Grounder>>,
    pub chooser: Option<Mutex<Box<dyn Decider>>>,
    pub max_choices: usize,
    pub stats: Mutex<BTreeMap<&'static str, u64>>,
}

impl Resolver {
    fn found(c: &Candidate, cands: &[Candidate], target: &str, via: &str, t0: Instant, score: f64, frame: Option<Frame>) -> Found {
        let x = (num(c, "x", 0.0) + num(c, "w", 0.0) / 2.0) as i64;
        let y = (num(c, "y", 0.0) + num(c, "h", 0.0) / 2.0) as i64;
        // A button in the middle of a row, or of another button, is what a click
        // there presses. (One of the same name is the same, and one that is not
        // inside it lies behind it.)
        let within: Vec<Candidate> = cands.iter().filter(|o| inside(o, c)).cloned().collect();
        let top = smallest_at(&within, x, y)
            .filter(|top| CONTROLS.contains(&kind(top)) && names(top) != names(c))
            .filter(|top| !names(top).is_empty() || !CONTROLS.contains(&kind(c)));
        let exact = via == "ax" && score == 1.0 && top.is_none();
        Found {
            x,
            y,
            label: top.map_or_else(|| describe(c), |t| format!("{}, at its {}", describe(c), describe(t))),
            via: via.into(),
            ms: t0.elapsed().as_secs_f64() * 1000.0,
            score,
            role: role(c),
            frame,
            element: Some(top.unwrap_or(c).clone()),
            asked: if exact { String::new() } else { target.into() },
            over: Self::above(c, cands, x, y, t0),
            acts: 0,
        }
    }

    fn above(c: &Candidate, cands: &[Candidate], x: i64, y: i64, t0: Instant) -> Option<Box<Found>> {
        over(c, cands, x, y).map(|i| Box::new(Self::found(&cands[i], &[], "", "ax", t0, 1.0, None)))
    }

    fn count(&self, k: &'static str) {
        *self.stats.lock().unwrap_or_else(|e| e.into_inner()).entry(k).or_default() += 1;
    }

    /// The element the chooser picked. Err(true): it answered that none of
    /// them is the target; Err(false): it gave no answer to act on.
    fn choose(&self, target: &str, cands: &[&Candidate]) -> Result<Candidate, bool> {
        let chooser = self.chooser.as_ref().ok_or(false)?;
        let mut usable: Vec<Candidate> = cands
            .iter()
            .filter(|c| num(c, "w", 0.0) > 0.0 && num(c, "h", 0.0) > 0.0)
            .take(self.max_choices)
            .map(|c| (*c).clone())
            .collect();
        if usable.is_empty() {
            return Err(false);
        }
        usable.sort_by(by_place);
        let says: Vec<String> = usable
            .iter()
            .map(|c| {
                let value = text_of(c.get("value"));
                let tail = if value.is_empty() {
                    String::new()
                } else if FIELDS.contains(&kind(c)) || (kind(c) != "text" && !CONTROLS.contains(&kind(c))) {
                    " (has text)".into() // what one types into: it can be a password
                } else {
                    format!(" = {}", skynet_pycompat::text::repr(&value.chars().take(40).collect::<String>()))
                };
                format!("{}{tail}", describe(c))
            })
            .collect();
        if says.len() > 1 && says.iter().all(|s| *s == says[0]) {
            return Err(false); // they all read the same: nothing to choose by
        }
        let mut options: Vec<String> = says.iter().enumerate().map(|(i, s)| format!("{}. {s}", i + 1)).collect();
        options.push("none of these".into());
        let q = Question {
            name: "target".into(),
            kind: Kind::Choice,
            instructions: format!(
                "Elements of the app on screen, in reading order (top to bottom). Which one does the user mean by: {}?",
                skynet_pycompat::text::repr(target)
            ),
            options: Some(options.clone()),
            levels: None,
        };
        let answers = chooser
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .decide(&[q], "", &[], Some(Duration::from_secs(6)))
            .map_err(|_| false)?;
        let a = answers.first().ok_or(false)?;
        let choice = a.choice.clone().ok_or(false)?;
        let i = options.iter().position(|o| *o == choice).ok_or(false)?;
        let p = a
            .probabilities
            .as_ref()
            .and_then(|m| m.get(&choice).copied())
            .or(a.confidence);
        if p.is_none_or(|p| p <= 0.5) {
            return Err(false); // no better than a guess, or not told
        }
        if i == says.len() {
            return Err(true);
        }
        if says.iter().filter(|s| **s == says[i]).count() > 1 {
            return Err(false); // another one reads the same: the choice was a guess
        }
        Ok(usable.swap_remove(i))
    }

    /// Wait up to `delay` for an element table that matches (never acting on
    /// the pushed coordinates: it only wakes a fresh query).
    fn wait_for_retry(&self, target: &str, previous: i64, delay: Duration, cancel: Option<&AtomicBool>) {
        if !self.elements {
            let _ = self.s.wait_until(cancel, delay, |_| None::<()>);
            return;
        }
        let mut seen = previous;
        let _ = self.s.wait_until(cancel, delay, |st| {
            if st.elements.received == seen {
                return None;
            }
            seen = st.elements.received;
            let cands: Vec<Candidate> =
                st.elements.latest.as_ref().map(|t| t.elements.iter().map(|(_, e)| e.clone()).collect()).unwrap_or_default();
            match_ax(target, &cands).map(|_| ())
        });
    }

    /// AX first (retrying briefly: the element may be about to appear), then
    /// the choice question, then the grounder. `newest`: waits for a frame
    /// that shows what the last action did (None: there is none).
    pub fn find(&self, target: &str, wait: Duration, cancel: Option<&AtomicBool>, newest: &dyn Fn() -> Option<Frame>) -> Look {
        let t0 = Instant::now();
        let deadline = t0 + wait;
        let stopped = || cancel.is_some_and(|c| c.load(Ordering::SeqCst));
        let mut cands: Vec<Candidate> = vec![];
        let mut m = Match::default();
        let mut looked = 0;
        let mut start = self.s.lock().ring.newest().map(|f| f.seq);
        let mut settled = false;
        while self.ax && !stopped() {
            let previous = self.s.lock().elements.received;
            let Some(list) = self.s.ax_query(cancel) else {
                (cands, m) = (vec![], Match::default());
                break;
            };
            cands = list;
            looked += 1;
            m = look(target, &cands);
            if m.found.is_some() && m.score < 1.0 && !settled {
                // Counted: not on a page that is about to change.
                settled = true;
                let seen = newest().map(|f| f.seq);
                if seen != start {
                    start = seen;
                    continue;
                }
            }
            if let Some(i) = m.found {
                self.count("ax");
                return Look::Found(Box::new(Self::found(&cands[i], &cands, target, "ax", t0, m.score, None)));
            }
            // Several of that name will not become one. Others that share a
            // word with it: one more look, then somebody has to choose.
            if m.tie || (!m.options.is_empty() && looked > 1) {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            self.wait_for_retry(target, previous, AX_POLL.min(deadline - now), cancel);
        }
        if stopped() || (cands.is_empty() && self.grounder.is_none()) {
            self.count("miss");
            return Look::Nothing;
        }
        // What follows is slow: the picture it is about is this one.
        let src = newest();
        if looked > 0 && src.as_ref().map(|f| f.seq) != start {
            // The tree may be from before that picture: once more, after it.
            cands = if stopped() { vec![] } else { self.s.ax_query(cancel).unwrap_or_default() };
            m = look(target, &cands);
        }
        if let Some(i) = m.found {
            self.count("ax");
            return Look::Found(Box::new(Self::found(&cands[i], &cands, target, "ax", t0, m.score, None)));
        }
        let options: Vec<&Candidate> = m.options.iter().map(|&i| &cands[i]).collect();
        let mut none_of_them = false;
        if !cands.is_empty() && !stopped() {
            // The likely ones first: only so many are asked about.
            let rest = cands.iter().enumerate().filter(|(i, _)| !m.tie && !m.options.contains(i)).map(|(_, c)| c);
            match self.choose(target, &options.iter().copied().chain(rest).collect::<Vec<_>>()) {
                Ok(_) if stopped() => return Look::Nothing,
                Ok(c) => {
                    self.count("ax_choice");
                    return Look::Found(Box::new(Self::found(&c, &cands, target, "ax+choice", t0, 0.8, src)));
                }
                Err(none) => none_of_them = none,
            }
        }
        // A grounder is no tie-breaker: it looks only for what the tree does not have.
        if let Some(frame) = &src
            && (options.is_empty() || (none_of_them && !m.tie))
            && !stopped()
            && let Some(f) = self.ground(target, &cands, t0, frame)
            && !stopped()
        {
            self.count("grounder");
            return Look::Found(Box::new(f));
        }
        self.count("miss");
        if options.is_empty() || stopped() {
            return Look::Nothing;
        }
        Look::Unsure(options.into_iter().map(|c| Self::found(c, &cands, target, "ax", t0, 0.5, src.clone())).collect())
    }

    /// What the element tree has at this point.
    /// `near`: the element it was meant for.
    pub fn at(&self, x: i64, y: i64, near: Option<&Candidate>, cancel: Option<&AtomicBool>) -> Option<Found> {
        let t0 = Instant::now();
        let cands = if self.ax { self.s.ax_query(cancel)? } else { return None };
        let c = smallest_at(&cands, x, y)?;
        let over = Self::above(near.unwrap_or(c), &cands, x, y, t0);
        Some(Found { x, y, over, ..Self::found(c, &[], "", "ax", t0, 1.0, None) })
    }

    fn ground(&self, target: &str, cands: &[Candidate], t0: Instant, frame: &Frame) -> Option<Found> {
        let mut g = self.grounder.as_ref()?.lock().unwrap_or_else(|e| e.into_inner());
        let (x, y) = g.locate(target, frame)?;
        let element = smallest_at(cands, x, y).cloned(); // for the safety gate to read
        Some(Found {
            x,
            y,
            label: element.as_ref().map_or(target.into(), describe),
            via: format!("grounder:{}", g.name),
            ms: t0.elapsed().as_secs_f64() * 1000.0,
            score: 0.7,
            role: String::new(),
            frame: Some(frame.clone()),
            element,
            asked: target.into(),
            over: None,
            acts: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_drop_plurals() {
        assert_eq!(words("Results, jevs and class's"), ["result", "jev", "and", "class", "s"]);
        assert_eq!(words("保存 (Ctrl+S)…"), ["保存", "ctrl", "+", "s"]);
    }

    #[test]
    fn a_grounder_never_uses_the_line_its_reply_broke_off_in() {
        use crate::provider::{Cut, Stream};
        struct Fixed(&'static str, Option<Cut>);
        impl Provider for Fixed {
            fn name(&self) -> &str {
                "test:fixed"
            }
            fn stream(&mut self, _: &Request) -> Result<Stream<'_>, crate::http::CallError> {
                Ok(Box::new(std::iter::once(Ok(self.0.to_string().into()))))
            }
            fn cut(&self) -> Option<Cut> {
                self.1
            }
        }
        let frame = Frame {
            seq: 1,
            jpeg: Arc::default(),
            width: 1280,
            height: 720,
            t: 0.0,
            changed: true,
            display: 1,
            client_ts: 0.0,
            captured: None,
            region: None,
            changed_rect: None,
            windows: None,
        };
        for (text, cut, want) in [
            ("click 640 352", None, Some((640, 352))),
            ("click 640 35", Some(Cut::Length), None),
            ("click 640 352\nsay \"o", Some(Cut::Length), Some((640, 352))),
        ] {
            let mut g = Grounder { name: "t".into(), provider: Box::new(Fixed(text, cut)) };
            assert_eq!(g.locate("Search", &frame), want, "{text}");
        }
    }

    /// A grounder is asked only with a picture from after the last action, and
    /// not once a stop has come; what it says after one is dropped too.
    #[test]
    fn a_stop_wins_over_a_lookup() {
        use crate::provider::Stream;
        use std::sync::atomic::AtomicU32;
        struct Counts(Arc<AtomicU32>, Arc<AtomicBool>, bool);
        impl Provider for Counts {
            fn name(&self) -> &str {
                "test:counts"
            }
            fn stream(&mut self, _: &Request) -> Result<Stream<'_>, crate::http::CallError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                self.1.store(self.2, Ordering::SeqCst);
                Ok(Box::new(std::iter::once(Ok("click 640 352".to_string().into()))))
            }
        }
        let frame = crate::frames::tests::frame(1, 0.0, b"a", true);
        let (tx, _rx) = std::sync::mpsc::channel();
        let s = Session::new(crate::Config::default(), Arc::new(crate::session::Hub::default()), tx);
        for (shown, before, during, asked, found) in [
            (true, false, false, 1, true),
            (false, false, false, 0, false),
            (true, true, false, 0, false),
            (true, false, true, 1, false),
        ] {
            let (calls, stop) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(before)));
            let provider = Box::new(Counts(calls.clone(), stop.clone(), during));
            let r = Resolver {
                s: s.clone(),
                ax: false,
                elements: false,
                grounder: Some(Mutex::new(Grounder { name: "t".into(), provider })),
                chooser: None,
                max_choices: 40,
                stats: Mutex::default(),
            };
            let got = r.find("the icon", Duration::ZERO, Some(&stop), &|| shown.then(|| frame.clone()));
            assert_eq!(calls.load(Ordering::SeqCst), asked);
            assert_eq!(matches!(got, Look::Found(_)), found);
        }
    }

    /// The chooser says which, and how sure it is.
    #[test]
    fn a_choice_that_may_be_a_guess_is_none() {
        struct Picks(&'static str, Option<f64>);
        impl Decider for Picks {
            fn name(&self) -> &str {
                "test:picks"
            }
            fn decide(
                &mut self,
                _: &[Question],
                _: &str,
                _: &[Image],
                _: Option<Duration>,
            ) -> Result<Vec<crate::decider::Answer>, crate::decider::DecideError> {
                Ok(vec![crate::decider::Answer {
                    name: "target".into(),
                    probability: None,
                    choice: Some(self.0.into()),
                    probabilities: None,
                    score: None,
                    latency_ms: 0.0,
                    backend: String::new(),
                    confidence: self.1,
                }])
            }
        }
        let (tx, _rx) = std::sync::mpsc::channel();
        let s = Session::new(crate::Config::default(), Arc::new(crate::session::Hub::default()), tx);
        let el = |title: &str, y: i64| {
            serde_json::json!({"role": "button", "title": title, "x": 0, "y": y, "w": 50, "h": 20}).as_object().unwrap().clone()
        };
        let cands = [el("Edit", 0), el("Edit", 40), el("Edit all", 80)];
        for (picks, sure, want) in [
            ("3. button 'Edit all'", Some(0.9), Ok("Edit all")),
            ("3. button 'Edit all'", Some(0.5), Err(false)),
            ("3. button 'Edit all'", None, Err(false)),
            ("2. button 'Edit'", Some(0.9), Err(false)), // the other one reads the same
            ("none of these", Some(0.9), Err(true)),
        ] {
            let r = Resolver {
                s: s.clone(),
                ax: false,
                elements: false,
                grounder: None,
                chooser: Some(Mutex::new(Box::new(Picks(picks, sure)))),
                max_choices: 40,
                stats: Mutex::default(),
            };
            let got = r.choose("edit", &cands.iter().collect::<Vec<_>>());
            assert_eq!(got.map(|c| text_of(c.get("title"))), want.map(str::to_string), "{picks} {sure:?}");
        }
    }

    #[test]
    fn a_click_is_for_what_lies_on_top() {
        let el = |v: serde_json::Value| v.as_object().unwrap().clone();
        let row = el(serde_json::json!({"role": "row", "title": "Invoice 42", "x": 0, "y": 0, "w": 1000, "h": 20}));
        let button = el(serde_json::json!({"role": "button", "title": "Delete", "x": 490, "y": 0, "w": 25, "h": 20}));
        let cands = [row, button];
        let f = Resolver::found(&cands[0], &cands, "Invoice 42", "ax", Instant::now(), 1.0, None);
        assert_eq!((f.label.as_str(), f.asked.as_str()), ("row 'Invoice 42', at its button 'Delete'", "Invoice 42"));
        assert_eq!(f.element.as_ref(), Some(&cands[1]), "the gate hears of the button");
        let link = el(serde_json::json!({"role": "link", "title": "Home", "x": 20, "y": 10, "w": 60, "h": 18}));
        let menu = el(serde_json::json!({"role": "menuitem", "title": "Delete all", "layer": "menu", "x": 10, "y": 10, "w": 200, "h": 30}));
        assert_eq!(smallest_at(&[link, menu.clone()], 40, 20), Some(&menu));
        // A menu open over it is told, and is no part of it.
        let report = el(serde_json::json!({"role": "row", "title": "Report", "x": 0, "y": 100, "w": 400, "h": 30}));
        let item = el(serde_json::json!({"role": "menuitem", "title": "Delete forever", "x": 150, "y": 112, "w": 120, "h": 24}));
        let cands = [report, item];
        let f = Resolver::found(&cands[0], &cands, "Report", "ax", Instant::now(), 1.0, None);
        assert_eq!((f.label.as_str(), f.over.unwrap().label.as_str()), ("row 'Report'", "menuitem 'Delete forever'"));
        let f = Resolver::found(&cands[1], &cands, "Delete forever", "ax", Instant::now(), 1.0, None);
        assert!(f.over.is_none());
        // A smaller one behind it is not what the click is for, nor a nameless part of it.
        let save = el(serde_json::json!({"role": "button", "title": "Save", "dialog": "Save it?", "x": 0, "y": 0, "w": 80, "h": 30}));
        let behind = el(serde_json::json!({"role": "button", "title": "Delete", "x": 30, "y": 5, "w": 20, "h": 20}));
        let part = el(serde_json::json!({"role": "field", "dialog": "Save it?", "x": 2, "y": 2, "w": 76, "h": 26}));
        let cands = [save, behind, part];
        let f = Resolver::found(&cands[0], &cands, "Save", "ax", Instant::now(), 1.0, None);
        assert_eq!((f.element.as_ref(), f.asked.as_str()), (Some(&cands[0]), ""));
    }

    #[test]
    fn python_rounding() {
        assert_eq!((py_round(2.5), py_round(3.5), py_round(-0.5), py_round(1.2)), (2, 4, 0, 1));
    }
}
