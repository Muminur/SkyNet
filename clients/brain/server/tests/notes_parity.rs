//! Memory and history hints, Insert's text, and per-app notes against the
//! Python functions (`fixtures/python.json`: `hints`, `app_notes`).

use serde_json::{Value, json};
use skynet_brain::app_notes::{AppNotes, app_key};
use skynet_brain::prompt::{history_hint, insert_text, memory_hint};

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/python.json")).unwrap()
}

#[test]
fn hints_match_python() {
    let f = fixtures();
    for c in f["hints"]["memory"].as_array().unwrap() {
        assert_eq!(memory_hint(c[0].as_str().unwrap()), c[1].as_str().unwrap());
    }
    for c in f["hints"]["history"].as_array().unwrap() {
        let rows: Vec<(String, String, bool)> = c[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r[0].as_str().unwrap().into(), r[1].as_str().unwrap().into(), r[2].as_bool().unwrap()))
            .collect();
        assert_eq!(history_hint(&rows), c[1].as_str().unwrap());
    }
    for c in f["hints"]["insert"].as_array().unwrap() {
        assert_eq!(insert_text(c[0].as_str().unwrap()), c[1].as_str().unwrap(), "{c}");
    }
}

fn temp() -> std::path::PathBuf {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("skynet-notes-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn app_notes_match_python() {
    let f = fixtures();
    for c in f["app_notes"]["keys"].as_array().unwrap() {
        assert_eq!(app_key(c[0].as_str().unwrap()), c[1].as_str().unwrap());
    }
    let dir = temp();
    let store = AppNotes::in_data_dir(&dir);
    for c in f["app_notes"]["cases"].as_array().unwrap() {
        if let Some(adds) = c.get("adds") {
            let _ = std::fs::remove_file(&store.path);
            for a in adds.as_array().unwrap() {
                let got = match store.add(a[0].as_str().unwrap(), a[1].as_str().unwrap()) {
                    Ok((app, lines)) => json!([app, lines]),
                    Err(e) => json!(format!("error: {e}")),
                };
                assert_eq!(got, a[2], "{a}");
            }
            // Python reads back what this port wrote, and the other way round.
            let written: Value = serde_json::from_str(&std::fs::read_to_string(&store.path).unwrap()).unwrap();
            assert_eq!(written, c["written"]);
            continue;
        }
        // The file exactly as Python wrote it (key order matters: the first ten apps count).
        std::fs::write(&store.path, c["file_text"].as_str().unwrap()).unwrap();
        let all = store.all().ok().map(|n| {
            Value::Object(n.into_iter().map(|(k, v)| (k, json!(v))).collect())
        });
        match (&all, c["all"].is_null()) {
            (None, true) => {}
            (Some(a), false) => assert!(same_unordered(a, &c["all"]), "{a} vs {}", c["all"]),
            _ => panic!("all: {all:?} vs {}", c["all"]),
        }
        for (name, want) in c["for_app"].as_object().unwrap() {
            let got = store.for_app(Some(name)).map(|(a, l)| json!([a, l])).unwrap_or(Value::Null);
            assert_eq!(&got, want, "for_app {name:?} in {}", c["file"]);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn same_unordered(a: &Value, b: &Value) -> bool {
    a == b
}
