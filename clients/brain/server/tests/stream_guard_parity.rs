//! The stream guard against Python's `StreamGuard` on the same chunk
//! sequences (`fake.unreliable` streams and hand-made restarts, gaps and
//! conflicts; `fixtures/python.json`, `stream_guard`).

use serde_json::Value;
use skynet_brain::stream_guard::{Delta, StreamGuard};

#[test]
fn guard_matches_python() {
    let f: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    let cases = f["stream_guard"].as_array().unwrap();
    assert!(cases.len() >= 30);
    for c in cases {
        let mut g = StreamGuard::new();
        let mut text = String::new();
        for ch in c["chunks"].as_array().unwrap() {
            let d = Delta {
                text: ch[0].as_str().unwrap().into(),
                offset: ch[1].as_u64().map(|o| o as usize),
                attempt: ch[2].as_u64().unwrap() as u32,
            };
            text.push_str(&g.feed(&d));
        }
        assert_eq!(text, c["text"].as_str().unwrap(), "{c}");
        assert_eq!(g.repeats as u64, c["repeats"].as_u64().unwrap(), "repeats {c}");
        assert_eq!(g.reordered as u64, c["reordered"].as_u64().unwrap(), "reordered {c}");
        assert_eq!(g.restarts as u64, c["restarts"].as_u64().unwrap(), "restarts {c}");
        assert_eq!(g.diverged.as_deref(), c["diverged"].as_str(), "diverged {c}");
        assert_eq!(g.missing() as u64, c["missing"].as_u64().unwrap(), "missing {c}");
    }
}
