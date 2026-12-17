//! Saved routines against the Python code (`fixtures/python.json`,
//! `routines`): field-name checks, reading and resolving routines, the
//! catalog and "run <name>" lookup, and recording a candidate from lines.

use skynet_lines::commands::Elements;
use skynet_lines::elements::parse_table;
use skynet_lines::{Parsed, parse_line};
use serde_json::Value;
use skynet_brain::routines::{Recording, Routine, catalog, fast_name_ok, find};

fn fixtures() -> Value {
    let f: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    f["routines"].clone()
}

#[test]
fn field_names_match_python() {
    for c in fixtures()["fast_name_ok"].as_array().unwrap() {
        assert_eq!(fast_name_ok(c[0].as_str().unwrap()), c[1].as_bool().unwrap(), "{c}");
    }
}

#[test]
fn reading_and_resolving_match_python() {
    let f = fixtures();
    let table = parse_table(f["table"].as_object().unwrap()).unwrap();
    for c in f["read"].as_array().unwrap() {
        match Routine::read(&c["plan"]) {
            Err(e) => assert_eq!(Some(e.as_str()), c["error"].as_str(), "{}", c["plan"]),
            Ok(r) => {
                assert!(c["error"].is_null(), "python refused {}: {}", c["plan"], c["error"]);
                assert_eq!(r.payload(), c["payload"]);
                let resolved: Vec<Value> = r
                    .steps
                    .iter()
                    .map(|s| s.resolve(&table, &r.request).map_or(Value::Null, |c| Value::String(c.raw)))
                    .collect();
                assert_eq!(Value::Array(resolved), c["resolved"], "{}", c["plan"]);
            }
        }
    }
}

#[test]
fn catalog_and_lookup_match_python() {
    for c in fixtures()["catalog"].as_array().unwrap() {
        match catalog(&c["data"]) {
            Err(e) => assert_eq!(Some(e.as_str()), c["error"].as_str(), "{}", c["data"]),
            Ok(cat) => {
                let keys: Vec<&String> = cat.keys().collect();
                assert_eq!(serde_json::to_value(&keys).unwrap(), c["keys"]);
                for (k, want) in c["matches"].as_object().unwrap() {
                    let (text, exact) = k.rsplit_once('|').unwrap();
                    let got = find(&cat, text, exact == "True").map(|r| r.request.clone());
                    assert_eq!(got.as_deref(), want.as_str(), "{k}");
                }
            }
        }
    }
}

#[test]
fn recordings_match_python() {
    let f = fixtures();
    let table = parse_table(f["table"].as_object().unwrap()).unwrap();
    let elements = Elements {
        table: Value::String(table.table.clone()),
        items: table.elements.iter().map(|(n, el)| (*n, Value::Object(el.clone()))).collect(),
    };
    let n = |el: &serde_json::Map<String, Value>, k: &str| el[k].as_i64().unwrap();
    for c in f["recordings"].as_array().unwrap() {
        let mut rec = Recording::new(c["request"].as_str().unwrap(), "Shop");
        for line in c["lines"].as_array().unwrap() {
            let Some(Parsed::Command(cmd)) = parse_line(line.as_str().unwrap(), Some(1280), Some(720), 0, Some(&elements), cfg!(windows))
            else {
                panic!("{line}")
            };
            let hit = if ["click", "double", "drag", "move", "scroll"].contains(&cmd.verb.as_str()) {
                let (x, y) = (cmd.int("x"), cmd.int("y"));
                table
                    .elements
                    .iter()
                    .filter(|(_, el)| n(el, "x") <= x && x < n(el, "x") + n(el, "w") && n(el, "y") <= y && y < n(el, "y") + n(el, "h"))
                    .min_by_key(|(k, el)| (n(el, "w") * n(el, "h"), *k))
                    .map(|(_, el)| el.clone())
            } else {
                None
            };
            rec.acknowledge(&cmd, hit.as_ref());
        }
        let got = rec.candidate("done").map(|r| r.payload()).unwrap_or(Value::Null);
        assert_eq!(got, c["candidate"], "{}", c["lines"]);
        assert_eq!(rec.candidate("stopped").is_some(), c["not_done"].as_bool().unwrap());
    }
}
