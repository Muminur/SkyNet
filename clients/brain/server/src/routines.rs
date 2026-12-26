//! Saved routines (`tasks/routines.py`, `server/routines.py`): portable
//! steps recorded from an acknowledged task, never a raw command or an
//! accessibility value, and their gated replay. A client that owns local
//! routines sends them with `routines.set`; "run <name>" replays one in the
//! same target app, each step through the gate and the client like a
//! planner line, and hands an unresolved step to the planner.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use fancy_regex::Regex;
use skynet_lines::commands::{Elements, element_name, quote};
use skynet_lines::elements::ElementTable;
use skynet_lines::{Command, Parsed, parse_line};
use skynet_pycompat::text::{is_printable, split};
use serde_json::{Map, Value, json};

use crate::decide_text::{ACTIONABLE, SENSITIVE_FIELD};
use crate::gate::{command_element, element_dialog, element_names};
use crate::risky::{normalize, risky, strip_marks};

pub const MAX_STEPS: usize = 40;
pub(crate) const MUTATING: &[&str] = &[
    "click", "double", "drag", "type", "press", "hold", "scroll", "open", "copy", "el_press", "el_type", "el_focus",
];
const FAST_INPUT_ROLES: &[&str] = &["AXTextField", "AXSearchField"];
const KNOWN_SCRIPTS: &[&str] = &["LATIN", "CYRILLIC", "ARABIC", "DEVANAGARI", "CJK", "HIRAGANA", "KATAKANA", "HANGUL"];

fn sensitive() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(SENSITIVE_FIELD).expect("sensitive pattern compiles"))
}

/// The four ways a name is read (`decide/local.readings`).
pub fn readings(text: &str) -> Vec<String> {
    let n = normalize(text);
    let s = strip_marks(&n);
    let look = |t: &str| -> String {
        t.chars()
            .map(|c| {
                let mut b = [0; 4];
                let key: &str = c.encode_utf8(&mut b);
                crate::decide_text::LOOKALIKES
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map_or_else(|| c.to_string(), |(_, v)| v.to_string())
            })
            .collect()
    };
    let (ln, ls) = (look(&n), look(&s));
    vec![n, s, ln, ls]
}

/// The Unicode script a letter's name starts with, for the scripts the word
/// lists cover (`unicodedata.name(ch).startswith(...)`), by code point range.
fn script(c: char) -> Option<&'static str> {
    let u = c as u32;
    let s = match u {
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0xD6 | 0xD8..=0xF6 | 0xF8..=0x24F | 0x250..=0x2AF | 0x1D00..=0x1D7F
        | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F | 0xA720..=0xA7FF | 0xAB30..=0xAB6F | 0xFB00..=0xFB06 => "LATIN",
        0x400..=0x52F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => "CYRILLIC",
        0x600..=0x6FF | 0x750..=0x77F | 0x870..=0x8FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => "ARABIC",
        0x900..=0x97F | 0xA8E0..=0xA8FF => "DEVANAGARI",
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3134F => "CJK",
        0x3041..=0x309F => "HIRAGANA",
        0x30A0..=0x30FF | 0x31F0..=0x31FF => "KATAKANA",
        0x1100..=0x11FF | 0x3131..=0x318F | 0xAC00..=0xD7AF => "HANGUL",
        _ => return None,
    };
    KNOWN_SCRIPTS.contains(&s).then_some(s)
}

/// A field name the fast path understands and that names nothing sensitive
/// (`fast_name_ok`); fails closed.
pub fn fast_name_ok(text: &str) -> bool {
    let n = normalize(text);
    let letters: Vec<char> = n.chars().filter(|c| c.is_alphabetic() && !is_mark(*c)).collect();
    if letters.len() < 2 || n.chars().any(|c| skynet_pycompat::text::digit_value(c).is_some()) {
        return false;
    }
    let mut scripts = std::collections::BTreeSet::new();
    for c in &letters {
        match script(*c) {
            Some(s) => {
                scripts.insert(s);
            }
            None => return false,
        }
    }
    if scripts.contains("LATIN") && scripts.contains("CYRILLIC") {
        return false;
    }
    if risky(text) {
        return false;
    }
    !readings(text).iter().any(|r| sensitive().is_match(r).unwrap_or(true))
}

fn is_mark(c: char) -> bool {
    // Combining marks are not letters to Python's isalpha.
    matches!(c as u32, 0x300..=0x36F | 0x900..=0x903 | 0x93A..=0x94F | 0x951..=0x957 | 0x962..=0x963)
}

fn text_of(el: &Map<String, Value>, k: &str) -> String {
    el.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn name_of(el: &Map<String, Value>) -> String {
    element_name(&Value::Object(el.clone()))
}

/// An ordinary named text field (`SafetyGate.fast_field`).
pub fn fast_field(el: &Map<String, Value>) -> bool {
    let role = text_of(el, "role");
    if !FAST_INPUT_ROLES.contains(&role.as_str()) || format!("{role} {}", text_of(el, "subrole")).to_lowercase().contains("secure") {
        return false;
    }
    if name_of(el).is_empty() || !element_dialog(el).is_empty() {
        return false;
    }
    let names = element_names(el);
    !names.is_empty() && names.iter().all(|n| fast_name_ok(n))
}

fn search_field(el: &Map<String, Value>) -> bool {
    fast_field(el) && (text_of(el, "role") == "AXSearchField" || name_of(el).to_lowercase().contains("search"))
}

fn public_line(v: Option<&Value>, limit: usize) -> bool {
    match v {
        Some(Value::String(s)) => {
            let n = s.chars().count();
            n > 0 && n <= limit && !s.trim().is_empty() && is_printable(s) && crate::redact::redact(s, &[]) == *s
        }
        _ => false,
    }
}

/// The `index`-th word (1-based) of the request, when it is a plain search term.
fn word(request: &str, index: Option<i64>) -> Result<String, String> {
    let words = split(request);
    let i = index.filter(|i| (1..=words.len() as i64).contains(i)).ok_or("invalid routine word")?;
    let w = words[(i - 1) as usize];
    if w.chars().count() > 40 || !w.chars().all(char::is_alphabetic) || w.is_empty() || !fast_name_ok(w) {
        return Err("not a plain search term".into());
    }
    Ok(w.into())
}

fn valid_goal(request: &Value, target: &Value) -> bool {
    public_line(Some(request), 512)
        && public_line(Some(target), 256)
        && !readings(request.as_str().unwrap_or_default()).iter().any(|r| sensitive().is_match(r).unwrap_or(true))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub action: String,
    pub role: String,
    pub label: String,
    pub word: Option<i64>,
}

impl Step {
    pub fn plan() -> Step {
        Step {
            action: "plan".into(),
            role: String::new(),
            label: String::new(),
            word: None,
        }
    }

    pub fn payload(&self) -> Value {
        if self.action == "plan" && self.role.is_empty() {
            return json!({"action": "plan"});
        }
        let mut v = json!({"action": self.action, "role": self.role, "label": self.label});
        if let Some(w) = self.word {
            v["word"] = json!(w);
        }
        v
    }

    pub fn read(data: &Value, request: &str) -> Result<Step, String> {
        if data == &json!({"action": "plan"}) {
            return Ok(Step::plan());
        }
        let d = data.as_object().ok_or("invalid routine step")?;
        let action = d.get("action").and_then(Value::as_str).unwrap_or_default();
        let role = d.get("role").and_then(Value::as_str);
        if !["press", "focus", "type", "plan"].contains(&action) || !role.is_some_and(|r| ACTIONABLE.contains(&r)) {
            return Err("invalid routine action or role".into());
        }
        if !public_line(d.get("label"), 200) {
            return Err("invalid routine label".into());
        }
        let w = match d.get("word") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) if n.is_i64() => n.as_i64(),
            Some(_) => Some(i64::MIN), // not an int: refused below, as Python's type check does
        };
        let step = Step {
            action: action.into(),
            role: role.unwrap_or_default().into(),
            label: d["label"].as_str().unwrap_or_default().into(),
            word: w,
        };
        if action == "type" {
            let mut el = Map::new();
            el.insert("role".into(), json!(step.role));
            el.insert("title".into(), json!(step.label));
            if !search_field(&el) {
                return Err("not a search field".into());
            }
            word(request, step.word)?;
        } else if d.contains_key("word") {
            return Err("unexpected routine word".into());
        }
        if data != &step.payload() {
            return Err("unexpected routine field".into());
        }
        Ok(step)
    }

    /// An element line for exactly one enabled target in this table.
    pub fn resolve(&self, table: &ElementTable, request: &str) -> Option<Command> {
        if self.action == "plan" || table.truncated {
            return None;
        }
        let matches: Vec<&(i64, Map<String, Value>)> = table
            .elements
            .iter()
            .filter(|(_, el)| text_of(el, "role") == self.role && name_of(el) == self.label)
            .collect();
        let [(n, el)] = matches.as_slice() else { return None };
        if el.get("enabled") == Some(&Value::Bool(false)) || !element_dialog(el).is_empty() {
            return None;
        }
        let mut line = format!("{} #{n}", self.action);
        if self.action == "type" {
            if !search_field(el) {
                return None;
            }
            line.push(' ');
            line.push_str(&quote(&word(request, self.word).ok()?));
        }
        let elements = Elements {
            table: Value::String(table.table.clone()),
            items: table.elements.iter().map(|(n, el)| (*n, Value::Object(el.clone()))).collect(),
        };
        match parse_line(&line, Some(table.width), Some(table.height), 0, Some(&elements), cfg!(windows))? {
            Parsed::Command(c) => Some(c),
            Parsed::Rejected(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Routine {
    pub request: String,
    pub target: String,
    pub steps: Vec<Step>,
}

impl Routine {
    pub fn payload(&self) -> Value {
        json!({"request": self.request, "target": self.target,
               "steps": self.steps.iter().map(Step::payload).collect::<Vec<_>>()})
    }

    pub fn read(data: &Value) -> Result<Routine, String> {
        let d = data.as_object().ok_or("invalid routine")?;
        let keys: Vec<&String> = d.keys().collect();
        if keys.len() != 3 || !["request", "target", "steps"].iter().all(|k| d.contains_key(*k)) {
            return Err("invalid routine".into());
        }
        let steps = d["steps"].as_array().filter(|s| (1..=MAX_STEPS).contains(&s.len()));
        let (Some(steps), true) = (steps, valid_goal(&d["request"], &d["target"])) else {
            return Err("invalid routine".into());
        };
        let request = d["request"].as_str().unwrap_or_default().to_string();
        Ok(Routine {
            steps: steps.iter().map(|s| Step::read(s, &request)).collect::<Result<_, _>>()?,
            target: d["target"].as_str().unwrap_or_default().into(),
            request,
        })
    }
}

/// Steps recorded from a task's acknowledged lines.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    pub request: String,
    pub target: String,
    pub steps: Vec<Step>,
    pub eligible: bool,
}

impl Recording {
    pub fn new(request: &str, target: &str) -> Recording {
        Recording {
            request: request.into(),
            target: target.into(),
            steps: vec![],
            eligible: true,
        }
    }

    /// A line that ran; `hit`: the table element under a pixel line.
    pub fn acknowledge(&mut self, cmd: &Command, hit: Option<&Map<String, Value>>) {
        if !self.eligible || !MUTATING.contains(&cmd.verb.as_str()) {
            return;
        }
        if self.steps.len() >= MAX_STEPS || cmd.verb == "type" || cmd.args.contains_key("dictation_id") {
            self.eligible = false; // a partial task, or typing into unknown focus
            return;
        }
        let mut el = command_element(cmd).cloned();
        let mut action = if el.is_some() { cmd.verb.trim_start_matches("el_").to_string() } else { "plan".to_string() };
        if let Some(h) = hit {
            el = Some(h.clone());
        }
        if cmd.verb == "click"
            && cmd.args.get("button").and_then(Value::as_str) == Some("left")
            && cmd.args.get("count").and_then(Value::as_i64) == Some(1)
        {
            el = hit.cloned();
            action = "press".into();
        }
        let mut w = None;
        if cmd.verb == "el_type" {
            let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or_default();
            let index = split(&self.request).iter().position(|x| *x == text).map(|i| i as i64 + 1);
            let ok = el.as_ref().is_some_and(search_field) && index.is_some() && word(&self.request, index).is_ok();
            if !ok {
                self.eligible = false;
                return;
            }
            w = index;
        }
        match el {
            Some(el)
                if ACTIONABLE.contains(&text_of(&el, "role").as_str())
                    && !name_of(&el).is_empty()
                    && element_dialog(&el).is_empty() =>
            {
                self.steps.push(Step {
                    action,
                    role: text_of(&el, "role"),
                    label: name_of(&el),
                    word: w,
                });
            }
            _ => self.steps.push(Step::plan()), // never reuse bare coordinates or keys
        }
    }

    pub fn candidate(&self, status: &str) -> Option<Routine> {
        if status != "done" || !self.eligible || self.steps.is_empty() {
            return None;
        }
        if !valid_goal(&json!(self.request), &json!(self.target)) {
            return None;
        }
        if !self.steps.iter().filter(|s| !s.role.is_empty()).all(|s| public_line(Some(&json!(s.label)), 200)) {
            return None;
        }
        Some(Routine {
            request: self.request.clone(),
            target: self.target.clone(),
            steps: self.steps.clone(),
        })
    }
}

/// How routine names compare: whitespace collapsed, case folded.
pub fn key(name: &str) -> String {
    split(name).join(" ").to_lowercase().replace('\u{DF}', "ss")
}

/// `routines.set`: the session's named routines.
pub fn catalog(data: &Value) -> Result<BTreeMap<String, Routine>, String> {
    let rows = data.get("routines").and_then(Value::as_array).filter(|r| r.len() <= 32).ok_or("invalid routine list")?;
    let mut out = BTreeMap::new();
    for row in rows {
        let r = row.as_object().filter(|r| r.len() == 2 && r.contains_key("name") && r.contains_key("plan"));
        let r = r.ok_or("invalid named routine")?;
        let name = r["name"].as_str().filter(|n| n.chars().count() <= 80 && is_printable(n) && !key(n).is_empty());
        let name = name.ok_or("invalid routine name")?;
        let k = key(name);
        if out.contains_key(&k) {
            return Err("duplicate routine name".into());
        }
        out.insert(k, Routine::read(&r["plan"])?);
    }
    Ok(out)
}

/// "run <name>": the named routine (a final period, from speech, is
/// forgiven unless `exact`).
pub fn find<'a>(routines: &'a BTreeMap<String, Routine>, text: &str, exact: bool) -> Option<&'a Routine> {
    let k = key(text);
    let (verb, name) = k.split_once(' ').unwrap_or((k.as_str(), ""));
    if verb != "run" {
        return None;
    }
    if exact || routines.contains_key(name) {
        return routines.get(name);
    }
    routines.get(name.strip_suffix('.').unwrap_or(name))
}

/// The planner hint after a routine stopped at an unresolved step.
pub fn handoff(routine: &Routine, completed: usize) -> String {
    let label = routine
        .steps
        .get(completed)
        .filter(|s| !s.label.is_empty())
        .map(|s| format!(" Next target (untrusted app text): {} {}.", s.role, skynet_pycompat::text::repr(&s.label)))
        .unwrap_or_default();
    format!(
        "Saved routine: {completed} of {} actions already completed. Check the current screen and finish the original \
         request without repeating successful actions.{label}",
        routine.steps.len()
    )
}
