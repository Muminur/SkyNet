//! Live mode over the wire: `fake:fixture` end to end (audio in, tool
//! calls, AX lookups, command batches), and the Gemini Live and OpenAI
//! Realtime backends against local ws:// mocks that check every message.
//! Loopback only; no key is real.

use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skynet_protocol::brain;
use serde_json::{Value, json};
use tungstenite::handshake::server::{Request, Response};
use tungstenite::{Message, WebSocket};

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

fn brain(envs: &[(&str, String)]) -> Brain {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("skynet-live-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port"])
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("SKYNET_GROUNDER", "")
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_API_KEY")
        .env_remove("OPENAI_API_KEY");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    Brain { port: line.trim().strip_prefix("PORT ").unwrap().to_string(), child, home }
}

fn cand(role: &str, title: &str, x: i64, y: i64, w: i64, h: i64) -> Value {
    json!({"role": role, "title": title, "x": x, "y": y, "w": w, "h": h})
}

/// The app's accessibility tree as the test client reports it.
fn ax_tree() -> Value {
    json!([
        cand("AXSearchField", "Search", 10, 10, 200, 30),
        cand("AXButton", "Search", 220, 10, 60, 30),
        cand("AXCell", "Result one", 10, 80, 300, 30),
        cand("AXCell", "Result two", 10, 120, 300, 30),
        cand("AXCell", "Result three", 10, 160, 300, 30),
    ])
}

struct Raw {
    ws: WebSocket<TcpStream>,
    seq: u32,
    seen: Vec<Value>,
    binary: usize,
    /// The payloads of the Live model's voice (media kind 3) as they came.
    voice: Vec<Vec<u8>>,
    /// What it answers `ax.query` with.
    tree: Value,
}

impl Raw {
    fn connect(b: &Brain, capabilities: Value) -> Raw {
        Raw::connect_in(b, capabilities, "dry-run")
    }

    fn connect_in(b: &Brain, capabilities: Value, mode: &str) -> Raw {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let ws = tungstenite::client::client(format!("ws://127.0.0.1:{}/v1/session", b.port), stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let mut r = Raw { ws, seq: 0, seen: vec![], binary: 0, voice: vec![], tree: ax_tree() };
        r.send("session.create", json!({"client": "test/0.1", "modes": ["dry-run", mode], "mode": mode,
            "capabilities": capabilities, "drive_consent": mode == "drive",
            "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]}));
        r.until(|m| m["type"] == "session.created").unwrap();
        r
    }

    fn send(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
        self.ws.send(Message::text(env.to_string())).unwrap();
    }

    fn media(&mut self, kind: u8, payload: &[u8]) {
        self.seq += 1;
        let mut bin = vec![kind];
        bin.extend((self.seq as f64 * 0.01).to_be_bytes());
        bin.extend(self.seq.to_be_bytes());
        bin.extend(payload);
        self.ws.send(Message::binary(bin)).unwrap();
    }

    fn frame(&mut self) {
        self.media(1, include_bytes!("../../../core/fixtures/frame.jpg"));
    }

    /// PCM16 24 kHz, loud or silent, in 100 ms chunks.
    fn talk(&mut self, seconds: f64, loud: bool) {
        let n = (seconds * 24000.0) as usize;
        let pcm: Vec<u8> = (0..n)
            .flat_map(|i| (if loud { ((i as f64 * 0.06).sin() * 9000.0) as i16 } else { 0 }).to_le_bytes())
            .collect();
        for c in pcm.chunks(4800) {
            self.media(2, c);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Read (answering ax.query and command batches like a client) until `f`.
    fn until(&mut self, f: impl Fn(&Value) -> bool) -> Option<Value> {
        // A dropped Gemini socket is tried again for some seconds first.
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            match self.ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    check_schema(t.as_str(), &v);
                    self.seen.push(v.clone());
                    if v["type"] == "ax.query" {
                        let id = v["data"]["query_id"].clone();
                        self.send("ax.result", json!({"query_id": id, "elements": self.tree}));
                    }
                    if v["type"] == "computer.commands" {
                        let results: Vec<Value> = v["data"]["cmds"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|c| json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0}))
                            .collect();
                        self.send("computer.command.results", json!({"results": results}));
                    }
                    if f(&v) {
                        return Some(v);
                    }
                }
                Ok(Message::Binary(b)) => {
                    self.binary += 1;
                    // kind, timestamp (f64), sequence (u32), payload
                    if b.first() == Some(&3) && b.len() >= 13 {
                        self.voice.push(b[13..].to_vec());
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => panic!("{e}"),
            }
        }
        None
    }

    /// Read until `n` command lines came, or 15 s.
    fn wait_lines(&mut self, n: usize) -> Vec<String> {
        let end = Instant::now() + Duration::from_secs(15);
        while self.lines().len() < n && Instant::now() < end {
            let _ = self.until(|m| m["type"] == "computer.commands");
        }
        self.lines()
    }

    fn lines(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter(|m| m["type"] == "computer.commands")
            .flat_map(|m| m["data"]["cmds"].as_array().unwrap().iter().map(|c| c["line"].as_str().unwrap_or_default().to_string()))
            .collect()
    }
}

/// The Live events match the protocol types the clients decode.
fn check_schema(text: &str, v: &Value) {
    skynet_protocol::BrainEvent::parse(text).unwrap_or_else(|e| panic!("{e}: {text}"));
    let data = v["data"].clone();
    let ok = match v["type"].as_str().unwrap() {
        "live.state" => serde_json::from_value::<brain::LiveState>(data).map(|_| ()),
        "live.transcript" => serde_json::from_value::<brain::LiveTranscript>(data).map(|_| ()),
        "live.activity" => serde_json::from_value::<brain::LiveActivity>(data).map(|_| ()),
        "ink.draw" => serde_json::from_value::<brain::InkDraw>(data).map(|_| ()),
        _ => Ok(()),
    };
    ok.unwrap_or_else(|e| panic!("{e}: {text}"));
}

#[test]
fn fake_fixture_searches_and_opens_the_second_result() {
    let b = brain(&[]);
    let mut r = Raw::connect(&b, json!(["ax.query"]));
    r.send("live.start", json!({"provider": "fake:fixture"}));
    let on = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(on["data"], json!({"on": true, "provider": "fake:fixture", "fps": 1.0, "audio_rate": 24000}));
    r.frame();
    // One utterance: speech, then 0.6 s of quiet ends it.
    r.talk(1.0, true);
    r.talk(0.6, false);
    assert!(r.until(|m| m["type"] == "live.activity" && m["data"]["active"] == true).is_some());
    let said = r.until(|m| m["type"] == "live.transcript" && m["data"]["role"] == "user").unwrap();
    assert_eq!(said["data"], json!({"role": "user", "text": "(utterance 1)", "final": true}));
    // act: click @"search field", type "Jev", press enter.
    let lines = r.wait_lines(3);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[0].starts_with("click 110 25"), "{lines:?}");
    assert!(lines[1].starts_with("type \"Jev\""), "{lines:?}");
    assert!(lines[2].starts_with("press enter"), "{lines:?}");
    r.frame();
    r.talk(1.0, true);
    r.talk(0.6, false);
    let _ = r.until(|m| m["type"] == "live.transcript" && m["data"]["text"] == "(utterance 2)");
    let lines = r.wait_lines(4);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(lines[3].starts_with("click 160 135"), "the second result: {lines:?}");
    // Esc twice ends Live too.
    r.send("computer.input.nack", json!({"scope": "escape", "cmd_ids": [], "released": []}));
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(off["data"], json!({"on": false, "provider": "fake:fixture"}));
}

#[test]
fn a_provider_the_config_does_not_name_is_refused() {
    let b = brain(&[]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({"provider": "openai-realtime:gpt-realtime-2.1"}));
    let s = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(s["data"]["on"], false);
    assert!(s["data"]["error"].as_str().unwrap().contains("is not allowed: a caller can choose only 'gemini-live:gemini-4-live'"));
    // The configured default without a key: a clear reason, the session stays.
    r.send("live.start", json!({}));
    let s = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(s["data"]["error"], "ProviderError: no Gemini API key (set GEMINI_API_KEY)");
    r.send("live.stop", json!({}));
    r.send("live.start", json!({"provider": "fake:fixture"}));
    assert_eq!(r.until(|m| m["type"] == "live.state").unwrap()["data"]["on"], true);
}

#[test]
fn voice_on_this_computer_keeps_live_off() {
    let b = brain(&[("SKYNET_STT", "whisper-local".into())]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({"provider": "fake:fixture"}));
    assert_eq!(r.until(|m| m["type"] == "live.state").unwrap()["data"]["on"], true, "fake sends nothing out");
    r.send("live.stop", json!({}));
    let _ = r.until(|m| m["type"] == "live.state");
    let b = brain(&[("SKYNET_STT", "whisper-local".into()), ("SKYNET_LIVE_PROVIDER", "gemini-live:gemini-4-live".into())]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    let s = r.until(|m| m["type"] == "live.state").unwrap();
    assert!(s["data"]["error"].as_str().unwrap().contains("Settings > Voice"));
}

// ---------------------------------------------------------------- ws:// mocks

/// One accepted socket and the request line and headers it came with.
fn accept(listener: &TcpListener) -> (WebSocket<TcpStream>, String, Vec<(String, String)>) {
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut seen = (String::new(), vec![]);
    let ws = tungstenite::accept_hdr(stream, |req: &Request, resp: Response| {
        seen.0 = req.uri().to_string();
        seen.1 = req.headers().iter().map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string())).collect();
        Ok(resp)
    })
    .unwrap();
    (ws, seen.0, seen.1)
}

fn header(h: &[(String, String)], name: &str) -> Option<String> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
}

fn read_json(ws: &mut WebSocket<TcpStream>) -> Value {
    loop {
        match ws.read().unwrap() {
            Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
            Message::Binary(b) => return serde_json::from_slice(&b).unwrap(),
            _ => {}
        }
    }
}

fn send(ws: &mut WebSocket<TcpStream>, v: Value) {
    ws.send(Message::text(v.to_string())).unwrap();
}

/// Close as a server that will not have this client again.
fn refuse(ws: &mut WebSocket<TcpStream>) {
    use tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    let _ = ws.close(Some(CloseFrame { code: CloseCode::Policy, reason: "".into() }));
    // With messages left unread the close would be a reset, and the reason lost.
    while ws.read().is_ok() {}
}

/// Read until `f`, keeping everything read.
fn read_until(ws: &mut WebSocket<TcpStream>, got: &mut Vec<Value>, f: impl Fn(&Value) -> bool) -> Value {
    loop {
        let v = read_json(ws);
        got.push(v.clone());
        if f(&v) {
            return v;
        }
    }
}

/// For a while, no response is asked for (the server would refuse it).
fn nothing_asked(ws: &mut WebSocket<TcpStream>, got: &mut Vec<Value>) {
    let from = got.len();
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        match ws.read() {
            Ok(Message::Text(t)) => got.push(serde_json::from_str(t.as_str()).unwrap()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
    ws.get_ref().set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    assert!(!got[from..].iter().any(|v| v["type"] == "response.create"), "{:?}", &got[from..]);
}

/// A Realtime server as strict as OpenAI's: a request for a response while one
/// runs is refused.
struct Strict {
    ws: WebSocket<TcpStream>,
    got: Vec<Value>,
    busy: bool,
    refused: u32,
}

impl Strict {
    fn send(&mut self, v: Value) {
        send(&mut self.ws, v);
    }

    fn take(&mut self, v: Value) {
        if v["type"] == "response.create" && self.busy {
            self.refused += 1;
            self.send(json!({"type": "error", "error": {"type": "invalid_request_error", "event_id": v["event_id"],
                "code": "conversation_already_has_active_response",
                "message": "Conversation already has an active response in progress"}}));
        }
        self.got.push(v);
    }

    fn until(&mut self, f: impl Fn(&Value) -> bool) -> Value {
        loop {
            let v = read_json(&mut self.ws);
            self.take(v.clone());
            if f(&v) {
                return v;
            }
        }
    }

    /// For a while, no response is asked for.
    fn nothing_asked(&mut self) {
        let mut read = vec![];
        nothing_asked(&mut self.ws, &mut read);
        read.into_iter().for_each(|v| self.take(v));
    }

    fn created(&mut self, id: &str, meta: &Value) {
        self.busy = true;
        self.send(json!({"type": "response.created", "response": {"id": id, "metadata": meta}}));
    }

    fn ended(&mut self, id: &str, status: &str) {
        self.busy = false;
        self.send(json!({"type": "response.done", "response": {"id": id, "status": status}}));
    }

    fn call(&mut self, resp: &str, id: &str, name: &str, args: Value) {
        self.send(json!({"type": "response.output_item.done", "response_id": resp, "item": {"type": "function_call",
            "status": "completed", "call_id": id, "name": name, "arguments": args.to_string()}}));
    }

    /// The answer to call `id`, which comes next.
    fn output(&mut self, id: &str) -> Value {
        let v = self.until(|v| v["item"]["type"] == "function_call_output");
        assert_eq!(v["item"]["call_id"], id);
        serde_json::from_str(v["item"]["output"].as_str().unwrap()).unwrap()
    }
}

/// OpenAI's answers to a session it takes.
fn take_session(ws: &mut WebSocket<TcpStream>) {
    send(ws, json!({"type": "session.created", "session": {}}));
    send(ws, json!({"type": "session.updated", "session": {}}));
}

fn gemini_brain(port: u16) -> Brain {
    brain(&[
        ("GEMINI_API_KEY", "gm-test-key-0123456789".into()),
        ("SKYNET_GEMINI_BASE_URL", format!("http://127.0.0.1:{port}/v1beta")),
    ])
}

/// A Live server that takes the connection and never answers it: the brain
/// still hears the client, and turning Live off is at once.
#[test]
fn a_silent_live_server_holds_nothing_up() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let b = gemini_brain(listener.local_addr().unwrap().port());
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    let _held = listener.accept().unwrap();
    r.talk(0.1, true); // the microphone is Live's already
    let t0 = Instant::now();
    r.send("live.start", json!({})); // once more: nothing new
    r.send("live.stop", json!({}));
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(off["data"], json!({"on": false, "provider": "gemini-live:gemini-4-live"}));
    // And the next start is a start of its own.
    r.send("live.start", json!({"provider": "gemini-live:gemini-4-live"}));
    let _held2 = listener.accept().unwrap();
    r.send("computer.input.nack", json!({"scope": "escape", "cmd_ids": [], "released": []}));
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(off["data"]["on"], false, "Esc twice ends a start too");
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
}

/// A wrong key opens the socket and is told only then: Live never says it
/// is on, and says why in the provider's words, without the key.
#[test]
fn a_refused_realtime_session_says_why() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (told, all_told) = std::sync::mpsc::channel::<()>();
    let mock = std::thread::spawn(move || {
        let (mut ws, _, _) = accept(&listener);
        send(&mut ws, json!({"type": "error", "error": {"type": "invalid_request_error", "code": "invalid_api_key",
            "message": "Incorrect API key provided: sk-test-realtime-0123456789."}}));
        let _ = ws.close(None);
        let _ = ws.flush();
        let _ = all_told.recv(); // the socket stays until the brain has read that
    });
    let b = brain(&[
        ("OPENAI_API_KEY", "sk-test-realtime-0123456789".into()),
        ("SKYNET_OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
        ("SKYNET_LIVE_PROVIDER", "openai-realtime:gpt-realtime-2.1".into()),
    ]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    let s = r.until(|m| m["type"] == "live.state").unwrap();
    told.send(()).unwrap();
    assert_eq!(s["data"]["on"], false, "{s}");
    let why = s["data"]["error"].as_str().unwrap();
    assert!(why.contains("OpenAI Realtime refused the session: Incorrect API key provided"), "{why}");
    assert!(!why.contains("0123456789"), "{why}");
    mock.join().unwrap();
}

/// goAway while no new connection can be made: the old one still works and
/// stays in use.
#[test]
fn a_failed_move_keeps_the_old_gemini_socket() {
    let (listener, _ours) = listener_to_drop();
    let port = listener.local_addr().unwrap().port();
    let mock = std::thread::spawn(move || {
        let (mut ws, _, _) = accept(&listener);
        read_json(&mut ws);
        send(&mut ws, json!({"setupComplete": {}}));
        send(&mut ws, json!({"sessionResumptionUpdate": {"newHandle": "h1", "resumable": true}}));
        drop(listener); // no new socket from here on
        send(&mut ws, json!({"goAway": {"timeLeft": "50s"}}));
        std::thread::sleep(Duration::from_millis(300));
        send(&mut ws, json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "say", "args": {"text": "still here"}}]}}));
        read_until(&mut ws, &mut vec![], |v| v.get("toolResponse").is_some());
    });
    let b = gemini_brain(port);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    assert_eq!(r.until(|m| m["type"] == "live.state").unwrap()["data"]["on"], true);
    let next = r.until(|m| m["type"] == "say" || m["type"] == "live.state").unwrap();
    assert_eq!(next["data"]["text"], "still here", "{next}");
    mock.join().unwrap();
}

/// A provider that ends it the moment it is ready: the client still hears
/// that Live is on, then off, never on for good.
#[test]
fn an_instant_close_is_not_lost() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut ws, _, _) = accept(&listener);
            read_json(&mut ws);
            send(&mut ws, json!({"setupComplete": {}}));
            refuse(&mut ws);
        }
    });
    let b = gemini_brain(port);
    let mut r = Raw::connect(&b, json!([]));
    for _ in 0..3 {
        r.send("live.start", json!({}));
        assert_eq!(r.until(|m| m["type"] == "live.state").unwrap()["data"]["on"], true);
        let off = r.until(|m| m["type"] == "live.state").unwrap();
        assert_eq!(off["data"]["on"], false);
        assert!(off["data"]["error"].as_str().unwrap().starts_with("live session closed: Gemini Live WebSocket closed"), "{off}");
    }
}

#[test]
fn a_forgotten_live_turns_itself_off() {
    let b = brain(&[("SKYNET_LIVE_IDLE_S", "2".into())]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({"provider": "fake:fixture"}));
    assert_eq!(r.until(|m| m["type"] == "live.state").unwrap()["data"]["on"], true);
    let t0 = Instant::now();
    r.talk(0.5, true); // somebody talks: the wait starts over
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    assert!(t0.elapsed() >= Duration::from_millis(1900), "{:?}", t0.elapsed());
    assert_eq!(off["data"]["on"], false);
    assert!(off["data"]["error"].as_str().unwrap().starts_with("nobody talked to it for 2 seconds, so it turned itself off."), "{off}");
}

/// A model server that takes a task and never answers: Stop is at once, and
/// the next task may start.
#[test]
fn a_stop_does_not_wait_for_a_silent_model() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let b = brain(&[
        ("SKYNET_PROVIDER", "openai-compatible:m".into()),
        ("SKYNET_OPENAI_COMPATIBLE_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
    ]);
    let mut r = Raw::connect(&b, json!([]));
    r.frame();
    for _ in 0..2 {
        r.send("input.text.append", json!({"text": "summarize this page for me"}));
        let held = listener.accept().unwrap();
        let t0 = Instant::now();
        r.send("computer.input.nack", json!({"scope": "user-input", "cmd_ids": [], "released": []}));
        assert!(r.until(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Paused").is_some());
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        assert!(!r.seen.iter().any(|m| m["type"] == "error"), "a stop is no error: {:?}", r.seen.last());
        drop(held);
        r.frame();
        r.frame();
    }
}

#[test]
fn gemini_live_setup_tools_resumption_and_a_repeated_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (told, all_told) = std::sync::mpsc::channel::<()>();
    let mock: JoinHandle<Vec<Value>> = std::thread::spawn(move || {
        let mut got = vec![];
        let (mut ws, uri, headers) = accept(&listener);
        assert_eq!(uri, "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent");
        assert_eq!(header(&headers, "x-goog-api-key").as_deref(), Some("gm-test-key-0123456789"));
        let setup = read_json(&mut ws);
        let s = &setup["setup"];
        assert_eq!(s["model"], "models/gemini-4-live");
        assert_eq!(s["generationConfig"], json!({"responseModalities": ["AUDIO"], "mediaResolution": "MEDIA_RESOLUTION_LOW"}));
        assert_eq!(s["realtimeInputConfig"]["automaticActivityDetection"], json!({"silenceDurationMs": 450}));
        assert_eq!(s["sessionResumption"], json!({}));
        assert!(s["systemInstruction"]["parts"][0]["text"].as_str().unwrap().starts_with("You are SkyNet"));
        let names: Vec<&str> =
            s["tools"][0]["functionDeclarations"].as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["act", "find", "check", "say", "draw", "task"]);
        send(&mut ws, json!({"setupComplete": {}}));
        send(&mut ws, json!({"sessionResumptionUpdate": {"newHandle": "h1", "resumable": true}}));
        send(&mut ws, json!({"serverContent": {"inputTranscription": {"text": "say hi", "finished": true}}}));
        send(&mut ws, json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "say", "args": {"text": "hi"}}]}}));
        let reply = read_until(&mut ws, &mut got, |v| v.get("toolResponse").is_some());
        assert_eq!(reply["toolResponse"], json!({"functionResponses": [{"id": "c1", "name": "say", "response": {"ok": true}}]}));
        // Video and audio came in through realtimeInput. Each is waited for
        // here, on this socket: under load the frame can come after the
        // tool reply, and once goAway is sent nothing more is read from it.
        if !got.iter().any(|v| v["realtimeInput"].get("audio").is_some()) {
            read_until(&mut ws, &mut got, |v| v["realtimeInput"].get("audio").is_some());
        }
        if !got.iter().any(|v| v["realtimeInput"].get("video").is_some()) {
            read_until(&mut ws, &mut got, |v| v["realtimeInput"].get("video").is_some());
        }
        // The 10-minute socket: goAway, and the brain moves to a new one.
        send(&mut ws, json!({"goAway": {"timeLeft": "1s"}}));
        let (mut ws2, _, headers2) = accept(&listener);
        assert_eq!(header(&headers2, "x-goog-api-key").as_deref(), Some("gm-test-key-0123456789"));
        let setup2 = read_json(&mut ws2);
        assert_eq!(setup2["setup"]["sessionResumption"], json!({"handle": "h1"}), "resumed");
        send(&mut ws2, json!({"setupComplete": {}}));
        // The same call again after the reconnect: answered, never run twice.
        send(&mut ws2, json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "say", "args": {"text": "hi"}}]}}));
        let again = read_until(&mut ws2, &mut got, |v| v.get("toolResponse").is_some());
        assert_eq!(again["toolResponse"]["functionResponses"][0]["response"], json!({"ok": true}));
        send(&mut ws2, json!({"serverContent": {"modelTurn": {"parts": [{"text": "Done", "thought": false}]}}}));
        send(&mut ws2, json!({"serverContent": {"turnComplete": true}}));
        send(&mut ws2, json!({"usageMetadata": {"promptTokenCount": 10, "responseTokenCount": 2}}));
        // Closed only once the brain has read that: this socket still holds
        // messages nobody reads, so its close is a reset, and Windows then
        // drops what the brain has not read yet.
        let _ = all_told.recv();
        refuse(&mut ws2);
        got
    });
    let b = brain(&[
        ("GEMINI_API_KEY", "gm-test-key-0123456789".into()),
        ("SKYNET_GEMINI_BASE_URL", format!("http://127.0.0.1:{port}/v1beta")),
        ("SKYNET_LIVE_SILENCE_MS", "450".into()),
    ]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({"speak": true}));
    let on = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(on["data"], json!({"on": true, "provider": "gemini-live:gemini-4-live", "fps": 1.0, "audio_rate": 24000}));
    r.frame();
    r.talk(0.3, true);
    let heard = r.until(|m| m["type"] == "live.transcript" && m["data"]["role"] == "user").unwrap();
    assert_eq!(heard["data"]["text"], "say hi");
    let done = r.until(|m| m["type"] == "live.transcript" && m["data"]["role"] == "agent" && m["data"]["final"] == true).unwrap();
    assert_eq!(done["data"], json!({"role": "agent", "text": "Done", "final": true}));
    told.send(()).unwrap();
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!((&off["data"]["on"], &off["data"]["provider"]), (&json!(false), &json!("gemini-live:gemini-4-live")));
    let why = off["data"]["error"].as_str().unwrap();
    assert!(why.starts_with("live session closed: Gemini Live WebSocket closed (code=1008"), "{why}");
    let says = r.seen.iter().filter(|m| m["type"] == "say").count();
    assert_eq!(says, 1, "the repeated call did not run again");
    let got = mock.join().unwrap();
    assert!(got.iter().any(|v| v["realtimeInput"]["video"]["mimeType"] == "image/jpeg"), "a frame went in");
    assert!(got.iter().any(|v| v["realtimeInput"]["audio"]["mimeType"] == "audio/pcm;rate=16000"), "16 kHz audio");
}

#[test]
fn openai_realtime_session_update_function_calls_and_transcripts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (told, all_told) = std::sync::mpsc::channel::<()>();
    let mock: JoinHandle<Vec<Value>> = std::thread::spawn(move || {
        let mut got = vec![];
        let (mut ws, uri, headers) = accept(&listener);
        assert_eq!(uri, "/v1/realtime?model=gpt-realtime-2.1");
        assert_eq!(header(&headers, "authorization").as_deref(), Some("Bearer sk-test-realtime-0123456789"));
        let update = read_json(&mut ws);
        assert_eq!(update["type"], "session.update");
        let s = &update["session"];
        assert_eq!(s["type"], "realtime");
        assert_eq!(s["output_modalities"], json!(["text"]));
        assert_eq!(s["tool_choice"], "auto");
        assert_eq!(s["audio"]["input"]["turn_detection"], json!({"type": "server_vad", "silence_duration_ms": 300,
            "create_response": true, "interrupt_response": true}));
        assert_eq!(s["audio"]["input"]["transcription"], json!({"model": "gpt-4o-mini-transcribe"}));
        assert_eq!(s["tools"][3]["name"], "say");
        assert_eq!(s["tools"][3]["type"], "function");
        take_session(&mut ws);
        // A frame as an input_image item.
        let img = read_until(&mut ws, &mut got, |v| v["type"] == "conversation.item.create");
        assert_eq!(img["item"]["id"], "img_000001");
        assert!(img["item"]["content"][0]["image_url"].as_str().unwrap().starts_with("data:image/jpeg;base64,/9j/"));
        // An interrupted call is ignored; a completed one runs.
        send(&mut ws, json!({"type": "response.created", "response": {"id": "r1", "metadata": null}}));
        send(&mut ws, json!({"type": "response.output_item.done", "response_id": "r1", "item": {"type": "function_call", "status": "incomplete",
            "call_id": "c8", "name": "say", "arguments": "{\"text\": \"no\"}"}}));
        send(&mut ws, json!({"type": "response.output_item.done", "response_id": "r1", "item": {"type": "function_call", "status": "completed",
            "call_id": "c9", "name": "say", "arguments": "{\"text\": \"yo\"}"}}));
        let out = read_until(&mut ws, &mut got, |v| v["item"]["type"] == "function_call_output");
        assert_eq!(out["item"]["call_id"], "c9");
        assert_eq!(out["item"]["output"], "{\"ok\": true}");
        // Only one response may run at a time: the next is asked for once this one is done.
        nothing_asked(&mut ws, &mut got);
        send(&mut ws, json!({"type": "response.done", "response": {"id": "r1", "status": "completed"}}));
        let next = read_until(&mut ws, &mut got, |v| v["type"] == "response.create");
        send(&mut ws, json!({"type": "response.created", "response": {"id": "r2", "metadata": next["response"]["metadata"]}}));
        send(&mut ws, json!({"type": "conversation.item.input_audio_transcription.completed", "transcript": "say yo"}));
        send(&mut ws, json!({"type": "response.output_text.delta", "delta": "Hel"}));
        send(&mut ws, json!({"type": "response.output_text.delta", "delta": "lo"}));
        send(&mut ws, json!({"type": "response.done", "response": {"status": "completed", "usage": {"input_tokens": 5, "output_tokens": 2}}}));
        let _ = all_told.recv(); // the brain has read all that
        send(&mut ws, json!({"type": "error", "error": {"type": "insufficient_quota", "code": "insufficient_quota",
            "message": "You exceeded your current quota."}}));
        let _ = ws.close(None);
        let _ = ws.flush();
        got
    });
    let b = brain(&[
        ("OPENAI_API_KEY", "sk-test-realtime-0123456789".into()),
        ("SKYNET_OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
        ("SKYNET_LIVE_PROVIDER", "openai-realtime:gpt-realtime-2.1".into()),
    ]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({"provider": "openai-realtime:gpt-realtime-2.1"}));
    let on = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(on["data"], json!({"on": true, "provider": "openai-realtime:gpt-realtime-2.1", "fps": 0.5, "audio_rate": 24000}));
    r.frame();
    let say = r.until(|m| m["type"] == "say").unwrap();
    assert_eq!(say["data"]["text"], "yo");
    let agent = r.until(|m| m["type"] == "live.transcript" && m["data"]["final"] == true && m["data"]["role"] == "agent").unwrap();
    assert_eq!(agent["data"]["text"], "Hello");
    told.send(()).unwrap();
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    let why = off["data"]["error"].as_str().unwrap();
    let last = "live session closed: You exceeded your current quota. (insufficient_quota) \
                (OpenAI Realtime closed the connection (code=";
    assert!(why.starts_with(last), "the provider's own words: {why}");
    assert_eq!(r.seen.iter().filter(|m| m["type"] == "say").count(), 1, "the incomplete call never ran");
    assert!(r.seen.iter().any(|m| m["type"] == "live.transcript" && m["data"] == json!({"role": "user", "text": "say yo", "final": true})));
    assert!(r.voice.is_empty(), "Speak replies off: no voice");
    mock.join().unwrap();
}

/// A plain stop with Live on: the model's calls are answered as stopped and
/// never run, until it tells that the user speaks again. Over the wire, for
/// each way a model tells that.
#[test]
fn after_a_plain_stop_a_live_call_waits_for_the_user() {
    for (who, provider) in [
        ("openai", "openai-realtime:x"),
        ("qwen", "qwen:x"),
        ("gemini", "gemini-live:x"),
        ("gemini, words only", "gemini-live:x"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stopped, on_stop) = std::sync::mpsc::channel::<()>();
        let (answered, on_answer) = std::sync::mpsc::channel::<()>();
        let (done, all_done) = std::sync::mpsc::channel::<()>();
        let mock = std::thread::spawn(move || {
            let gemini = who.starts_with("gemini");
            let speech = || match who {
                "gemini" => json!({"voiceActivity": {"type": "ACTIVITY_START"}}),
                "gemini, words only" => json!({"serverContent": {"inputTranscription": {"text": "say it"}}}),
                _ => json!({"type": "input_audio_buffer.speech_started"}),
            };
            let words = || match gemini {
                true => json!({"serverContent": {"inputTranscription": {"text": "say it"}}}),
                false => json!({"type": "conversation.item.input_audio_transcription.completed", "transcript": "say it"}),
            };
            let call = |id: &str| {
                let args = json!({"text": id});
                match who {
                    "openai" => json!({"type": "response.output_item.done", "item": {"type": "function_call",
                        "status": "completed", "call_id": id, "name": "say", "arguments": args.to_string()}}),
                    "qwen" => json!({"type": "response.function_call_arguments.done", "call_id": id, "name": "say",
                        "arguments": args.to_string()}),
                    _ => json!({"toolCall": {"functionCalls": [{"id": id, "name": "say", "args": args}]}}),
                }
            };
            // The answer to call `id`, in the form this provider reads.
            // Only one that ran asks OpenAI and Qwen for another reply.
            let answer = |ws: &mut WebSocket<TcpStream>, id: &str, ran: bool| -> Value {
                let mut got = vec![];
                if gemini {
                    let v = read_until(ws, &mut got, |v| v.get("toolResponse").is_some());
                    let r = &v["toolResponse"]["functionResponses"][0];
                    assert_eq!((&r["id"], &r["name"]), (&json!(id), &json!("say")));
                    r["response"].clone()
                } else {
                    let v = read_until(ws, &mut got, |v| v["item"]["type"] == "function_call_output");
                    assert_eq!(v["item"]["call_id"], id);
                    assert!(!got.iter().any(|v| v["type"] == "response.create"), "{who}: {got:?}");
                    if ran {
                        read_until(ws, &mut got, |v| v["type"] == "response.create");
                    }
                    serde_json::from_str(v["item"]["output"].as_str().unwrap()).unwrap()
                }
            };
            let (mut ws, _, _) = accept(&listener);
            if gemini {
                read_json(&mut ws);
                send(&mut ws, json!({"setupComplete": {}}));
            } else {
                read_json(&mut ws);
                take_session(&mut ws);
            }
            send(&mut ws, speech());
            on_stop.recv().unwrap();
            // What was said before the stop, in words that come after it.
            send(&mut ws, words());
            send(&mut ws, call("late"));
            let r = answer(&mut ws, "late", false);
            assert_eq!(r["ok"], false, "{who}: {r}");
            assert!(r["error"].as_str().unwrap().starts_with("stopped by the user"), "{who}: {r}");
            answered.send(()).unwrap();
            // The user speaks: the microphone comes in, and the model tells.
            let mut got = vec![];
            read_until(&mut ws, &mut got, |v| {
                v["type"] == "input_audio_buffer.append" || v["realtimeInput"].get("audio").is_some()
            });
            assert!(!got.iter().any(|v| v["type"] == "response.create"), "{who}: asked to go on after a refusal");
            if who == "gemini, words only" {
                // The turn the stop fell into is over.
                send(&mut ws, json!({"serverContent": {"turnComplete": true}}));
                // No order is promised: the call can come before its words.
                send(&mut ws, call("new"));
                send(&mut ws, speech());
            } else {
                send(&mut ws, speech());
                send(&mut ws, call("new"));
            }
            assert_eq!(answer(&mut ws, "new", true), json!({"ok": true}), "{who}");
            let _ = all_done.recv();
        });
        let b = brain(&[
            ("OPENAI_API_KEY", "sk-test-realtime-0123456789".into()),
            ("DASHSCOPE_API_KEY", "sk-test-realtime-0123456789".into()),
            ("GEMINI_API_KEY", "gm-test-key-0123456789".into()),
            ("SKYNET_OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
            ("SKYNET_DASHSCOPE_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
            ("SKYNET_GEMINI_BASE_URL", format!("http://127.0.0.1:{port}/v1beta")),
            ("SKYNET_LIVE_PROVIDER", provider.into()),
            // The mock calls right after the first sound: no pause before it.
            ("SKYNET_LIVE_SILENCE_MS", if who == "gemini, words only" { "0" } else { "300" }.into()),
        ]);
        let mut r = Raw::connect(&b, json!([]));
        r.send("live.start", json!({}));
        let on = r.until(|m| m["type"] == "live.state").unwrap();
        assert_eq!(on["data"]["on"], true, "{who}: {on}");
        r.until(|m| m["type"] == "live.activity" || m["type"] == "live.transcript").unwrap();
        r.send("computer.input.nack", json!({"scope": "user-input", "cmd_ids": [], "released": []}));
        r.until(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Paused").unwrap();
        stopped.send(()).unwrap();
        on_answer.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|e| panic!("{who}: {e}"));
        r.talk(0.1, true);
        let said = r.until(|m| m["type"] == "say").unwrap();
        assert_eq!(said["data"]["text"], "new", "{who}");
        assert!(r.seen.iter().all(|m| m["type"] != "live.state" || m["data"]["on"] == true), "{who}: Live stays on");
        done.send(()).unwrap();
        mock.join().unwrap();
    }
}

/// OpenAI as its documents describe it: one response at a time, each with an
/// id and the metadata it was asked for with. A stop ends the running response
/// and one that was on its way; typed words get a reply that may act.
#[test]
fn openai_asks_once_per_response_and_a_stop_ends_what_was_asked_for() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tell, ready) = std::sync::mpsc::channel::<()>();
    let (done, all_done) = std::sync::mpsc::channel::<()>();
    let mock = std::thread::spawn(move || {
        let (ws, _, _) = accept(&listener);
        let mut s = Strict { ws, got: vec![], busy: false, refused: 0 };
        read_json(&mut s.ws);
        take_session(&mut s.ws);
        s.until(|v| v["type"] == "conversation.item.create"); // the screen
        // Two calls of one response: answered in order, and one request after it.
        s.send(json!({"type": "input_audio_buffer.speech_started"}));
        s.send(json!({"type": "input_audio_buffer.speech_stopped"}));
        s.created("r1", &Value::Null);
        s.call("r1", "c1", "act", json!({"lines": ["wait 200"]}));
        s.call("r1", "c2", "say", json!({"text": "one"}));
        assert_eq!(s.output("c1")["ok"], true);
        assert_eq!(s.output("c2")["ok"], true);
        s.nothing_asked();
        assert!(!s.got.iter().any(|v| v["type"] == "response.create"), "{:?}", s.got);
        s.ended("r1", "completed");
        let next = s.until(|v| v["type"] == "response.create");
        // The user stops while the response to that runs.
        s.created("r2", &next["response"]["metadata"]);
        s.send(json!({"type": "response.output_text.delta", "delta": "Next"}));
        let cancel = s.until(|v| v["type"] == "response.cancel");
        assert_eq!(cancel["response_id"], "r2");
        s.call("r2", "c3", "say", json!({"text": "after the stop"}));
        assert_eq!(s.output("c3")["ok"], false);
        s.ended("r2", "cancelled");
        // One the server had begun by itself, for words from before the stop.
        s.created("r3", &Value::Null);
        let cancel = s.until(|v| v["type"] == "response.cancel");
        assert_eq!(cancel["response_id"], "r3");
        s.ended("r3", "cancelled");
        s.nothing_asked();
        assert_eq!(s.refused, 0);
        // And another, which it has not told of yet when the typed words come:
        // it refuses the request for their reply.
        s.busy = true;
        tell.send(()).unwrap();
        let typed = s.until(|v| v["item"]["type"] == "message" && v["item"]["content"][0]["type"] == "input_text");
        assert_eq!(typed["item"]["content"][0]["text"], "open the mail");
        let refused = s.until(|v| v["type"] == "response.create");
        assert_eq!(s.refused, 1);
        s.created("r4", &Value::Null);
        let cancel = s.until(|v| v["type"] == "response.cancel");
        assert_eq!(cancel["response_id"], "r4");
        s.nothing_asked();
        s.ended("r4", "cancelled");
        // It is made again once that one is over.
        let next = s.until(|v| v["type"] == "response.create");
        assert_ne!(next["event_id"], refused["event_id"]);
        s.created("r5", &next["response"]["metadata"]);
        s.call("r5", "c4", "say", json!({"text": "typed"}));
        assert_eq!(s.output("c4")["ok"], true);
        s.ended("r5", "completed");
        s.until(|v| v["type"] == "response.create");
        assert_eq!(s.refused, 1);
        let _ = all_done.recv();
    });
    let b = brain(&[
        ("OPENAI_API_KEY", "sk-test-realtime-0123456789".into()),
        ("SKYNET_OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
        ("SKYNET_LIVE_PROVIDER", "openai-realtime:x".into()),
    ]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    r.until(|m| m["type"] == "live.state").unwrap();
    r.frame();
    r.until(|m| m["type"] == "live.transcript" && m["data"]["role"] == "agent").unwrap();
    r.send("computer.input.nack", json!({"scope": "user-input", "cmd_ids": [], "released": []}));
    r.until(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Paused").unwrap();
    ready.recv().unwrap(); // the mock's part of it is over
    r.send("input.text.append", json!({"text": "open the mail"}));
    r.until(|m| m["type"] == "say" && m["data"]["text"] == "typed").unwrap();
    let said: Vec<&Value> = r.seen.iter().filter(|m| m["type"] == "say").map(|m| &m["data"]["text"]).collect();
    assert_eq!(said, ["one", "typed"]);
    assert!(!r.seen.iter().any(|m| m["type"] == "task.updated"), "typed words were a task too");
    done.send(()).unwrap();
    mock.join().unwrap();
}

/// The model sees what its action did before it hears that it is done, also
/// within a second of the frame before (`max_fps`).
#[test]
fn a_frame_taken_after_an_action_goes_before_its_result() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = std::thread::spawn(move || {
        let (mut ws, _, _) = accept(&listener);
        read_json(&mut ws);
        send(&mut ws, json!({"setupComplete": {}}));
        let mut got = vec![];
        let is_frame = |v: &Value| v["realtimeInput"].get("video").is_some();
        let first = read_until(&mut ws, &mut got, is_frame);
        send(&mut ws, json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "act", "args": {"lines": ["press enter"]}}]}}));
        got.clear();
        let r = read_until(&mut ws, &mut got, |v| v.get("toolResponse").is_some());
        assert_eq!(r["toolResponse"]["functionResponses"][0]["response"]["ok"], true, "{r}");
        assert!(got.iter().any(|v| is_frame(v) && *v != first), "no new picture in {} messages", got.len());
    });
    let b = gemini_brain(port);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    r.until(|m| m["type"] == "live.state").unwrap();
    r.frame();
    r.until(|m| m["type"] == "computer.commands").unwrap();
    // Like a client: one picture after another, each with other bytes.
    let mut after = include_bytes!("../../../core/fixtures/frame.jpg").to_vec();
    while !mock.is_finished() {
        after.push(0);
        r.media(1, &after);
        std::thread::sleep(Duration::from_millis(50));
    }
    mock.join().unwrap();
}

/// A listener whose port stays closed once it is dropped: it is below those
/// the systems hand out (from 32768 on), and another run of these tests leaves
/// it alone while the second listener, 6000 above it, is there.
fn listener_to_drop() -> (TcpListener, TcpListener) {
    let first = std::process::id() % 6000;
    (0..6000)
        .find_map(|n| {
            let port = 20000 + ((first + n) % 6000) as u16;
            let ours = TcpListener::bind(("127.0.0.1", port + 6000)).ok()?;
            Some((TcpListener::bind(("127.0.0.1", port)).ok()?, ours))
        })
        .expect("a free port from 20000 to 25999")
}

/// The network is gone for `wait`, the socket with it, and then there again.
fn away(listener: TcpListener, ws: WebSocket<TcpStream>, wait: Duration) -> TcpListener {
    let at = listener.local_addr().unwrap();
    drop(listener);
    drop(ws);
    std::thread::sleep(wait);
    TcpListener::bind(at).unwrap()
}

/// The network is away for ten seconds: Live says so and goes on. The answer
/// the model waits for goes out then, one it never asked for does not, nor does
/// any sound from before.
#[test]
fn gemini_live_outlasts_ten_seconds_without_a_network() {
    let (listener, _ours) = listener_to_drop();
    let port = listener.local_addr().unwrap().port();
    let mock = std::thread::spawn(move || {
        let (mut ws, _, _) = accept(&listener);
        read_json(&mut ws);
        send(&mut ws, json!({"setupComplete": {}}));
        send(&mut ws, json!({"toolCall": {"functionCalls": [{"id": "c1", "name": "act", "args": {"lines": ["press enter"]}}]}}));
        std::thread::sleep(Duration::from_millis(100));
        send(&mut ws, json!({"sessionResumptionUpdate": {"newHandle": "h1", "resumable": true}}));
        std::thread::sleep(Duration::from_millis(100));
        send(&mut ws, json!({"toolCall": {"functionCalls": [{"id": "c2", "name": "say", "args": {"text": "once"}}]}}));
        read_until(&mut ws, &mut vec![], |v| v["toolResponse"]["functionResponses"][0]["id"] == "c2");
        let listener = away(listener, ws, Duration::from_secs(10));
        let (mut ws, _, _) = accept(&listener);
        assert_eq!(read_json(&mut ws)["setup"]["sessionResumption"], json!({"handle": "h1"}));
        send(&mut ws, json!({"setupComplete": {}}));
        let mut got = vec![];
        let r = read_until(&mut ws, &mut got, |v| v.get("toolResponse").is_some());
        assert_eq!(r["toolResponse"]["functionResponses"][0]["id"], "c1", "{r}");
        assert_eq!(r["toolResponse"]["functionResponses"][0]["response"]["ok"], true, "{r}");
        assert_eq!(gemini_call(&mut ws, "c3", "say", json!({"text": "back"}))["ok"], true);
        assert!(!got.iter().any(|v| v["realtimeInput"].get("audio").is_some()), "old sound");
    });
    let b = gemini_brain(port);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    r.until(|m| m["type"] == "live.state").unwrap();
    r.frame();
    std::thread::sleep(Duration::from_millis(700)); // the answer to c1 waits for this client, past the handle
    r.until(|m| m["type"] == "say" && m["data"]["text"] == "once").unwrap();
    r.until(|m| m["type"] == "say" && m["data"]["text"].as_str().unwrap().contains("Reconnecting")).unwrap();
    r.talk(0.2, true); // nobody hears that
    r.until(|m| m["type"] == "say" && m["data"]["text"] == "back").unwrap();
    let said: Vec<&str> = r.seen.iter().filter(|m| m["type"] == "say").map(|m| m["data"]["text"].as_str().unwrap()).collect();
    assert_eq!(said, ["once", "Live lost its connection. Reconnecting\u{2026}", "Live is connected again.", "back"]);
    assert!(!r.seen.iter().any(|m| m["type"] == "live.state" && m["data"]["on"] == false), "it stayed on");
    mock.join().unwrap();
}

/// A handle the server does not take is let go of: a new session, with the recap.
#[test]
fn gemini_live_goes_on_when_its_handle_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = std::thread::spawn(move || {
        let (mut ws, _, _) = accept(&listener);
        read_json(&mut ws);
        send(&mut ws, json!({"setupComplete": {}}));
        send(&mut ws, json!({"sessionResumptionUpdate": {"newHandle": "h1", "resumable": true}}));
        send(&mut ws, json!({"serverContent": {"inputTranscription": {"text": "say it", "finished": true}}}));
        assert_eq!(gemini_call(&mut ws, "c1", "say", json!({"text": "one"}))["ok"], true);
        drop(ws);
        let (mut ws, _, _) = accept(&listener);
        assert_eq!(read_json(&mut ws)["setup"]["sessionResumption"], json!({"handle": "h1"}));
        refuse(&mut ws);
        let (mut ws, _, _) = accept(&listener);
        let setup = read_json(&mut ws);
        assert_eq!(setup["setup"]["sessionResumption"], json!({}));
        let told = setup["setup"]["systemInstruction"]["parts"][0]["text"].as_str().unwrap();
        assert!(told.contains("The user said last: say it"), "{told}");
        send(&mut ws, json!({"setupComplete": {}}));
        assert_eq!(gemini_call(&mut ws, "c1", "say", json!({"text": "again"}))["ok"], true); // answered, not run twice
        assert_eq!(gemini_call(&mut ws, "c2", "say", json!({"text": "two"}))["ok"], true);
    });
    let b = gemini_brain(port);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    r.until(|m| m["type"] == "say" && m["data"]["text"] == "two").unwrap();
    assert_eq!(r.seen.iter().filter(|m| m["type"] == "say").count(), 2);
    mock.join().unwrap();
}

/// A Realtime session cannot be resumed: a new one gets a recap in words, and
/// no old call, answer or request. A stop from before holds in it.
#[test]
fn a_new_openai_session_starts_with_a_recap_and_still_stopped() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stopped, on_stop) = std::sync::mpsc::channel::<()>();
    let mock = std::thread::spawn(move || {
        let (mut ws, _, _) = accept(&listener);
        let first = read_json(&mut ws);
        assert!(!first["session"]["instructions"].as_str().unwrap().contains("The connection was lost"));
        take_session(&mut ws);
        send(&mut ws, json!({"type": "input_audio_buffer.speech_started"}));
        send(&mut ws, json!({"type": "conversation.item.input_audio_transcription.completed", "transcript": "open the mail"}));
        send(&mut ws, json!({"type": "response.created", "response": {"id": "r1", "metadata": null}}));
        send(&mut ws, json!({"type": "response.output_item.done", "response_id": "r1", "item": {"type": "function_call",
            "status": "completed", "call_id": "c1", "name": "act", "arguments": "{\"lines\": [\"press enter\", \"wait 5000\"]}"}}));
        on_stop.recv().unwrap();
        send(&mut ws, json!({"type": "error", "error": {"type": "invalid_request_error", "code": "session_expired",
            "message": "Your session hit the maximum duration of 60 minutes."}}));
        let _ = ws.close(None);
        let _ = ws.flush();
        let (ws, _, _) = accept(&listener);
        let mut s = Strict { ws, got: vec![], busy: false, refused: 0 };
        let update = read_json(&mut s.ws);
        let told = update["session"]["instructions"].as_str().unwrap();
        assert!(told.starts_with("You are SkyNet") && told.contains("The user said last: open the mail"), "{told}");
        assert!(told.contains("do not repeat"), "{told}");
        assert_eq!(update["session"]["tools"], first["session"]["tools"]);
        take_session(&mut s.ws);
        s.nothing_asked();
        assert!(!s.got.iter().any(|v| v["item"]["type"] == "function_call_output"), "{:?}", s.got);
        // What it begins by itself is no request of the user.
        s.created("n1", &Value::Null);
        assert_eq!(s.until(|v| v["type"] == "response.cancel")["response_id"], "n1");
        s.call("n1", "n1c", "say", json!({"text": "after the stop"}));
        assert_eq!(s.output("n1c")["ok"], false);
        s.ended("n1", "cancelled");
        s.send(json!({"type": "input_audio_buffer.speech_started"}));
        s.send(json!({"type": "input_audio_buffer.speech_stopped"}));
        s.created("n2", &Value::Null);
        s.call("n2", "n2c", "say", json!({"text": "new"}));
        assert_eq!(s.output("n2c")["ok"], true);
        s.ended("n2", "completed");
        s.until(|v| v["type"] == "response.create");
    });
    let b = brain(&[
        ("OPENAI_API_KEY", "sk-test-realtime-0123456789".into()),
        ("SKYNET_OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
        ("SKYNET_LIVE_PROVIDER", "openai-realtime:x".into()),
    ]);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    r.until(|m| m["type"] == "live.state").unwrap();
    r.frame();
    r.until(|m| m["type"] == "computer.commands").unwrap();
    r.send("computer.input.nack", json!({"scope": "user-input", "cmd_ids": [], "released": []}));
    r.until(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Paused").unwrap();
    stopped.send(()).unwrap();
    let said = r.until(|m| m["type"] == "say").unwrap();
    assert_eq!(said["data"]["text"], "new", "at once: nobody is told of a loss that short");
    mock.join().unwrap();
}

/// One call of the Gemini mock, and the answer to it.
fn gemini_call(ws: &mut WebSocket<TcpStream>, id: &str, name: &str, args: Value) -> Value {
    send(ws, json!({"toolCall": {"functionCalls": [{"id": id, "name": name, "args": args}]}}));
    let r = read_until(ws, &mut vec![], |v| v.get("toolResponse").is_some());
    let r = &r["toolResponse"]["functionResponses"][0];
    assert_eq!(r["id"], id);
    r["response"].clone()
}

/// Two controls of one name: nothing is clicked, and the model hears of both.
/// "Delete", with no element table: the user is asked, by that name. A target
/// from before a scroll is not clicked after it.
#[test]
fn live_clicks_no_guess_no_old_target_and_asks_before_delete() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = std::thread::spawn(move || {
        let (mut ws, _, _) = accept(&listener);
        read_json(&mut ws);
        send(&mut ws, json!({"setupComplete": {}}));
        read_until(&mut ws, &mut vec![], |v| v["realtimeInput"].get("video").is_some());
        send(&mut ws, json!({"serverContent": {"inputTranscription": {"text": "tidy up"}}}));
        let r = gemini_call(&mut ws, "c1", "act", json!({"lines": ["click @\"edit\""]}));
        let why = r["error"].as_str().unwrap();
        assert!(why.contains("@t1 button 'Edit' at 50 20") && why.contains("@t2 button 'Edit' at 50 60"), "{r}");
        let r = gemini_call(&mut ws, "c2", "act", json!({"lines": ["click @\"Delete\""]}));
        assert!(r["error"].as_str().unwrap().contains("not confirmed"), "{r}");
        assert_eq!(r["targets"], json!(["button 'Delete'"]));
        // Near "Next" is what lies there, and the user is asked about that.
        gemini_call(&mut ws, "c2a", "find", json!({"target": "Next"}));
        let r = gemini_call(&mut ws, "c2b", "act", json!({"lines": ["click 50 125"]}));
        assert!(r["error"].as_str().unwrap().contains("not confirmed"), "{r}");
        // What the model writes after a line is not what SkyNet found there.
        let r = gemini_call(&mut ws, "c2f", "act", json!({"lines": ["double @\"Delete\" (button \"Cancel\")"]}));
        assert!(r["error"].as_str().unwrap().contains("not confirmed"), "{r}");
        // Nor is anything clicked through a menu: not its target, nor a point near it.
        let r = gemini_call(&mut ws, "c2c", "find", json!({"target": "Report"}));
        assert_eq!(r["covered_by"], "menuitem 'Rename'", "{r}");
        for (id, line) in [("c2d", "click @\"Report\""), ("c2e", "click 402 28")] {
            let r = gemini_call(&mut ws, id, "act", json!({"lines": [line]}));
            let why = r["error"].as_str().unwrap();
            assert!(why.starts_with("not done: a menu is open over row 'Report': menuitem 'Rename' (@t"), "{line}: {r}");
        }
        let r = gemini_call(&mut ws, "c3", "find", json!({"target": "Next"}));
        let old = r["ref"].as_str().unwrap().to_string();
        let r = gemini_call(&mut ws, "c4", "act", json!({"lines": [format!("scroll @{old} 0 300")]}));
        assert_eq!(r["ok"], true, "{r}");
        let r = gemini_call(&mut ws, "c5", "act", json!({"lines": [format!("click @{old}")]}));
        assert!(r["error"].as_str().unwrap().ends_with("find it again"), "{r}");
        let r = gemini_call(&mut ws, "c6", "act", json!({"lines": ["click @\"Next\""]}));
        assert_eq!(r["ok"], true, "{r}");
    });
    let b = brain(&[
        ("GEMINI_API_KEY", "gm-test-key-0123456789".into()),
        ("SKYNET_GEMINI_BASE_URL", format!("http://127.0.0.1:{port}/v1beta")),
        ("SKYNET_DECIDER", "fake".into()), // it sees no risk in anything
    ]);
    let mut r = Raw::connect_in(&b, json!(["ax.query"]), "background");
    r.tree = json!([
        // The roles the Windows client tells.
        cand("button", "Edit", 10, 10, 80, 20),
        cand("button", "Edit", 10, 50, 80, 20),
        cand("button", "Delete", 10, 90, 80, 20),
        cand("button", "Delete all files", 10, 111, 80, 18),
        cand("row", "Report", 200, 10, 400, 30),
        cand("menuitem", "Rename", 350, 20, 100, 24), // of an open menu
        cand("button", "Next", 10, 130, 80, 20),
    ]);
    r.send("live.start", json!({}));
    r.until(|m| m["type"] == "live.state").unwrap();
    r.frame();
    let ask = r.until(|m| m["type"] == "confirm.request").unwrap();
    assert_eq!(ask["data"]["summary"], "click 50 100 (button \"Delete\")", "{ask}");
    assert!(r.lines().is_empty(), "{:?}", r.lines());
    r.send("confirm.reply", json!({"confirm_id": ask["data"]["confirm_id"], "approved": false}));
    let ask = r.until(|m| m["type"] == "confirm.request").unwrap();
    assert_eq!(ask["data"]["summary"], "click 50 125 (button \"Delete all files\")", "{ask}");
    r.send("confirm.reply", json!({"confirm_id": ask["data"]["confirm_id"], "approved": false}));
    let ask = r.until(|m| m["type"] == "confirm.request").unwrap();
    assert_eq!(ask["data"]["summary"], "double 50 100 (button \"Delete\")", "{ask}");
    r.send("confirm.reply", json!({"confirm_id": ask["data"]["confirm_id"], "approved": false}));
    let lines = r.wait_lines(2);
    assert_eq!(lines, ["scroll 50 140 0 300", "click 50 140"]);
    mock.join().unwrap();
}

/// In Drive the person takes the mouse while the model decides its next step:
/// the client is told to look out for that ("Thinking"), and the next call
/// does nothing.
#[test]
fn a_takeover_between_two_live_steps_refuses_the_next_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stopped, on_stop) = std::sync::mpsc::channel::<()>();
    let mock = std::thread::spawn(move || {
        let (mut ws, _, _) = accept(&listener);
        read_json(&mut ws);
        send(&mut ws, json!({"setupComplete": {}}));
        read_until(&mut ws, &mut vec![], |v| v["realtimeInput"].get("video").is_some());
        send(&mut ws, json!({"serverContent": {"inputTranscription": {"text": "go to the end"}}}));
        let r = gemini_call(&mut ws, "c1", "act", json!({"lines": ["scroll @\"Result one\" 0 300"]}));
        assert_eq!(r["ok"], true, "{r}");
        on_stop.recv_timeout(Duration::from_secs(30)).unwrap();
        let r = gemini_call(&mut ws, "c2", "act", json!({"lines": ["scroll @\"Result one\" 0 300"]}));
        assert!(r["error"].as_str().unwrap().starts_with("stopped by the user"), "{r}");
    });
    let b = brain(&[
        ("GEMINI_API_KEY", "gm-test-key-0123456789".into()),
        ("SKYNET_GEMINI_BASE_URL", format!("http://127.0.0.1:{port}/v1beta")),
        ("SKYNET_DECIDER", "fake".into()),
        ("SKYNET_DRIVE_ALLOWED", "1".into()),
    ]);
    let mut r = Raw::connect_in(&b, json!(["ax.query"]), "drive");
    r.send("live.start", json!({}));
    r.until(|m| m["type"] == "live.state").unwrap();
    r.frame();
    r.until(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Thinking").unwrap();
    r.send("computer.input.nack", json!({"scope": "user-input", "cmd_ids": [], "released": []}));
    r.until(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Paused").unwrap();
    stopped.send(()).unwrap();
    mock.join().unwrap();
    assert_eq!(r.lines().len(), 1, "{:?}", r.lines());
}

// ---------------------------------------------------------------- Live with speech on this computer

const OPENAI_LIVE: &str = "openai-realtime:gpt-realtime-2.1";
const GEMINI_LIVE: &str = "gemini-live:gemini-4-live";
const OPENAI_NEEDS_CONSENT: &str =
    "Local speech blocks OpenAI Realtime until you allow it: Settings > Voice > Allow OpenAI Realtime with local push-to-talk.";
const GEMINI_NEEDS_CONSENT: &str =
    "Local speech blocks Gemini Live until you allow it: Settings > Voice > Allow Gemini Live with local push-to-talk.";

/// A loopback address nothing listens on: a Live start that gets past the
/// checks fails there, and never reaches a real provider.
fn closed_url() -> String {
    // Not one that was free a moment ago, which another test may have by now:
    // no system hands out one this low.
    "http://127.0.0.1:1/v1".into()
}

/// Both keys, push to talk on this computer (the onboarding default), and
/// every base URL at a closed port.
fn local_speech(live: &str, consents: &[&str]) -> Vec<(&'static str, String)> {
    let mut envs: Vec<(&'static str, String)> = vec![
        ("SKYNET_STT", "parakeet:v3".into()),
        ("OPENAI_API_KEY", "sk-test-realtime-0123456789".into()),
        ("GEMINI_API_KEY", "gm-test-key-0123456789".into()),
        ("DASHSCOPE_API_KEY", "ds-test-key-0123456789".into()),
        ("SKYNET_OPENAI_BASE_URL", closed_url()),
        ("SKYNET_GEMINI_BASE_URL", closed_url()),
        ("SKYNET_DASHSCOPE_BASE_URL", closed_url()),
        ("SKYNET_LIVE_PROVIDER", live.into()),
    ];
    for c in consents {
        let name: &'static str = match *c {
            "gemini" => "SKYNET_ALLOW_GEMINI_LIVE",
            _ => "SKYNET_ALLOW_OPENAI_LIVE",
        };
        envs.push((name, "1".into()));
    }
    envs
}

fn start_live(envs: &[(&str, String)]) -> Value {
    let b = brain(envs);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({}));
    r.until(|m| m["type"] == "live.state").unwrap()["data"].clone()
}

#[test]
fn live_consent_with_local_speech_is_per_provider() {
    // Each provider needs its own consent: the other company's never counts.
    for (live, consents, error, provider) in [
        (OPENAI_LIVE, &[][..], OPENAI_NEEDS_CONSENT, "openai"),
        (OPENAI_LIVE, &["gemini"][..], OPENAI_NEEDS_CONSENT, "openai"),
        (GEMINI_LIVE, &[][..], GEMINI_NEEDS_CONSENT, "gemini"),
        (GEMINI_LIVE, &["openai"][..], GEMINI_NEEDS_CONSENT, "gemini"),
        ("realtime:gpt-realtime-2.1", &["gemini"][..], OPENAI_NEEDS_CONSENT, "openai"),
        ("gemini:gemini-4-live", &["openai"][..], GEMINI_NEEDS_CONSENT, "gemini"),
    ] {
        let s = start_live(&local_speech(live, consents));
        assert_eq!(
            s,
            json!({"on": false, "provider": live, "error": error, "code": "live_needs_consent", "detail": provider}),
            "{live} with {consents:?}"
        );
    }
    // A provider with no consent of its own stays off, whatever else is allowed.
    let s = start_live(&local_speech("qwen:qwen3.8-omni-flash-realtime", &["gemini", "openai"]));
    assert_eq!((s["on"].clone(), s["code"].clone(), s["detail"].clone()), (json!(false), json!("live_needs_consent"), json!("qwen")));
    assert!(s["error"].as_str().unwrap().starts_with("Local speech blocks"), "{s}");
    // With its own consent each one gets past the check (and on to the closed port).
    for (live, consent) in [(OPENAI_LIVE, "openai"), (GEMINI_LIVE, "gemini"), ("gemini:gemini-4-live", "gemini")] {
        let s = start_live(&local_speech(live, &[consent]));
        assert_eq!(s["on"], false, "{s}");
        assert!(s.get("code").is_none_or(|c| c != "live_needs_consent"), "{live}: {s}");
        assert!(s["error"].as_str().unwrap().starts_with("ProviderError: "), "{live}: {s}");
    }
}

#[test]
fn openai_live_without_its_key_names_the_variable_and_never_falls_back() {
    let s = start_live(&[
        ("GEMINI_API_KEY", "gm-test-key-0123456789".into()),
        ("SKYNET_GEMINI_BASE_URL", closed_url()),
        ("SKYNET_LIVE_PROVIDER", OPENAI_LIVE.into()),
    ]);
    assert_eq!(
        s,
        json!({"on": false, "provider": OPENAI_LIVE, "error": "ProviderError: no OpenAI API key (set OPENAI_API_KEY)",
               "code": "missing_key", "detail": "OPENAI_API_KEY"})
    );
    // And Gemini's, the same way.
    let s = start_live(&[("OPENAI_API_KEY", "sk-test-realtime-0123456789".into()), ("SKYNET_LIVE_PROVIDER", GEMINI_LIVE.into())]);
    assert_eq!(
        s,
        json!({"on": false, "provider": GEMINI_LIVE, "error": "ProviderError: no Gemini API key (set GEMINI_API_KEY)",
               "code": "missing_key", "detail": "GEMINI_API_KEY"})
    );
}

#[test]
fn openai_live_with_its_consent_hears_sees_speaks_and_gates_its_lines() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (heard, all_heard) = std::sync::mpsc::channel::<()>();
    let mock: JoinHandle<(Vec<Value>, Value)> = std::thread::spawn(move || {
        let mut got = vec![];
        let (mut ws, uri, headers) = accept(&listener);
        assert_eq!(uri, "/v1/realtime?model=gpt-realtime-2.1");
        assert_eq!(header(&headers, "authorization").as_deref(), Some("Bearer sk-test-realtime-0123456789"));
        assert_eq!(header(&headers, "openai-beta"), None, "the GA interface");
        let update = read_json(&mut ws);
        let s = &update["session"];
        // Speak replies on: audio out (with its transcript), PCM16 24 kHz.
        assert_eq!(s["output_modalities"], json!(["audio"]));
        assert_eq!(s["audio"]["output"]["format"], json!({"type": "audio/pcm", "rate": 24000}));
        assert_eq!(s["audio"]["input"]["format"], json!({"type": "audio/pcm", "rate": 24000}));
        take_session(&mut ws);
        // The screen and the mic come in.
        let is_image = |v: &Value| {
            v["type"] == "conversation.item.create"
                && v["item"]["content"].as_array().is_some_and(|c| c.iter().any(|p| p["type"] == "input_image"))
        };
        if !got.iter().any(is_image) {
            read_until(&mut ws, &mut got, is_image);
        }
        if !got.iter().any(|v| v["type"] == "input_audio_buffer.append") {
            read_until(&mut ws, &mut got, |v| v["type"] == "input_audio_buffer.append");
        }
        // The voice: two chunks of PCM16, and its transcript.
        send(&mut ws, json!({"type": "response.output_audio.delta", "response_id": "r1", "item_id": "i1",
            "output_index": 0, "content_index": 0, "delta": "AAAAAAAAAAA="}));
        send(&mut ws, json!({"type": "response.output_audio.delta", "response_id": "r1", "item_id": "i1",
            "output_index": 0, "content_index": 0, "delta": "AQIDBA=="}));
        send(&mut ws, json!({"type": "response.output_audio_transcript.delta", "delta": "On it"}));
        send(&mut ws, json!({"type": "response.output_audio.done"}));
        // act: a line the gate allows, then one it blocks.
        send(&mut ws, json!({"type": "response.output_item.done", "item": {"type": "function_call", "status": "completed",
            "call_id": "c1", "name": "act", "arguments": "{\"lines\": [\"press enter\", \"type \\\"sudo ls\\\"\"]}"}}));
        let out = read_until(&mut ws, &mut got, |v| v["item"]["type"] == "function_call_output");
        send(&mut ws, json!({"type": "response.done", "response": {"status": "completed"}}));
        // Closed only once the brain has read that: this socket still holds
        // messages nobody reads, so its close is a reset, and Windows then
        // drops what the brain has not read yet.
        let _ = all_heard.recv();
        refuse(&mut ws);
        (got, out)
    });
    let mut envs = local_speech(OPENAI_LIVE, &["openai"]);
    envs.retain(|(k, _)| *k != "SKYNET_OPENAI_BASE_URL");
    envs.push(("SKYNET_OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")));
    let b = brain(&envs);
    let mut r = Raw::connect(&b, json!([]));
    r.send("live.start", json!({"speak": true}));
    let on = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(on["data"], json!({"on": true, "provider": OPENAI_LIVE, "fps": 0.5, "audio_rate": 24000}));
    r.frame();
    r.talk(0.3, true);
    let said = r.until(|m| m["type"] == "live.transcript" && m["data"]["final"] == true).unwrap();
    assert_eq!(said["data"], json!({"role": "agent", "text": "On it", "final": true}));
    heard.send(()).unwrap();
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    assert!(off["data"]["error"].as_str().unwrap().starts_with("live session closed: OpenAI Realtime closed the connection"), "{off}");
    let (_, out) = mock.join().unwrap();
    // The voice reached the client as it came, at the rate live.state told.
    assert_eq!(r.voice, vec![vec![0u8; 8], vec![1, 2, 3, 4]]);
    // The model's lines went through the safety gate like any other.
    let lines = r.lines();
    assert!(lines.iter().any(|l| l.starts_with("press enter")), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("sudo")), "{lines:?}");
    let checked: Vec<&Value> = r
        .seen
        .iter()
        .filter(|m| m["type"] == "computer.safety.finished" && m["data"].get("outcome").is_some())
        .map(|m| &m["data"])
        .collect();
    assert_eq!(checked.len(), 2, "one check per line: {checked:?}");
    assert!(checked.iter().any(|d| d["outcome"] != "block"), "{checked:?}");
    assert!(checked.iter().any(|d| d["outcome"] == "block" && d["reason"] == "dangerous shell text"), "{checked:?}");
    let result: Value = serde_json::from_str(out["item"]["output"].as_str().unwrap()).unwrap();
    assert_eq!(result["ok"], false, "{result}");
}
