//! skynet-brain on the wire: the handshake rules, error events, the confirm
//! flow and Guide mode, with every brain frame checked against the protocol
//! types (`skynet-protocol`). Scripted replies come from
//! SKYNET_FAKE_SCRIPT_FILE; nothing leaves 127.0.0.1.

use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use skynet_client_core::fakes;
use skynet_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use skynet_client_core::protocol::{BRAIN_TO_CLIENT, BrainEvent, Mode, brain};
use skynet_client_core::safety::ConfirmPolicy;
use skynet_client_core::transport::WsTransport;
use skynet_client_core::{Client, ClientConfig};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};

struct Brain {
    child: Child,
    port: String,
    _dir: Option<std::path::PathBuf>,
}

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(d) = &self._dir {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

fn start(script: Option<&str>) -> Brain {
    start_with(script, &[])
}

fn start_with(script: Option<&str>, args: &[&str]) -> Brain {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port"]).args(args);
    cmd.env("USERPROFILE", test_home()).env("HOME", test_home());
    let mut dir = None;
    match script {
        Some(s) => {
            let d = std::env::temp_dir().join(format!("skynet-brain-test-{}-{}", std::process::id(), rand_tag()));
            std::fs::create_dir_all(&d).unwrap();
            let f = d.join("script.txt");
            std::fs::write(&f, s).unwrap();
            cmd.args(["--provider", "fake:scripted"]).env("SKYNET_FAKE_SCRIPT_FILE", &f);
            dir = Some(d);
        }
        None => {
            cmd.env_remove("SKYNET_FAKE_SCRIPT_FILE");
        }
    }
    let mut child = cmd
        .env_remove("SKYNET_FAKE_ANSWERS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain { child, port, _dir: dir }
}

fn rand_tag() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("{t}-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

impl Brain {
    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}/v1/session", self.port)
    }

    fn raw(&self, path: &str) -> WebSocket<TcpStream> {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", self.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let url = format!("ws://127.0.0.1:{}{path}", self.port);
        tungstenite::client::client(url, stream).unwrap().0
    }
}

/// Every text frame the brain sends parses as a brain event, and the
/// payloads the clients do not decode match the brain-side protocol types.
fn check_frame(text: &str) -> Value {
    let v: Value = serde_json::from_str(text).unwrap();
    let kind = v["type"].as_str().unwrap();
    assert!(BRAIN_TO_CLIENT.contains(&kind), "{kind}");
    assert!(v["id"].as_str().unwrap().starts_with("evt_") && v["session"].is_string() && v["ts"].is_number());
    BrainEvent::parse(text).unwrap_or_else(|e| panic!("{e}: {text}"));
    let data = v["data"].clone();
    let ok = match kind {
        "computer.safety.started" | "computer.safety.finished" => {
            serde_json::from_value::<brain::SafetyEvent>(data).map(|_| ()).map_err(|e| e.to_string())
        }
        "clock.report" => serde_json::from_value::<brain::ClockReport>(data).map(|_| ()).map_err(|e| e.to_string()),
        "ink.draw" => serde_json::from_value::<brain::InkDraw>(data).map(|_| ()).map_err(|e| e.to_string()),
        "live.state" => serde_json::from_value::<brain::LiveState>(data).map(|_| ()).map_err(|e| e.to_string()),
        _ => Ok(()),
    };
    ok.unwrap_or_else(|e| panic!("{kind}: {e}: {text}"));
    v
}

fn send(ws: &mut WebSocket<TcpStream>, kind: &str, data: Value) {
    let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
    ws.send(Message::text(env.to_string())).unwrap();
}

/// Frames until one of `kind` (or the socket closes: None).
fn until(ws: &mut WebSocket<TcpStream>, kind: &str) -> Option<Value> {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        match ws.read() {
            Ok(Message::Text(t)) => {
                let v = check_frame(t.as_str());
                if v["type"] == kind {
                    return Some(v);
                }
            }
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
    panic!("no {kind}");
}

fn create(mode: &str, extra: Value) -> Value {
    let mut d = json!({"client": "test/0.1", "modes": ["dry-run", mode], "mode": mode,
                       "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 720.0, "scale": 1.0, "origin": [0.0, 0.0]}]});
    for (k, v) in extra.as_object().unwrap() {
        d[k] = v.clone();
    }
    d
}

#[test]
fn only_session_create_on_the_session_path_opens_a_session() {
    let b = start(None);
    let mut ws = b.raw("/other");
    assert!(until(&mut ws, "session.created").is_none(), "wrong path is closed");
    let mut ws = b.raw("/v1/session");
    send(&mut ws, "input.text.append", json!({"text": "hi"}));
    assert!(until(&mut ws, "session.created").is_none(), "first event must be session.create");
    let mut ws = b.raw("/v1/session");
    send(&mut ws, "session.create", create("dry-run", json!({"bogus": 1})));
    assert!(until(&mut ws, "session.created").is_none(), "unknown fields are refused");
    let mut ws = b.raw("/v1/session");
    send(&mut ws, "session.create", create("drive", json!({"drive_consent": true})));
    assert!(until(&mut ws, "session.created").is_none(), "drive without the brain's consent");
}

/// The head of the brain's answer to a WebSocket handshake for the session
/// path that also carries the header lines `more`.
fn handshake(b: &Brain, more: &str) -> String {
    use std::io::Write;
    let mut stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let ask = format!(
        "GET /v1/session HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: abcdefghijklmnopqrstuw==\r\n{more}\r\n",
        b.port
    );
    stream.write_all(ask.as_bytes()).unwrap();
    let mut head = String::new();
    let mut lines = BufReader::new(stream);
    while lines.read_line(&mut head).is_ok_and(|n| n > 0) && !head.ends_with("\r\n\r\n") {}
    head
}

/// A page in the person's own browser can open a WebSocket to 127.0.0.1, and a
/// browser names the page in `Origin` on every such handshake; the apps send
/// no such header. The brain refuses a page before it reads a message, as the
/// Python brain does, and the app's own client connects as before.
#[test]
fn a_web_page_cannot_open_a_session() {
    let b = start(None);
    for origin in ["https://example.invalid", "http://127.0.0.1:8765", "http://localhost", "null", ""] {
        let head = handshake(&b, &format!("Origin: {origin}\r\n"));
        assert!(head.starts_with("HTTP/1.1 403 "), "{origin:?}: {head:?}");
    }
    assert!(handshake(&b, "").starts_with("HTTP/1.1 101 "), "a program that is no browser");
    // The client the tray app and the Linux client are built on.
    let (backends, _h) = fakes::backends(Some(APP));
    let t = WsTransport::connect(&b.url(), Duration::from_secs(5)).unwrap();
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), t, backends);
    c.start(Duration::from_secs(5)).unwrap();
}

#[test]
fn bad_events_get_an_error_and_the_session_stays_open() {
    let b = start(None);
    let mut ws = b.raw("/v1/session");
    send(&mut ws, "session.create", create("dry-run", json!({})));
    let c = until(&mut ws, "session.created").unwrap();
    assert_eq!(c["data"]["brain"], "skynet/0.2");
    assert_eq!(c["data"]["provider"], "fake:demo");
    send(&mut ws, "task.finish", json!({"task_id": 99}));
    assert_eq!(until(&mut ws, "error").unwrap()["data"]["code"], "bad_event");
    send(&mut ws, "say", json!({"text": "x"}));
    assert_eq!(until(&mut ws, "error").unwrap()["data"]["code"], "bad_event");
    send(&mut ws, "ax.elements", json!({"table": "t1", "frame_seq": 1, "frame": [10, 10], "elements": []}));
    assert_eq!(until(&mut ws, "error").unwrap()["data"]["code"], "bad_event", "tables need a target app");
    send(&mut ws, "live.start", json!({}));
    assert_eq!(until(&mut ws, "live.state").unwrap()["data"]["on"], false);
    send(&mut ws, "input.audio.end", json!({}));
    assert_eq!(until(&mut ws, "error").unwrap()["data"]["code"], "audio_empty", "nothing was recorded");
    ws.send(Message::binary(vec![9u8; 20])).unwrap();
    assert_eq!(until(&mut ws, "error").unwrap()["data"]["code"], "bad_event", "unknown media kind");
}

/// A frame of the whole display 1 (1280x720 points), 1280x800 pixels.
fn frame(ws: &mut WebSocket<TcpStream>, seq: u32) {
    let mut bin = vec![1u8];
    bin.extend((f64::from(seq) * 0.1).to_be_bytes());
    bin.extend(seq.to_be_bytes());
    bin.extend(fakes::FIXTURE_JPEG);
    ws.send(Message::binary(bin)).unwrap();
    send(ws, "media.frame.meta", json!({"seq": seq, "width": 1280, "height": 800, "display": 1, "scale": 1.0}));
}

/// The lines of the next request, each answered as done.
fn lines_of(ws: &mut WebSocket<TcpStream>) -> Vec<String> {
    let v = until(ws, "computer.commands").unwrap();
    let cmds = v["data"]["cmds"].as_array().unwrap();
    let results: Vec<Value> = cmds.iter().map(|c| json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0})).collect();
    send(ws, "computer.command.results", json!({"results": results}));
    cmds.iter().map(|c| c["line"].as_str().unwrap().to_string()).collect()
}

/// "click" and "scroll down" land where the pointer was when the person asked,
/// for that request only. A client that sends no pointer (an older one) and
/// one that sends its state without one work as before.
#[test]
fn an_instant_click_lands_where_the_pointer_was_with_that_request() {
    let b = start(None);
    let mut ws = b.raw("/v1/session");
    send(&mut ws, "session.create", create("dry-run", json!({})));
    assert_eq!(until(&mut ws, "session.created").unwrap()["data"]["request_pointer"], true);
    send(&mut ws, "client.state", json!({"held": [], "frontmost_app": null}));
    send(&mut ws, "client.state", json!({"held": [], "frontmost_app": null, "pointer": {"x": 5, "y": 5}}));
    frame(&mut ws, 1);
    send(&mut ws, "input.text.append", json!({"text": "click", "pointer": {"x": 640, "y": 360}}));
    assert_eq!(lines_of(&mut ws), ["click 640 400"]);
    let done = |ws: &mut WebSocket<TcpStream>| while until(ws, "task.updated").unwrap()["data"]["state"] != "done" {};
    done(&mut ws);
    // Nothing of that pointer, nor of the state's, is left for the next one;
    // and off that display it is not over the screen the brain sees.
    // (Told of the end of a task, the brain may still be ending its thread and
    // refuse the next request for a moment: asked again then.)
    for refused in [json!({"text": "click"}), json!({"text": "click", "pointer": {"x": -10, "y": 360}})] {
        let e = (0..100)
            .find_map(|_| {
                send(&mut ws, "input.text.append", refused.clone());
                let e = until(&mut ws, "error").unwrap();
                if e["data"]["code"] != "bad_event" {
                    return Some(e);
                }
                std::thread::sleep(Duration::from_millis(20));
                None
            })
            .expect("the brain stayed busy");
        assert_eq!(e["data"]["code"], "instant", "{e}");
        assert!(e["data"]["message"].as_str().unwrap().contains("pointer"), "{e}");
    }
    std::thread::sleep(Duration::from_millis(300));
    send(&mut ws, "input.text.append", json!({"text": "scroll down", "pointer": {"x": 128, "y": 72}}));
    assert!(lines_of(&mut ws)[0].starts_with("scroll 128 80 "));
    done(&mut ws);
    send(&mut ws, "input.audio.end", json!({"pointer": {"x": 1, "y": 1}}));
    assert_eq!(until(&mut ws, "error").unwrap()["data"]["code"], "audio_empty");
    send(&mut ws, "input.audio.end", json!({"pointer": {"x": 1}}));
    assert_eq!(until(&mut ws, "error").unwrap()["data"]["code"], "bad_event");
}

#[test]
fn the_scripted_planner_never_acts_outside_dry_run_without_a_target_app() {
    let b = start(None);
    let mut ws = b.raw("/v1/session");
    send(&mut ws, "session.create", create("background", json!({})));
    until(&mut ws, "session.created").unwrap();
    send(&mut ws, "input.text.append", json!({"text": "show me a dry run"}));
    assert_eq!(until(&mut ws, "error").unwrap()["data"]["code"], "dry_run_only");
}

fn transcript(script: &str, mode: Mode, confirm: ConfirmPolicy, request: &str) -> (Client<WsTransport>, String) {
    transcript_with(script, mode, confirm, request, false)
}

/// `overlay`: the client draws (an overlay set, so it offers `draw`).
fn transcript_with(
    script: &str,
    mode: Mode,
    confirm: ConfirmPolicy,
    request: &str,
    overlay: bool,
) -> (Client<WsTransport>, String) {
    let b = start(Some(script));
    let (backends, h) = fakes::backends(Some(APP));
    h.tree.borrow_mut().push(AxNode {
        role: "button".into(),
        title: Some("Send".into()),
        enabled: true,
        owner: Some(APP),
        rect: [600, 300, 80, 30],
        ..Default::default()
    });
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = mode;
    cfg.confirm = confirm;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let t = WsTransport::connect(&b.url(), Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, backends);
    if overlay {
        c.set_overlay(Box::new(NoOverlay));
    }
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text(request).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let mut state = String::new();
    while Instant::now() < end && state.is_empty() {
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
            && (t.state == "done" || t.state == "stopped")
        {
            state = t.state;
        }
    }
    drop(b);
    (c, state)
}

#[test]
fn a_click_on_send_asks_and_runs_once_approved() {
    // A last line that is a click on a screen that never changes is not done
    // (public #624), so the script ends with typing.
    let script = "click 640 315\ntype \"ok\"\ndone \"sent\"\n";
    let (c, state) = transcript(script, Mode::Background, ConfirmPolicy::Approve, "send it");
    assert_eq!(state, "done", "{:?}", c.log);
    // The client logs the command id and the gate's reason, never the summary (it may hold a password).
    assert!(
        c.log.iter().any(|l| l.starts_with("confirm true: c_") && l.ends_with("(target is button \"Send\")")),
        "{:?}",
        c.log
    );
    assert_eq!(c.results.len(), 3, "{:?}", c.results);
    assert_eq!(c.results[0].observed.as_ref().unwrap()["via"], "pid-events");
}

#[test]
fn a_denied_confirmation_stops_the_task_before_the_click() {
    let script = "click 640 315\ndone \"sent\"\n";
    let (c, state) = transcript(script, Mode::Background, ConfirmPolicy::Deny, "send it");
    assert_eq!(state, "stopped");
    assert!(c.results.is_empty(), "nothing ran: {:?}", c.results);
    assert!(c.log.iter().any(|l| l.contains("brain error stopped")), "{:?}", c.log);
}

#[test]
fn dry_run_never_asks_and_shell_text_is_denied() {
    let (c, state) = transcript("click 640 315\ndone \"sent\"\n", Mode::DryRun, ConfirmPolicy::Deny, "send it");
    assert_eq!(state, "done");
    assert!(!c.log.iter().any(|l| l.starts_with("confirm")), "{:?}", c.log);
    let (c, state) = transcript("type \"sudo rm -rf /\"\ndone\n", Mode::DryRun, ConfirmPolicy::Deny, "clean up");
    assert_eq!(state, "stopped");
    assert!(c.results.is_empty(), "the denied line never reached the client: {:?}", c.results);
}

#[test]
fn guide_mode_explains_and_never_acts() {
    let script = "click 640 315\nsay \"The Send button is at the top right.\"\ndone \"explained\"\n";
    let (c, state) = transcript(script, Mode::Guide, ConfirmPolicy::Deny, "where is send?");
    assert_eq!(state, "done", "{:?}", c.log);
    assert!(c.said.iter().any(|s| s.contains("Send button")));
    assert!(
        c.results.iter().all(|r| r.observed.as_ref().is_some_and(|o| o["via"] == "noop")),
        "only say and done reached the client: {:?}",
        c.results
    );
}

/// An overlay that draws nothing: the client then offers `draw`, as the app's does.
struct NoOverlay;

impl skynet_client_core::draw::Overlay for NoOverlay {
    fn update(&mut self, _: &skynet_client_core::draw::Scene, _: f64, _: skynet_client_core::draw::Companion, _: Option<(f64, f64)>) {}
}

#[test]
fn guide_mode_points_and_draws() {
    let b = start(Some("circle 640 315 24 \"Send\"\ndone \"shown\"\n"));
    let (backends, _h) = fakes::backends(Some(APP));
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::Guide;
    let t = WsTransport::connect(&b.url(), Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, backends);
    c.set_overlay(Box::new(NoOverlay));
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text("where is send?").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let mut state = String::new();
    while Instant::now() < end && state.is_empty() {
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
            && (t.state == "done" || t.state == "stopped")
        {
            state = t.state;
        }
    }
    assert_eq!(state, "done", "{:?}", c.log);
    assert!(
        c.results.iter().any(|r| r.observed.as_ref().is_some_and(|o| o["via"] == "overlay")),
        "the drawing reached the overlay in Guide: {:?}",
        c.results
    );
}

#[test]
fn drawings_reach_the_overlay_and_never_ask() {
    // An element drawing, an alias (`rect` is box), the answer card, clear.
    let script = "box #1 \"Send\"\nrect 600 300 80 30\nanswer \"Send is at the top right.\"\nclear\ndone \"shown\"\n";
    for mode in [Mode::DryRun, Mode::Background] {
        let (c, state) = transcript_with(script, mode, ConfirmPolicy::Deny, "where is send?", true);
        assert_eq!(state, "done", "{mode:?}: {:?}", c.log);
        assert!(!c.log.iter().any(|l| l.starts_with("confirm")), "{:?}", c.log);
        let via: Vec<String> =
            c.results.iter().map(|r| r.observed.as_ref().map_or("error".into(), |o| o["via"].to_string())).collect();
        assert_eq!(via[..4], ["\"overlay\""; 4], "{mode:?}: {:?}", c.results);
        assert!(c.scene.items.is_empty(), "clear took the drawings down");
    }
    // Without an overlay the client offers no `draw`: only plain ink goes out.
    let script = "box #1 \"Send\"\nsay \"Top right.\"\ndone \"shown\"\n";
    let (c, state) = transcript(script, Mode::DryRun, ConfirmPolicy::Deny, "where?");
    assert_eq!(state, "done", "{:?}", c.log);
    assert_eq!(c.results.len(), 2, "say and done only: {:?}", c.results);
}

#[test]
fn instant_commands_run_without_the_model() {
    let (c, state) = transcript("done \"unused\"\n", Mode::DryRun, ConfirmPolicy::Deny, "scroll down");
    assert_eq!(state, "done", "{:?}", c.log);
    assert_eq!(c.results.len(), 1);
    assert!(c.results[0].observed.as_ref().unwrap()["planned"].to_string().contains("scroll"));
}

#[test]
fn a_session_run_log_replays_with_its_timing_table() {
    let runs = test_home().join("runs");
    let runs_arg = runs.to_string_lossy().into_owned();
    let b = start_with(Some("click 640 315\ndone \"clicked\"\n"), &["--runs-dir", &runs_arg]);
    let (backends, _h) = fakes::backends(Some(APP));
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::DryRun;
    cfg.scope = CaptureScope::Private { display: 1, binding: APP, name: "FixtureApp".into() };
    let t = WsTransport::connect(&b.url(), Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text("send it").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let mut state = String::new();
    while Instant::now() < end && state.is_empty() {
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
            && (t.state == "done" || t.state == "stopped")
        {
            state = t.state;
        }
    }
    assert_eq!(state, "done", "{:?}", c.log);
    drop(b);
    let logs: Vec<_> = std::fs::read_dir(&runs).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(logs.len(), 1, "one log per session: {logs:?}");
    let text = std::fs::read_to_string(&logs[0]).unwrap();
    let events: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let kinds: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    for k in ["task_start", "turn", "turn_done", "timing", "run_done"] {
        assert!(kinds.contains(&k), "{k} in {kinds:?}");
    }
    assert!(text.lines().all(|l| l.starts_with("{\"t\":")), "t comes first");
    let timing = events.iter().find(|e| e["type"] == "timing").unwrap();
    assert_eq!(timing["command"], "click 640 315");
    assert!(timing["clocks"]["observation"].is_number() && timing["clocks"]["total"].is_number(), "{timing}");
    let done = events.iter().find(|e| e["type"] == "run_done").unwrap();
    assert_eq!((done["status"].as_str(), done["commands"].as_u64()), (Some("done"), Some(2)));
    let (mut out, mut err) = (vec![], vec![]);
    assert_eq!(skynet_brain::cli::replay(&runs, &mut out, &mut err), 0, "{}", String::from_utf8_lossy(&err));
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("| click 640 315") && out.contains("done: clicked"), "{out}");
    assert!(out.lines().any(|l| l.starts_with("1.1 ") && l.contains("click 640 315")), "{out}");
}

/// A fresh, empty home folder for one test brain.
fn test_home() -> std::path::PathBuf {
    // A counter, not the clock: parallel tests can read the same instant.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("skynet-test-home-{}-{t}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}
