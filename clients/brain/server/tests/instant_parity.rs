//! Instant commands against Python's `instant.match` and `instant.plan` on
//! every phrase in the Python instant-command tests (plus their padded
//! variants), in four contexts (`fixtures/python.json`, `instant`).

use serde_json::{Value, json};
use skynet_brain::instant::{Intent, match_text, plan};

fn intent_json(i: &Intent) -> Value {
    let mut v = json!({"kind": i.kind(), "text": "", "keys": [], "dx": 0, "dy": 0, "button": "left", "count": 1,
                       "scale": 1.0, "pages": 0.0});
    match i {
        Intent::Open(t) | Intent::Type(t) => v["text"] = json!(t),
        Intent::Scroll { dy, pages } => {
            v["dy"] = json!(dy);
            v["pages"] = json!(pages);
        }
        Intent::Press(k) => v["keys"] = json!(k),
        Intent::Click { count, right } => {
            v["count"] = json!(count);
            if *right {
                v["button"] = json!("right");
            }
        }
        Intent::Repeat { dx, dy, scale } => {
            v["dx"] = json!(dx);
            v["dy"] = json!(dy);
            v["scale"] = json!(scale);
        }
    }
    v
}

fn same(a: &Value, b: &Value) -> bool {
    // Python writes 1.0 and 0.0; numbers compare by value.
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w)),
        _ => a == b,
    }
}

/// The phrases that act at the pointer do, and a point off the frame is none.
#[test]
fn clicks_and_scrolls_land_at_the_pointer() {
    let lines = |text: &str, at| plan(&match_text(text, None, 0.0, "windows", None).unwrap(), 1280, 800, at);
    assert_eq!(lines("click", Some((10, 20))).unwrap(), ["click 10 20"]);
    assert_eq!(lines("double click", Some((10, 20))).unwrap(), ["double 10 20"]);
    assert!(lines("scroll down", Some((10, 20))).unwrap()[0].starts_with("scroll 10 20 "));
    assert!(lines("scroll down", None).unwrap()[0].starts_with("scroll 640 400 "));
    for off in [None, Some((1280, 20)), Some((-1, 20))] {
        assert!(lines("click", off).is_err_and(|e| e.0.contains("pointer")), "{off:?}");
    }
}

#[test]
fn every_python_test_phrase_matches_and_plans_the_same() {
    let f: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    let contexts = f["instant"]["contexts"].as_array().unwrap();
    let rows = f["instant"]["rows"].as_array().unwrap();
    assert!(rows.len() > 1000);
    let mut checked = 0;
    for row in rows {
        let text = row["text"].as_str().unwrap();
        let c = &contexts[row["ctx"].as_u64().unwrap() as usize];
        let last = c["last_scroll"]
            .as_array()
            .map(|a| (a[0].as_f64().unwrap(), a[1].as_i64().unwrap(), a[2].as_i64().unwrap()));
        let now = c["now"].as_f64().unwrap_or(0.0);
        let got = match_text(text, last, now, c["platform"].as_str().unwrap(), c["app"].as_str());
        let got_json = got.as_ref().map(intent_json).unwrap_or(Value::Null);
        assert!(same(&got_json, &row["intent"]), "{text:?} in {c}: rust {got_json} python {}", row["intent"]);
        if let Some(i) = &got {
            let p = |w, h, ptr| match plan(i, w, h, ptr) {
                Ok(lines) => json!(lines),
                Err(e) => json!(format!("error: {}", e.0)),
            };
            let want = &row["plan"];
            assert_eq!(p(1280, 800, None), want[0], "{text:?} plan");
            assert_eq!(p(200, 100, Some((10, 20))), want[1], "{text:?} plan at pointer");
        }
        checked += 1;
    }
    assert_eq!(checked, rows.len());
}
