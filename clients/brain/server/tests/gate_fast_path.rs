//! The gate's fast path (`safety/gate.py`, `tests/test_gate_fast_path.py`)
//! and the "starts another agent" rule: `press #N` on, and `type #N` of one
//! plain line into, an ordinary named text field skips the decider call;
//! everything else takes the normal path. Field names and plain lines
//! against what Python answers (`fixtures/python.json`).

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use skynet_brain::decider::{Answer, DecideError, Decider, Question};
use skynet_brain::gate::{Gate, TypedLine, Verdict, fast_name_ok, plain_line};
use skynet_brain::provider::Image;
use skynet_gate::Action;
use skynet_lines::{Elements, Parsed, parse_line};

/// Counts risk questions; answers risk 0.
#[derive(Default)]
struct Counting {
    calls: usize,
}

impl Decider for Counting {
    fn name(&self) -> &str {
        "counting"
    }

    fn decide(&mut self, qs: &[Question], _: &str, _: &[Image], _: Option<Duration>) -> Result<Vec<Answer>, DecideError> {
        self.calls += 1;
        Ok(qs
            .iter()
            .map(|q| Answer { name: q.name.clone(), score: Some(0.0), probability: Some(0.0), ..Default::default() })
            .collect())
    }
}

fn el(n: i64, role: &str, title: &str, extra: Value) -> (i64, Value) {
    let mut e = json!({"n": n, "role": role, "title": title, "x": 4, "y": 4 + 10 * n, "w": 60, "h": 8});
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    (n, e)
}

fn cmd(line: &str, els: &[(i64, Value)]) -> skynet_lines::Command {
    let table = Elements { table: json!("t1"), items: els.iter().cloned().collect() };
    match parse_line(line, Some(1280), Some(720), 0, Some(&table), false) {
        Some(Parsed::Command(c)) => c,
        other => panic!("{line}: {other:?}"),
    }
}

fn assess(line: &str, els: &[(i64, Value)], held: &[String]) -> (Verdict, usize) {
    let mut d = Counting::default();
    let v = {
        let mut g = Gate::new("macos", true, "mutating", true, 0.6, &BTreeSet::new(), Some(&[]), &mut d);
        g.assess(&cmd(line, els), held, "", &[], "Task: x", &[])
    };
    (v, d.calls)
}

#[test]
fn field_names_and_plain_lines_match_python() {
    let all: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    let f = &all["fast_path"];
    assert!(f.get("skipped").is_none(), "{f}");
    let mut differ = vec![];
    for c in f["fast_name_ok"].as_array().unwrap() {
        let name = c[0].as_str().unwrap();
        if fast_name_ok(name) != c[1].as_bool().unwrap() {
            differ.push(name.to_string());
        }
    }
    assert!(differ.is_empty(), "fast_name_ok differs from Python for {differ:?}");
    for c in f["plain_line"].as_array().unwrap() {
        assert_eq!(plain_line(c[0].as_str().unwrap()), c[1].as_bool().unwrap(), "{c}");
    }
}

#[test]
fn press_and_one_line_into_a_plain_field_skip_the_decider() {
    let field = [el(1, "AXTextField", "Search", json!({}))];
    for line in ["press #1", "type #1 \"Jev\"", "type #1 \"Jev and more\""] {
        let (v, calls) = assess(line, &field, &[]);
        assert_eq!((v.action, v.fast, calls, v.backend.as_str()), (Action::Allow, true, 0, "fast path"), "{line}");
        assert!(v.reason.starts_with("fast path: "), "{}", v.reason);
    }
    // Pixel lines, other roles, sensitive names, dialogs, line breaks and held keys take the normal path.
    let (v, calls) = assess("click 40 18", &field, &[]);
    assert!(!v.fast && calls == 1);
    for (els, line) in [
        (vec![el(1, "AXTextArea", "Search", json!({}))], "press #1"),
        (vec![el(1, "AXSecureTextField", "Search", json!({}))], "press #1"),
        (vec![el(1, "AXTextField", "Search", json!({"subrole": "AXSecureTextField"}))], "press #1"),
        (vec![el(1, "AXTextField", "Password", json!({}))], "type #1 \"x\""),
        (vec![el(1, "AXTextField", "Card number", json!({}))], "type #1 \"x\""),
        (vec![el(1, "AXTextField", "Digit 1", json!({}))], "type #1 \"4\""),
        (vec![el(1, "AXTextField", "Name", json!({"dialog": "Rename"}))], "type #1 \"x\""),
        (vec![el(1, "AXButton", "Search", json!({}))], "press #1"),
        (vec![el(1, "AXTextField", "Search", json!({}))], "type #1 \"a\\tb\""),
    ] {
        let (v, calls) = assess(line, &els, &[]);
        assert!(!v.fast && calls >= 1, "{line} on {:?}: {v:?}", els[0].1);
    }
    let (v, calls) = assess("press #1", &field, &["cmd".to_string()]);
    assert!(!v.fast && calls == 1, "{v:?}");
}

#[test]
fn a_key_held_after_the_fast_path_withdraws_it() {
    let field = [el(1, "AXTextField", "Search", json!({}))];
    let (v, _) = assess("type #1 \"Jev\"", &field, &[]);
    assert!(v.fast);
    let mut d = Counting::default();
    let held: BTreeSet<String> = ["cmd".to_string()].into();
    let g = Gate::new("macos", true, "mutating", true, 0.6, &held, Some(&[]), &mut d);
    let again = g.ordered_verdict(&cmd("type #1 \"Jev\"", &field), v, &TypedLine::default());
    assert_eq!((again.action, again.fast), (Action::Confirm, false));
    assert_eq!(again.reason, "a key or mouse button is held (fast path withdrawn)");
}

#[test]
fn typing_a_command_that_starts_another_agent_asks_or_is_refused() {
    let none: [(i64, Value); 0] = [];
    let (v, _) = assess("type \"skynet run --text hi\"", &none, &[]);
    assert_eq!((v.action, v.reason.as_str()), (Action::Confirm, "starts another SkyNet agent"));
    let (v, _) = assess("type \"skynet run --live --yes-live --text hi\"", &none, &[]);
    assert_eq!((v.action, v.reason.as_str()), (Action::Deny, "starts another SkyNet agent with its checks off"));
    // Typed in pieces, the whole line is checked on Return.
    let mut d = Counting::default();
    let mut g = Gate::new("macos", true, "mutating", true, 0.6, &BTreeSet::new(), Some(&[]), &mut d);
    let mut line = TypedLine::default();
    for piece in ["type \"skynet run --live \"", "type \"--yes-live\""] {
        g.note_ran(&cmd(piece, &none), &mut line);
    }
    let v = g.ordered_verdict(&cmd("press return", &none), Verdict::new(Action::Allow, ""), &line);
    assert_eq!(v.action, Action::Deny);
    assert!(v.reason.starts_with("starts another SkyNet agent with its checks off"), "{}", v.reason);
    // A backslash line continuation joins the shell's way: su\ Return do is sudo.
    let (v, _) = assess("type \"su\\\\\\ndo ls\"", &none, &[]);
    assert_eq!(v.action, Action::Deny, "{v:?}");
    let _ = (Map::<String, Value>::new(), Instant::now());
}
