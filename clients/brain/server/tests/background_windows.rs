//! Background mode on Windows, end to end over the wire: what the model is
//! told, what happens when the client refuses a line (the Windows Background
//! executor refuses shortcuts with modifiers, points outside the app and
//! elements that take no text), instant commands that press a modifier, and
//! typing that changes nothing on screen. The model is a local mock
//! (`ollama:`) and the client is a scripted socket; every URL is loopback.

mod common;

use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use common::{Mock, Reply, serve, sse};
use serde_json::{Value, json};
use skynet_brain::Config;
use skynet_brain::session::{Hub, Session};
use skynet_protocol::OFF_TARGET_UNSENT;
use tungstenite::{Message, WebSocket};

const NO_MODIFIERS: &str = "bad_command: shortcuts with modifiers need drive mode on Windows";
/// The model's step_done: under the 0.8 that ends a task without another turn,
/// over the 0.5 that accepts its `done`.
const ANSWERS: &str = r#"{"needs_replan": 0.1, "step_done": 0.6}"#;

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
    let d = std::env::temp_dir().join(format!("skynet-bgwin-{}-{t}-{n}", std::process::id()));
    std::fs::create_dir_all(d.join(".skynet")).unwrap();
    d
}

fn brain(m: &Mock) -> Brain {
    brain_that(m, ANSWERS)
}

fn brain_that(m: &Mock, answers: &str) -> Brain {
    // The screen is given half a second to react, not a second and a half.
    brain_with(m, answers, "fake", "0.5")
}

/// `brain_that` with this decider, and this long (seconds) for the screen to
/// react to a line.
fn brain_with(m: &Mock, answers: &str, decider: &str, response_s: &str) -> Brain {
    brain_of(m, answers, decider, response_s, 0)
}

/// `turns`: the turn limit (0: the usual one).
fn brain_of(m: &Mock, answers: &str, decider: &str, response_s: &str, turns: u32) -> Brain {
    let home = home();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port", "--provider", "ollama:test", "--decider", decider]);
    cmd.env("USERPROFILE", &home).env("HOME", &home).env_remove("SKYNET_DATA_DIR");
    cmd.env("SKYNET_OLLAMA_BASE_URL", format!("{}/v1", m.base));
    cmd.env("SKYNET_FAKE_ANSWERS", answers).env("SKYNET_DRIVE_ALLOWED", "1");
    cmd.env("SKYNET_APP_RESPONSE_TIMEOUT_S", response_s).env("SKYNET_MAX_TURNS", turns.to_string());
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain { child, port, home }
}

/// The client: a socket that answers every line `ok`, except the ones it is
/// told to refuse, the way the Windows executor does.
struct Raw {
    ws: WebSocket<TcpStream>,
    seq: u32,
    /// Every brain event so far, in order.
    seen: Vec<Value>,
    /// A line that starts with the first is answered with the second as its error.
    refuse: Vec<(&'static str, &'static str)>,
    /// After a `type` line ran, send this frame (captured after it).
    after_type: Option<Frame>,
    /// Every click changes the picture, as in an app that works.
    clicks_show: bool,
    /// After every click, the client's heartbeat with other JPEG bytes.
    clicks_blink: bool,
    /// After every click a caret at once, and the new picture only a moment
    /// later: after the wait for the screen, in the pause before the next turn.
    clicks_late: bool,
    /// Every click and text changes a spot as large as a button, and a heartbeat follows.
    lights_up: bool,
    /// After the next line the app shows another picture, with this button as #2.
    then_button: Option<&'static str>,
    /// The same for every `press`: a new picture each time, for a press that is refused.
    presses_blink: bool,
}

#[derive(Clone, Copy)]
enum Frame {
    /// The same picture again, as the client's heartbeat sends it.
    Same,
    /// A heartbeat with other JPEG bytes: a change too small for the client
    /// to count (a caret, one thin letter).
    Tiny,
    /// A different picture, as when the typed text appeared.
    Other,
}

impl Raw {
    fn connect(b: &Brain) -> Raw {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let url = format!("ws://127.0.0.1:{}/v1/session", b.port);
        let ws = tungstenite::client::client(url, stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        Raw { ws, seq: 0, seen: vec![], refuse: vec![], after_type: None, clicks_show: false, clicks_blink: false, clicks_late: false, lights_up: false, then_button: None, presses_blink: false }
    }

    fn send(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
        self.ws.send(Message::text(env.to_string())).unwrap();
    }

    /// A frame of the fixture picture, `extra` bytes after it for another one.
    fn send_frame(&mut self, ts: f64, extra: &[u8], meta: Value) {
        self.seq += 1;
        let mut jpeg = include_bytes!("../../../core/fixtures/frame.jpg").to_vec();
        jpeg.extend(extra);
        let mut bin = vec![1u8];
        bin.extend(ts.to_be_bytes());
        bin.extend(self.seq.to_be_bytes());
        bin.extend(jpeg);
        self.ws.send(Message::binary(bin)).unwrap();
        let mut m = json!({"seq": self.seq, "width": 1280, "height": 800, "display": 1, "scale": 1.0});
        for (k, v) in meta.as_object().unwrap() {
            m[k] = v.clone();
        }
        self.send("media.frame.meta", m);
    }

    /// The first frame, with the element table of a bound target.
    fn frame(&mut self) {
        self.send_frame(self.seq as f64 * 0.1 + 0.1, b"", json!({}));
        let mut t = table();
        t["frame_seq"] = json!(self.seq);
        self.send("ax.elements", t);
    }

    /// A frame the client captured at 5.0 on its own clock, after the 1.0 it
    /// acknowledged every line at.
    fn later_frame(&mut self, which: Frame) {
        match which {
            Frame::Same => self.send_frame(5.0, b"", json!({"captured": 5.0, "changed_rect": []})),
            Frame::Tiny => self.send_frame(5.0, b"caret", json!({"captured": 5.0, "changed_rect": []})),
            Frame::Other => self.send_frame(5.0, b"changed", json!({"captured": 5.0, "changed_rect": [100, 100, 800, 500]})),
        }
    }

    /// Answer the brain like an approving client until `until` holds for an
    /// event (or ten seconds pass).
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
                    let cmds = msg["data"]["cmds"].as_array().unwrap();
                    let results: Vec<Value> = cmds
                        .iter()
                        .map(|c| {
                            let line = c["line"].as_str().unwrap_or_default();
                            match self.refuse.iter().find(|(prefix, _)| line.starts_with(prefix)) {
                                Some((_, error)) => json!({"cmd_id": c["cmd_id"], "ok": false, "at": 1.0, "error": error}),
                                None => json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0, "observed": {"via": "test"}}),
                            }
                        })
                        .collect();
                    let typed = cmds.iter().any(|c| c["line"].as_str().is_some_and(|l| l.starts_with("type")));
                    self.send("computer.command.results", json!({"results": results}));
                    if let (true, Some(which)) = (typed, self.after_type) {
                        self.later_frame(which);
                    }
                    let late = self.clicks_late && cmds.iter().any(|c| c["line"].as_str().is_some_and(|l| l.starts_with("click")));
                    if late {
                        let at = 5.0 + self.seq as f64;
                        self.send_frame(at, format!("caret {}", self.seq).as_bytes(), json!({"captured": at, "changed_rect": []}));
                        std::thread::sleep(Duration::from_millis(150));
                        let meta = json!({"captured": at + 0.5, "changed_rect": [100, 100, 800, 500]});
                        self.send_frame(at + 0.5, format!("picture {}", self.seq).as_bytes(), meta);
                    }
                    if let Some(name) = self.then_button.take() {
                        let at = 5.0 + self.seq as f64;
                        self.send_frame(at, name.as_bytes(), json!({"captured": at, "changed_rect": [100, 100, 800, 500]}));
                        let mut t = table();
                        (t["table"], t["frame_seq"], t["elements"][1]["title"]) = (json!("t2"), json!(self.seq), json!(name));
                        self.send("ax.elements", t);
                    }
                    if self.lights_up && cmds.iter().any(|c| c["line"].as_str().is_some_and(|l| l.starts_with("click") || l.starts_with("type"))) {
                        let (at, lit) = (5.0 + self.seq as f64, format!("lit {}", self.seq));
                        self.send_frame(at, lit.as_bytes(), json!({"captured": at, "changed_rect": [600, 300, 80, 24]}));
                        self.send_frame(at + 0.2, lit.as_bytes(), json!({"captured": at + 0.2, "changed_rect": []}));
                    }
                    if self.presses_blink && cmds.iter().any(|c| c["line"].as_str().is_some_and(|l| l.starts_with("press"))) {
                        let at = 5.0 + self.seq as f64;
                        self.send_frame(at, format!("video {}", self.seq).as_bytes(), json!({"captured": at, "changed_rect": [0, 0, 900, 700]}));
                    }
                    if self.clicks_blink && cmds.iter().any(|c| c["line"].as_str().is_some_and(|l| l.starts_with("click"))) {
                        let at = 5.0 + self.seq as f64;
                        let caret = format!("caret {}", self.seq);
                        self.send_frame(at, caret.as_bytes(), json!({"captured": at, "changed_rect": []}));
                    }
                    if self.clicks_show && cmds.iter().any(|c| c["line"].as_str().is_some_and(|l| l.starts_with("click"))) {
                        let at = 5.0 + self.seq as f64;
                        let new = format!("picture {}", self.seq);
                        self.send_frame(at, new.as_bytes(), json!({"captured": at, "changed_rect": [100, 100, 800, 500]}));
                    }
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

    /// The lines the brain sent that acted on the app: not `say`, `done` and the like.
    fn acted(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter(|m| m["type"] == "computer.commands")
            .flat_map(|m| m["data"]["cmds"].as_array().unwrap().iter().map(|c| c["line"].as_str().unwrap().to_string()))
            .filter(|l| !["say", "done", "note", "task", "answer"].contains(&l.split(' ').next().unwrap_or_default()))
            .collect()
    }
}

fn ended(m: &Value) -> bool {
    m["type"] == "task.updated" && (m["data"]["state"] == "done" || m["data"]["state"] == "stopped")
}

fn table() -> Value {
    json!({"table": "t1", "frame_seq": 1, "frame": [1280, 800], "elements": [
        {"n": 1, "role": "AXSearchField", "title": "Search", "x": 10, "y": 10, "w": 200, "h": 30},
        {"n": 2, "role": "AXButton", "title": "Go", "x": 220, "y": 10, "w": 40, "h": 30}]})
}

fn chat(text: &str) -> Reply {
    sse(&[json!({"choices": [{"delta": {"content": text}}]})], true)
}

fn session_data(mode: &str, platform: &str) -> Value {
    json!({"client": "test/0.1", "modes": ["dry-run", mode], "mode": mode, "target_app": "Shop", "platform": platform,
           "drive_consent": mode == "drive", "capture": "app", "capabilities": ["ax.query", "ax.elements"],
           "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]})
}

/// A brain on a mock model with the replies given, and a client of `platform`
/// connected to it in `mode`, its first frame sent.
fn start(replies: Vec<Reply>, mode: &str, platform: &str) -> (Mock, Brain, Raw) {
    start_with(replies, session_data(mode, platform))
}

/// `start` for a client that sends `data` in session.create.
fn start_with(replies: Vec<Reply>, data: Value) -> (Mock, Brain, Raw) {
    start_that(replies, data, ANSWERS)
}

fn start_that(replies: Vec<Reply>, data: Value, answers: &str) -> (Mock, Brain, Raw) {
    start_on(replies, data, |m| brain_that(m, answers))
}

/// `start_that` on Windows Background with the brain `make` starts.
fn start_on(replies: Vec<Reply>, data: Value, make: impl Fn(&Mock) -> Brain) -> (Mock, Brain, Raw) {
    let m = serve(replies);
    let b = make(&m);
    let mut raw = Raw::connect(&b);
    raw.send("session.create", data);
    raw.run(|m| m["type"] == "session.created").expect("session.created");
    raw.frame();
    (m, b, raw)
}

fn ask(raw: &mut Raw, text: &str) -> Value {
    raw.send("input.text.append", json!({"text": text}));
    raw.run(ended).unwrap_or_else(|| panic!("the task never ended: {:?}", raw.seen))
}

fn requests(m: &Mock) -> usize {
    m.requests.lock().unwrap().len()
}

fn system_prompt(m: &Mock, i: usize) -> String {
    m.requests.lock().unwrap()[i].json()["messages"][0]["content"].as_str().unwrap().to_string()
}

/// What the model was told that turn besides the system prompt.
fn context(m: &Mock, i: usize) -> String {
    let body = m.requests.lock().unwrap()[i].json();
    let user = body["messages"].as_array().unwrap().last().unwrap().clone();
    match &user["content"] {
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        other => other.as_str().unwrap_or_default().to_string(),
    }
}

/// What a client of `platform` is told when it asks for `text` and never sends a
/// screen picture (no app connected that can capture one).
fn told_with_no_picture(platform: &str, text: &str) -> String {
    let m = serve(vec![chat("done \"never\"\n")]);
    let b = brain(&m);
    let mut raw = Raw::connect(&b);
    raw.send("session.create", session_data("background", platform));
    raw.run(|m| m["type"] == "session.created").expect("session.created");
    raw.send("input.text.append", json!({"text": text}));
    // The brain waits five seconds for a first frame.
    let err = raw.run(|m| m["type"] == "error").unwrap_or_else(|| panic!("no error: {:?}", raw.seen));
    assert_eq!(requests(&m), 0, "the model was never asked");
    err["data"]["message"].as_str().unwrap().to_string()
}

#[test]
fn a_windows_client_with_no_screen_picture_is_not_sent_to_a_macos_permission() {
    let failed = told_with_no_picture("windows", "look at the page");
    assert_eq!(
        failed,
        "Task failed: no screen picture arrived: no app is connected, or the app could not capture the screen. \
         Open SkyNet and try again."
    );
    let instant = told_with_no_picture("windows", "scroll down");
    assert_eq!(
        instant,
        "No screen picture yet: no app is connected, or the app could not capture the screen. \
         Open SkyNet and try again."
    );
    for said in [&failed, &instant] {
        assert!(!said.contains("Screen Recording") && !said.contains("frame"), "{said}");
    }
}

#[test]
fn a_macos_client_with_no_screen_picture_is_still_told_about_screen_recording() {
    assert_eq!(
        told_with_no_picture("macos", "look at the page"),
        "Task failed: no frames captured (Screen Recording permission?)"
    );
    assert_eq!(
        told_with_no_picture("macos", "scroll down"),
        "No screen frame yet: SkyNet needs Screen Recording to act."
    );
}

#[test]
fn a_line_the_windows_executor_refuses_is_fed_back_and_the_task_goes_on() {
    for (line, error, code, hint) in [
        (
            "press control+z",
            NO_MODIFIERS,
            "bad_command",
            "Background cannot press shortcuts with ctrl/alt/shift/win on Windows",
        ),
        ("click 500 500", OFF_TARGET_UNSENT, "off_target_window", "that point is outside the target app's window"),
        ("type #1 \"x\"", "bad_command: element takes no text", "bad_command", "that element takes no typed text"),
        ("type #1 \"x\"", "bad_command: the field takes digits only", "bad_command", "that field takes digits only"),
        ("type #1 \"x\"", "bad_command: the field is not on the screen", "bad_command", "that field cannot be seen"),
    ] {
        let (m, _b, mut raw) = start(
            vec![chat(&format!("{line}\n")), chat("say \"I need Drive mode for that.\"\ndone \"told the user\"\n")],
            "background",
            "windows",
        );
        raw.refuse = vec![(line.split(' ').next().unwrap(), error)];
        let end = ask(&mut raw, "undo the last change");
        assert_eq!(end["data"]["state"], "done", "{line}: {:?}", raw.seen);
        assert_eq!(raw.acted(), [line], "the refused line went out once and nothing else did");
        assert_eq!(requests(&m), 2, "{line}: the model was asked again");
        let ctx = context(&m, 1);
        // A line that types is told back masked: it was not acknowledged, so it may have been a password.
        let told = if line.starts_with("type #1") { "type #1 \"•••••••\"" } else { line };
        assert!(ctx.contains(&format!("{told} did not run ({code}): {hint}")), "{line}: {ctx}");
    }
}

#[test]
fn an_app_that_refuses_an_element_or_a_click_is_fed_back_too() {
    let (m, _b, mut raw) = start(
        vec![chat("press #2\n"), chat("click 100 100\n"), chat("say \"The app will not take it.\"\ndone \"blocked\"\n")],
        "background",
        "windows",
    );
    raw.refuse = vec![("press #2", "uia: act: The element is not available."), ("click", "input: post: Access is denied.")];
    let end = ask(&mut raw, "press go");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 3);
    let first = context(&m, 1);
    // The call may have acted before it failed: the model looks first, and never presses twice.
    assert!(first.contains("press #2 reported an error (uia) and may or may not have taken effect: the app reported an error for that element action"), "{first}");
    assert!(first.contains("but the action may already have taken effect"), "{first}");
    assert!(first.contains("Look at the new screenshot first. Only if it shows the step did not happen"), "{first}");
    assert!(
        first.contains("Never repeat a step that sends, deletes or pays unless the screenshot shows it failed"),
        "{first}"
    );
    assert!(!first.contains("the app refused that element action"), "{first}");
    assert!(!first.contains("did not run"), "a line that may have acted is not said to have not run: {first}");
    let second = context(&m, 2);
    assert!(second.contains("click 100 100 reported an error (input) and may or may not have taken effect: the app did not accept the click or keys"), "{second}");
    assert!(second.contains("part of the line may have reached it"), "{second}");
    assert!(!second.contains("did not run"), "{second}");
}

#[test]
fn the_third_refusal_in_a_row_still_stops_the_task() {
    let (m, _b, mut raw) = start(
        vec![chat("press control+z\n"), chat("press control+y\n"), chat("press control+a\n"), chat("done \"never\"\n")],
        "background",
        "windows",
    );
    raw.refuse = vec![("press", NO_MODIFIERS)];
    let end = ask(&mut raw, "undo the last change");
    assert_eq!(end["data"]["state"], "stopped", "{:?}", raw.seen);
    assert_eq!(requests(&m), 3, "two recoveries, then the task stops");
    assert_eq!(raw.acted(), ["press control+z", "press control+y", "press control+a"]);
    assert!(context(&m, 2).contains("press control+y did not run (bad_command)"));
}

#[test]
fn errors_that_must_stop_the_task_still_do() {
    for error in [
        "bad_command: stopped by the user",
        "bad_command: secure text fields are never read or typed by element",
        "uia: the target app exited",
        "input: Windows blocked releasing ctrl",
        "no acknowledgement",
    ] {
        let (m, _b, mut raw) = start(vec![chat("click 10 10\n"), chat("done \"never\"\n")], "background", "windows");
        raw.refuse = vec![("click", error)];
        let end = ask(&mut raw, "click the button");
        assert_eq!(end["data"]["state"], "stopped", "{error}: {:?}", raw.seen);
        assert_eq!(requests(&m), 1, "{error}: the model was not asked again");
    }
}

#[test]
fn a_routine_step_that_may_have_reached_the_app_is_not_handed_to_the_planner() {
    // A routine hands what is left to the planner, which finishes the request "without
    // repeating successful actions". A step whose call failed after it had acted (a Send,
    // a Delete) does not count as successful, so the planner would do it again: only a
    // refusal that posted nothing hands off.
    for (error, handed_off) in [
        ("uia: act: The element is not available.", false),
        ("input: post: Access is denied.", false),
        // An older Windows client: also when the first press of a line closed the window.
        ("off_target_window", false),
        (OFF_TARGET_UNSENT, true),
        ("element_disabled", true),
    ] {
        let mut data = session_data("background", "windows");
        data["capabilities"] = json!(["ax.query", "ax.elements", "routines"]);
        let (m, _b, mut raw) = start_with(vec![chat("say \"I could not finish it.\"\ndone \"told the user\"\n")], data);
        let step = json!({"action": "press", "role": "AXButton", "label": "Go"});
        let plan = json!({"request": "find shoes", "target": "Shop", "steps": [step]});
        raw.send("routines.set", json!({"routines": [{"name": "Shoes", "plan": plan}]}));
        raw.refuse = vec![("press", error)];
        let end = ask(&mut raw, "run shoes");
        assert_eq!(raw.acted(), ["press #2"], "{error}: the routine's step went out once and nothing else did");
        if handed_off {
            assert_eq!(end["data"]["state"], "done", "{error}: {:?}", raw.seen);
            assert_eq!(requests(&m), 1, "{error}: the planner took over");
            let ctx = context(&m, 0);
            assert!(ctx.contains("Saved routine: 0 of 1 actions already completed"), "{error}: {ctx}");
        } else {
            assert_eq!(end["data"]["state"], "stopped", "{error}: {:?}", raw.seen);
            assert_eq!(requests(&m), 0, "{error}: the planner was not asked to finish it");
        }
    }
}

#[test]
fn windows_background_plans_without_the_shortcuts_it_cannot_press() {
    let reply = || vec![chat("done \"looked\"\n")];
    let (m, _b, mut raw) = start(reply(), "background", "windows");
    assert_eq!(ask(&mut raw, "look at the page")["data"]["state"], "done");
    let system = system_prompt(&m, 0);
    for gone in ["ctrl", "hold KEY | release KEY", "Prefer keyboard shortcuts", "press alt to reach the menu bar"] {
        assert!(!system.contains(gone), "{gone}: {system}");
    }
    assert!(system.contains("write open \"Name\"") && system.contains("press return, press tab, press down"), "{system}");
    let ctx = context(&m, 0);
    assert!(ctx.contains("Mode: background. You act inside the one app the user chose"), "{ctx}");
    assert!(ctx.contains("Shortcuts with ctrl, alt, shift or win are not available"), "{ctx}");
    assert!(!ctx.contains("system-wide shortcuts (Spotlight"), "the macOS wording is not sent: {ctx}");

    // Dry-run on the same platform plans as before: shortcuts and no mode hint.
    let (m, _b, mut raw) = start(reply(), "dry-run", "windows");
    ask(&mut raw, "look at the page");
    let system = system_prompt(&m, 0);
    assert!(system.contains("press ctrl+l, press return, press ctrl+shift+t"), "{system}");
    assert!(system.contains("Prefer keyboard shortcuts inside an app: ctrl+l"), "{system}");
    assert!(!context(&m, 0).contains("Mode: background"), "{}", context(&m, 0));

    // Background on macOS keeps its own prompt and its own hint.
    let (m, _b, mut raw) = start(reply(), "background", "macos");
    ask(&mut raw, "look at the page");
    assert!(system_prompt(&m, 0).contains("Prefer keyboard shortcuts inside an app: cmd+l"));
    let ctx = context(&m, 0);
    assert!(ctx.contains("Mode: background. You act inside app windows while the user keeps their own pointer"), "{ctx}");
    assert!(!ctx.contains("the one app the user chose"), "{ctx}");
}

fn hints_for(mode: &str, platform: &str) -> Vec<String> {
    let (tx, rx) = channel();
    let cfg = Config { drive_allowed: true, ..Default::default() };
    let s: Arc<Session> = Session::new(cfg, Arc::new(Hub::default()), tx);
    let mut d = session_data(mode, platform);
    d["modes"] = json!(["dry-run", "guide", "background", "drive"]);
    d["drive_consent"] = json!(true);
    s.create(d).unwrap();
    std::mem::forget(rx);
    s.planner_hints()
}

#[test]
fn the_windows_background_hint_goes_to_windows_background_and_nothing_else() {
    let windows = skynet_brain::prompt::BACKGROUND_HINT_WINDOWS;
    let mac = skynet_brain::prompt::BACKGROUND_HINT;
    assert_ne!(windows, mac);
    assert!(windows.starts_with("Mode: background.") && windows.contains("numbered elements (#N)"), "{windows}");
    assert_eq!(hints_for("background", "windows"), [windows]);
    assert_eq!(hints_for("background", "macos"), [mac]);
    for (mode, platform) in [("dry-run", "windows"), ("guide", "windows"), ("drive", "windows"), ("background", "linux"), ("drive", "macos")] {
        let hints = hints_for(mode, platform);
        assert!(!hints.iter().any(|h| h == windows || h == mac), "{mode} {platform}: {hints:?}");
    }
}

#[test]
fn a_chord_with_a_modifier_goes_to_the_model_in_windows_background() {
    // The executor refuses `press control+z` there, so the user's "undo" is a
    // task to plan, not an instant command to send.
    let (m, _b, mut raw) = start(
        vec![chat("say \"Undo needs a shortcut, which Background cannot press.\"\ndone \"told the user\"\n")],
        "background",
        "windows",
    );
    let end = ask(&mut raw, "undo");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 1, "the model planned it");
    assert!(raw.acted().is_empty(), "no chord was sent: {:?}", raw.acted());
    assert!(context(&m, 0).contains("undo"), "{}", context(&m, 0));
}

#[test]
fn instant_commands_that_need_no_modifier_stay_instant() {
    for (platform, text, line) in [
        // A plain key and scrolling in Windows Background.
        ("windows", "press enter", "press return"),
        ("windows", "scroll down", "scroll "),
        // The chord is still instant where the executor can press it.
        ("macos", "undo", "press cmd+z"),
    ] {
        let (m, _b, mut raw) = start(vec![chat("done \"never asked\"\n")], "background", platform);
        let end = ask(&mut raw, text);
        assert_eq!(end["data"]["state"], "done", "{text}: {:?}", raw.seen);
        let acted = raw.acted();
        assert!(acted.len() == 1 && acted[0].starts_with(line), "{platform} {text}: {acted:?}");
        assert_eq!(requests(&m), 0, "{platform} {text}: no model call");
    }
}

#[test]
fn typing_that_changes_nothing_is_not_taken_as_done() {
    let (m, _b, mut raw) = start(
        vec![chat("type \"hello\"\ndone \"typed it\"\n"), chat("done \"typed it\"\n")],
        "background",
        "windows",
    );
    // The client keeps sending the same picture: it is alive, and nothing changed.
    raw.after_type = Some(Frame::Same);
    let end = ask(&mut raw, "type hello into the notes");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 2, "the first done was not taken");
    let ctx = context(&m, 1);
    assert!(ctx.contains("No visible screen change after typing."), "{ctx}");
    assert!(ctx.contains("click inside the text area (or use type #N on a field) and type it again"), "{ctx}");
    let feedback = ctx.lines().find(|l| l.starts_with("Feedback:")).unwrap_or_default();
    assert!(!feedback.contains("hello"), "the feedback does not repeat what was typed: {feedback}");
}

#[test]
fn typing_that_shows_on_screen_is_done() {
    let (m, _b, mut raw) = start(vec![chat("type \"hello\"\ndone \"typed it\"\n")], "background", "windows");
    raw.after_type = Some(Frame::Other);
    let end = ask(&mut raw, "type hello into the notes");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 1, "{}", context(&m, 0));
}

#[test]
fn only_typing_in_background_is_judged_by_the_screen() {
    // Drive types real keys into the front app and is read as it always was.
    let (m, _b, mut raw) = start(vec![chat("type \"hello\"\ndone \"typed it\"\n")], "drive", "windows");
    raw.after_type = Some(Frame::Same);
    let end = ask(&mut raw, "type hello into the notes");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 1, "{}", context(&m, 0));
    // Typing into a numbered element is not judged by the screen: the executor
    // answers with an error when the field takes no text.
    let (m, _b, mut raw) = start(vec![chat("type #1 \"hello\"\ndone \"typed it\"\n")], "background", "windows");
    raw.after_type = Some(Frame::Same);
    let end = ask(&mut raw, "type hello into the search field");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 1, "{}", context(&m, 0));
}

#[test]
fn typing_is_not_judged_before_any_frame_came_after_it() {
    // No frame follows the line (a stalled stream), so nothing says it failed.
    let (m, _b, mut raw) = start(vec![chat("type \"hello\"\ndone \"typed it\"\n")], "background", "windows");
    let end = ask(&mut raw, "type hello into the notes");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 1);
}

#[test]
fn typing_in_macos_background_is_not_judged_by_the_screen() {
    // Only the Windows executor posts characters to whatever control has
    // focus. Background on macOS acts as it always did: a screen that does not
    // change after typing says nothing there, and the model's first done is taken.
    let (m, _b, mut raw) = start(
        vec![chat("type \"hello\"\ndone \"typed it\"\n"), chat("done \"typed it\"\n")],
        "background",
        "macos",
    );
    // The client is alive and sends the same picture again: the case that is a failure on Windows.
    raw.after_type = Some(Frame::Same);
    let end = ask(&mut raw, "type hello into the notes");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    let told: Vec<String> = (0..requests(&m)).map(|i| context(&m, i)).collect();
    assert!(told.iter().all(|c| !c.contains("No visible screen change")), "{told:?}");
    assert_eq!(requests(&m), 1, "the first done was not taken: {told:?}");
}

fn stop_message(raw: &Raw) -> (String, String) {
    let e = raw.seen.iter().rev().find(|m| m["type"] == "error").unwrap_or_else(|| panic!("no error: {:?}", raw.seen));
    (e["data"]["code"].as_str().unwrap().into(), e["data"]["message"].as_str().unwrap().into())
}

/// A flight search was stopped after six turns while every one of them got
/// further.
#[test]
fn a_task_that_gets_further_is_not_stopped_after_a_few_turns() {
    for mode in ["background", "drive", "dry-run"] {
        let mut replies: Vec<Reply> = (0..14).map(|i| chat(&format!("click {} 300\n", 200 + i * 40))).collect();
        replies.push(chat("done \"found it\"\n"));
        let (m, _b, mut raw) = start(replies, mode, "windows");
        raw.clicks_show = true;
        let end = ask(&mut raw, "find the cheapest flight");
        assert_eq!(end["data"]["state"], "done", "{mode}: {:?}", raw.seen.last());
        assert_eq!((requests(&m), raw.acted().len()), (15, 14), "{mode}");
    }
}

/// "search argus and install it": six turns without one action, and nobody
/// was told what the model had said instead.
#[test]
fn a_model_that_only_talks_is_stopped_and_quoted() {
    let talk = || chat("I am not able to install software on this computer.\n");
    let (m, _b, mut raw) = start((0..9).map(|_| talk()).collect(), "background", "windows");
    let end = ask(&mut raw, "look into argus and install it");
    assert_eq!(end["data"]["state"], "stopped");
    assert_eq!(requests(&m), 3, "asked three times, not until the turns run out");
    let (code, said) = stop_message(&raw);
    assert_eq!(code, "stuck", "{said}");
    assert!(said.contains("3 times") && said.contains("not able to install software"), "{said}");

    // One answer without an action is no reason to stop.
    let (m, _b, mut raw) = start(vec![talk(), chat("click 200 300\n"), talk(), talk(), chat("done \"ok\"\n")], "background", "windows");
    raw.clicks_show = true;
    assert_eq!(ask(&mut raw, "look into argus")["data"]["state"], "done", "{:?}", raw.seen.last());
    assert_eq!(requests(&m), 5);
}

#[test]
fn actions_that_change_nothing_on_screen_stop_the_task() {
    let (m, _b, mut raw) =
        start((0..12).map(|i| chat(&format!("click {} 300\n", 200 + i * 40))).collect(), "background", "windows");
    let end = ask(&mut raw, "find the cheapest flight");
    assert_eq!(end["data"]["state"], "stopped");
    assert_eq!(requests(&m), 5, "five tries, each somewhere else, and the picture never changed");
    let (code, said) = stop_message(&raw);
    assert_eq!(code, "stuck", "{said}");
    assert!(said.contains("changed nothing on screen"), "{said}");
}

/// The client's heartbeat may carry other JPEG bytes (a blinking caret) for a
/// screen it says did not change.
#[test]
fn a_heartbeat_is_no_screen_change() {
    let (m, _b, mut raw) =
        start((0..12).map(|i| chat(&format!("click {} 300\n", 200 + i * 40))).collect(), "background", "windows");
    raw.clicks_blink = true;
    let end = ask(&mut raw, "find the cheapest flight");
    assert_eq!(end["data"]["state"], "stopped");
    assert_eq!(requests(&m), 5, "a caret is no progress");
    // It did react, though: it is not said that nothing changed, and the
    // `done` after it is checked, not refused.
    assert!(!context(&m, 1).contains("screen change after"), "{}", context(&m, 1));
    let (m, _b, mut raw) = start(vec![chat("click 200 300\ndone \"in the field\"\n")], "background", "windows");
    raw.clicks_blink = true;
    assert_eq!(ask(&mut raw, "click into the notes field")["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 1);
}

#[test]
fn a_model_that_writes_only_rejected_lines_is_stopped_after_five() {
    let (m, _b, mut raw) = start(vec![chat("click #99\ntype \"x\"\n")], "background", "windows");
    assert_eq!(ask(&mut raw, "save it")["data"]["state"], "stopped");
    assert_eq!((requests(&m), stop_message(&raw).0.as_str()), (5, "stuck"));
}

#[test]
fn a_sentence_that_starts_like_a_command_stops_nothing() {
    let reply = "Scroll down to find the prices.\nclick 300 300\n";
    let (_m, _b, mut raw) = start(vec![chat(reply), chat("done \"ok\"\n")], "background", "windows");
    raw.clicks_show = true;
    ask(&mut raw, "find the prices");
    assert_eq!(raw.acted(), ["click 300 300"]);
    // And a question stays a question.
    let reply = "say \"Which account?\"\nTask paused until you answer.\n";
    let (m, _b, mut raw) = start(vec![chat(reply)], "background", "windows");
    assert_eq!(ask(&mut raw, "log in")["data"]["state"], "done", "{:?}", raw.seen.last());
    assert_eq!(requests(&m), 1);
}

/// A caret ends the wait after a click, and the page it opened comes later.
#[test]
fn a_page_that_comes_after_the_caret_is_progress() {
    // A wizard's Next, the same click each turn; and other places each turn, for the count of turns without a change.
    for step in [0, 40] {
        let mut replies: Vec<Reply> = (0..7).map(|i| chat(&format!("click {} 300\n", 200 + i * step))).collect();
        replies.push(chat("done \"finished\"\n"));
        let (m, _b, mut raw) = start(replies, "background", "windows");
        raw.clicks_late = true;
        assert_eq!(ask(&mut raw, "finish the setup")["data"]["state"], "done", "{step}: {:?}", raw.seen.last());
        assert_eq!((requests(&m), raw.acted().len()), (8, 7), "{step}");
    }
}

#[test]
fn a_change_too_small_for_the_client_does_not_prove_that_typing_failed() {
    let (m, _b, mut raw) = start(vec![chat("type \"i\"\ndone \"typed it\"\n")], "background", "windows");
    raw.after_type = Some(Frame::Tiny);
    let end = ask(&mut raw, "type i into the notes");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 1, "it is not told to type it again");
}

#[test]
fn lines_after_a_rejected_line_do_not_run() {
    for bad in ["press #99", "click 5000 20", "press nosuchkey"] {
        let reply = format!("click 300 300\n{bad}\ntype \"x\"\npress return\ndone \"saved\"\n");
        let (m, _b, mut raw) = start(vec![chat(&reply), chat("done \"ok\"\n")], "background", "windows");
        raw.clicks_show = true;
        let end = ask(&mut raw, "save it");
        assert_eq!(end["data"]["state"], "done", "{bad}: {:?}", raw.seen);
        assert_eq!(raw.acted(), ["click 300 300"], "{bad}");
        assert_eq!(requests(&m), 2, "{bad}: the model was asked again");
        let ctx = context(&m, 1);
        assert!(ctx.contains(&format!("rejected '{bad}'")), "{ctx}");
        assert!(ctx.contains("The lines after the rejected line did not run"), "{ctx}");
        assert!(!ctx.contains("no valid command lines"), "{ctx}");
    }
}

#[test]
fn a_held_key_is_let_go_and_a_rejected_drawing_stops_nothing() {
    let (_m, _b, mut raw) =
        start(vec![chat("hold shift\nclick 5000 20\nclick 5 5\nrelease shift\n"), chat("done \"ok\"\n")], "drive", "windows");
    ask(&mut raw, "select it");
    assert_eq!(raw.acted(), ["hold shift", "release shift"]);
    // A drag under way goes on to where it was to end.
    let drag = "move 100 100\nhold mouse\nmove 5000 300\nclick 7 7\nmove 400 300\nrelease mouse\nmove 9 9\n";
    let (_m, _b, mut raw) = start(vec![chat(drag), chat("done \"ok\"\n")], "drive", "windows");
    ask(&mut raw, "drag it");
    assert_eq!(raw.acted(), ["move 100 100", "hold mouse", "move 400 300", "release mouse"]);
    let (m, _b, mut raw) =
        start(vec![chat("circle 5000 10 5\nnote \"cut\nclick 300 300\n"), chat("done \"ok\"\n")], "background", "windows");
    raw.clicks_show = true;
    ask(&mut raw, "show it");
    assert_eq!(raw.acted(), ["click 300 300"]);
    assert!(!context(&m, 1).contains("The lines after the rejected line did not run"), "{}", context(&m, 1));
}

#[test]
fn saying_with_a_rejected_action_does_not_end_the_task() {
    for reply in ["say \"I will click Save\"\nclick 5000 20\n", "click 5000 20\nsay \"Clicked it\"\n"] {
        let (m, _b, mut raw) = start(vec![chat(reply), chat("done \"ok\"\n")], "background", "windows");
        assert_eq!(ask(&mut raw, "save it")["data"]["state"], "done", "{:?}", raw.seen);
        assert_eq!(requests(&m), 2, "{reply}: the model was told of the rejection");
        assert!(context(&m, 1).contains("rejected 'click 5000 20'"), "{}", context(&m, 1));
    }
}

#[test]
fn a_line_refused_as_stale_is_no_repeat() {
    // A caret blinks at the target: no screen change, and no click ever ran.
    let (m, _b, mut raw) = start(vec![chat("click 200 300\n")], "background", "windows");
    (raw.clicks_blink, raw.refuse) = (true, vec![("click", "stale_target")]);
    assert_eq!(ask(&mut raw, "press play")["data"]["state"], "stopped");
    assert_eq!((requests(&m), raw.acted().len()), (5, 5), "each was tried, up to the cap");
    let (_, said) = stop_message(&raw);
    assert!(said.contains("the screen kept changing at its target, 5 tries in a row"), "{said}");
    assert!((1..5).all(|i| !context(&m, i).contains("exactly the same actions")), "{}", context(&m, 2));
}

#[test]
fn a_question_with_a_malformed_wait_is_still_a_question() {
    let question = "say \"Which account?\"\nwait for the user\n";
    let (m, _b, mut raw) = start(vec![chat(question)], "background", "windows");
    assert_eq!(ask(&mut raw, "log in")["data"]["state"], "done", "{:?}", raw.seen.last());
    assert_eq!(requests(&m), 1);
    // A wait that is too long is one: the model is told, and goes on waiting.
    let (m, _b, mut raw) =
        start(vec![chat("say \"Downloading\"\nwait 60000\n"), chat("done \"ok\"\n")], "background", "windows");
    ask(&mut raw, "download it");
    assert_eq!(requests(&m), 2);
    assert!(context(&m, 1).contains("rejected 'wait 60000'"), "{}", context(&m, 1));
    // Not when an action after it did not run.
    let reply = format!("{question}click 300 300\n");
    let (m, _b, mut raw) = start(vec![chat(&reply), chat("done \"ok\"\n")], "background", "windows");
    ask(&mut raw, "log in");
    assert_eq!(requests(&m), 2);
}

#[test]
fn a_target_that_never_holds_still_ends_the_task() {
    let stale = || chat("click 200 300\n");
    let (m, _b, mut raw) = start(vec![stale()], "background", "windows");
    (raw.clicks_show, raw.refuse) = (true, vec![("click", "stale_target")]);
    assert_eq!(ask(&mut raw, "press play")["data"]["state"], "stopped");
    assert_eq!(requests(&m), 5);
    let (code, said) = stop_message(&raw);
    assert_eq!(code, "stopped", "{said}");
    assert!(said.contains("click 200 300: the screen kept changing at its target, 5 tries in a row"), "{said}");
    let ctx = context(&m, 1);
    assert!(ctx.contains("The screen changed at the target of that line") && !ctx.contains("The user interrupted"), "{ctx}");

    // A line that ran in between starts the count again.
    let mut replies: Vec<Reply> = (0..4).map(|_| stale()).collect();
    replies.push(chat("click 900 300\n"));
    replies.extend((0..4).map(|_| stale()));
    replies.push(chat("done \"ok\"\n"));
    let (m, _b, mut raw) = start(replies, "background", "windows");
    (raw.clicks_show, raw.refuse) = (true, vec![("click 2", "stale_target")]);
    assert_eq!(ask(&mut raw, "press play")["data"]["state"], "done", "{:?}", raw.seen.last());
    assert_eq!(requests(&m), 10);
}

/// The model says done, the check says no, again and again: with room for 400
/// turns that would be 400 paid calls.
#[test]
fn a_done_the_check_never_accepts_ends_the_task() {
    let no = r#"{"needs_replan": 0.1, "step_done": 0.1}"#;
    let (m, _b, mut raw) = start_that(vec![chat("done \"booked it\"\n")], session_data("background", "windows"), no);
    let end = ask(&mut raw, "book the flight");
    assert_eq!(end["data"]["state"], "stopped");
    assert_eq!(requests(&m), 4);
    let (code, said) = stop_message(&raw);
    assert_eq!(code, "unverified", "{said}");
    assert!(said.contains("4 times in a row"), "{said}");
}

#[test]
fn a_model_that_only_looks_is_stopped_but_may_wait() {
    let (m, _b, mut raw) = start(vec![chat("inspect 100 100 300 300\n")], "background", "windows");
    assert_eq!(ask(&mut raw, "find the cheapest flight")["data"]["state"], "stopped");
    assert_eq!((requests(&m), stop_message(&raw).0.as_str()), (5, "stuck"));

    // A download takes a while: nothing moves, and that is fine.
    let mut replies: Vec<Reply> = (0..12).map(|_| chat("wait 1\n")).collect();
    replies.push(chat("done \"installed\"\n"));
    let (m, _b, mut raw) = start(replies, "background", "windows");
    let end = ask(&mut raw, "wait for the download");
    assert_eq!(end["data"]["state"], "done", "{:?}", raw.seen.last());
    assert_eq!(requests(&m), 13);
}

/// Dry-run only writes its commands down, so its screen never answers.
#[test]
fn a_dry_run_that_never_ends_is_stopped() {
    let (m, _b, mut raw) =
        start((0..40).map(|i| chat(&format!("click {} 300\n", 200 + i * 10))).collect(), "dry-run", "windows");
    assert_eq!(ask(&mut raw, "find the cheapest flight")["data"]["state"], "stopped");
    assert_eq!((requests(&m), stop_message(&raw).0.as_str()), (20, "stuck"));
}

/// The default decider (`local`) cannot see the screen, so it never says
/// whether a task is done. A `done` written in the same reply as an action was
/// written before its result was on screen: the model is shown it once more.
#[test]
fn a_done_written_with_an_action_is_confirmed_on_a_new_picture() {
    let local = |m: &Mock| brain_with(m, "{}", "local", "0.5");
    let windows = || session_data("background", "windows");
    let (m, _b, mut raw) = start_on(vec![chat("click 200 300\ndone \"saved\"\n"), chat("done \"saved\"\n")], windows(), local);
    raw.clicks_show = true;
    assert_eq!(ask(&mut raw, "save it")["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!((requests(&m), raw.acted().len()), (2, 1), "one more look, and no second click");
    let ctx = context(&m, 1);
    assert!(ctx.contains("You wrote done in the same reply as an action, so you have not seen its result."), "{ctx}");

    // The model sees that it is not done, and goes on.
    let replies = vec![chat("click 200 300\ndone \"saved\"\n"), chat("click 500 300\n"), chat("done \"saved\"\n")];
    let (m, _b, mut raw) = start_on(replies, windows(), local);
    raw.clicks_show = true;
    assert_eq!(ask(&mut raw, "save it")["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!((requests(&m), raw.acted().len()), (3, 2));

    // `done` alone, on a picture taken after the last action, needs no more turns; nor does one after only words.
    for first in ["click 200 300\n", "note \"seen\"\n"] {
        let (m, _b, mut raw) = start_on(vec![chat(first), chat("say \"Saved.\"\ndone \"saved\"\n")], windows(), local);
        raw.clicks_show = true;
        assert_eq!(ask(&mut raw, "save it")["data"]["state"], "done", "{:?}", raw.seen);
        assert_eq!(requests(&m), 2, "{first}");
        assert!(!context(&m, 1).contains("You wrote done"), "{}", context(&m, 1));
    }
}

#[test]
fn a_done_that_always_comes_with_another_action_ends_the_task_unverified() {
    let replies = (0..9).map(|i| chat(&format!("click {} 300\ndone \"saved\"\n", 200 + i * 40))).collect();
    let (m, _b, mut raw) = start_on(replies, session_data("background", "windows"), |m| brain_with(m, "{}", "local", "0.5"));
    raw.clicks_show = true;
    assert_eq!(ask(&mut raw, "save it")["data"]["state"], "stopped", "{:?}", raw.seen);
    assert_eq!(requests(&m), 4);
    let (code, said) = stop_message(&raw);
    assert_eq!(code, "unverified", "{said}");
    assert!(said.contains("without seeing the result of its last action") && said.contains("4 times in a row"), "{said}");
}

/// A weak model that writes its whole reply again when its `done` was not taken
/// would click, or type the text, four times.
#[test]
fn the_same_lines_written_with_done_again_run_once() {
    let local = |m: &Mock| brain_with(m, "{}", "local", "0.5");
    let cut_off = |r: &str| {
        sse(&[json!({"choices": [{"delta": {"content": r}}]}), json!({"choices": [{"delta": {}, "finish_reason": "length"}]})], true)
    };
    let task = |replies: &[&str]| {
        // One that does not end with a line break broke off there.
        let replies = replies.iter().map(|r| if r.ends_with('\n') { chat(r) } else { cut_off(r) }).collect();
        let (m, b, mut raw) = start_on(replies, session_data("background", "windows"), local);
        (raw.clicks_show, raw.presses_blink, raw.after_type) = (true, true, Some(Frame::Other));
        let state = ask(&mut raw, "greet them")["data"]["state"].as_str().unwrap().to_string();
        (m, b, raw, state)
    };
    let all = "click 200 300\ntype \"hello\"\ndone \"typed\"\n";
    let (m, _b, raw, state) = task(&[all; 9]);
    assert_eq!((state.as_str(), requests(&m), raw.acted().len()), ("stopped", 4, 2), "{:?}", raw.acted());
    let (code, said) = stop_message(&raw);
    assert!(code == "unverified" && said.contains("4 times in a row"), "{said}");
    assert!(context(&m, 1).contains("You wrote done in the same reply as an action"));
    for i in [2, 3] {
        let told = context(&m, i);
        assert!(told.contains("already ran and was not run again.") && told.contains("write it without done"), "{told}");
    }

    // It looks, and says so: done.
    let (m, _b, raw, state) = task(&[all, all, "done \"typed\"\n"]);
    assert_eq!((state.as_str(), requests(&m), raw.acted().len()), ("done", 3, 2));

    // One more Tab on purpose: written without `done` it runs, also after it was not run with it.
    let (tab, again) = ("press tab\ndone \"moved\"\n", "press tab\n");
    let (m, _b, raw, state) = task(&[tab, again, "done \"moved\"\n"]);
    assert_eq!((state.as_str(), requests(&m), raw.acted().len()), ("done", 3, 2));
    let (m, _b, raw, state) = task(&[tab, tab, again, "done \"moved\"\n"]);
    assert_eq!((state.as_str(), requests(&m), raw.acted().len()), ("done", 4, 2));

    // Not after a reply without a command, nor beside a line that cannot be read and stops nothing,
    // nor when the reply is cut off: nobody knows whether `done` was to follow.
    let (_m, _b, raw, state) = task(&[all, "Hm.\n", all, "done \"typed\"\n"]);
    assert_eq!((state.as_str(), raw.acted().len()), ("done", 2), "{:?}", raw.acted());
    let prose = "click 200 300\nClick on the button to finish.\ndone \"typed\"\n";
    let (_m, _b, raw, state) = task(&[prose, prose, "done \"typed\"\n"]);
    assert_eq!((state.as_str(), raw.acted().len()), ("done", 1), "{:?}", raw.acted());
    let (m, _b, raw, state) = task(&[all, "click 200 300\ntype \"hello\"\ndone \"ty", all, "done \"typed\"\n"]);
    assert_eq!((state.as_str(), requests(&m), raw.acted().len()), ("done", 4, 2), "{:?}", raw.acted());
    assert!(context(&m, 2).contains("already ran and was not run again."), "{}", context(&m, 2));

    // Lines that differ run, all of them and in order; so do the same ones with more after them.
    let other = "click 200 300\ntype \"hello, world\"\ndone \"typed\"\n";
    let (_m, _b, raw, state) = task(&[all, other, "done \"typed\"\n"]);
    assert_eq!((state.as_str(), raw.acted().len()), ("done", 4));
    assert!(raw.acted()[2].starts_with("click") && raw.acted()[3].contains("world"), "{:?}", raw.acted());
    let more = "click 200 300\ntype \"hello\"\npress tab\ndone \"typed\"\n";
    let (_m, _b, raw, state) = task(&[all, more, "done \"typed\"\n"]);
    assert_eq!((state.as_str(), raw.acted().len()), ("done", 5), "{:?}", raw.acted());
    let (_m, _b, raw, state) = task(&[all, "click 200 300\ndone \"typed\"\n", "done \"typed\"\n"]);
    assert_eq!((state.as_str(), raw.acted().len()), ("done", 3), "{:?}", raw.acted());
}

/// The lines are remembered only while nothing else is done; what does not act on the app is said again, and a wait is not waited for again.
#[test]
fn which_lines_written_again_with_done_run() {
    let start = |replies: &[&str]| {
        let replies = replies.iter().map(|r| chat(r)).collect();
        let (m, b, mut raw) = start_on(replies, session_data("background", "windows"), |m| brain_with(m, "{}", "local", "0.5"));
        raw.clicks_show = true;
        (m, b, raw)
    };
    let done = "done \"saved\"\n";
    let again = "click 200 300\ndone \"saved\"\n";
    let (_m, _b, mut raw) = start(&[again, "click 500 300\n", again, done, again, done]);
    assert_eq!(ask(&mut raw, "save it")["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(raw.acted().len(), 3, "another action came between");
    raw.seen.clear();
    assert_eq!(ask(&mut raw, "save it again")["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(raw.acted().len(), 1, "another task");

    // #2 of the next table: the same button is not pressed again, another one is.
    for (next, presses) in [("Go", 1), ("Save", 2)] {
        let press = "press #2\ndone \"saved\"\n";
        let (_m, _b, mut raw) = start(&[press, press, done]);
        raw.then_button = Some(next);
        assert_eq!(ask(&mut raw, "save it")["data"]["state"], "done", "{:?}", raw.seen);
        assert_eq!(raw.acted().len(), presses, "{next}: {:?}", raw.acted());
    }

    let both = "click 200 300\nclick 500 300\ndone \"saved\"\n";
    let (_m, _b, mut raw) = start(&[both, both, done]);
    raw.refuse = vec![("click 500", "uia: act: The element is not available.")];
    ask(&mut raw, "save it");
    assert_eq!(raw.acted().len(), 4, "one of them failed: {:?}", raw.acted());

    let waits = "click 200 300\nwait 20\nsay \"Saved.\"\ndone \"saved\"\n";
    let (_m, _b, mut raw) = start(&[waits, waits, done]);
    assert_eq!(ask(&mut raw, "save it")["data"]["state"], "done", "{:?}", raw.seen);
    let sent = |verb: &str| {
        let lines = raw.seen.iter().filter(|m| m["type"] == "computer.commands").flat_map(|m| m["data"]["cmds"].as_array().unwrap());
        lines.filter(|c| c["line"].as_str().is_some_and(|l| l.starts_with(verb))).count()
    };
    assert_eq!((sent("click"), sent("wait"), sent("say")), (1, 1, 2));
}

/// "Press Next twice": the second click is not run, and the model calls it done. The user hears it
/// where a done task is shown: in its notes, behind what the model said.
#[test]
fn a_wanted_repeat_that_was_left_out_does_not_end_silently() {
    let again = "click 640 700\ndone \"Pressed twice.\"\n";
    let done = "done \"Pressed twice.\"\n";
    let told = "(the actions it wrote a second time were not run again)";
    let start = |replies: Vec<Reply>| {
        let (m, b, mut raw) = start_on(replies, session_data("background", "windows"), |m| brain_with(m, "{}", "local", "0.5"));
        raw.clicks_show = true;
        (m, b, raw)
    };
    let (_m, _b, mut raw) = start([again, again, done, done].map(chat).to_vec());
    let end = ask(&mut raw, "press Next twice");
    assert_eq!((end["data"]["state"].as_str(), raw.acted().len()), (Some("done"), 1));
    assert_eq!(end["data"]["notes"], json!(["Pressed twice.", told]));
    assert!(!raw.seen.iter().any(|m| m["type"] == "error"), "no failure");
    raw.seen.clear();
    assert_eq!(ask(&mut raw, "is that all?")["data"]["notes"], json!(["Pressed twice."]), "another task");

    // Run after all: nothing was left out.
    let (_m, _b, mut raw) = start([again, again, "click 640 700\n", done].map(chat).to_vec());
    let end = ask(&mut raw, "press Next twice");
    assert_eq!((end["data"]["notes"].clone(), raw.acted().len()), (json!(["Pressed twice."]), 2));
    // Of two lines only one: the other still was.
    let both = "click 10 10\nclick 30 30\ndone \"x\"\n";
    let (_m, _b, mut raw) = start([both, both, "click 10 10\n", "done \"x\"\n"].map(chat).to_vec());
    assert_eq!(ask(&mut raw, "press them")["data"]["notes"], json!(["x", told]));
    // The first of two was, though the second ran after all.
    let (other, alone) = ("click 30 30\ndone \"x\"\n", "click 30 30\n");
    let (_m, _b, mut raw) = start([again, again, alone, other, other, alone, done].map(chat).to_vec());
    assert_eq!(ask(&mut raw, "press them")["data"]["notes"], json!(["Pressed twice.", told]));
    // Left out of a reply that was cut off.
    let cut = json!({"choices": [{"delta": {"content": "click 640 700\ndone \"Pr"}, "finish_reason": "length"}]});
    let (_m, _b, mut raw) = start(vec![chat(again), sse(&[cut], true), chat(done)]);
    assert_eq!(ask(&mut raw, "press Next twice")["data"]["notes"], json!(["Pressed twice.", told]));
}

/// What an action does at once (a button lights up, a letter appears) may not be all: the next model
/// request comes 300 ms after it at the soonest, also when a heartbeat says that nothing changed since.
#[test]
fn the_first_change_after_an_action_is_given_its_time() {
    for line in ["click 200 300\n", "type \"hello\"\n"] {
        let replies = vec![chat(line), chat("done \"ok\"\n")];
        let (_m, _b, mut raw) =
            start_on(replies, session_data("background", "windows"), |m| brain_with(m, "{}", "local", "0.5"));
        raw.lights_up = true;
        let start = Instant::now();
        assert_eq!(ask(&mut raw, "fill it in")["data"]["state"], "done", "{:?}", raw.seen);
        // A busy PC only makes it longer.
        assert!(start.elapsed() >= Duration::from_millis(300), "{line}: {:?}", start.elapsed());
    }
}

/// No turn follows in which the model could look: the user hears that the lines did not run.
#[test]
fn the_user_hears_of_lines_that_were_not_run() {
    let again = "click 200 300\ndone \"saved\"\n";
    let (_m, _b, mut raw) = start_on(vec![chat(again); 4], session_data("background", "windows"), |m| {
        brain_with(m, "{}", "local", "0.5")
    });
    raw.clicks_show = true;
    ask(&mut raw, "save it");
    assert_eq!(raw.acted().len(), 1);
    let (_, said) = stop_message(&raw);
    let not_run = "the actions it wrote a second time were not run again";
    assert_eq!(said.matches(not_run).count(), 1, "{said}");
    // A reply that is cut off on the last turn.
    let cut = json!({"choices": [{"delta": {"content": "click 200 300\ndone \"sa"}, "finish_reason": "length"}]});
    let (_m, _b, mut raw) = start_on(vec![chat(again), sse(&[cut], true)], session_data("background", "windows"), |m| {
        brain_of(m, "{}", "local", "0.5", 2)
    });
    raw.clicks_show = true;
    ask(&mut raw, "save it");
    assert_eq!(raw.acted().len(), 1);
    let (_, said) = stop_message(&raw);
    assert_eq!(said, format!("Stopped after 2 turns without finishing: {not_run}"));
    // Not in the last turn, but in one before it.
    let replies = [again, again, "wait 1\n"].map(chat).to_vec();
    let (_m, _b, mut raw) =
        start_on(replies, session_data("background", "windows"), |m| brain_of(m, "{}", "local", "0.5", 3));
    raw.clicks_show = true;
    ask(&mut raw, "save it");
    let (_, said) = stop_message(&raw);
    assert_eq!(said, format!("Stopped after 3 turns without finishing: {not_run}"));
}

/// Nothing was posted for a refused line, so nothing on screen can answer it:
/// the next model request does not wait for the screen. A call that may have
/// acted before it failed still gets the whole wait.
#[test]
fn a_line_that_was_never_posted_does_not_wait_for_the_screen() {
    let took = |line: &str, error: &'static str| {
        let replies = vec![chat(&format!("{line}\n")), chat("say \"It will not take it.\"\ndone \"blocked\"\n")];
        let (m, _b, mut raw) =
            start_on(replies, session_data("background", "windows"), |m| brain_with(m, ANSWERS, "fake", "1.5"));
        raw.refuse = vec![("click", error), ("press", error)];
        let start = Instant::now();
        assert_eq!(ask(&mut raw, "undo it")["data"]["state"], "done", "{:?}", raw.seen);
        assert_eq!(requests(&m), 2, "{line}");
        println!("{line} ({error}): {} ms for the task", start.elapsed().as_millis());
        start.elapsed()
    };
    for (line, error) in
        [("press control+z", NO_MODIFIERS), ("click 500 500", "no_target_app"), ("click 500 500", OFF_TARGET_UNSENT)]
    {
        let t = took(line, error);
        assert!(t < Duration::from_millis(1200), "{line}: {t:?}");
    }
    // The macOS client's Cmd+A may have set the selection before it could not confirm it, and the
    // older Windows client says `off_target_window` also when the window went away part way through a line.
    for error in ["uia: act: The element is not available.", "input: post: Access is denied.", "selection_unverified", "off_target_window"] {
        let t = took("click 500 500", error);
        assert!(t >= Duration::from_millis(1500), "{error}: {t:?}");
    }
}

/// A client whose capture is starting has no picture yet and refuses every
/// line until the first one, about five seconds later: one refusal, one wait.
#[test]
fn a_capture_that_takes_seconds_to_start_does_not_end_the_task() {
    let replies = vec![chat("press return\n"), chat("press return\n"), chat("done \"ok\"\n")];
    let (m, _b, mut raw) = start(replies, "background", "windows");
    raw.refuse = vec![("press", "stale_target")];
    raw.send("input.text.append", json!({"text": "send it"}));
    raw.run(|m| m["type"] == "computer.commands").expect("a line");
    std::thread::sleep(Duration::from_millis(5500));
    assert_eq!(requests(&m), 1, "no new request without a new picture");
    raw.refuse.clear();
    raw.later_frame(Frame::Other);
    assert_eq!(raw.run(ended).expect("an end")["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 3);
}

/// A click that shows nothing is waited for once, not after every turn that
/// follows it without an action.
#[test]
fn an_action_is_waited_for_once() {
    let replies = vec![chat("click 200 300\n"), chat("note \"a\"\n"), chat("note \"b\"\n"), chat("done \"ok\"\n")];
    let (m, _b, mut raw) =
        start_on(replies, session_data("background", "windows"), |m| brain_with(m, ANSWERS, "fake", "1.5"));
    let start = Instant::now();
    assert_eq!(ask(&mut raw, "look")["data"]["state"], "done", "{:?}", raw.seen);
    assert_eq!(requests(&m), 4);
    let t = start.elapsed();
    assert!(t >= Duration::from_millis(1500) && t < Duration::from_millis(3000), "{t:?}");
}

#[test]
fn an_element_that_never_holds_still_ends_the_task_too() {
    let (m, _b, mut raw) = start(vec![chat("press #2\n")], "background", "windows");
    // The client reads the element again before it presses: the brain does not compare its pixels.
    raw.refuse = vec![("press", "stale_target")];
    raw.presses_blink = true;
    assert_eq!(ask(&mut raw, "press play")["data"]["state"], "stopped", "{:?}", raw.seen);
    assert_eq!((requests(&m), raw.acted().len()), (5, 5));
    let (_, said) = stop_message(&raw);
    assert!(said.contains("press #2: the screen kept changing at its target, 5 tries in a row"), "{said}");
}

/// `clock.report`: what the brain measured itself is in it, and the time the
/// app took to answer comes in a second report.
#[test]
fn a_steps_clocks_are_filled_in() {
    let (_m, _b, mut raw) = start(vec![chat("click 200 300\n"), chat("done \"ok\"\n")], "background", "windows");
    raw.clicks_show = true;
    assert_eq!(ask(&mut raw, "save it")["data"]["state"], "done", "{:?}", raw.seen);
    let id = raw.seen.iter().find(|m| m["type"] == "computer.commands").unwrap()["data"]["cmds"][0]["cmd_id"].clone();
    let of_click: Vec<&Value> =
        raw.seen.iter().filter(|m| m["type"] == "clock.report" && m["data"]["cmd_id"] == id).map(|m| &m["data"]).collect();
    for clock in ["obs", "net", "inf", "line", "disp"] {
        assert!(of_click[0][clock].as_f64().is_some_and(|ms| ms >= 0.0), "{clock}: {of_click:?}");
    }
    assert!(of_click[0]["app"].is_null(), "not known yet: {of_click:?}");
    let last = of_click.last().unwrap();
    assert!(last["app"].as_f64().is_some_and(|ms| ms >= 0.0) && last["fb"].as_f64().is_some_and(|ms| ms >= 0.0), "{of_click:?}");
}

/// The client lets go of what it holds when a line fails, whatever the error
/// says: with a button down, a refusal puts a move and a button-up in the app.
#[test]
fn a_refusal_while_a_button_is_held_still_waits_for_the_screen() {
    for (first, held) in [("move 300 300\nhold mouse\nmove 400 300\n", true), ("move 300 300\n", false)] {
        let replies = vec![chat(first), chat("press control+z\n"), chat("say \"No.\"\ndone \"blocked\"\n")];
        let (m, _b, mut raw) =
            start_on(replies, session_data("background", "windows"), |m| brain_with(m, ANSWERS, "fake", "1.5"));
        raw.refuse = vec![("press", NO_MODIFIERS)];
        let start = Instant::now();
        assert_eq!(ask(&mut raw, "drag it")["data"]["state"], "done", "{:?}", raw.seen);
        let t = start.elapsed();
        println!("a refusal, held {held}: {} ms for the task", t.as_millis());
        assert_eq!((requests(&m), t >= Duration::from_millis(3000)), (3, held), "{t:?}");
    }
}

/// Letting go ends a drag: what it did is waited for like any action.
#[test]
fn a_release_is_waited_for_before_the_done_after_it() {
    for (decider, asked) in [("fake", 2), ("local", 3)] {
        let done = "done \"moved\"\n";
        let replies = vec![chat("move 300 300\nhold mouse\nmove 400 300\n"), chat(&format!("release mouse\n{done}")), chat(done)];
        let (m, _b, mut raw) =
            start_on(replies, session_data("background", "windows"), |m| brain_with(m, ANSWERS, decider, "1.5"));
        let start = Instant::now();
        assert_eq!(ask(&mut raw, "drag it")["data"]["state"], "done", "{:?}", raw.seen);
        let t = start.elapsed();
        assert_eq!(requests(&m), asked, "{decider}");
        assert!(t >= Duration::from_millis(3000), "{decider}: {t:?}");
    }
}
