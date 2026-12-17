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
}

impl Raw {
    fn connect(b: &Brain, capabilities: Value) -> Raw {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let ws = tungstenite::client::client(format!("ws://127.0.0.1:{}/v1/session", b.port), stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let mut r = Raw { ws, seq: 0, seen: vec![], binary: 0 };
        r.send("session.create", json!({"client": "test/0.1", "modes": ["dry-run"], "mode": "dry-run",
            "capabilities": capabilities,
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
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            match self.ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    check_schema(t.as_str(), &v);
                    self.seen.push(v.clone());
                    if v["type"] == "ax.query" {
                        let id = v["data"]["query_id"].clone();
                        self.send("ax.result", json!({"query_id": id, "elements": ax_tree()}));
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
                Ok(Message::Binary(_)) => self.binary += 1,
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
    assert_eq!(s["data"]["error"], "Voice stays on this Mac is on: Live mode would stream your voice to its model");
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

#[test]
fn gemini_live_setup_tools_resumption_and_a_repeated_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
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
        // Video and audio came in through realtimeInput.
        if !got.iter().any(|v| v["realtimeInput"].get("audio").is_some()) {
            read_until(&mut ws, &mut got, |v| v["realtimeInput"].get("audio").is_some());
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
        std::thread::sleep(Duration::from_millis(300));
        drop(listener); // no third socket: the drop below ends the session
        let _ = ws2.close(None);
        let _ = ws2.flush();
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
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(off["data"], json!({"on": false, "provider": "gemini-live:gemini-4-live", "error": "live session closed"}));
    let says = r.seen.iter().filter(|m| m["type"] == "say").count();
    assert_eq!(says, 1, "the repeated call did not run again");
    assert!(r.seen.iter().any(|m| m["type"] == "live.transcript" && m["data"] == json!({"role": "agent", "text": "Done", "final": true})));
    let got = mock.join().unwrap();
    assert!(got.iter().any(|v| v["realtimeInput"]["video"]["mimeType"] == "image/jpeg"), "a frame went in");
    assert!(got.iter().any(|v| v["realtimeInput"]["audio"]["mimeType"] == "audio/pcm;rate=16000"), "16 kHz audio");
}

#[test]
fn openai_realtime_session_update_function_calls_and_transcripts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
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
        // A frame as an input_image item.
        let img = read_until(&mut ws, &mut got, |v| v["type"] == "conversation.item.create");
        assert_eq!(img["item"]["id"], "img_000001");
        assert!(img["item"]["content"][0]["image_url"].as_str().unwrap().starts_with("data:image/jpeg;base64,/9j/"));
        // An interrupted call is ignored; a completed one runs.
        send(&mut ws, json!({"type": "response.output_item.done", "item": {"type": "function_call", "status": "incomplete",
            "call_id": "c8", "name": "say", "arguments": "{\"text\": \"no\"}"}}));
        send(&mut ws, json!({"type": "response.output_item.done", "item": {"type": "function_call", "status": "completed",
            "call_id": "c9", "name": "say", "arguments": "{\"text\": \"yo\"}"}}));
        let out = read_until(&mut ws, &mut got, |v| v["item"]["type"] == "function_call_output");
        assert_eq!(out["item"]["call_id"], "c9");
        assert_eq!(out["item"]["output"], "{\"ok\": true}");
        read_until(&mut ws, &mut got, |v| v["type"] == "response.create");
        send(&mut ws, json!({"type": "conversation.item.input_audio_transcription.completed", "transcript": "say yo"}));
        send(&mut ws, json!({"type": "response.output_text.delta", "delta": "Hel"}));
        send(&mut ws, json!({"type": "response.output_text.delta", "delta": "lo"}));
        send(&mut ws, json!({"type": "response.done", "response": {"status": "completed", "usage": {"input_tokens": 5, "output_tokens": 2}}}));
        std::thread::sleep(Duration::from_millis(300));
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
    let off = r.until(|m| m["type"] == "live.state").unwrap();
    assert_eq!(off["data"]["error"], "live session closed");
    assert_eq!(r.seen.iter().filter(|m| m["type"] == "say").count(), 1, "the incomplete call never ran");
    assert!(r.seen.iter().any(|m| m["type"] == "live.transcript" && m["data"] == json!({"role": "user", "text": "say yo", "final": true})));
    mock.join().unwrap();
}
