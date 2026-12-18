//! Drawings and `copy` in the planner against the Python brain's own code
//! (`tests/fixtures/python.json`, `draw`, written by
//! `tests/fixtures/gen_fixtures.py`): Guide's verbs, which draw lines a
//! client with or without `draw` gets and the draw budget's answers, the
//! `draw.event` feedback lines, and the region `copy` cuts from the frame.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use skynet_brain::planner::{CLIPBOARD_NOTICE, DrawLane, GUIDE_VERBS, crop_png, draw_refusal};
use skynet_brain::session::{add_draw_note, draw_event_parts, event_error_text};
use skynet_lines::commands::{Elements, Parsed, parse_line};
use skynet_lines::draw::{DrawBudget, is_legacy, text_of};

fn draw() -> Value {
    let f: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    assert!(f["draw"].get("skipped").is_none(), "the generator skipped drawings: {}", f["draw"]["skipped"]);
    f["draw"].clone()
}

fn table() -> Elements {
    Elements {
        table: json!("t_fixture"),
        items: [(3, json!({"role": "button", "title": "Send", "x": 600, "y": 300, "w": 80, "h": 30}))].into(),
    }
}

fn parse(line: &str) -> skynet_lines::Command {
    match parse_line(line, Some(1280), Some(720), 0, Some(&table()), false) {
        Some(Parsed::Command(c)) => c,
        other => panic!("{line}: {other:?}"),
    }
}

#[test]
fn guide_points_and_draws_like_python() {
    let d = draw();
    let want: BTreeSet<&str> = d["guide_verbs"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let got: BTreeSet<&str> = GUIDE_VERBS.iter().copied().collect();
    assert_eq!(got, want);
    for v in d["show_verbs"].as_array().unwrap() {
        assert!(GUIDE_VERBS.contains(&v.as_str().unwrap()), "{v}");
    }
}

#[test]
fn draw_lines_with_and_without_the_draw_capability_match_python() {
    let d = draw();
    let rows = d["refusals"].as_array().unwrap();
    assert!(rows.len() >= 70);
    let mut budgets = [DrawBudget::default(), DrawBudget::default()];
    let mut diffs = vec![];
    let mut i = 0;
    let mut last_can = None;
    for r in rows {
        let can = r[0].as_bool().unwrap();
        if last_can != Some(can) {
            (i, last_can) = (0, Some(can));
        }
        let budget = &mut budgets[can as usize];
        if i % 7 == 0 {
            budget.new_turn();
        }
        i += 1;
        let line = r[1].as_str().unwrap();
        let now = r[2].as_f64().unwrap();
        let cmd = parse(line);
        let got = json!([
            can,
            line,
            now,
            cmd.raw,
            cmd.verb,
            is_legacy(&cmd.verb, &cmd.args),
            text_of(&cmd.args),
            draw_refusal(can, budget, &cmd, now),
        ]);
        if &got != r {
            diffs.push(format!("rust   {got}\npython {r}"));
        }
    }
    assert!(diffs.is_empty(), "{} of {} differ:\n{}", diffs.len(), rows.len(), diffs.join("\n"));
}

#[test]
fn draw_events_match_python() {
    let d = draw();
    let mut notes: Vec<String> = vec![];
    for c in d["events"].as_array().unwrap() {
        let ev: skynet_protocol::brain::DrawEvent = serde_json::from_value(c["in"].clone()).unwrap();
        match draw_event_parts(&ev) {
            Ok((kind, ids, by)) => {
                assert!(c["error"].is_null(), "{c}");
                add_draw_note(&mut notes, skynet_lines::draw::feedback_line(kind, &ids, by));
            }
            Err(e) => assert_eq!(json!(event_error_text(&e)), c["error"], "{c}"),
        }
        assert_eq!(json!(notes), c["notes"], "{c}");
    }
    // While a task plans: the brain's budget and its next turn's feedback.
    let mut lane = DrawLane::default();
    let keep = parse("circle 10 10 5 @k1 keep");
    for c in d["brain_events"].as_array().unwrap() {
        lane.budget.check(&keep.verb, &keep.args, 1.0);
        let ids: Vec<String> = c[1].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        lane.event(c[0].as_str().unwrap(), &ids, c[2].as_str().unwrap());
        assert_eq!(json!(lane.feedback), c[3], "{c}");
        assert_eq!(json!(lane.budget.kept), c[4], "{c}");
        assert_eq!(json!(lane.budget.kept_anonymous), c[5], "{c}");
    }
}

#[test]
fn copy_cuts_the_region_python_cuts() {
    let d = draw();
    let c = &d["copy"];
    assert_eq!(c["notice"], CLIPBOARD_NOTICE);
    let jpeg = skynet_brain::live_backends::b64decode(c["jpeg"].as_str().unwrap()).unwrap();
    for case in c["crops"].as_array().unwrap() {
        let a: Vec<i64> = case[0].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
        let mut cmd = skynet_lines::Command::new("copy", Default::default(), "copy", 0);
        for (k, v) in ["x", "y", "w", "h"].iter().zip(&a) {
            cmd.args.insert(k.to_string(), json!(v));
        }
        let got = crop_png(&jpeg, &cmd);
        let size = got.as_ref().map(|g| json!([g["width"], g["height"]])).unwrap_or(Value::Null);
        assert_eq!(size, case[1], "copy {a:?}");
        if let Some(g) = got {
            let png = skynet_brain::live_backends::b64decode(g["png"].as_str().unwrap()).unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            let (w, h) = (g["width"].as_u64().unwrap() as u32, g["height"].as_u64().unwrap() as u32);
            assert_eq!(&png[16..24], [w.to_be_bytes(), h.to_be_bytes()].concat(), "the IHDR size");
        }
    }
}
