//! Push to talk over the wire: PCM16 24 kHz media frames, input.audio.end,
//! transcription (the scripted `fake:` STT, and `whisper-local` against a
//! loopback mock that checks the request), stop words, silence, the
//! 120-second cap. Loopback only.

mod common;

use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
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
    let home = std::env::temp_dir().join(format!("skynet-voice-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port"]).env("USERPROFILE", &home).env("HOME", &home);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    Brain { port: line.trim().strip_prefix("PORT ").unwrap().to_string(), child, home }
}

struct Raw {
    ws: WebSocket<TcpStream>,
    seq: u32,
}

impl Raw {
    fn connect(b: &Brain) -> Raw {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
        // A generous timeout for the handshake; short reads once connected.
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let ws = tungstenite::client::client(format!("ws://127.0.0.1:{}/v1/session", b.port), stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let mut r = Raw { ws, seq: 0 };
        r.send("session.create", json!({"client": "test/0.1", "modes": ["dry-run"], "mode": "dry-run",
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

    /// Talk: `seconds` of PCM16 24 kHz, loud (speech) or silent, in 100 ms chunks.
    fn talk(&mut self, seconds: f64, loud: bool) {
        let n = (seconds * 24000.0) as usize;
        let pcm: Vec<u8> = (0..n)
            .flat_map(|i| {
                let v = if loud { ((i as f64 * 0.06).sin() * 9000.0) as i16 } else { 0 };
                v.to_le_bytes()
            })
            .collect();
        for c in pcm.chunks(4800) {
            self.media(2, c);
        }
    }

    fn until(&mut self, f: impl Fn(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            match self.ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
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
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => panic!("{e}"),
            }
        }
        None
    }
}

fn error_code(m: &Value) -> Option<String> {
    (m["type"] == "error").then(|| m["data"]["code"].as_str().unwrap_or_default().to_string())
}

#[test]
fn spoken_requests_start_tasks_and_spoken_stops_stop() {
    let b = brain(&[("SKYNET_STT", "fake:show me a dry run".into())]);
    let mut r = Raw::connect(&b);
    r.frame();
    r.send("input.audio.end", json!({}));
    assert_eq!(r.until(|m| m["type"] == "error").and_then(|m| error_code(&m)).as_deref(), Some("audio_empty"));
    r.talk(0.5, false);
    r.send("input.audio.end", json!({}));
    let e = r.until(|m| m["type"] == "error").unwrap();
    assert_eq!(e["data"]["message"], "No speech heard", "silence is never transcribed");
    r.talk(2.0, true);
    r.send("input.audio.end", json!({}));
    let t = r.until(|m| m["type"] == "task.updated").unwrap();
    assert_eq!(t["data"]["title"], "show me a dry run");
    assert_eq!(t["data"]["origin"], "user");
    let done = r.until(|m| m["type"] == "task.updated" && m["data"]["state"] == "done");
    assert!(done.is_some());

    let b = brain(&[("SKYNET_STT", "fake:stop".into())]);
    let mut r = Raw::connect(&b);
    r.frame();
    r.talk(1.0, true);
    r.send("input.audio.end", json!({}));
    let paused = r.until(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Paused");
    assert!(paused.is_some(), "a spoken stop stops, it starts nothing");
    r.talk(1.0, true);
    r.send("input.audio.end", json!({}));
    let paused = r.until(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Paused");
    assert!(paused.is_some(), "said again: answered again, so the client stops sending its screen");
}

#[test]
fn a_push_to_talk_past_two_minutes_is_dropped_whole() {
    let b = brain(&[("SKYNET_STT", "fake:show me a dry run".into())]);
    let mut r = Raw::connect(&b);
    r.talk(121.0, true);
    r.send("input.audio.end", json!({}));
    let e = r.until(|m| m["type"] == "error").unwrap();
    assert_eq!(e["data"]["code"], "audio");
    assert!(e["data"]["message"].as_str().unwrap().starts_with("That push to talk ran past 120 s"));
    r.media(2, &[1, 2, 3]);
    assert_eq!(r.until(|m| m["type"] == "error").and_then(|m| error_code(&m)).as_deref(), Some("bad_event"), "odd PCM16");
}

#[test]
fn whisper_local_gets_16_khz_wav_and_no_key() {
    let m = common::serve(vec![common::Reply {
        status: 200,
        content_type: "application/json",
        body: r#"{"text": " show me a dry run "}"#.into(),
        chunk: 4096,
    }]);
    let b = brain(&[
        ("SKYNET_STT", "whisper-local".into()),
        ("SKYNET_STT_LANGUAGE", "es-MX".into()),
        ("SKYNET_WHISPER_LOCAL_BASE_URL", format!("{}/v1", m.base)),
        ("OPENAI_API_KEY", "sk-should-never-be-sent-0123456789".into()),
    ]);
    let mut r = Raw::connect(&b);
    r.frame();
    r.talk(1.0, true);
    r.send("input.audio.end", json!({}));
    let t = r.until(|m| m["type"] == "task.updated").unwrap();
    assert_eq!(t["data"]["title"], "show me a dry run");
    let req = m.requests.lock().unwrap()[0].clone();
    assert_eq!(req.path, "/v1/audio/transcriptions");
    assert!(req.header("authorization").is_none(), "no key goes to a local server");
    assert!(req.body.contains("name=\"model\"\r\n\r\nwhisper-1"));
    assert!(req.body.contains("name=\"language\"\r\n\r\nes"));
    assert!(req.body.contains("name=\"response_format\"\r\n\r\njson"));
    // 16 kHz mono WAV: the rate field of the header.
    let at = req.raw.windows(4).position(|w| w == b"RIFF").unwrap();
    let rate_bytes = &req.raw[at + 24..at + 28];
    assert_eq!(u32::from_le_bytes(rate_bytes.try_into().unwrap()), 16000);
}

fn gemini(body: Value) -> common::Reply {
    common::Reply { status: 200, content_type: "application/json", body: body.to_string(), chunk: 4096 }
}

/// Gemini's answer to a push to talk: the first thing the client is told, and
/// what was sent.
fn ask_gemini(reply: Value) -> (Value, Value) {
    let m = common::serve(vec![gemini(reply)]);
    let b = brain(&[
        ("SKYNET_STT", "gemini:gemini-3.5-flash-lite".into()),
        ("SKYNET_GEMINI_BASE_URL", m.base.clone()),
        ("GEMINI_API_KEY", "test-key".into()),
    ]);
    let mut r = Raw::connect(&b);
    r.frame();
    r.talk(2.0, true);
    r.send("input.audio.end", json!({}));
    let first = r.until(|m| m["type"] == "task.updated" || m["type"] == "error").expect("an answer");
    let sent = m.requests.lock().unwrap()[0].json();
    (first, sent)
}

/// Gemini stops at its token limit, or at a filter, with what it had until
/// then: a part of the request, which must not run as if it were all of it.
#[test]
fn a_transcript_gemini_cut_short_starts_nothing() {
    let said = json!({"content": {"parts": [{"text": "show me a dry run"}]}});
    // Google: without a reason "the model has not stopped generating tokens".
    for finish in ["STOP", "MAX_TOKENS", "SAFETY", "RECITATION", "FINISH_REASON_UNSPECIFIED", "", "none given"] {
        let mut cand = said.clone();
        if finish != "none given" {
            cand["finishReason"] = json!(finish);
        }
        let (first, sent) = ask_gemini(json!({"candidates": [cand]}));
        if finish == "STOP" {
            assert_eq!(first["data"]["title"], "show me a dry run");
        } else {
            assert_eq!((&first["type"], &first["data"]["code"]), (&json!("error"), &json!("audio")), "{finish}: {first}");
            assert_eq!(
                first["data"]["message"],
                "Only part of your speech was understood, so nothing was started. Say it in shorter parts, or type it."
            );
        }
        let cap = sent["generationConfig"]["maxOutputTokens"].as_u64().unwrap();
        assert!(cap >= 4096, "room for two minutes of speech: {cap}");
    }
}

#[test]
fn a_gemini_reply_without_a_transcript_is_an_error_not_silence() {
    for reply in [json!({}), json!({"candidates": []}), json!({"promptFeedback": {"blockReason": "SAFETY"}})] {
        let (first, _) = ask_gemini(reply.clone());
        assert_eq!(first["type"], "error", "{reply}: {first}");
        assert_eq!(
            first["data"]["message"],
            "The speech service gave no transcript for that recording, so nothing was started. Try again, or type it."
        );
    }
}

#[test]
fn a_whisper_server_off_loopback_is_refused() {
    let b = brain(&[
        ("SKYNET_STT", "whisper-local".into()),
        ("SKYNET_WHISPER_LOCAL_BASE_URL", "http://localhost:8178/v1".into()),
    ]);
    let mut r = Raw::connect(&b);
    r.talk(1.0, true);
    r.send("input.audio.end", json!({}));
    let e = r.until(|m| m["type"] == "error").unwrap();
    assert_eq!(e["data"]["code"], "audio");
    assert_eq!(e["data"]["message"], "Transcription failed. Try typing.");
}
