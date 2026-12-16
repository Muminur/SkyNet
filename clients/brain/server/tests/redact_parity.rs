//! Key scrubbing and the offline decider against the Python functions'
//! outputs for the same inputs (`fixtures/python.json`).

use serde_json::Value;
use skynet_brain::decider::{imperative, risk_level};
use skynet_brain::redact::{redact, safe_error_text, scrub_long_tokens};
use skynet_brain::risky::risky;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/python.json")).unwrap()
}

/// The fixture set this env var's value as a key; passing it as `extra`
/// scrubs it the same way.
const FIXTURE_SECRET: &str = "fixture-secret-value-123";

#[test]
fn redact_matches_python() {
    for c in fixtures()["redact"].as_array().unwrap() {
        let text = c[0].as_str().unwrap();
        let r = redact(text, &[FIXTURE_SECRET]);
        assert_eq!(r, c[1].as_str().unwrap(), "redact {text:?}");
        assert_eq!(scrub_long_tokens(&r), c[2].as_str().unwrap(), "provider text {text:?}");
    }
}

#[test]
fn error_bodies_match_python() {
    for c in fixtures()["safe_error_text"].as_array().unwrap() {
        assert_eq!(safe_error_text(c[0].as_str().unwrap().as_bytes(), 400), c[1].as_str().unwrap(), "{c}");
    }
}

#[test]
fn offline_decider_matches_python() {
    let f = fixtures();
    for c in f["local"].as_array().unwrap() {
        let text = c[0].as_str().unwrap();
        assert_eq!(risk_level(text, 5), c[1].as_f64().unwrap(), "risk_level {text:?}");
        assert_eq!(imperative(text), c[2].as_bool().unwrap(), "imperative {text:?}");
    }
    for c in f["risky"].as_array().unwrap() {
        assert_eq!(risky(c[0].as_str().unwrap()), c[1].as_bool().unwrap(), "risky {c}");
    }
}
