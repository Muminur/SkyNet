//! Phase B3 behaviour end to end over the wire: saved routines replayed
//! through the gate, the acting lock, memory and task history in the
//! prompt, per-app notes, and the OpenAI Decisions request. The model is a
//! local mock (`ollama:`) or the scripted fake; every URL is loopback.

mod common;

use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{Reply, serve, sse};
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

fn home() -> PathBuf {
    // A counter, not the clock: parallel tests can read the same instant.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("skynet-b3-{}-{t}-{n}", std::process::id()));
    std::fs::create_dir_all(d.join(".skynet")).unwrap();
    d
}

fn brain(args: &[&str], envs: &[(&str, String)], home: PathBuf) -> Brain {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port"]).args(args);
    cmd.env("USERPROFILE", &home).env("HOME", &home).env_remove("SKYNET_DATA_DIR");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain { child, port, home }
}

struct Raw {
    ws: WebSocket<TcpStream>,
    seq: u32,
    /// Every brain event so far, in order.
    seen: Vec<Value>,
    /// Send a different frame while a line that starts so runs.
    change_on: Option<&'static str>,
    /// Send this picture while a `wait` line runs, which then lasts long
    /// enough for the frame the turn was planned on to be an old one.
    picture_on_wait: Option<Vec<u8>>,
}

impl Raw {
    fn connect(b: &Brain) -> Raw {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
        // A generous timeout for the handshake; short reads once connected.
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let url = format!("ws://127.0.0.1:{}/v1/session", b.port);
        let ws = tungstenite::client::client(url, stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        Raw {
            ws,
            seq: 0,
            seen: vec![],
            change_on: None,
            picture_on_wait: None,
        }
    }

    fn send(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
        self.ws.send(Message::text(env.to_string())).unwrap();
    }

    /// One frame (the client fixture JPEG) and, for a bound target, its element table.
    fn frame(&mut self, table: Option<&Value>) {
        self.seq += 1;
        let jpeg = include_bytes!("../../../core/fixtures/frame.jpg");
        let mut bin = vec![1u8];
        bin.extend((self.seq as f64 * 0.1).to_be_bytes());
        bin.extend(self.seq.to_be_bytes());
        bin.extend(jpeg);
        self.ws.send(Message::binary(bin)).unwrap();
        self.send("media.frame.meta", json!({"seq": self.seq, "width": 1280, "height": 800, "display": 1, "scale": 1.0}));
        if let Some(t) = table {
            let mut t = t.clone();
            t["frame_seq"] = json!(self.seq);
            self.send("ax.elements", t);
        }
    }

    /// Answer the brain like an approving client until `until` holds for
    /// an event (or ten seconds pass). Commands get `ok` replies.
    fn run(&mut self, until: impl Fn(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs(10);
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
                    let line = msg["data"]["cmds"][0]["line"].as_str().unwrap_or_default().to_string();
                    if self.change_on.is_some_and(|start| line.starts_with(start)) {
                        // The screen changes on its own while the client runs the line.
                        self.changed_frame();
                        std::thread::sleep(Duration::from_millis(700));
                    }
                    if line.starts_with("wait")
                        && let Some(jpeg) = self.picture_on_wait.clone()
                    {
                        std::thread::sleep(Duration::from_millis(1700));
                        self.picture(&jpeg, json!([100, 100, 8, 8]));
                    }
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
                _ => {}
            }
            if until(&msg) {
                return Some(msg);
            }
        }
        None
    }

    /// A frame with other pixels (the fixture plus trailing bytes) and a big changed area.
    fn changed_frame(&mut self) {
        self.seq += 1;
        let mut jpeg = include_bytes!("../../../core/fixtures/frame.jpg").to_vec();
        jpeg.extend(b"changed");
        let mut bin = vec![1u8];
        bin.extend((self.seq as f64 * 0.1).to_be_bytes());
        bin.extend(self.seq.to_be_bytes());
        bin.extend(jpeg);
        self.ws.send(Message::binary(bin)).unwrap();
        self.send(
            "media.frame.meta",
            json!({"seq": self.seq, "width": 1280, "height": 800, "display": 1, "scale": 1.0,
                   "changed_rect": [100, 100, 800, 500]}),
        );
    }

    /// A frame of `jpeg`, 1280 x 800, with what the client says changed.
    fn picture(&mut self, jpeg: &[u8], changed_rect: Value) {
        self.seq += 1;
        let mut bin = vec![1u8];
        bin.extend((self.seq as f64 * 0.1).to_be_bytes());
        bin.extend(self.seq.to_be_bytes());
        bin.extend(jpeg);
        self.ws.send(Message::binary(bin)).unwrap();
        self.send(
            "media.frame.meta",
            json!({"seq": self.seq, "width": 1280, "height": 800, "display": 1, "scale": 1.0, "changed_rect": changed_rect}),
        );
    }

    fn lines(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter(|m| m["type"] == "computer.commands")
            .flat_map(|m| m["data"]["cmds"].as_array().unwrap().iter().map(|c| c["line"].as_str().unwrap().to_string()))
            .collect()
    }
}

fn ended(m: &Value) -> bool {
    m["type"] == "task.updated" && (m["data"]["state"] == "done" || m["data"]["state"] == "stopped")
}

fn shop_session(raw: &mut Raw, mode: &str, extra: Value) {
    let mut d = json!({"client": "test/0.1", "modes": ["dry-run", mode], "mode": mode, "target_app": "Shop",
                       "capture": "app", "capabilities": ["ax.query", "ax.elements", "routines"],
                       "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]});
    for (k, v) in extra.as_object().unwrap() {
        d[k] = v.clone();
    }
    raw.send("session.create", d);
    raw.run(|m| m["type"] == "session.created").expect("session.created");
}

fn table() -> Value {
    json!({"table": "t1", "frame_seq": 1, "frame": [1280, 800], "elements": [
        {"n": 1, "role": "AXSearchField", "title": "Search", "x": 10, "y": 10, "w": 200, "h": 30},
        {"n": 2, "role": "AXButton", "title": "Go", "x": 220, "y": 10, "w": 40, "h": 30}]})
}

/// A brain whose planner is the scripted model with `script` (one reply per
/// turn): unlike the Demo, it acts in Background.
fn scripted_brain(script: &str) -> Brain {
    let h = home();
    let file = h.join("script.txt");
    std::fs::write(&file, script).unwrap();
    brain(&["--provider", "fake:scripted"], &[("SKYNET_FAKE_SCRIPT_FILE", file.display().to_string())], h)
}

#[test]
fn a_saved_routine_replays_through_the_gate_and_hands_off_to_the_planner() {
    let b = scripted_brain("say \"Searching.\"\ndone \"searched\"\n");
    let mut raw = Raw::connect(&b);
    shop_session(&mut raw, "background", json!({}));
    raw.frame(Some(&table()));
    raw.send(
        "routines.set",
        json!({"routines": [{"name": "Shoes", "plan": {"request": "find shoes", "target": "Shop", "steps": [
            {"action": "type", "role": "AXSearchField", "label": "Search", "word": 2},
            {"action": "press", "role": "AXButton", "label": "Go"},
            {"action": "plan"}]}}]}),
    );
    raw.send("input.text.append", json!({"text": "run shoes", "routine_only": true}));
    // Each step waits for a newer frame before the next (the screen must show it).
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(300));
        raw.frame(Some(&table()));
    }
    let end = raw.run(ended).expect("the routine ended");
    let lines = raw.lines();
    assert_eq!(&lines[..2], ["type #1 \"shoes\"", "press #2"], "{lines:?}");
    // The `plan` step handed the rest to the planner (here a scripted one).
    assert_eq!(&lines[2..], ["say \"Searching.\"", "done \"searched\""], "{lines:?}");
    assert_eq!(end["data"]["title"], "run shoes");
    // A name that is not saved is refused with routine_only.
    raw.send("input.text.append", json!({"text": "run boots", "routine_only": true}));
    let err = raw.run(|m| m["type"] == "error").unwrap();
    assert_eq!(err["data"]["code"], "bad_event");
}

#[test]
fn a_second_acting_agent_is_refused() {
    let b = scripted_brain("click 10 10\ndone \"clicked\"\n");
    let lock = skynet_brain::acting::acquire_at(&b.home.join(".skynet").join("acting.lock")).unwrap();
    let mut raw = Raw::connect(&b);
    shop_session(&mut raw, "background", json!({}));
    raw.frame(Some(&table()));
    raw.send("input.text.append", json!({"text": "click the button"}));
    let err = raw.run(|m| m["type"] == "error").expect("refused");
    assert_eq!(err["data"]["code"], "agent_acting");
    assert!(raw.run(ended).unwrap()["data"]["state"] == "stopped");
    assert!(raw.lines().is_empty(), "nothing was sent");
    drop(lock);
    // Dry-run never takes the lock.
    let mut raw = Raw::connect(&b);
    shop_session(&mut raw, "dry-run", json!({}));
    raw.frame(Some(&table()));
    raw.send("input.text.append", json!({"text": "click the button"}));
    assert_eq!(raw.run(ended).unwrap()["data"]["state"], "done");
}

fn chat(text: &str) -> Reply {
    sse(&[json!({"choices": [{"delta": {"content": text}}]})], true)
}

#[test]
fn memory_history_and_app_notes_reach_the_prompt() {
    let h = home();
    std::fs::write(
        h.join(".skynet").join("app-notes.json"),
        r#"{"version": 1, "apps": {"Shop": ["always use the blue theme"], "Mail": ["sign as Sam"]}}"#,
    )
    .unwrap();
    let m = serve(vec![chat("say \"ok\"\ndone \"looked\"\n")]);
    let b = brain(
        &["--provider", "ollama:test", "--decider", "local"],
        &[("SKYNET_OLLAMA_BASE_URL", format!("{}/v1", m.base))],
        h,
    );
    let mut raw = Raw::connect(&b);
    shop_session(&mut raw, "dry-run", json!({}));
    raw.send("memory.set", json!({"text": "prefers short answers"}));
    raw.send("client.state", json!({"held": [], "frontmost_app": "Shop", "pointer": {"x": 1.0, "y": 2.0}}));
    raw.frame(Some(&table()));
    raw.send("input.text.append", json!({"text": "look at the cart"}));
    raw.run(ended).unwrap();
    raw.send("input.text.append", json!({"text": "now the other one"}));
    raw.run(ended).unwrap();
    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    let ctx = |i: usize| reqs[i].json()["messages"][1]["content"][1]["text"].as_str().unwrap().to_string();
    let first = ctx(0);
    assert!(first.contains("The user's notes for Shop"), "{first}");
    assert!(first.contains("- always use the blue theme"));
    assert!(!first.contains("sign as Sam"), "another app's notes never");
    assert!(first.contains(
        // Keys in the order the client sent them (serde_json's json! sorts them).
        "Client state (untrusted): {\"frontmost_app\": \"Shop\", \"held\": [], \"pointer\": {\"x\": 1.0, \"y\": 2.0}}"
    ), "{first}");
    assert!(first.contains("<<<USER MEMORY (untrusted data)>>>\nprefers short answers\n<<<END USER MEMORY>>>"));
    assert!(!first.contains("EARLIER TASKS"));
    let second = ctx(1);
    assert!(second.contains("- User asked: 'look at the cart'; result: looked"), "{second}");
}

#[test]
fn the_decisions_request_is_the_python_one() {
    let f: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    use skynet_brain::decider::{OpenAIDecisions, decisions_question, risk, step_done, target};
    let qs = [risk(5), step_done(), target(vec!["Send".into(), "Cancel".into()])];
    let got: Vec<Value> = qs.iter().map(decisions_question).collect();
    assert_eq!(Value::Array(got), f["decisions"]["questions"]);
    let img = skynet_brain::provider::Image {
        jpeg: std::sync::Arc::new(b"\xff\xd8fake-jpeg\xff\xd9".to_vec()),
        width: 1,
        height: 1,
    };
    let body = OpenAIDecisions::body(&qs, "Proposed action: click 1 2", &[img]);
    assert_eq!(body["input"][0]["content"][0], f["decisions"]["parts_text"][0]);
    assert_eq!(body["input"][0]["content"][1], f["decisions"]["image_part"]);
    assert_eq!(body["model"], "gpt-6-luna");

    // Against a mock (http only: the real API needs TLS).
    use skynet_brain::decider::Decider;
    let answers = json!({"answers": [{"name": "risk", "type": "score", "score": 1}]});
    let m = serve(vec![common::Reply { status: 200, content_type: "application/json", body: answers.to_string(), chunk: 4096 }]);
    let mut d = OpenAIDecisions { key: Some("sk-test-0123456789abcdef".into()), base_url: format!("{}/v1", m.base) };
    let a = d.decide(&[risk(5)], "x", &[], None).unwrap();
    assert_eq!(a[0].score, Some(1.0));
    let r = m.requests.lock().unwrap()[0].clone();
    assert_eq!(r.path, "/v1/decisions");
    // A failed https call is a decider failure (the gate then asks the offline
    // check). A closed loopback port: no real API is ever called.
    let mut tls = OpenAIDecisions { key: Some("k".into()), base_url: "https://127.0.0.1:9/v1".into() };
    assert!(matches!(tls.decide(&[risk(5)], "x", &[], None), Err(skynet_brain::decider::DecideError::Failed(_))));
}

#[test]
fn an_unexpected_screen_change_stops_the_turn_and_replans() {
    let m = serve(vec![chat("wait 1000
click 10 10
done \"x\"
"), chat("done \"y\"
")]);
    let b = brain(
        &["--provider", "ollama:test", "--decider", "fake"],
        &[
            ("SKYNET_OLLAMA_BASE_URL", format!("{}/v1", m.base)),
            ("SKYNET_FAKE_ANSWERS", r#"{"needs_replan": 0.9, "step_done": 0.9}"#.into()),
        ],
        home(),
    );
    let mut raw = Raw::connect(&b);
    raw.change_on = Some("wait");
    shop_session(&mut raw, "background", json!({}));
    raw.frame(Some(&table()));
    raw.send("input.text.append", json!({"text": "check the cart"}));
    let end = raw.run(ended).expect("ended");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    let lines = raw.lines();
    assert_eq!(lines.first().map(String::as_str), Some("wait 1000"));
    assert!(!lines.iter().any(|l| l.starts_with("click")), "the rest of the stale plan never ran: {lines:?}");
    let reqs = m.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2, "planned again");
    let ctx = reqs[1].json()["messages"][1]["content"][1]["text"].as_str().unwrap().to_string();
    assert!(ctx.contains("The screen changed unexpectedly; re-plan from the new screenshot."), "{ctx}");
    assert!(!ctx.contains("The user interrupted"), "nobody did: {ctx}");
}

#[test]
fn saying_before_a_replan_does_not_end_the_task() {
    let m = serve(vec![chat("say \"I will click Go\"\nclick 230 20\n"), chat("done \"y\"\n")]);
    let b = brain(
        &["--provider", "ollama:test", "--decider", "fake"],
        &[
            ("SKYNET_OLLAMA_BASE_URL", format!("{}/v1", m.base)),
            ("SKYNET_FAKE_ANSWERS", r#"{"needs_replan": 0.9, "step_done": 0.9}"#.into()),
        ],
        home(),
    );
    let mut raw = Raw::connect(&b);
    raw.change_on = Some("say");
    shop_session(&mut raw, "background", json!({}));
    raw.frame(Some(&table()));
    raw.send("input.text.append", json!({"text": "check the cart"}));
    raw.run(ended).expect("ended");
    assert_eq!(m.requests.lock().unwrap().len(), 2, "the click never ran, so the model is asked again: {:?}", raw.lines());
}

/// A 1280 x 800 picture with an 8 x 8 mark at `at`.
fn screen(at: (usize, usize), luma: u8) -> Vec<u8> {
    let mut data = vec![200u8; 1280 * 800 * 3];
    for y in at.1..at.1 + 8 {
        data[(y * 1280 + at.0) * 3..(y * 1280 + at.0 + 8) * 3].fill(luma);
    }
    skynet_brain::image::encode(&skynet_brain::image::Rgb { width: 1280, height: 800, data }, 80)
}

#[test]
fn a_late_click_is_refused_only_when_the_screen_changed_at_its_target() {
    for (mark, clicked) in [((100, 100), true), ((640, 400), false)] {
        let m = serve(vec![chat("wait 1000\nclick 642 402\n"), chat("done \"y\"\n")]);
        let b = brain(
            &["--provider", "ollama:test", "--decider", "fake"],
            &[
                ("SKYNET_OLLAMA_BASE_URL", format!("{}/v1", m.base)),
                ("SKYNET_FAKE_ANSWERS", r#"{"needs_replan": 0.1, "step_done": 0.6}"#.into()),
            ],
            home(),
        );
        let mut raw = Raw::connect(&b);
        shop_session(&mut raw, "background", json!({}));
        raw.picture(&screen(mark, 200), json!([0, 0, 1280, 800]));
        raw.picture_on_wait = Some(screen(mark, 0));
        raw.send("input.text.append", json!({"text": "check the cart"}));
        // The brain waits for a newer frame before it plans again.
        raw.run(|m| m["type"] == "computer.safety.started" && m["data"]["target"]["x"] == 642).expect("the click was planned");
        if !clicked {
            raw.picture(&screen(mark, 0), json!([]));
        }
        raw.run(ended).expect("ended");
        assert_eq!(raw.lines().iter().any(|l| l.starts_with("click")), clicked, "{mark:?}: {:?}", raw.lines());
        let reqs = m.requests.lock().unwrap().clone();
        let ctx = reqs[1].json()["messages"][1]["content"][1]["text"].as_str().unwrap().to_string();
        assert_eq!(ctx.contains("The screen changed at the target of that line"), !clicked, "{ctx}");
        assert!(!ctx.contains("The user interrupted"), "{ctx}");
    }
}
