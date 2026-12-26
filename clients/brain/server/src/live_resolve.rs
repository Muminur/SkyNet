//! Resolve a spoken target ("the search field", "the second result") to a
//! point (`live/resolve.py`).
//!
//! Order, cheapest first:
//! 1. the accessibility tree from the client (`ax.query`: no model, a few ms);
//! 2. a choice question over the numbered AX list (the decider, text only);
//! 3. a grounding model on the newest frame (`grounder` in the config).
//!
//! The Live model never sends raw coordinates it is unsure of: it names the
//! target and this module finds it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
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

/// Lower-case ASCII words and digits, a plural `s` dropped (`words`).
pub fn words(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = vec![];
    let mut cur = String::new();
    for c in lower.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            cur.push(c);
        } else if !cur.is_empty() {
            let w = std::mem::take(&mut cur);
            if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") {
                out.push(w[..w.len() - 1].to_string());
            } else {
                out.push(w);
            }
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

fn score_candidate(target: &[String], roles: Option<&BTreeSet<&str>>, c: &Candidate) -> f64 {
    let cw: BTreeSet<String> = words(&candidate_text(c)).into_iter().collect();
    let mut s = if target.is_empty() {
        if roles.is_some() { 0.6 } else { 0.0 }
    } else {
        let hit = target
            .iter()
            .filter(|w| cw.contains(*w) || cw.iter().any(|x| x.len() > 2 && (x.starts_with(w.as_str()) || w.starts_with(x.as_str()))))
            .count();
        hit as f64 / target.len() as f64
    };
    let r = role(c);
    if let Some(roles) = roles {
        s = if roles.contains(r.as_str()) { s + 0.3 } else { s * 0.5 };
    }
    if r == "AXStaticText" {
        s *= 0.8;
    } else if !interactive(&r) {
        s *= 0.6;
    }
    if num(c, "w", 1.0) <= 0.0 || num(c, "h", 1.0) <= 0.0 {
        s = 0.0;
    }
    s.min(1.0)
}

/// Python's `round(x)`: halves to even.
fn py_round(x: f64) -> i64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { (r - x.signum()) as i64 } else { r as i64 }
}

/// Best AX candidate for a description, with ordinals ("second result"):
/// (index into `candidates`, score).
pub fn match_ax(target: &str, candidates: &[Candidate]) -> Option<(usize, f64)> {
    match_ax_with(target, candidates, 0.5)
}

pub fn match_ax_with(target: &str, candidates: &[Candidate], threshold: f64) -> Option<(usize, f64)> {
    let toks = words(target);
    let ord = toks.iter().find_map(|t| ordinal(t));
    let mut roles: Option<BTreeSet<&str>> = None;
    for t in &toks {
        if let Some(r) = role_words(t) {
            roles.get_or_insert_with(BTreeSet::new).extend(r);
        }
    }
    let content: Vec<String> =
        toks.iter().filter(|t| !STOP.contains(&t.as_str()) && ordinal(t).is_none() && role_words(t).is_none()).cloned().collect();
    let scored: Vec<(f64, usize)> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| (score_candidate(&content, roles.as_ref(), c), i))
        .filter(|(s, _)| *s > 0.0)
        .collect();
    if scored.is_empty() {
        return None;
    }
    let best = scored.iter().map(|(s, _)| *s).fold(f64::MIN, f64::max);
    if best < threshold {
        return None;
    }
    let Some(ord) = ord else {
        // Equal matches: what sits in an open menu, popover, sheet or dialog
        // wins (it is on top), then the higher one. Python's max keeps the
        // first of equal keys.
        let key = |&(s, i): &(f64, usize)| {
            let c = &candidates[i];
            let layer = c.get("layer").is_some_and(truthy);
            (s, layer, -num(c, "y", 0.0))
        };
        let mut pick = scored[0];
        for sc in &scored[1..] {
            if key(sc).partial_cmp(&key(&pick)) == Some(std::cmp::Ordering::Greater) {
                pick = *sc;
            }
        }
        return Some((pick.1, pick.0));
    };
    // Ordinals: among good matches keep the most common role (rows of
    // results rather than the heading that also says "results"), then count
    // in reading order.
    let group: Vec<(f64, usize)> = scored.iter().copied().filter(|(s, _)| *s >= best - 0.15).collect();
    let mut counts: Vec<(String, usize)> = vec![]; // insertion order, like a dict
    for (_, i) in &group {
        let r = role(&candidates[*i]);
        match counts.iter_mut().find(|(k, _)| *k == r) {
            Some((_, n)) => *n += 1,
            None => counts.push((r, 1)),
        }
    }
    let rank = |(r, n): &(String, usize)| (*n, interactive(r) && r != "AXStaticText");
    let mut chosen = &counts[0];
    for c in &counts[1..] {
        if rank(c) > rank(chosen) {
            chosen = c;
        }
    }
    let mut rows: Vec<usize> = group.iter().map(|(_, i)| *i).filter(|i| role(&candidates[*i]) == chosen.0).collect();
    rows.sort_by(|a, b| {
        let ka = (py_round(num(&candidates[*a], "y", 0.0) / 8.0), num(&candidates[*a], "x", 0.0));
        let kb = (py_round(num(&candidates[*b], "y", 0.0) / 8.0), num(&candidates[*b], "x", 0.0));
        ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
    });
    if rows.is_empty() {
        return None;
    }
    let i = if ord == -1 { rows.len() - 1 } else { (ord - 1) as usize };
    rows.get(i).map(|&c| (c, best))
}

/// What a lookup found: the point in frame pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub x: i64,
    pub y: i64,
    pub label: String,
    /// `ax`, `ax+choice` or `grounder:<spec>`.
    pub via: String,
    pub ms: f64,
    pub score: f64,
    pub role: String,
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

/// Tiers: AX fuzzy match -> a choice question over the numbered AX list ->
/// the pixel grounder on the frame.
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
    fn found(c: &Candidate, via: &str, t0: Instant, score: f64) -> Found {
        Found {
            x: (num(c, "x", 0.0) + num(c, "w", 0.0) / 2.0) as i64,
            y: (num(c, "y", 0.0) + num(c, "h", 0.0) / 2.0) as i64,
            label: describe(c),
            via: via.into(),
            ms: t0.elapsed().as_secs_f64() * 1000.0,
            score,
            role: role(c),
        }
    }

    fn count(&self, k: &'static str) {
        *self.stats.lock().unwrap_or_else(|e| e.into_inner()).entry(k).or_default() += 1;
    }

    fn choose(&self, target: &str, cands: &[Candidate]) -> Option<Candidate> {
        let chooser = self.chooser.as_ref()?;
        let mut usable: Vec<Candidate> = cands
            .iter()
            .filter(|c| num(c, "w", 0.0) > 0.0 && num(c, "h", 0.0) > 0.0)
            .take(self.max_choices)
            .cloned()
            .collect();
        if usable.is_empty() {
            return None;
        }
        usable.sort_by(|a, b| {
            let ka = (py_round(num(a, "y", 0.0) / 8.0), num(a, "x", 0.0));
            let kb = (py_round(num(b, "y", 0.0) / 8.0), num(b, "x", 0.0));
            ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut options: Vec<String> = usable
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let value = text_of(c.get("value"));
                let tail = if value.is_empty() {
                    String::new()
                } else {
                    format!(" = {}", skynet_pycompat::text::repr(&value.chars().take(40).collect::<String>()))
                };
                format!("{}. {}{tail}", i + 1, describe(c))
            })
            .collect();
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
            .ok()?;
        let a = answers.first()?;
        let choice = a.choice.clone().filter(|c| !c.is_empty() && c != "none of these")?;
        let p = a
            .probabilities
            .as_ref()
            .and_then(|m| m.get(&choice).copied())
            .unwrap_or(a.confidence.unwrap_or(1.0));
        if p < 0.4 {
            return None;
        }
        options.iter().position(|o| *o == choice).and_then(|i| usable.get(i).cloned())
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
    /// the choice question, then the grounder.
    pub fn find(&self, target: &str, wait: Duration, cancel: Option<&AtomicBool>) -> Option<Found> {
        let t0 = Instant::now();
        let deadline = t0 + wait;
        let mut cands: Option<Vec<Candidate>> = None;
        #[allow(clippy::while_immutable_condition)]
        while self.ax {
            let previous = self.s.lock().elements.received;
            cands = self.s.ax_query(cancel);
            let Some(list) = &cands else { break };
            if let Some((i, s)) = match_ax(target, list) {
                self.count("ax");
                return Some(Self::found(&list[i], "ax", t0, s));
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            self.wait_for_retry(target, previous, AX_POLL.min(deadline - now), cancel);
        }
        if let Some(list) = cands.filter(|c| !c.is_empty())
            && let Some(c) = self.choose(target, &list)
        {
            self.count("ax_choice");
            return Some(Self::found(&c, "ax+choice", t0, 0.8));
        }
        let frame = self.s.lock().ring.newest().cloned();
        if let (Some(g), Some(frame)) = (&self.grounder, frame) {
            let mut g = g.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((x, y)) = g.locate(target, &frame) {
                self.count("grounder");
                return Some(Found {
                    x,
                    y,
                    label: target.into(),
                    via: format!("grounder:{}", g.name),
                    ms: t0.elapsed().as_secs_f64() * 1000.0,
                    score: 0.7,
                    role: String::new(),
                });
            }
        }
        self.count("miss");
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_drop_plurals() {
        assert_eq!(words("Results, jevs and class's"), ["result", "jev", "and", "class", "s"]);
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

    #[test]
    fn python_rounding() {
        assert_eq!((py_round(2.5), py_round(3.5), py_round(-0.5), py_round(1.2)), (2, 4, 0, 1));
    }
}
