//! The Demo model's refusal outside Dry-run says which real providers have a
//! key in the brain's environment (`detail`: their names, comma separated),
//! so the app can point at the model the user could choose. Never a key.
//! The brain is the real binary with a temporary home; loopback only.

use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

const DEMO_ONLY: &str = "The Demo model only shows a plan. Pick a model in Settings to act.";

/// Every variable a provider key is read from (`config::DEFAULT_KEY_ENVS`).
const KEY_ENVS: &[&str] = &[
    "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CLAUDE_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY", "OPENROUTER_API_KEY",
    "DEEPSEEK_API_KEY", "GROQ_API_KEY", "MISTRAL_API_KEY", "AI_GATEWAY_API_KEY", "OPENAI_COMPATIBLE_API_KEY", "DEEPGRAM_API_KEY",
    "TYPESAFE_API_KEY", "DASHSCOPE_API_KEY", "SKYNET_DEXTER_KEY",
];

struct Brain {
    child: Child,
    port: String,
    home: PathBuf,
}

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn brain(keys: &[(&str, &str)]) -> Brain {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("skynet-demo-keys-{}-{n}", std::process::id()));
    std::fs::create_dir_all(home.join(".skynet")).unwrap();
    // No --provider: the default model is the Demo.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port", "--decider", "fake"]);
    cmd.env("USERPROFILE", &home).env("HOME", &home);
    cmd.env_remove("SKYNET_PROVIDER").env_remove("SKYNET_FAKE_SCRIPT_FILE").env_remove("SKYNET_DATA_DIR");
    for k in KEY_ENVS {
        cmd.env_remove(k);
    }
    for (k, v) in keys {
        cmd.env(k, v);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain { child, port, home }
}

/// The text of the first `error` event after asking for a task in Background.
fn refusal(b: &Brain) -> String {
    let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut ws: WebSocket<TcpStream> =
        tungstenite::client::client(format!("ws://127.0.0.1:{}/v1/session", b.port), stream).unwrap().0;
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let send = |ws: &mut WebSocket<TcpStream>, kind: &str, data: Value| {
        let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
        ws.send(Message::text(env.to_string())).unwrap();
    };
    send(
        &mut ws,
        "session.create",
        json!({"client": "test/0.1", "modes": ["dry-run", "background"], "mode": "background", "platform": "windows",
               "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]}),
    );
    let mut asked = false;
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        let text = match ws.read() {
            Ok(Message::Text(t)) => t.as_str().to_string(),
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        let v: Value = serde_json::from_str(&text).unwrap();
        if v["type"] == "session.created" && !asked {
            asked = true;
            send(&mut ws, "input.text.append", json!({"text": "show me a dry run"}));
        }
        if v["type"] == "error" {
            skynet_protocol::BrainEvent::parse(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
            return text;
        }
    }
    panic!("no refusal came");
}

#[test]
fn the_demo_refusal_names_the_providers_with_a_key_and_never_a_key() {
    let openai = "sk-test-demo-0123456789abcdef";
    let gemini = "AQ.Ab8RN6test0123456789abcdefghijklmnopqrstuvwxyz";
    let b = brain(&[("OPENAI_API_KEY", openai), ("GEMINI_API_KEY", gemini), ("DEEPGRAM_API_KEY", "dg-test-0123456789")]);
    let text = refusal(&b);
    let v: Value = serde_json::from_str(&text).unwrap();
    // Speech-only keys (Deepgram) cannot plan: not named.
    assert_eq!(v["data"], json!({"code": "dry_run_only", "message": DEMO_ONLY, "detail": "openai,gemini"}));
    for key in [openai, gemini, "dg-test-0123456789"] {
        assert!(!text.contains(key), "{text}");
    }
    let mistral = "k3yF".repeat(8);
    let b = brain(&[("MISTRAL_API_KEY", &mistral)]);
    let text = refusal(&b);
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["data"]["detail"], "mistral");
    assert!(!text.contains(&mistral), "{text}");
    // No key at all: the refusal as it was.
    let b = brain(&[]);
    let v: Value = serde_json::from_str(&refusal(&b)).unwrap();
    assert_eq!(v["data"], json!({"code": "dry_run_only", "message": DEMO_ONLY}));
}
