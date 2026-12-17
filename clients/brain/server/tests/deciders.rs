//! The System One deciders (`decide/jev.py`, `decide/nemotron.py`): TypeSafe
//! Jev directly or through OpenRouter, and Nemotron Decision on the user's
//! own server. Questions and answers against what the Python module returns
//! (`fixtures/python.json`); requests against a local mock server. No real
//! API is called; every URL is http://127.0.0.1.

mod common;

use std::sync::Arc;
use std::time::Instant;

use common::{Reply, error, serve};
use serde_json::{Value, json};
use skynet_brain::decider::{
    DecideError, Decider, JevDecider, NemotronDecider, Question, get_decider, risk, step_done,
    systemone_answers, systemone_questions, target,
};
use skynet_brain::provider::Image;

const KEY: &str = "ts-test-0123456789abcdefghij";

fn fixtures() -> Value {
    let all: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    all["systemone"].clone()
}

fn image() -> Image {
    Image {
        jpeg: Arc::new(b"\xff\xd8fake-jpeg\xff\xd9".to_vec()),
        width: 1280,
        height: 720,
    }
}

fn questions() -> Vec<Question> {
    let mut r3 = risk(3);
    r3.name = "risk3".into();
    vec![risk(5), step_done(), target(vec!["Send".into(), "Cancel".into()]), r3]
}

fn ok(body: Value) -> Reply {
    Reply {
        status: 200,
        content_type: "application/json",
        body: body.to_string(),
        chunk: 1 << 20,
    }
}

fn reply() -> Value {
    fixtures()["answers"][0][0].clone()
}

#[test]
fn system_one_questions_and_answers_match_python() {
    let f = fixtures();
    let qs = questions();
    for (q, want) in qs.iter().zip(f["questions"].as_array().unwrap()) {
        assert_eq!(json!([q.name, q.kind.as_str(), q.instructions, q.options, q.levels]), *want);
    }
    assert_eq!(systemone_questions(&qs), f["systemone_questions"]);
    for case in f["answers"].as_array().unwrap() {
        let got = match systemone_answers(&qs, &case[0], "b", Instant::now()) {
            Ok(answers) => {
                let rows: Vec<Value> = answers
                    .iter()
                    .zip(&qs)
                    .map(|(a, q)| {
                        let mut v = a.to_json(q.kind);
                        v.as_object_mut().unwrap().remove("latency_ms");
                        v
                    })
                    .collect();
                json!({"answers": rows})
            }
            Err(e) => json!({"error": e}),
        };
        assert_eq!(got, case[1], "{}", case[0]);
    }
}

#[test]
fn jev_sends_system_one_with_frames_as_assets() {
    let m = serve(vec![ok(reply()), error(401, &format!(r#"{{"error": "bad key {KEY}"}}"#)), ok(json!({"answers": 3}))]);
    let mut d = JevDecider::new("jev-latest", Some(KEY.into()), &format!("{}/v1/", m.base), false);
    assert_eq!(d.name(), "typesafe:jev-latest");
    let qs = questions();
    let a = d.decide(&qs, "Proposed action: click 1 2", &[image()], None).unwrap();
    assert_eq!((a[0].score, a[1].probability, a[2].choice.as_deref()), (Some(2.0), Some(0.75), Some("Send")));
    assert_eq!(a[0].backend, "typesafe:jev-latest");
    let r = m.requests.lock().unwrap()[0].clone();
    assert_eq!(r.path, "/v1/systemone");
    assert_eq!(r.header("authorization"), Some(format!("Bearer {KEY}").as_str()));
    assert_eq!(r.header("typesafe-danger-zone-images"), Some("true"));
    let body = r.json();
    assert_eq!(body["model"], "jev-latest");
    assert_eq!(body["questions"], systemone_questions(&qs));
    let frames = body["state"]["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 1);
    let id = frames[0].as_str().unwrap();
    assert_eq!(id.len(), 36);
    assert_eq!(body["assets"][id], json!({"type": "image", "format": "jpg", "data_base64": image().b64()}));
    assert_eq!((&body["state"]["text"], &body["state"]["context"]), (&json!("Proposed action: click 1 2"), &json!({})));
    // An HTTP error or a bad reply is a failed decider (the offline check), never echoing the key.
    match d.decide(&qs, "x", &[], None) {
        Err(DecideError::Failed(e)) => assert!(e.contains("401") && !e.contains(KEY), "{e}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(d.decide(&qs, "x", &[], None), Err(DecideError::Failed(_))));
    // No frames: no assets and no danger-zone header.
    let r = m.requests.lock().unwrap()[1].clone();
    assert_eq!(r.header("typesafe-danger-zone-images"), None);
    assert!(r.json().get("assets").is_none() && r.json()["state"].get("frames").is_none());
}

#[test]
fn jev_through_openrouter_sends_inline_images() {
    let m = serve(vec![ok(reply())]);
    let base = format!("{}/api/v1", m.base);
    let cfg = skynet_brain::Config {
        base_urls: [("openrouter".to_string(), base)].into_iter().collect(),
        key_envs: [("openrouter".to_string(), vec!["SKYNET_TEST_OPENROUTER_UNSET".to_string()])].into_iter().collect(),
        ..Default::default()
    };
    let mut d = get_decider("jev:openrouter:typesafe/jev-1.14", &cfg).unwrap();
    assert_eq!(d.name(), "openrouter:typesafe/jev-1.14");
    let mut d2 = JevDecider::new("typesafe/jev-1.14", Some(KEY.into()), &format!("{}/api/v1", m.base), true);
    d2.decide(&questions(), "the \"text\"", &[image()], None).unwrap();
    let r = m.requests.lock().unwrap()[0].clone();
    assert_eq!(r.path, "/api/v1/decisions");
    assert_eq!(r.header("typesafe-danger-zone-images"), None);
    let body = r.json();
    // json.dumps of the evidence, then the frames as image_url parts.
    assert_eq!(body["state"][0], "{\"text\": \"the \\\"text\\\"\", \"context\": {}}");
    assert_eq!(body["state"][1], json!({"type": "image_url", "image_url": {"url": image().data_url()}}));
    assert!(body.get("assets").is_none());
    // Without a key it fails (offline check), before any request.
    let qs = [risk(5)];
    if std::env::var_os("OPENROUTER_API_KEY").is_none() {
        assert!(matches!(d.decide(&qs, "x", &[], None), Err(DecideError::Failed(e)) if e.contains("OPENROUTER_API_KEY")));
    }
    assert_eq!(get_decider("jev", &skynet_brain::Config::default()).unwrap().name(), "typesafe:jev-latest");
    assert_eq!(get_decider("typesafe:jev-2", &skynet_brain::Config::default()).unwrap().name(), "typesafe:jev-2");
}

#[test]
fn nemotron_reads_text_only_and_fails_closed_on_bad_replies() {
    let m = serve(vec![
        ok(reply()),
        error(500, "{\"detail\": \"boom\"}"),
        Reply { status: 200, content_type: "text/plain", body: "not json".into(), chunk: 1024 },
        ok(json!({"answers": {"risk": {"type": "score", "score": 2}}})),
    ]);
    let cfg = skynet_brain::Config {
        base_urls: [("nemotron".to_string(), format!("{}/v1", m.base))].into_iter().collect(),
        ..Default::default()
    };
    let mut d = get_decider("nemotron", &cfg).unwrap();
    assert_eq!(d.name(), "nemotron:nvidia/NVIDIA-Nemotron-3.5-Decision-8B-NVFP4");
    assert!(d.text_only());
    let qs = questions();
    let a = d.decide(&qs, "Proposed action: click 1 2", &[image()], None).unwrap();
    assert_eq!(a[3].score, Some(1.5));
    let r = m.requests.lock().unwrap()[0].clone();
    assert_eq!(r.path, "/v1/systemone");
    assert_eq!(r.header("authorization"), None);
    let body = r.json();
    assert_eq!(body["state"], json!({"text": "Proposed action: click 1 2", "context": {}}));
    assert!(!r.body.contains("base64"), "frames are never sent");
    for want in ["Nemotron server answered HTTP 500", "Nemotron server sent no usable answers", "Nemotron server sent no usable answers"] {
        match d.decide(&qs, "x", &[], None) {
            Err(DecideError::Malformed(e)) => assert_eq!(e, want),
            other => panic!("{other:?}"),
        }
    }
    // Only a screenshot: nothing it can read (a failed decider).
    assert!(matches!(d.decide(&qs, "", &[image()], None), Err(DecideError::Failed(_))));
    assert_eq!(m.requests.lock().unwrap().len(), 4);
    // A server that cannot be reached is a failed decider, like any other.
    let mut gone = NemotronDecider::new("m", "http://127.0.0.1:9/v1");
    assert!(matches!(gone.decide(&[risk(5)], "x", &[], None), Err(DecideError::Failed(_))));
    assert_eq!(get_decider("nemotron:my-model", &skynet_brain::Config::default()).unwrap().name(), "nemotron:my-model");
}
