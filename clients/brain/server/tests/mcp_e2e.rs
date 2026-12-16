//! B6 over real processes: `skynet-brain mcp` (stdio and HTTP) reaching a
//! running brain through its control channel while a scripted app is
//! connected, the local fallback, `doctor`, and `run`'s refusals.
//! Loopback only; home folders are temporary.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;

fn home() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("skynet-mcp-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    home
}

fn cmd(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    c.env("USERPROFILE", home)
        .env("HOME", home)
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("SKYNET_MCP_TOKEN");
    c
}

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A brain on a free port, and its port.
fn brain(home: &Path) -> (Proc, u16) {
    let mut child = cmd(home)
        .args(["--port", "0", "--print-port"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().parse().unwrap();
    (Proc(child), port)
}

/// A scripted app: session.create, one frame, then it acknowledges every
/// command batch until told to stop. Returns the lines it was sent.
fn app(port: u16, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (mut ws, _) = tungstenite::client::client(format!("ws://127.0.0.1:{port}/v1/session"), stream).unwrap();
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let send = |ws: &mut tungstenite::WebSocket<TcpStream>, kind: &str, data: Value| {
            let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
            ws.send(Message::text(env.to_string())).unwrap();
        };
        send(&mut ws, "session.create", json!({"client": "test/0.1", "modes": ["dry-run", "guide"], "mode": "dry-run",
            "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]}));
        let mut frame = vec![1u8];
        frame.extend(0.5f64.to_be_bytes());
        frame.extend(1u32.to_be_bytes());
        frame.extend(include_bytes!("../../../core/fixtures/frame.jpg"));
        ws.send(Message::binary(frame)).unwrap();
        let mut lines = vec![];
        while !stop.load(Ordering::SeqCst) {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    if v["type"] == "computer.commands" {
                        let mut results = vec![];
                        for c in v["data"]["cmds"].as_array().unwrap() {
                            lines.push(c["line"].as_str().unwrap_or_default().to_string());
                            results.push(json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0}));
                        }
                        send(&mut ws, "computer.command.results", json!({"results": results}));
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => break,
            }
        }
        lines
    })
}

struct Mcp {
    _p: Proc,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    id: u64,
}

impl Mcp {
    fn start(home: &Path, port: u16) -> Mcp {
        let mut child = cmd(home)
            .arg("mcp")
            .env("SKYNET_PORT", port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut m = Mcp { _p: Proc(child), stdin, stdout, id: 0 };
        let init = m.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}));
        assert_eq!(init["result"]["serverInfo"]["name"], "skynet");
        writeln!(m.stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
        m
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        writeln!(self.stdin, "{}", json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})).unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], self.id);
        v
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name": name, "arguments": args}))["result"].clone()
    }
}

fn text(result: &Value) -> String {
    result["content"][0]["text"].as_str().unwrap_or_default().to_string()
}

#[test]
fn mcp_tools_reach_the_running_brain_and_its_app() {
    let home = home();
    let (_brain, port) = brain(&home);
    let endpoint = home.join(".skynet").join(format!("control-{port}.json"));
    let end = Instant::now() + Duration::from_secs(5);
    while !endpoint.is_file() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let ep: Value = serde_json::from_str(&std::fs::read_to_string(&endpoint).unwrap()).unwrap();
    assert_eq!(ep["token"].as_str().unwrap().len(), 64);

    // No app yet: the local session answers (dry-run, no tasks).
    let mut m = Mcp::start(&home, port);
    assert_eq!(m.tool("skynet_tasks", json!({}))["structuredContent"], json!({"result": []}));

    let stop = Arc::new(AtomicBool::new(false));
    let client = app(port, stop.clone());
    std::thread::sleep(Duration::from_millis(300));

    let observed = m.tool("skynet_observe", json!({}));
    assert_eq!(observed["content"][1]["type"], "image");
    assert!(observed["content"][1]["data"].as_str().unwrap().starts_with("/9j/"));
    let meta: Value = serde_json::from_str(&text(&observed)).unwrap();
    assert_eq!((meta["seq"].clone(), meta["mode"].clone()), (json!(1), json!("dry-run")));

    // act: through the gate to the app, which acknowledges.
    let acted = m.tool("skynet_act", json!({"lines": ["click 10 10"]}));
    assert_eq!(acted["isError"], false, "{acted}");
    let outcomes = acted["structuredContent"]["result"].as_array().unwrap().clone();
    assert!(outcomes.last().unwrap().as_str().unwrap().ends_with("(ok, simulated)"), "{outcomes:?}");

    // A provider the config does not name is refused, never swapped.
    let refused = m.tool("skynet_run_task", json!({"text": "hi", "provider": "openai:gpt-x"}));
    assert_eq!(refused["isError"], true);
    assert!(text(&refused).contains("provider 'openai:gpt-x' is not allowed"), "{}", text(&refused));

    let started = m.tool("skynet_run_task", json!({"text": "show me a dry run", "mode": "dry-run"}));
    assert_eq!(started["isError"], false, "{started}");
    let id = started["structuredContent"]["task_id"].as_i64().unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let mut state = String::new();
    while Instant::now() < end {
        let s = m.tool("skynet_task_status", json!({"id": id}));
        state = s["structuredContent"]["state"].as_str().unwrap_or_default().to_string();
        if state != "active" {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(state, "done");
    assert!(text(&m.tool("skynet_task_status", json!({"id": 9999}))).contains("unknown task"));

    let decided = m.tool("skynet_decide", json!({"questions": [{"name": "q", "kind": "predicate", "instructions": "Is a window open?"}]}));
    assert_eq!(decided["isError"], false, "{decided}");
    assert_eq!(decided["structuredContent"]["result"][0]["name"], "q");
    assert_eq!(decided["structuredContent"]["result"][0]["kind"], "predicate");

    assert_eq!(m.tool("skynet_set_mode", json!({"mode": "guide"}))["structuredContent"], json!({"mode": "guide"}));
    assert!(text(&m.tool("skynet_set_mode", json!({"mode": "drive"}))).contains("mode unavailable"));
    assert_eq!(m.tool("skynet_stop", json!({}))["structuredContent"], json!({"stopped": true}));
    assert_eq!(m.tool("skynet_tasks", json!({}))["structuredContent"]["result"][0]["task_id"], id);

    stop.store(true, Ordering::SeqCst);
    let lines = client.join().unwrap();
    assert!(lines.iter().any(|l| l.starts_with("click 10 10")), "{lines:?}");
    let _ = std::fs::remove_dir_all(home);
}

fn http(port: u16, method: &str, auth: Option<&str>, body: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let auth = auth.map(|a| format!("Authorization: {a}\r\n")).unwrap_or_default();
    write!(
        s,
        "{method} /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{auth}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let status = resp.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, resp.split("\r\n\r\n").nth(1).unwrap_or_default().to_string())
}

#[test]
fn http_needs_its_bearer_token() {
    let home = home();
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let addr = format!("127.0.0.1:{port}");
    let out = cmd(&home).args(["mcp", "--http", &addr]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Set SKYNET_MCP_TOKEN"));
    let out = cmd(&home).args(["mcp", "--http", &format!("0.0.0.0:{port}")]).env("SKYNET_MCP_TOKEN", "x".repeat(40)).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("MCP HTTP requires 127.0.0.1"));

    let token = "t0ken-for-tests-0123456789abcdef0123456789";
    let _server = Proc(cmd(&home).args(["mcp", "--http", &addr]).env("SKYNET_MCP_TOKEN", token).stderr(Stdio::null()).spawn().unwrap());
    let end = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", port)).is_err() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    assert_eq!(http(port, "POST", None, &list).0, 401);
    assert_eq!(http(port, "POST", Some("Bearer wrong"), &list).0, 401);
    let (status, body) = http(port, "POST", Some(&format!("Bearer {token}")), &list);
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["tools"].as_array().unwrap().len(), 9);
    assert_eq!(http(port, "GET", Some(&format!("Bearer {token}")), "").0, 405);
    let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string();
    assert_eq!(http(port, "POST", Some(&format!("Bearer {token}")), &note).0, 202);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn doctor_and_run_refusals() {
    let home = home();
    let out = cmd(&home).arg("doctor").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("skynet "), "{text}");
    assert!(text.contains("  openai             missing (OPENAI_API_KEY)"), "{text}");
    assert!(text.contains("Configured: provider=fake:demo decider=fake"), "{text}");
    assert!(text.contains("Voice (speech-to-text): openai:gpt-4o-mini-transcribe, audio is sent to"), "{text}");
    assert!(text.contains("To fix (1):"), "the voice key: {text}");

    let run = |args: &[&str], stdin: &str| {
        let mut c = cmd(&home).arg("run").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let (code, out) = run(&[], "");
    assert_eq!((code, out.trim()), (Some(2), "nothing to do: pass --text"));
    let (code, out) = run(&["--text", "hi", "--live"], "");
    assert_eq!(code, Some(2));
    assert!(out.contains("refusing --live: fake:demo is a scripted model"), "{out}");
    let (code, out) = run(&["--text", "hi", "--live", "--provider", "ollama:x", "--client", "D:/nowhere/client.exe"], "nope\n");
    assert_eq!(code, Some(2));
    assert!(out.contains("Type 'live' to continue: aborted"), "{out}");
    let _ = std::fs::remove_dir_all(home);
}
