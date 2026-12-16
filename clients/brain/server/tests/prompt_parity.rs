//! The Rust-built planner prompt, context and helper texts against what the
//! Python brain's own code builds for the same inputs
//! (`tests/fixtures/python.json`, written by `tests/fixtures/gen_fixtures.py`).

use serde_json::Value;
use skynet_brain::prompt::{Context, PromptOptions, build_context, plain_note, system_prompt};

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/python.json")).unwrap()
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().map(s).collect()).unwrap_or_default()
}

fn b(v: &Value) -> bool {
    v.as_bool().unwrap_or(false)
}

#[test]
fn system_prompts_match_python() {
    let f = fixtures();
    let cases = f["system_prompt"].as_array().unwrap();
    assert!(cases.len() >= 90);
    for c in cases {
        let o = PromptOptions {
            space: s(&c["space"]),
            pointer: b(&c["pointer"]),
            elements: b(&c["elements"]),
            guide: b(&c["guide"]),
            platform: s(&c["platform"]),
            language: s(&c["language"]),
            app_client: b(&c["app_client"]),
            draw: c["draw"].as_bool().unwrap_or(true),
            draw_visible: b(&c["draw_visible"]),
        };
        assert_eq!(system_prompt(&o), s(&c["text"]), "{o:?}");
    }
}

#[test]
fn contexts_match_python() {
    for c in fixtures()["build_context"].as_array().unwrap() {
        let a = &c["args"];
        let ctx = Context {
            task: s(&a["task"]),
            width: a["frame"]["width"].as_u64().unwrap() as u32,
            height: a["frame"]["height"].as_u64().unwrap() as u32,
            t: a["frame"]["t"].as_f64().unwrap(),
            turn: a["turn"].as_u64().unwrap() as u32,
            max_turns: a["max_turns"].as_u64().unwrap() as u32,
            held: s(&a["held"]),
            confirmed: strings(&a["confirmed"]),
            feedback: strings(&a["feedback"]),
            tasks_summary: s(&a["tasks_summary"]),
            notes: strings(&a["notes"]),
            transcript: strings(&a["transcript"]),
            cursor_px: a["cursor_px"].as_array().map(|p| (p[0].as_i64().unwrap(), p[1].as_i64().unwrap())),
            hints: strings(&a["hints"]),
            dry_run: b(&a["dry_run"]),
            space: a["space"].as_str().unwrap_or("pixels").into(),
            elements: a["elements"].as_array().map(|_| strings(&a["elements"])),
            elements_truncated: b(&a["elements_truncated"]),
            guide: b(&a["guide"]),
            app_notes: a["app_notes"].as_array().map(|p| (s(&p[0]), strings(&p[1]))),
        };
        assert_eq!(build_context(&ctx), s(&c["text"]));
    }
}

#[test]
fn plain_notes_match_python() {
    for c in fixtures()["plain_note"].as_array().unwrap() {
        assert_eq!(plain_note(&s(&c[0])), s(&c[1]), "{c}");
    }
}
