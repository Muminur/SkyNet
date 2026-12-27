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

const TEXT_ROLES: &[&str] = &["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];
const BUTTON_ROLES: &[&str] = &[
    "AXButton",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXCheckBox",
    "AXRadioButton",
    "AXTab",
    "AXMenuItem",
];
const OTHER_INTERACTIVE: &[&str] =
    &["AXCell", "AXRow", "AXMenuBarItem", "AXDisclosureTriangle", "AXImage", "AXStaticText"];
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

fn role_words(w: &str) -> Option<Vec<&'static str>> {
    Some(match w {
        "field" | "box" | "input" | "textbox" | "searchbox" | "bar" => TEXT_ROLES.to_vec(),
        "button" => BUTTON_ROLES.to_vec(),
        "link" => vec!["AXLink"],
        "checkbox" => vec!["AXCheckBox"],
        "tab" => vec!["AXTab", "AXRadioButton"],
        "menu" => vec!["AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXMenuBarItem"],
        _ => return None,
    })
}

fn interactive(role: &str) -> bool {
    TEXT_ROLES.contains(&role) || BUTTON_ROLES.contains(&role) || OTHER_INTERACTIVE.contains(&role)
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
    format!("{} '{name}'", role(c)).trim().to_string()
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

/// The names a description may mean, the fullest first: (words left out, the
/// name, the roles that were left out). "the Save button" is a control named
/// "the Save button", or a button named "Save".
fn variants(toks: &[String]) -> Vec<(usize, Vec<String>, Roles)> {
    let mut fronts = vec![(0, Roles::new())];
    let mut roles = Roles::new();
    for (i, t) in toks.iter().enumerate() {
        if let Some(r) = role_words(t) {
            roles.extend(r);
        } else if !LEAD.contains(&t.as_str()) && !NAMED.contains(&t.as_str()) {
            break;
        }
        fronts.push((i + 1, roles.clone()));
    }
    let mut backs = vec![(toks.len(), Roles::new())];
    let (mut n, mut roles) = (toks.len(), Roles::new());
    while n > 0 {
        let at = |i: usize| toks[i].as_str();
        if let Some(r) = role_words(at(n - 1)) {
            roles.extend(r);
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
            out.push((a + toks.len() - b, toks[*a..*b].to_vec(), ra | rb));
        }
    }
    out.sort_by_key(|v| v.0);
    out
}

fn names(c: &Candidate) -> Vec<Vec<String>> {
    let value = if role(c) == "AXStaticText" { Some("value") } else { None };
    ["title", "label", "placeholder"].into_iter().chain(value).map(|k| text_of(c.get(k))).filter(|s| !s.is_empty()).map(|s| words(&s)).collect()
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
    first(some, &|c| interactive(&role(c)) && role(c) != "AXStaticText")
}

/// The one control all of these are (a link in a cell of the same name).
fn one_control(some: &[usize], cands: &[Candidate]) -> Option<usize> {
    let holds = |a: usize, b: usize| {
        let ((ax, ay, aw, ah), (bx, by, bw, bh)) = (rect(&cands[a]), rect(&cands[b]));
        let (x, y) = (bx + bw / 2.0, by + bh / 2.0);
        ax <= x && x < ax + aw && ay <= y && y < ay + ah
    };
    let key = |i: usize| {
        let r = role(&cands[i]);
        let (_, _, w, h) = rect(&cands[i]);
        (!TEXT_ROLES.contains(&r.as_str()) && !BUTTON_ROLES.contains(&r.as_str()), w * h)
    };
    let mut best = *some.first()?;
    for &i in some {
        if key(i).partial_cmp(&key(best)) == Some(std::cmp::Ordering::Less) {
            best = i;
        }
    }
    some.iter().all(|&i| i == best || holds(i, best)).then_some(best)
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
/// name is found, or one counted out of a list ("second result"). The rest
/// (several of that name, names that only share words with it) are options.
pub fn look(target: &str, cands: &[Candidate]) -> Match {
    let toks = words(target);
    let usable: Vec<usize> = (0..cands.len()).filter(|&i| usable(&cands[i])).collect();
    let named: BTreeMap<usize, Vec<Vec<String>>> = usable.iter().map(|&i| (i, names(&cands[i]))).collect();
    let has_role = |i: usize, roles: &Roles| roles.contains(role(&cands[i]).as_str());
    let exact = |toks: &[String]| -> Vec<usize> {
        let all = variants(toks);
        for same in all.chunk_by(|a, b| a.0 == b.0) {
            let goes_by = |i: usize| same.iter().any(|(_, name, roles)| named[&i].contains(name) && (roles.is_empty() || has_role(i, roles)));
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

    let hit = on_top(exact(&toks), cands);
    if !hit.is_empty() {
        return match one_control(&hit, cands) {
            Some(i) => Match { found: Some(i), score: 1.0, ..Match::default() },
            None => Match { options: options(&hit), tie: true, ..Match::default() },
        };
    }

    let ord = toks.iter().find_map(|t| ordinal(t));
    let roles: Roles = toks.iter().filter_map(|t| role_words(t)).flatten().collect();
    let field = |t: Option<&String>| t.and_then(|t| role_words(t)).is_some_and(|r| r == TEXT_ROLES);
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
    if let Some(ord) = ord {
        // The rows that all go by these words, of the most common role (rows
        // of results rather than the heading that also says "results"),
        // counted in reading order.
        let mut pool: Vec<usize> = usable.iter().copied().filter(|i| cover[i] >= 1.0).collect();
        let of_role: Vec<usize> = pool.iter().copied().filter(|&i| has_role(i, &roles)).collect();
        if !of_role.is_empty() {
            pool = of_role;
        }
        let rest: Vec<String> = toks.iter().filter(|t| ordinal(t).is_none()).cloned().collect();
        let same: Vec<usize> =
            exact(&rest).into_iter().filter(|i| pool.contains(i) && role(&cands[*i]) != "AXStaticText").collect();
        if same.len() > 1 {
            pool.clone_from(&same);
        }
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for &i in &pool {
            *counts.entry(role(&cands[i])).or_default() += 1;
        }
        let top = counts.values().copied().max().unwrap_or(0);
        let most: Vec<&String> = counts.iter().filter(|(_, n)| **n == top).map(|(r, _)| r).collect();
        let mut rows: Vec<usize> = pool.iter().copied().filter(|&i| most.contains(&&role(&cands[i]))).collect();
        rows.sort_by(|&a, &b| by_place(&cands[a], &cands[b]));
        let at = if ord == -1 { rows.len().wrapping_sub(1) } else { (ord - 1) as usize };
        // A list has more than one row, and not just one of that very name.
        if most.len() == 1 && same.len() != 1 && rows.len() > 1 && at < rows.len() {
            return Match { found: Some(rows[at]), score: 0.9, ..Match::default() };
        }
        if !pool.is_empty() {
            return Match { options: options(&pool), ..Match::default() };
        }
    } else if content.is_empty() && !roles.is_empty() {
        let pool = on_top(usable.iter().copied().filter(|i| cover[i] > 0.0).collect(), cands);
        let plain = toks.iter().all(|t| role_words(t).is_some() || ARTICLES.contains(&t.as_str()));
        if pool.len() == 1 && plain {
            return Match { found: Some(pool[0]), score: 0.9, ..Match::default() };
        }
        return Match { options: options(&pool), ..Match::default() };
    }
    let weight = |i: usize| {
        let s = if !roles.is_empty() && !has_role(i, &roles) { cover[&i] * 0.5 } else { cover[&i] };
        match role(&cands[i]).as_str() {
            "AXStaticText" => s * 0.8,
            r if interactive(r) => s,
            _ => s * 0.6,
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
    fn found(c: &Candidate, via: &str, t0: Instant, score: f64, frame: Option<Frame>, asked: &str) -> Found {
        Found {
            x: (num(c, "x", 0.0) + num(c, "w", 0.0) / 2.0) as i64,
            y: (num(c, "y", 0.0) + num(c, "h", 0.0) / 2.0) as i64,
            label: describe(c),
            via: via.into(),
            ms: t0.elapsed().as_secs_f64() * 1000.0,
            score,
            role: role(c),
            frame,
            element: Some(c.clone()),
            asked: asked.into(),
            acts: 0,
        }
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
            .unwrap_or(a.confidence.unwrap_or(1.0));
        if p <= 0.5 {
            return Err(false); // no better than a guess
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
        while self.ax && !stopped() {
            let previous = self.s.lock().elements.received;
            let Some(list) = self.s.ax_query(cancel) else {
                (cands, m) = (vec![], Match::default());
                break;
            };
            cands = list;
            looked += 1;
            m = look(target, &cands);
            if let Some(i) = m.found {
                self.count("ax");
                return Look::Found(Box::new(Self::found(&cands[i], "ax", t0, m.score, None, "")));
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
        if !cands.is_empty() || looked > 0 {
            // The tree may be from before that picture: once more, after it.
            cands = if stopped() { vec![] } else { self.s.ax_query(cancel).unwrap_or_default() };
            m = look(target, &cands);
            if let Some(i) = m.found {
                self.count("ax");
                return Look::Found(Box::new(Self::found(&cands[i], "ax", t0, m.score, None, "")));
            }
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
                    return Look::Found(Box::new(Self::found(&c, "ax+choice", t0, 0.8, src, target)));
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
        Look::Unsure(options.into_iter().map(|c| Self::found(c, "ax", t0, 0.5, src.clone(), target)).collect())
    }

    fn ground(&self, target: &str, cands: &[Candidate], t0: Instant, frame: &Frame) -> Option<Found> {
        let mut g = self.grounder.as_ref()?.lock().unwrap_or_else(|e| e.into_inner());
        let (x, y) = g.locate(target, frame)?;
        // What the tree has at that point, for the safety gate to read.
        let covers = |c: &&Candidate| {
            let (cx, cy, w, h) = rect(c);
            let (px, py) = (x as f64, y as f64);
            usable(c) && interactive(&role(c)) && cx <= px && px < cx + w && cy <= py && py < cy + h
        };
        let area = |c: &Candidate| num(c, "w", 0.0) * num(c, "h", 0.0);
        let element = cands.iter().filter(covers).min_by(|a, b| area(a).total_cmp(&area(b))).cloned();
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

    #[test]
    fn python_rounding() {
        assert_eq!((py_round(2.5), py_round(3.5), py_round(-0.5), py_round(1.2)), (2, 4, 0, 1));
    }
}
