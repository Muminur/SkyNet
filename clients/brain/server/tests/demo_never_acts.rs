//! The Demo model (`fake:demo`, "Demo (no key, never acts)") shows a plan and
//! never acts. Outside Dry-run the brain refuses it with the reason, and
//! none of its lines reach the client, whatever the client would answer
//! (here it approves every confirmation and acknowledges every line).
//! The brain is the real binary with a temporary home; loopback only.

use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

const DEMO_ONLY: &str = "The Demo model only shows a plan. Pick a model in Settings to act.";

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

fn brain() -> Brain {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("skynet-demo-{}-{n}", std::process::id()));
    std::fs::create_dir_all(home.join(".skynet")).unwrap();
    // No --provider: the default model is the Demo.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port", "--decider", "fake"]);
    cmd.env("USERPROFILE", &home).env("HOME", &home).env("SKYNET_DRIVE_ALLOWED", "1");
    cmd.env_remove("SKYNET_PROVIDER").env_remove("SKYNET_FAKE_SCRIPT_FILE").env_remove("SKYNET_DATA_DIR");
    cmd.env("SKYNET_APP_RESPONSE_TIMEOUT_S", "0.5");
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain { child, port, home }
}

/// A client that approves every confirmation and acknowledges every line.
struct Client {
    ws: WebSocket<TcpStream>,
    seen: Vec<Value>,
}

impl Client {
    fn connect(b: &Brain, mode: &str) -> Client {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let ws = tungstenite::client::client(format!("ws://127.0.0.1:{}/v1/session", b.port), stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let mut c = Client { ws, seen: vec![] };
        let mut modes = vec!["dry-run", "guide"];
        if !modes.contains(&mode) {
            modes.push(mode);
        }
        c.send(
            "session.create",
            json!({"client": "test/0.1", "modes": modes, "mode": mode, "target_app": "Shop",
                   "platform": "windows", "drive_consent": mode == "drive", "capture": "app",
                   "capabilities": ["ax.query", "ax.elements"],
                   "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]}),
        );
        c.run(|m| m["type"] == "session.created").expect("session.created");
        // One frame, and the element table of the target app.
        let mut bin = vec![1u8];
        bin.extend(0.1f64.to_be_bytes());
        bin.extend(1u32.to_be_bytes());
        bin.extend(include_bytes!("../../../core/fixtures/frame.jpg"));
        c.ws.send(Message::binary(bin)).unwrap();
        c.send("media.frame.meta", json!({"seq": 1, "width": 1280, "height": 800, "display": 1, "scale": 1.0}));
        c.send(
            "ax.elements",
            json!({"table": "t1", "frame_seq": 1, "frame": [1280, 800], "elements": [
                {"n": 1, "role": "AXSearchField", "title": "Search", "x": 10, "y": 10, "w": 200, "h": 30},
                {"n": 2, "role": "AXButton", "title": "Go", "x": 220, "y": 10, "w": 40, "h": 30}]}),
        );
        c
    }

    fn send(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
        self.ws.send(Message::text(env.to_string())).unwrap();
    }

    /// Answer like an approving client until `until` holds for an event (or ten seconds pass).
    fn run(&mut self, until: impl Fn(&Value) -> bool) -> Option<Value> {
        self.run_for(Duration::from_secs(10), until)
    }

    /// `run`, for at most `limit`.
    fn run_for(&mut self, limit: Duration, until: impl Fn(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            let msg = match self.ws.read() {
                Ok(Message::Text(t)) => serde_json::from_str::<Value>(t.as_str()).unwrap(),
                Ok(_) => continue,
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                {
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            self.seen.push(msg.clone());
            match msg["type"].as_str().unwrap() {
                "computer.commands" => {
                    let results: Vec<Value> = msg["data"]["cmds"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|c| json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0, "observed": {"via": "test"}}))
                        .collect();
                    self.send("computer.command.results", json!({"results": results}));
                }
                "confirm.request" => {
                    self.send("confirm.reply", json!({"confirm_id": msg["data"]["confirm_id"], "approved": true}));
                }
                "ax.query" => {
                    // The target app's elements, as Live looks them up.
                    let elements = json!([
                        {"role": "AXSearchField", "title": "Search", "x": 10, "y": 10, "w": 200, "h": 30},
                        {"role": "AXCell", "title": "Result one", "x": 10, "y": 80, "w": 300, "h": 30},
                        {"role": "AXCell", "title": "Result two", "x": 10, "y": 120, "w": 300, "h": 30}]);
                    self.send("ax.result", json!({"query_id": msg["data"]["query_id"], "elements": elements}));
                }
                _ => {}
            }
            if until(&msg) {
                return Some(msg);
            }
        }
        None
    }

    /// PCM16 24 kHz audio (media kind 2), loud or silent, in 100 ms chunks,
    /// answering the brain between them.
    fn talk(&mut self, seconds: f64, loud: bool) {
        let n = (seconds * 24000.0) as usize;
        let pcm: Vec<u8> = (0..n)
            .flat_map(|i| (if loud { ((i as f64 * 0.06).sin() * 9000.0) as i16 } else { 0 }).to_le_bytes())
            .collect();
        for (i, c) in pcm.chunks(4800).enumerate() {
            let mut bin = vec![2u8];
            bin.extend((1.0 + i as f64 * 0.1).to_be_bytes());
            bin.extend((100 + i as u32).to_be_bytes());
            bin.extend(c);
            self.ws.send(Message::binary(bin)).unwrap();
            self.run_for(Duration::from_millis(20), |_| false);
        }
    }

    /// Every line the brain sent the client, whatever it was.
    fn lines(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter(|m| m["type"] == "computer.commands")
            .flat_map(|m| m["data"]["cmds"].as_array().unwrap().iter().map(|c| c["line"].as_str().unwrap().to_string()))
            .collect()
    }

    /// The lines that act on the app: not `say`, `done` and the like.
    fn acted(&self) -> Vec<String> {
        self.lines()
            .into_iter()
            .filter(|l| !["say", "done", "note", "task", "answer"].contains(&l.split(' ').next().unwrap_or_default()))
            .collect()
    }

    /// The events so far, one short word each (for a failure message).
    fn kinds(&self) -> Vec<String> {
        self.seen
            .iter()
            .map(|m| match m["type"].as_str().unwrap() {
                "task.updated" => format!("task {}", m["data"]["state"].as_str().unwrap_or_default()),
                "error" => format!("error {}", m["data"]["code"].as_str().unwrap_or_default()),
                other => other.to_string(),
            })
            .collect()
    }

    fn errors(&self) -> Vec<(String, String)> {
        self.seen
            .iter()
            .filter(|m| m["type"] == "error")
            .map(|m| (m["data"]["code"].as_str().unwrap().to_string(), m["data"]["message"].as_str().unwrap().to_string()))
            .collect()
    }
}

fn ended_or_refused(m: &Value) -> bool {
    m["type"] == "error" || (m["type"] == "task.updated" && (m["data"]["state"] == "done" || m["data"]["state"] == "stopped"))
}

#[test]
fn the_demo_never_acts_outside_dry_run_and_says_why() {
    for mode in ["background", "drive", "guide"] {
        let b = brain();
        let mut c = Client::connect(&b, mode);
        c.send("input.text.append", json!({"text": "show me a dry run"}));
        c.run(ended_or_refused).unwrap_or_else(|| panic!("{mode}: nothing came of it: {:?}", c.kinds()));
        // Give a task that had started time to send what it would send.
        c.run_for(Duration::from_millis(800), |_| false);
        assert_eq!(c.lines(), Vec::<String>::new(), "{mode}: no line of the Demo reached the client");
        assert_eq!(c.errors(), [("dry_run_only".to_string(), DEMO_ONLY.to_string())], "{mode}: {:?}", c.kinds());
        assert!(
            !c.seen.iter().any(|m| m["type"] == "task.updated" && m["data"]["state"] == "stopped"),
            "{mode}: it never started, so nothing was stopped: {:?}",
            c.seen
        );
    }
}

#[test]
fn the_demos_session_runs_no_instant_command_outside_dry_run() {
    // An instant command runs without a model: with the Demo picked it is refused all the same.
    for mode in ["background", "drive"] {
        for text in ["type \"hello\"", "scroll down"] {
            let b = brain();
            let mut c = Client::connect(&b, mode);
            c.send("input.text.append", json!({"text": text}));
            c.run(ended_or_refused).unwrap_or_else(|| panic!("{mode} {text}: nothing came of it: {:?}", c.kinds()));
            c.run_for(Duration::from_millis(800), |_| false);
            assert_eq!(c.lines(), Vec::<String>::new(), "{mode} {text}: nothing reached the client");
            assert_eq!(c.errors(), [("dry_run_only".to_string(), DEMO_ONLY.to_string())], "{mode} {text}: {:?}", c.kinds());
        }
    }
    // In dry-run the instant command is planned as ever.
    let b = brain();
    let mut c = Client::connect(&b, "dry-run");
    c.send("input.text.append", json!({"text": "type \"hello\""}));
    let end = c.run(ended_or_refused).expect("the instant command ends");
    assert_eq!(end["data"]["state"], "done", "{:?}", c.kinds());
    assert_eq!(c.errors(), Vec::<(String, String)>::new());
}

/// `skynet-brain mcp`, talking to `b` (SKYNET_PORT), one JSON-RPC line each way.
struct Mcp {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Mcp {
    fn start(b: &Brain) -> Mcp {
        let ep = b.home.join(".skynet").join(format!("control-{}.json", b.port));
        let end = Instant::now() + Duration::from_secs(5);
        while !ep.is_file() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
            .arg("mcp")
            .env("USERPROFILE", &b.home)
            .env("HOME", &b.home)
            .env_remove("SKYNET_DATA_DIR")
            .env_remove("SKYNET_MCP_TOKEN")
            .env("SKYNET_PORT", &b.port)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut m = Mcp { child, stdin, stdout, id: 0 };
        let init = m.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}));
        assert_eq!(init["result"]["serverInfo"]["name"], "skynet");
        m
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        use std::io::Write;
        self.id += 1;
        writeln!(self.stdin, "{}", json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})).unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

/// A tool call on another thread, while the client answers the brain.
fn tool(c: &mut Client, mut mcp: Mcp, name: &str, arguments: Value) -> Value {
    let (tx, rx) = std::sync::mpsc::channel();
    let name = name.to_string();
    let t = std::thread::spawn(move || {
        let r = mcp.rpc("tools/call", json!({"name": name, "arguments": arguments}));
        let _ = tx.send(r["result"].clone());
        mcp
    });
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(r) = rx.try_recv() {
            drop(t.join());
            return r;
        }
        assert!(Instant::now() < end, "the tool call never answered: {:?}", c.kinds());
        c.run_for(Duration::from_millis(100), |_| true);
    }
}

#[test]
fn the_demos_session_acts_on_no_mcp_call_outside_dry_run() {
    for mode in ["background", "drive"] {
        // skynet_act: the caller's own lines.
        let b = brain();
        let mut c = Client::connect(&b, mode);
        let r = tool(&mut c, Mcp::start(&b), "skynet_act", json!({"lines": ["click 10 10", "type \"hello\""]}));
        assert_eq!(r["isError"], true, "{mode}: {r}");
        assert!(r.to_string().contains(DEMO_ONLY), "{mode}: {r}");
        c.run_for(Duration::from_millis(500), |_| false);
        assert_eq!(c.lines(), Vec::<String>::new(), "{mode}: act sent nothing");
        drop(b);

        // skynet_run_task with an instant command, in the app's mode.
        let b = brain();
        let mut c = Client::connect(&b, mode);
        let r = tool(&mut c, Mcp::start(&b), "skynet_run_task", json!({"text": "scroll down"}));
        assert_eq!(r["isError"], true, "{mode}: {r}");
        assert!(r.to_string().contains(DEMO_ONLY), "{mode}: {r}");
        c.run_for(Duration::from_millis(800), |_| false);
        assert_eq!(c.lines(), Vec::<String>::new(), "{mode}: run_task sent nothing");
    }
}

/// Live's offline try-out (`fake:fixture`, scripted, no key) with the Demo
/// as the planner: its script clicks and types (`act`). Outside Dry-run none
/// of it reaches the client; in Dry-run it is planned as ever.
#[test]
fn the_demos_session_lets_no_live_try_out_act_outside_dry_run() {
    for mode in ["background", "drive", "dry-run"] {
        let b = brain();
        let mut c = Client::connect(&b, mode);
        c.send("live.start", json!({"provider": "fake:fixture"}));
        let on = c.run(|m| m["type"] == "live.state").unwrap_or_else(|| panic!("{mode}: {:?}", c.kinds()));
        assert_eq!(on["data"]["on"], true, "{mode}: {on}");
        // One utterance: speech, then quiet ends it; the script then acts.
        c.talk(1.0, true);
        c.talk(0.8, false);
        c.run_for(Duration::from_secs(3), |_| false);
        let heard = c.seen.iter().any(|m| m["type"] == "live.transcript" && m["data"]["role"] == "user");
        assert!(heard, "{mode}: never heard: {:?}", c.kinds());
        if mode == "dry-run" {
            assert!(c.acted().iter().any(|l| l.starts_with("click ")), "{mode}: planned as ever: {:?}", c.kinds());
        } else {
            assert_eq!(c.lines(), Vec::<String>::new(), "{mode}: no line of the try-out reached the client");
        }
        c.send("live.stop", json!({}));
    }
}

#[test]
fn the_demo_in_dry_run_still_plans_and_asks_nothing() {
    let b = brain();
    let mut c = Client::connect(&b, "dry-run");
    c.send("input.text.append", json!({"text": "show me a dry run"}));
    let end = c.run(ended_or_refused).expect("the task ends");
    assert_eq!(end["data"]["state"], "done", "{:?}", c.kinds());
    // The client is told every line (it posts nothing in dry-run): the plan is shown.
    assert!(c.acted().iter().any(|l| l.starts_with("click ")), "{:?}", c.lines());
    assert_eq!(c.errors(), Vec::<(String, String)>::new());
    assert!(!c.seen.iter().any(|m| m["type"] == "confirm.request"), "dry-run asks nothing");
}
