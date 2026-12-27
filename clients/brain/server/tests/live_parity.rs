//! Live mode against the Python brain: the resolver's matcher, the Gemini
//! Live setup message and socket URLs, the prompt and tool table
//! (tests/fixtures/python.json, from gen_fixtures.py).

use serde_json::{Map, Value, json};
use skynet_brain::live_backends::{GeminiConfig, gemini_setup, gemini_ws_url};
use skynet_brain::live_resolve::{describe, look, over};

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/python.json")).unwrap()
}

#[test]
fn look_picks_what_python_picks() {
    let f = fixtures();
    let screens = f["live_match"].as_array().unwrap();
    assert!(screens.len() >= 38, "each with the roles of macOS, and of Windows and Linux");
    for (n, screen) in screens.iter().enumerate() {
        let cands: Vec<Map<String, Value>> =
            screen["candidates"].as_array().unwrap().iter().map(|c| c.as_object().unwrap().clone()).collect();
        assert_eq!(json!(cands.iter().map(describe).collect::<Vec<_>>()), screen["labels"]);
        let cases = screen["cases"].as_array().unwrap();
        assert!(!cases.is_empty() && (n > 1 || cases.len() >= 40));
        for case in cases {
            let target = case["target"].as_str().unwrap();
            let got = look(target, &cands);
            let got = json!({"target": target, "found": got.found, "score": got.score, "options": got.options, "tie": got.tie});
            assert_eq!(got["score"].as_f64(), case["score"].as_f64(), "{target}");
            for k in ["found", "options", "tie"] {
                assert_eq!(got[k], case[k], "{target}: {k}");
            }
        }
    }
}

#[test]
fn what_an_open_menu_covers_is_what_python_says() {
    let f = fixtures();
    let screens = f["live_over"].as_array().unwrap();
    assert!(screens.len() >= 16);
    let mut covered = 0;
    for screen in screens {
        let cands: Vec<Map<String, Value>> =
            screen["candidates"].as_array().unwrap().iter().map(|c| c.as_object().unwrap().clone()).collect();
        for case in screen["cases"].as_array().unwrap() {
            let n = |i: usize| case[i].as_i64().unwrap();
            let got = over(&cands[n(0) as usize], &cands, n(1), n(2));
            assert_eq!(json!(got), case[3], "{case} in {screen}");
            covered += usize::from(got.is_some());
        }
    }
    assert!(covered > 10, "{covered}");
}

#[test]
fn gemini_setup_and_urls_match() {
    let f = fixtures();
    let g = &f["gemini_live"];
    assert!(g.get("skipped").is_none(), "regenerate the fixtures with gen_fixtures.py");
    let tools = skynet_brain::live::tools();
    let setup = gemini_setup("gemini-4-live", &GeminiConfig::default(), "SYS", &tools[..2], Some("h1"));
    assert_eq!(setup, g["setup"]);
    for pair in g["urls"].as_array().unwrap() {
        assert_eq!(gemini_ws_url(pair[0].as_str().unwrap()), pair[1].as_str().unwrap());
    }
}

#[test]
fn prompt_and_tools_are_the_pythons() {
    let prompt = skynet_brain::live::live_prompt();
    assert!(prompt.contains("act(lines): run SkyNet command lines in order"));
    assert!(prompt.contains(if cfg!(windows) { "press ctrl+a" } else { "press cmd+a" }));
    let tools = skynet_brain::live::tools();
    assert_eq!(tools.len(), 6);
    assert_eq!(tools[5]["parameters"]["properties"]["op"]["enum"], serde_json::json!(["delegate", "add", "status", "stop"]));
}
