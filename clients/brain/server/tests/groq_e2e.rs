//! `groq:<model>` end to end: a Rust client asks skynet-brain for a task,
//! the brain plans it with Groq's OpenAI-compatible chat endpoint (a local
//! mock at SKYNET_GROQ_BASE_URL), with GROQ_API_KEY from its environment the
//! way the Windows app passes it. Then Groq refuses the key, echoing it in
//! its error body, and neither the brain's log (stderr) nor its run logs
//! ever hold the key. The same for `mistral:<model>` and MISTRAL_API_KEY,
//! whose keys have no known shape. The keys are fake; loopback only.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{Reply, error, serve, sse};
use serde_json::{Value, json};
use skynet_client_core::fakes;
use skynet_client_core::protocol::BrainEvent;
use skynet_client_core::transport::WsTransport;
use skynet_client_core::{Client, ClientConfig};

/// Shaped like a Groq key (gsk_ and 52 more, 56 in all), and fake.
fn fake_key() -> String {
    format!("gsk_{}", "x".repeat(52))
}

/// A made-up Mistral key: nothing but its variable says that it is one.
fn mistral_key() -> String {
    "k3yF".repeat(8)
}

struct Brain(Child, String);

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn temp(name: &str) -> std::path::PathBuf {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("skynet-groq-{name}-{}-{t}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `keys`: the key's variable and value, and the base URL's.
fn brain(spec: &str, keys: [(&str, &str); 2], home: &std::path::Path, runs: &std::path::Path, log: &std::path::Path) -> Brain {
    let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
        .args(["--port", "0", "--print-port", "--provider", spec, "--decider", "local"])
        .arg("--runs-dir")
        .arg(runs)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .envs(keys)
        .env_remove("SKYNET_PROVIDER")
        .env_remove("SKYNET_COORDINATE_SPACE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(std::fs::File::create(log).unwrap()))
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

/// One task to its end: its final state and what the client heard.
fn run(url: &str, text: &str) -> (String, String) {
    let (backends, _) = fakes::backends(None);
    let t = WsTransport::connect(url, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text(text).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        match c.pump(Duration::from_millis(100)).unwrap() {
            Some(BrainEvent::TaskUpdated(t)) if t.state == "done" || t.state == "stopped" || t.state == "failed" => {
                return (t.state, format!("{:?}", c.log));
            }
            _ => {}
        }
    }
    panic!("no end: {:?}", c.log);
}

fn files_under(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(files_under(&p)) } else { out.push(p) }
    }
    out
}

#[test]
fn groq_plans_with_vision_and_its_key_never_reaches_a_log() {
    let key = fake_key();
    assert_eq!(key.len(), 56);
    let refusal = format!(
        r#"{{"error": {{"message": "Invalid API Key: {key}", "type": "invalid_request_error", "code": "invalid_api_key"}}}}"#
    );
    let m = serve(vec![chat("move 640 360\nclick 640 360\ndone \"clicked\"\n"), error(401, &refusal)]);
    let (home, runs) = (temp("home"), temp("runs"));
    let log = home.join("brain.log");
    {
        let base = format!("{}/openai/v1", m.base);
        let b = brain("groq:qwen/qwen3.8-27b", [("GROQ_API_KEY", &key), ("SKYNET_GROQ_BASE_URL", &base)], &home, &runs, &log);
        let (state, _) = run(&b.1, "click the middle");
        assert_eq!(state, "done");
        let (state, heard) = run(&b.1, "click it again");
        assert_ne!(state, "done", "Groq refused the key");
        assert!(!heard.contains(&key), "the client is never told the key");
    }

    let reqs = m.requests.lock().unwrap().clone();
    let r = &reqs[0];
    assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/openai/v1/chat/completions"));
    assert_eq!(r.header("authorization"), Some(format!("Bearer {key}").as_str()));
    let body = r.json();
    assert_eq!((body["model"].clone(), body["stream"].clone()), (json!("qwen/qwen3.8-27b"), json!(true)));
    assert!(body["max_completion_tokens"].as_u64().is_some_and(|n| n > 0), "{body}");
    assert!(body.get("max_tokens").is_none() && body.get("stream_options").is_none(), "{body}");
    let parts = body["messages"].as_array().unwrap().last().unwrap()["content"].as_array().unwrap().clone();
    assert_eq!(parts[0]["type"], "image_url", "the screenshot as an OpenAI-style image part");
    assert!(parts[0]["image_url"]["url"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));

    never_logged(&key, &home, &runs, &log);
}

fn never_logged(key: &str, home: &std::path::Path, runs: &std::path::Path, log: &std::path::Path) {
    let logs = files_under(runs);
    assert!(!logs.is_empty(), "the run was logged");
    let tail = &key[key.len() - 16..];
    for path in logs.iter().map(|p| p.as_path()).chain([log]) {
        let text = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
        assert!(!text.contains(key) && !text.contains(tail), "the key is in {}", path.display());
    }
    let _ = std::fs::remove_dir_all(home);
    let _ = std::fs::remove_dir_all(runs);
}

/// A rate limit in Mistral's own words is waited out like any other; then a
/// refusal that echoes the key ends the task without showing it.
#[test]
fn mistral_plans_after_a_rate_limit_and_its_key_never_reaches_a_log() {
    let key = mistral_key();
    let limited = r#"{"object": "error", "message": "Rate limit exceeded", "type": "rate_limited", "param": null, "code": "1300", "raw_status_code": 429}"#;
    let refusal = format!(r#"{{"detail": "Invalid API Key {key}"}}"#);
    let m = serve(vec![error(429, limited), chat("move 640 360\nclick 640 360\ndone \"clicked\"\n"), error(401, &refusal)]);
    let (home, runs) = (temp("m-home"), temp("m-runs"));
    let log = home.join("brain.log");
    {
        let base = format!("{}/v1", m.base);
        let keys = [("MISTRAL_API_KEY", key.as_str()), ("SKYNET_MISTRAL_BASE_URL", &base)];
        let b = brain("mistral:mistral-small-latest", keys, &home, &runs, &log);
        let (state, heard) = run(&b.1, "click the middle");
        assert_eq!(state, "done", "{heard}");
        let (state, heard) = run(&b.1, "click it again");
        assert_ne!(state, "done", "Mistral refused the key");
        assert!(heard.contains("Invalid API Key") && !heard.contains(&key), "{heard}");
    }
    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3, "a refused key is not tried again");
    assert_eq!((reqs[1].method.as_str(), reqs[1].path.as_str()), ("POST", "/v1/chat/completions"));
    let body = reqs[1].json();
    assert_eq!((body["model"].clone(), body["reasoning_effort"].clone()), (json!("mistral-small-latest"), json!("none")));
    assert!(body.get("stream_options").is_none(), "{body}");
    never_logged(&key, &home, &runs, &log);
}
