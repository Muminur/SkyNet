//! Drawings and `copy` end to end over the wire: what a client that offers
//! `draw` gets in Dry-run, Background, Drive and Guide, what a client
//! without it gets, element drawings (`box #N`), aliases, `clear`,
//! `answer`, the draw budget, `draw.event` feedback, and the picture `copy`
//! cuts from the frame. The model is a local mock (`ollama:`); every brain
//! frame is checked against the protocol types; every URL is loopback.

mod common;

use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{Reply, serve, sse};
use serde_json::{Value, json};
use skynet_brain::planner::CLIPBOARD_NOTICE;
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

fn home() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("skynet-draw-{}-{t}-{n}", std::process::id()));
    std::fs::create_dir_all(d.join(".skynet")).unwrap();
    d
}

/// A brain planning with the mock model at `base`; the fake decider says
/// every step is done.
fn brain(base: &str) -> Brain {
    let home = home();
    let mut child = Command::new(env!("CARGO_BIN_EXE_skynet-brain"))
        .args(["--port", "0", "--print-port", "--provider", "ollama:test", "--decider", "fake"])
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env_remove("SKYNET_DATA_DIR")
        .env("SKYNET_OLLAMA_BASE_URL", format!("{base}/v1"))
        .env("SKYNET_FAKE_ANSWERS", r#"{"step_done": 0.9}"#)
        .env("SKYNET_DRIVE_ALLOWED", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain { child, port, home }
}

fn chat(text: &str) -> Reply {
    sse(&[json!({"choices": [{"delta": {"content": text}}]})], true)
}

struct Raw {
    ws: WebSocket<TcpStream>,
    seq: u32,
    /// Every brain event so far, in order.
    seen: Vec<Value>,
    /// Before acknowledging a line starting with this, send this draw.event.
    event_on: Option<(&'static str, Value)>,
}

impl Raw {
    fn connect(b: &Brain) -> Raw {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let url = format!("ws://127.0.0.1:{}/v1/session", b.port);
        let ws = tungstenite::client::client(url, stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        Raw {
            ws,
            seq: 0,
            seen: vec![],
            event_on: None,
        }
    }

    fn send(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
        self.ws.send(Message::text(env.to_string())).unwrap();
    }

    /// A session bound to the app "Shop", with `caps`.
    fn create(&mut self, mode: &str, caps: &[&str]) {
        let mut caps: Vec<&str> = caps.to_vec();
        caps.extend(["ax.query", "ax.elements"]);
        self.send(
            "session.create",
            json!({"client": "test/0.1", "modes": ["dry-run", mode], "mode": mode, "target_app": "Shop",
                   "capture": "app", "capabilities": caps, "drive_consent": mode == "drive",
                   "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]}),
        );
        self.run(|m| m["type"] == "session.created").expect("session.created");
    }

    /// One frame (the client fixture JPEG) and its element table.
    fn frame(&mut self) {
        self.seq += 1;
        let mut bin = vec![1u8];
        bin.extend((self.seq as f64 * 0.1).to_be_bytes());
        bin.extend(self.seq.to_be_bytes());
        bin.extend(include_bytes!("../../../core/fixtures/frame.jpg"));
        self.ws.send(Message::binary(bin)).unwrap();
        self.send("media.frame.meta", json!({"seq": self.seq, "width": 1280, "height": 800, "display": 1, "scale": 1.0}));
        self.send(
            "ax.elements",
            json!({"table": "t1", "frame_seq": self.seq, "frame": [1280, 800], "elements": [
                {"n": 1, "role": "AXSearchField", "title": "Search", "x": 10, "y": 10, "w": 200, "h": 30},
                {"n": 2, "role": "AXButton", "title": "Go", "x": 220, "y": 10, "w": 40, "h": 30}]}),
        );
    }

    /// Answer like a client that draws until `until` holds for an event (or
    /// twenty seconds pass): every line is acknowledged, drawings `via
    /// overlay`; a confirmation is never expected.
    fn run(&mut self, until: impl Fn(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            let text = match self.ws.read() {
                Ok(Message::Text(t)) => t.as_str().to_string(),
                Ok(_) => continue,
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                {
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            skynet_client_core::protocol::BrainEvent::parse(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
            let msg: Value = serde_json::from_str(&text).unwrap();
            self.seen.push(msg.clone());
            match msg["type"].as_str().unwrap() {
                "computer.commands" => {
                    let cmds = msg["data"]["cmds"].as_array().unwrap().clone();
                    if let Some((prefix, ev)) = self.event_on.clone()
                        && cmds.iter().any(|c| c["line"].as_str().unwrap().starts_with(prefix))
                    {
                        self.send("draw.event", ev);
                    }
                    let results: Vec<Value> = cmds
                        .iter()
                        .map(|c| json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0, "observed": {"via": "overlay"}}))
                        .collect();
                    self.send("computer.command.results", json!({"results": results}));
                }
                "confirm.request" => panic!("a drawing or copy never asks: {msg}"),
                _ => {}
            }
            if until(&msg) {
                return Some(msg);
            }
        }
        None
    }

    fn cmds(&self) -> Vec<Value> {
        self.seen
            .iter()
            .filter(|m| m["type"] == "computer.commands")
            .flat_map(|m| m["data"]["cmds"].as_array().unwrap().clone())
            .collect()
    }

    fn lines(&self) -> Vec<String> {
        self.cmds().iter().map(|c| c["line"].as_str().unwrap().to_string()).collect()
    }

    fn said(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter(|m| m["type"] == "say")
            .map(|m| m["data"]["text"].as_str().unwrap().to_string())
            .collect()
    }
}

fn ended(m: &Value) -> bool {
    m["type"] == "task.updated" && (m["data"]["state"] == "done" || m["data"]["state"] == "stopped")
}

/// Run one request on a fresh session; the mock's requests and the client.
fn task(mode: &str, caps: &[&str], replies: &[&str], request: &str) -> (Raw, Vec<common::Recorded>, Value) {
    let m = serve(replies.iter().map(|r| chat(r)).collect());
    let b = brain(&m.base);
    let mut raw = Raw::connect(&b);
    raw.create(mode, caps);
    raw.frame();
    raw.send("input.text.append", json!({"text": request}));
    let end = raw.run(ended).expect("the task ended");
    let reqs = m.requests.lock().unwrap().clone();
    (raw, reqs, end)
}

fn system(r: &common::Recorded) -> String {
    r.json()["messages"][0]["content"].as_str().unwrap().to_string()
}

fn context(r: &common::Recorded) -> String {
    r.json()["messages"][1]["content"][1]["text"].as_str().unwrap().to_string()
}

const SHOW: &str = "circle 640 315 24 \"Send\"\nrect 100 100 200 50\nbox #2 \"Go\"\narrow #2 \"here\"\n\
                    answer \"The Go button is at the top.\"\nclear\ndone \"shown\"\n";

#[test]
fn a_client_that_draws_gets_every_drawing_in_every_mode() {
    for mode in ["dry-run", "background", "drive"] {
        let (raw, reqs, end) = task(mode, &["draw"], &[SHOW], "show me where Go is");
        assert_eq!(end["data"]["state"], "done", "{mode}: {:?}", raw.seen);
        assert_eq!(
            raw.lines(),
            [
                "circle 640 315 24 \"Send\"",
                "box 100 100 200 50", // `rect` is box
                "box #2 \"Go\"",
                "arrow #2 \"here\"",
                "answer \"The Go button is at the top.\"",
                "clear",
                "done \"shown\"",
            ],
            "{mode}"
        );
        let cmds = raw.cmds();
        // An element drawing names its element in this turn's table; the
        // client draws on the element's frame.
        assert_eq!(cmds[2]["element"], json!({"table": "t1", "n": 2}), "{mode}");
        assert_eq!((cmds[2]["target"]["x"].clone(), cmds[2]["target"]["y"].clone()), (json!(240), json!(25)));
        assert!(cmds.iter().all(|c| c["mode"] == mode && c.get("image").is_none()));
        // A drawing is no action: no preview of where it would act.
        assert!(
            !raw.seen.iter().any(|m| m["type"] == "computer.safety.started" && m["data"].get("target").is_some()),
            "{mode}"
        );
        // The prompt teaches the drawing lines to a client that draws.
        assert!(system(&reqs[0]).contains("Marking up the user's screen"), "{mode}");
        assert_eq!(reqs.len(), 1, "{mode}: one turn");
    }
}

#[test]
fn a_client_without_draw_gets_only_the_v1_ink() {
    let first = "circle 640 315 24 \"Send\"\ncircle 640 315 24\nbox 100 100 200 50\nhighlight #2\nclear\n";
    let (raw, reqs, end) = task("dry-run", &[], &[first, "done \"shown\"\n"], "show me where Go is");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(raw.lines(), ["circle 640 315 24", "clear", "done \"shown\""]);
    assert!(!system(&reqs[0]).contains("Marking up the user's screen"));
    let ctx = context(&reqs[1]);
    let why = "not drawn: this client cannot draw that; use say, point, or plain circle, arrow and highlight lines \
               without labels, ids or options";
    for line in ["circle 640 315 24 \"Send\"", "box 100 100 200 50", "highlight #2"] {
        assert!(ctx.contains(&format!("{line} {why}")), "{line}: {ctx}");
    }
    assert!(ctx.contains("circle 640 315 24 (ok, simulated)"), "{ctx}");
}

#[test]
fn guide_points_and_draws_and_never_acts() {
    let reply = "click 240 25\nstep 1 #2 \"Go\"\nanswer \"Click Go at the top.\"\n";
    let (raw, reqs, end) = task("guide", &["draw"], &[reply], "how do I search?");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(raw.lines(), ["step 1 #2 \"Go\"", "answer \"Click Go at the top.\""]);
    assert_eq!(reqs.len(), 1, "a turn that showed something ends the run");
    assert!(system(&reqs[0]).contains("Guide mode"));
}

#[test]
fn the_draw_budget_limits_one_turn() {
    let mut first = String::from("answer \"one\"\nanswer \"two\"\nanswer \"three\"\n");
    for i in 0..11 {
        first.push_str(&format!("circle {} 400 10\n", 100 + i * 20));
    }
    let (raw, reqs, end) = task("dry-run", &["draw"], &[&first, "done \"ok\"\n"], "mark the buttons");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    let lines = raw.lines();
    assert_eq!(lines.len(), 2 + 10 + 1, "{lines:?}");
    let ctx = context(&reqs[1]);
    assert!(ctx.contains("answer \"three\" not drawn: at most 2 answer cards per turn"), "{ctx}");
    let too_many = "circle 300 400 10 not drawn: too many drawings this turn (at most 12); clear or erase first";
    assert!(ctx.contains(too_many), "{ctx}");
}

#[test]
fn draw_events_reach_the_planner() {
    let m = serve(vec![chat("box 100 100 200 50 @a keep\nclear\n"), chat("done \"ok\"\n")]);
    let b = brain(&m.base);
    let mut raw = Raw::connect(&b);
    raw.create("dry-run", &["draw"]);
    raw.frame();
    // Between tasks: the next task's hints.
    raw.send("draw.event", json!({"kind": "dismissed", "ids": ["a"]}));
    raw.send("draw.event", json!({"kind": "dismissed", "ids": ["bad id"]}));
    assert_eq!(raw.run(|m| m["type"] == "error").unwrap()["data"]["code"], "bad_event");
    // While it plans (the user pressed Esc as `clear` ran): the next turn's feedback.
    raw.event_on = Some(("clear", json!({"kind": "cleared", "by": "user"})));
    raw.send("input.text.append", json!({"text": "mark the box"}));
    let end = raw.run(ended).unwrap();
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    assert!(context(&reqs[0]).contains("The user dismissed @a. Do not draw it again unless asked."));
    let second = context(&reqs[1]);
    assert!(second.contains("The user cleared your drawings. Do not draw them again unless asked."), "{second}");
}

#[test]
fn copy_cuts_the_region_from_the_frame_and_says_so_once() {
    let script = "copy 100 100 64 48\ncopy 1270 790 40 40\ndone \"copied\"\n";
    let (raw, _, end) = task("background", &["draw"], &[script], "copy the logo");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    let cmds = raw.cmds();
    assert_eq!(raw.lines()[..2], ["copy 100 100 64 48", "copy 1270 790 40 40"]);
    for (c, size) in cmds.iter().zip([(64, 48), (10, 10)]) {
        let image = &c["image"];
        assert_eq!((image["width"].clone(), image["height"].clone()), (json!(size.0), json!(size.1)), "{c}");
        let png = skynet_brain::live_backends::b64decode(image["png"].as_str().unwrap()).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
    assert_eq!(raw.said().iter().filter(|s| *s == CLIPBOARD_NOTICE).count(), 1, "{:?}", raw.said());

    // Dry-run: the picture goes out, nothing replaced the clipboard.
    let (raw, _, end) = task("dry-run", &[], &["copy 100 100 64 48\ndone \"copied\"\n"], "copy the logo");
    assert_eq!(end["data"]["state"], "done");
    assert!(raw.cmds()[0]["image"]["png"].is_string());
    assert!(!raw.said().iter().any(|s| s == CLIPBOARD_NOTICE));

    // Guide never copies.
    let (raw, _, _) = task("guide", &["draw"], &["copy 100 100 64 48\nsay \"It is the logo.\"\n"], "copy the logo");
    assert!(!raw.lines().iter().any(|l| l.starts_with("copy")), "{:?}", raw.lines());
}
