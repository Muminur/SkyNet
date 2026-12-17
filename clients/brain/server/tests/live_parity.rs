//! Live mode against the Python brain: the resolver's matcher, the Gemini
//! Live setup message and socket URLs, the prompt and tool table
//! (tests/fixtures/python.json, from gen_fixtures.py).

use serde_json::{Map, Value};
use skynet_brain::live_backends::{GeminiConfig, gemini_setup, gemini_ws_url};
use skynet_brain::live_resolve::match_ax;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/python.json")).unwrap()
}

#[test]
fn match_ax_picks_what_python_picks() {
    let f = fixtures();
    let cands: Vec<Map<String, Value>> =
        f["live_match"]["candidates"].as_array().unwrap().iter().map(|c| c.as_object().unwrap().clone()).collect();
    let cases = f["live_match"]["cases"].as_array().unwrap();
    assert!(cases.len() >= 10);
    for case in cases {
        let target = case[0].as_str().unwrap();
        let got = match_ax(target, &cands).map(|(i, s)| (i as u64, (s * 1e9).round() / 1e9));
        let want = case[1].as_array().map(|w| (w[0].as_u64().unwrap(), (w[1].as_f64().unwrap() * 1e9).round() / 1e9));
        assert_eq!(got, want, "{target}");
    }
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
