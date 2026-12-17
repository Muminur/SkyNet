//! The config TOML subset against Python's `tomllib` on the same documents
//! (`fixtures/python.json`, `toml`): equal values where Python reads one,
//! an error where Python refuses, and an error (never a misread) for valid
//! TOML outside the subset (dates, arrays of tables).

use serde_json::Value;

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64() && x.is_f64() == y.is_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w)),
        _ => a == b,
    }
}

#[test]
fn toml_matches_tomllib() {
    let f: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    for c in f["toml"].as_array().unwrap() {
        let doc = c["doc"].as_str().unwrap();
        let got = skynet_brain::toml::parse(doc);
        if let Some(want) = c.get("value") {
            let got = Value::Object(got.unwrap_or_else(|e| panic!("{doc:?}: {e}")));
            assert!(same(&got, want), "{doc:?}: rust {got} python {want}");
        } else {
            assert!(got.is_err(), "{doc:?} must be refused, got {got:?}");
        }
    }
}
