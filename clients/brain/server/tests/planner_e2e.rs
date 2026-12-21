//! The whole path with a real provider adapter: the Rust client (fake OS
//! backends) asks skynet-brain for a task, the brain plans it with
//! `ollama:` against a local mock model server, gates every line and sends
//! it to the client. Checks what the model was sent (the Python prompt, the
//! screenshot) and the retry of an unreadable reply. Loopback only.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{Reply, serve, sse};
use skynet_client_core::fakes;
use skynet_client_core::protocol::BrainEvent;
use skynet_client_core::transport::WsTransport;
use skynet_client_core::{Client, ClientConfig};
use serde_json::{Value, json};
use skynet_brain::prompt::{PromptOptions, system_prompt};

struct Brain(Child, String);

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn brain(provider: &str, model_base: &str) -> Brain {
    let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
        .args(["--port", "0", "--print-port", "--provider", provider, "--decider", "local"])
        // A home of its own: the acting lock and config are per user, and
        // test brains run side by side.
        .env("USERPROFILE", test_home())
        .env("HOME", test_home())
        .env("SKYNET_OLLAMA_BASE_URL", model_base)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("SKYNET_PROVIDER")
        .env_remove("SKYNET_COORDINATE_SPACE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain(child, format!("ws://127.0.0.1:{port}/v1/session"))
}

fn chat(text: &str) -> Reply {
    let events: Vec<Value> = text
        .as_bytes()
        .chunks(9)
        .map(|c| json!({"choices": [{"delta": {"content": String::from_utf8_lossy(c)}}]}))
        .collect();
    sse(&events, true)
}

/// Run "show me a dry run" to its end; the final task state.
fn run(url: &str) -> (Client<WsTransport>, String) {
    let (backends, _) = fakes::backends(None);
    let t = WsTransport::connect(url, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text("show me a dry run").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        match c.pump(Duration::from_millis(100)).unwrap() {
            Some(BrainEvent::TaskUpdated(t)) if t.state == "done" || t.state == "stopped" => return (c, t.state),
            _ => {}
        }
    }
    panic!("no end: {:?}", c.log);
}

const SCRIPT: &str = "say \"Planning it.\"\nmove 640 360\nclick 640 360\ntype \"hello\"\ndone \"typed hello\"\n";

#[test]
fn a_real_adapter_plans_the_task_with_the_python_prompt() {
    let m = serve(vec![chat(SCRIPT)]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!(state, "done", "{:?}", c.log);
    assert!(c.said.iter().any(|s| s == "Planning it."));
    assert_eq!(c.results.len(), 5, "{:?}", c.results);
    assert!(c.results.iter().all(|r| r.ok));

    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1, "one turn");
    let body = reqs[0].json();
    assert_eq!(body["model"], "test-vl");
    assert_eq!((body["reasoning_effort"].clone(), body["think"].clone()), (json!("none"), json!(false)));
    let messages = body["messages"].as_array().unwrap();
    let want = system_prompt(&PromptOptions {
        app_client: true,
        draw: false,
        ..PromptOptions::default()
    });
    assert_eq!(messages[0]["content"], json!(want), "the Python system prompt");
    let parts = messages[1]["content"].as_array().unwrap();
    assert!(parts[0]["image_url"]["url"].as_str().unwrap().starts_with("data:image/jpeg;base64,/9j/"));
    let context = parts[1]["text"].as_str().unwrap();
    let head = "Task: show me a dry run\nTasks:\n#1 [active] show me a dry run\nScreenshot: ";
    assert!(context.starts_with(head), "{context}");
    for line in [
        "Held modifiers: none",
        "Confirmed commands: none",
        "Mode: dry-run. Commands are recorded",
        "Turn 1 of 400. Reply with command lines only.",
    ] {
        assert!(context.contains(line), "{line}: {context}");
    }
}

#[test]
fn an_unreadable_reply_is_planned_once_more() {
    let m = serve(vec![
        sse(&[json!({"error": {"message": "XML syntax error on line 3: unexpected EOF"}})], false),
        chat(SCRIPT),
    ]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!(state, "done", "{:?}", c.log);
    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    let ctx = reqs[1].json()["messages"][1]["content"][1]["text"].as_str().unwrap().to_string();
    assert!(ctx.contains("Feedback: Your last reply could not be read by the model server."), "{ctx}");
}

#[test]
fn a_model_error_stops_the_task_and_a_missing_key_is_named() {
    let m = serve(vec![common::error(500, r#"{"error": {"message": "model crashed"}}"#)]);
    let b = brain("ollama:test-vl", &format!("{}/v1", m.base));
    let (c, state) = run(&b.1);
    assert_eq!(state, "stopped");
    assert!(
        c.log.iter().any(|l| l.starts_with("brain error error: Model call failed (ollama:test-vl): HTTP 500 from 127.0.0.1: model crashed")),
        "{:?}",
        c.log
    );

    let b = brain("openrouter:google/gemini-2.5-flash", "http://127.0.0.1:9/v1");
    let (backends, _) = fakes::backends(None);
    let t = WsTransport::connect(&b.1, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.send_text("write an email to Ana").unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end && c.log.is_empty() {
        c.pump(Duration::from_millis(100)).unwrap();
    }
    assert_eq!(
        c.log.first().map(String::as_str),
        Some("brain error missing_key: No key for OpenRouter. Add it in Settings > Models, or set OPENROUTER_API_KEY.")
    );
}

/// A fresh, empty home folder for one test brain.
fn test_home() -> std::path::PathBuf {
    // A counter, not the clock: parallel tests can read the same instant.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("skynet-test-home-{}-{t}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}
