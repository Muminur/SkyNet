//! `SKYNET_OPENROUTER_PROVIDERS` end to end: skynet-brain reads it from its
//! environment, sends the good slugs to OpenRouter (a local mock at
//! SKYNET_OPENROUTER_BASE_URL) in order, says which one it ignored, and its
//! run log names the backend that answered and the token counts. Without the
//! variable the request does not mention providers. Made-up text and a fake
//! key; loopback only.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{Reply, serve, sse};
use serde_json::{Value, json};
use skynet_client_core::fakes;
use skynet_client_core::protocol::BrainEvent;
use skynet_client_core::transport::WsTransport;
use skynet_client_core::{Client, ClientConfig};

struct Brain(Child);

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One task with `order` in the environment: the request OpenRouter got, the
/// `turn_done` record of the run log, and what the brain printed.
fn task(name: &str, reply: Reply, order: Option<&str>) -> (Value, Value, String) {
    let m = serve(vec![reply]);
    let home = std::env::temp_dir().join(format!("skynet-openrouter-{name}-{}", skynet_brain::ids::hex128()));
    let (runs, log) = (home.join("runs"), home.join("brain.log"));
    std::fs::create_dir_all(&home).unwrap();
    {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
        cmd.args(["--port", "0", "--print-port", "--provider", "openrouter:google/gemini-3.1-flash-lite", "--decider", "local"])
            .arg("--runs-dir")
            .arg(&runs)
            .current_dir(&home)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("OPENROUTER_API_KEY", "sk-or-v1-made-up-for-this-test")
            .env("SKYNET_OPENROUTER_BASE_URL", format!("{}/api/v1", m.base))
            .env_remove("SKYNET_OPENROUTER_PROVIDERS")
            .env_remove("SKYNET_PROVIDER")
            .env_remove("SKYNET_COORDINATE_SPACE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(std::fs::File::create(&log).unwrap()));
        if let Some(o) = order {
            cmd.env("SKYNET_OPENROUTER_PROVIDERS", o);
        }
        let mut brain = Brain(cmd.spawn().unwrap());
        let mut line = String::new();
        BufReader::new(brain.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let port = line.trim().strip_prefix("PORT ").unwrap();
        let (backends, _) = fakes::backends(None);
        let t = WsTransport::connect(&format!("ws://127.0.0.1:{port}/v1/session"), Duration::from_secs(5)).unwrap();
        let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), t, backends);
        c.start(Duration::from_secs(5)).unwrap();
        c.capture_once().unwrap();
        c.send_text("click the middle").unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < end, "no end: {:?}", c.log);
            if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
                && ["done", "stopped", "failed"].contains(&t.state.as_str())
            {
                assert_eq!(t.state, "done");
                break;
            }
        }
    }
    let run = std::fs::read_dir(&runs).unwrap().next().unwrap().unwrap().path();
    let done = std::fs::read_to_string(run)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|r| r["type"] == "turn_done")
        .expect("the turn is in the run log");
    let printed = std::fs::read_to_string(&log).unwrap();
    let sent = m.requests.lock().unwrap()[0].json();
    let _ = std::fs::remove_dir_all(&home);
    (sent, done, printed)
}

const REPLY: &str = "move 640 360\nclick 640 360\ndone \"clicked\"\n";

#[test]
fn the_chosen_order_is_sent_and_the_run_log_names_the_backend() {
    let reply = sse(
        &[
            json!({"provider": "Made Up Cloud", "choices": [{"index": 0, "delta": {"content": REPLY}}]}),
            json!({"provider": "Made Up Cloud", "choices": [], "usage": {"prompt_tokens": 2100, "completion_tokens": 31,
                   "prompt_tokens_details": {"cached_tokens": 1900}}}),
        ],
        true,
    );
    let (sent, done, printed) = task("order", reply, Some("google-ai-studio, Not A Slug ,google-vertex/global"));
    assert_eq!(sent["provider"], json!({"order": ["google-ai-studio", "google-vertex/global"]}));
    let warned: Vec<&str> = printed.lines().filter(|l| l.contains("openrouter_providers")).collect();
    assert_eq!(warned.len(), 1, "{printed}");
    assert!(warned[0].contains("entry 2") && !printed.contains("Not A Slug"), "{printed}");
    assert_eq!(
        (&done["served_by"], &done["input_tokens"], &done["output_tokens"], &done["cached_tokens"]),
        (&json!("Made Up Cloud"), &json!(2100), &json!(31), &json!(1900))
    );
}

#[test]
fn without_the_setting_or_usage_nothing_is_added() {
    let reply = sse(&[json!({"choices": [{"index": 0, "delta": {"content": REPLY}}]})], true);
    let (sent, done, printed) = task("plain", reply, None);
    assert!(sent["model"].is_string() && sent.get("provider").is_none(), "no provider field: {sent}");
    assert!(!printed.contains("openrouter_providers"), "{printed}");
    let mut keys: Vec<&str> = done.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "commands", "input_tokens", "model_ms", "output_tokens", "prose", "reordered_chunks", "repeated_chunks", "restarts", "t",
            "text", "ttft_ms", "turn", "type"
        ],
        "the record is what it was"
    );
    assert!(done["input_tokens"].is_null() && done["output_tokens"].is_null());
}
