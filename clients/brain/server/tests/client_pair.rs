//! The brain and the real Rust client together (`skynet-client-core` with
//! its fake OS backends), over a loopback WebSocket: what the password-field
//! floor of the client and the brain's questions do as a pair. The client
//! posts nothing anywhere (the fake input records it); the model is a local
//! mock (`ollama:`). Every event the client receives, every request the
//! model gets and everything the brain writes down (its run logs, its own
//! log and its home folder) is read back.

mod common;

use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use common::{Mock, Reply, serve, sse};
use serde_json::{Value, json};
use skynet_client_core::fakes::{self, FakeHandles};
use skynet_client_core::plan::PlannedEvent;
use skynet_client_core::privacy::{AxNode, CaptureScope, TargetBinding, WindowInfo};
use skynet_client_core::protocol::{BrainEvent, CONFIRM_SECURE_ENTRY, FocusKind, Mode};
use skynet_client_core::safety::ConfirmPolicy;
use skynet_client_core::transport::{Incoming, Transport, WsTransport};
use skynet_client_core::{Client, ClientConfig};

const APP: TargetBinding = TargetBinding { pid: 4242, start_time: 1 };

struct Brain {
    child: Child,
    url: String,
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
    let d = std::env::temp_dir().join(format!("skynet-pair-{}-{t}-{n}", std::process::id()));
    std::fs::create_dir_all(d.join(".skynet")).unwrap();
    d
}

/// The brain with a run log and its own log in its home, every risk score 0
/// (nothing asks but the password field), and no Drive without its owner.
fn brain(m: &Mock) -> Brain {
    let home = home();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port", "--provider", "ollama:test", "--decider", "fake"]);
    cmd.arg("--runs-dir").arg(home.join("runs"));
    cmd.env("USERPROFILE", &home).env("HOME", &home);
    cmd.env_remove("SKYNET_DATA_DIR").env_remove("SKYNET_MCP_TOKEN").env_remove("SKYNET_DRIVE_ALLOWED");
    cmd.env_remove("SKYNET_OWNER_TOKEN").env_remove("SKYNET_PROVIDER");
    cmd.env("SKYNET_OLLAMA_BASE_URL", format!("{}/v1", m.base));
    cmd.env("SKYNET_FAKE_ANSWERS", r#"{"needs_replan": 0.1, "step_done": 0.9, "risk": 0.0}"#);
    cmd.env("SKYNET_APP_RESPONSE_TIMEOUT_S", "0.5");
    let log = std::fs::File::create(home.join("brain.log")).unwrap();
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::from(log)).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain { child, url: format!("ws://127.0.0.1:{port}/v1/session"), home }
}

/// Every file under `dir`, as text.
fn all_files(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            all_files(&p, out);
        } else {
            out.push((p.clone(), String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default()).into_owned()));
        }
    }
}

/// The model's reply, streamed.
fn chat(text: &str) -> Reply {
    let events: Vec<Value> = text
        .as_bytes()
        .chunks(9)
        .map(|c| json!({"choices": [{"delta": {"content": String::from_utf8_lossy(c)}}]}))
        .collect();
    sse(&events, true)
}

/// The WebSocket, keeping every text event the brain sent the client.
struct Recording {
    ws: WsTransport,
    got: Rc<RefCell<Vec<String>>>,
}

impl Transport for Recording {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.ws.send_text(text)
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.ws.send_binary(bytes)
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        let m = self.ws.recv(timeout)?;
        if let Some(Incoming::Text(t)) = &m {
            self.got.borrow_mut().push(t.clone());
        }
        Ok(m)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Answer {
    No,
    Yes,
}

/// One task with the real client in Background, bound to a fake app.
struct Run {
    client: Client<Recording>,
    h: FakeHandles,
    got: Rc<RefCell<Vec<String>>>,
    state: String,
}

fn run(b: &Brain, mode: Mode, answer: Answer, tells: bool, focus: FocusKind, after_tab: Option<FocusKind>, ask: &str) -> Run {
    let (backends, h) = fakes::backends(Some(APP));
    *h.tells_focus_kind.borrow_mut() = tells;
    *h.focus_kind.borrow_mut() = focus;
    *h.focus_after_tab.borrow_mut() = after_tab;
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = mode;
    cfg.platform = Some("windows".into());
    cfg.scope = CaptureScope::Private { display: 1, binding: APP, name: "FixtureApp".into() };
    cfg.confirm = if answer == Answer::Yes { ConfirmPolicy::Approve } else { ConfirmPolicy::Deny };
    let got: Rc<RefCell<Vec<String>>> = Rc::default();
    let t = Recording { ws: WsTransport::connect(&b.url, Duration::from_secs(5)).unwrap(), got: got.clone() };
    let mut c = Client::new(cfg, t, backends);
    c.start(Duration::from_secs(5)).unwrap();
    c.capture_once().unwrap();
    c.send_text(ask).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    let mut last = Instant::now();
    let state = loop {
        assert!(Instant::now() < end, "the task did not end: {:?} {:?}", c.log, c.results);
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(50)).unwrap()
            && (t.state == "done" || t.state == "stopped")
        {
            break t.state;
        }
        if last.elapsed() > Duration::from_millis(400) {
            c.capture_once().unwrap();
            last = Instant::now();
        }
    };
    // Whatever the brain still sends after the end (its notes, the label).
    let quiet = Instant::now() + Duration::from_millis(600);
    while Instant::now() < quiet {
        c.pump(Duration::from_millis(50)).unwrap();
    }
    Run { client: c, h, got, state }
}

impl Run {
    /// The text the fake input typed, one entry per post.
    fn typed(&self) -> Vec<String> {
        self.h
            .posted
            .borrow()
            .iter()
            .filter_map(|(_, e)| match e {
                PlannedEvent::Unicode { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// Every event the brain sent, parsed.
    fn events(&self) -> Vec<Value> {
        self.got.borrow().iter().map(|t| serde_json::from_str(t).unwrap()).collect()
    }

    /// The lines the client was sent, with their `secure_ok`.
    fn lines(&self) -> Vec<(String, bool)> {
        self.events()
            .iter()
            .filter(|e| e["type"] == "computer.commands")
            .flat_map(|e| e["data"]["cmds"].as_array().cloned().unwrap_or_default())
            .map(|c| (c["line"].as_str().unwrap_or_default().to_string(), c["secure_ok"] == json!(true)))
            .collect()
    }

    /// The confirm pills: (summary, the reason the client logged).
    fn asked(&self) -> Vec<String> {
        self.events()
            .iter()
            .filter(|e| e["type"] == "confirm.request")
            .map(|e| e["data"]["summary"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

/// `secret` is nowhere but in the lines sent to the client: not in any other
/// event, the client's log, the model's requests, nor anything the brain
/// wrote (run logs, its own log, its home).
fn kept_nowhere(r: &Run, b: &Brain, m: &Mock, secret: &str, what: &str) {
    for e in r.events() {
        if e["type"] == "computer.commands" {
            continue;
        }
        assert!(!e.to_string().contains(secret), "{what}: told the client {e}");
    }
    for l in &r.client.log {
        assert!(!l.contains(secret), "{what}: the client's log {l}");
    }
    for (i, req) in m.requests.lock().unwrap().iter().enumerate() {
        assert!(!req.body.contains(secret), "{what}: the model heard it in request {i}");
    }
    let mut files = Vec::new();
    all_files(&b.home, &mut files);
    assert!(files.iter().any(|(p, _)| p.ends_with("brain.log")), "{what}: {files:?}");
    assert!(files.iter().any(|(p, _)| p.starts_with(b.home.join("runs"))), "{what}: no run log: {:?}", files.iter().map(|f| &f.0).collect::<Vec<_>>());
    for (p, text) in files {
        assert!(!text.contains(secret), "{what}: {} holds it:\n{text}", p.display());
    }
}

/// The model clicks a password field and types the
/// password in the same reply. A client that reports the focus kind is asked
/// before the line goes; one that reports nothing refuses it (its floor), and
/// the brain asks then. No types nothing; yes types it once, into the field.
/// The text is never in an event other than the line, nor in anything the
/// brain or the client keeps, nor told to the model.
#[test]
fn a_password_typed_after_a_click_is_typed_only_on_yes_and_kept_nowhere() {
    for tells in [true, false] {
        for answer in [Answer::No, Answer::Yes] {
            let what = format!("tells {tells}, {answer:?}");
            let secret = format!("Hunter2-{}-{tells}-{answer:?}", std::process::id());
            let m = serve(vec![chat(&format!("click 260 73\ntype \"{secret}\"\n")), chat("done \"signed in\"\n")]);
            let b = brain(&m);
            let r = run(&b, Mode::Background, answer, tells, FocusKind::Password, None, "sign me in");
            kept_nowhere(&r, &b, &m, &secret, &what);
            assert_eq!(r.asked(), ["type \"\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\""], "{what}: one pill, masked");
            assert!(
                r.client.log.iter().any(|l| l.starts_with("confirm ") && l.ends_with(&format!("({CONFIRM_SECURE_ENTRY})"))),
                "{what}: asked as a password field: {:?}",
                r.client.log
            );
            let typed = r.typed();
            let lines = r.lines();
            let carrying: Vec<&(String, bool)> = lines.iter().filter(|(l, _)| l.contains(&secret)).collect();
            match answer {
                Answer::No => {
                    assert_eq!(r.state, "stopped", "{what}");
                    assert!(typed.is_empty(), "{what}: typed {typed:?}");
                    if tells {
                        // Asked before it went: the line never left the brain.
                        assert!(carrying.is_empty(), "{what}: {lines:?}");
                    } else {
                        assert_eq!(carrying, [&(format!("type \"{secret}\""), false)], "{what}");
                    }
                }
                Answer::Yes => {
                    assert_eq!(r.state, "done", "{what}: {:?}", r.client.log);
                    assert_eq!(typed, std::slice::from_ref(&secret), "{what}: typed once, into the field");
                    assert_eq!(carrying.last().map(|l| l.1), Some(true), "{what}: sent with secure_ok: {lines:?}");
                    assert_eq!(carrying.len(), if tells { 1 } else { 2 }, "{what}: {lines:?}");
                }
            }
        }
    }
}

/// `type "user\tpassword"` with the focus in a user-name field whose Tab
/// leads to a password field: the client types "user" and the Tab, stops at
/// the password (typed 5), the brain asks once, and on yes sends only the
/// rest, which lands in the password field. On no, nothing more.
#[test]
fn a_user_name_tab_password_line_types_the_name_and_asks_before_the_rest() {
    for tells in [true, false] {
        for answer in [Answer::No, Answer::Yes] {
            let what = format!("tells {tells}, {answer:?}");
            let m = serve(vec![chat("click 120 30\ntype \"ana\\tS3cret-pw\"\n"), chat("done \"signed in\"\n")]);
            let b = brain(&m);
            let r = run(&b, Mode::Background, answer, tells, FocusKind::Plain, Some(FocusKind::Password), "sign me in");
            let typed = r.typed();
            assert_eq!(r.asked().len(), 1, "{what}: one question for the line: {:?}", r.asked());
            assert!(!r.asked()[0].contains("S3cret"), "{what}: {:?}", r.asked());
            match answer {
                Answer::No => {
                    assert_eq!(typed, ["ana\t"], "{what}: the name and the Tab only");
                    assert_eq!(r.state, "stopped", "{what}");
                }
                Answer::Yes => {
                    assert_eq!(typed, ["ana\t", "S3cret-pw"], "{what}: then only the rest");
                    let rest = r.lines().into_iter().find(|(l, _)| l == "type \"S3cret-pw\"");
                    assert_eq!(rest, Some(("type \"S3cret-pw\"".to_string(), true)), "{what}: {:?}", r.lines());
                    assert_eq!(r.state, "done", "{what}: {:?}", r.client.log);
                }
            }
            kept_nowhere(&r, &b, &m, "S3cret-pw", &what);
        }
    }
}

/// A Dry-run types nothing and checks no field, so the text of a line that
/// types is kept nowhere: not in the brain's run log, its own log, its home,
/// what the model is told next, or any event but the line itself.
#[test]
fn a_dry_run_keeps_no_typed_text() {
    let secret = format!("Dry-Secret-{}", std::process::id());
    let m = serve(vec![chat(&format!("click 260 73\ntype \"{secret}\"\n")), chat("done \"would sign in\"\n")]);
    let b = brain(&m);
    let r = run(&b, Mode::DryRun, Answer::Yes, true, FocusKind::Password, None, "sign me in");
    assert_eq!(r.state, "done", "{:?}", r.client.log);
    assert!(r.typed().is_empty(), "dry-run posts nothing");
    assert!(r.h.focus_asked.borrow().is_empty(), "a dry run asks no focus kind");
    assert!(r.lines().iter().any(|(l, _)| l.contains(&secret)), "the plan line itself is sent: {:?}", r.lines());
    kept_nowhere(&r, &b, &m, &secret, "dry-run");
}

/// `m`, but each request first waits until `more` frames were captured since
/// it came: a model that thinks, however fast or slow this computer is.
fn slow(m: &Mock, frames: Arc<AtomicU32>, more: u32) -> String {
    use std::net::{Shutdown, TcpListener, TcpStream};
    let to = m.base.strip_prefix("http://").unwrap().to_string();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for client in l.incoming().flatten() {
            let (to, frames) = (to.clone(), frames.clone());
            std::thread::spawn(move || {
                let from = frames.load(Ordering::SeqCst);
                while frames.load(Ordering::SeqCst) < from + more {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let model = TcpStream::connect(to).unwrap();
                let (mut from, mut into) = (client.try_clone().unwrap(), model.try_clone().unwrap());
                std::thread::spawn(move || std::io::copy(&mut from, &mut into));
                let _ = std::io::copy(&mut &model, &mut &client);
                let _ = client.shutdown(Shutdown::Both);
            });
        }
    });
    base
}

/// A busy screen (every picture differs, a clock ticks in the app) and a
/// model that thinks while 30 frames go by: its keys, its text, its click and
/// its element number all still work.
#[test]
fn a_slow_model_on_a_busy_screen_still_acts() {
    let m = serve(vec![chat("press #1\ntype \"hello\"\npress tab\nclick 300 200\n"), chat("done \"saved\"\n")]);
    let requests = m.requests.clone();
    let count = Arc::new(AtomicU32::new(0));
    let b = brain(&Mock { base: slow(&m, count.clone(), 30), requests });
    let (mut backends, h) = fakes::backends(Some(APP));
    let window = WindowInfo { owner: APP, rect: [100.0, 100.0, 800.0, 500.0], on_screen: true };
    backends.capture = Box::new(fakes::FakeCapture { owner: Some(APP), windows: vec![window], busy: true, ..Default::default() });
    let node = |role: &str, title: &str, y: i64, value: Option<String>| AxNode {
        role: role.into(),
        title: Some(title.into()),
        value,
        enabled: true,
        owner: Some(APP),
        rect: [20, y, 90, 24],
        ..Default::default()
    };
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::Background;
    cfg.platform = Some("windows".into());
    cfg.scope = CaptureScope::Private { display: 1, binding: APP, name: "FixtureApp".into() };
    let mut c = Client::new(cfg, WsTransport::connect(&b.url, Duration::from_secs(5)).unwrap(), backends);
    c.start(Duration::from_secs(5)).unwrap();
    let (end, mut frames, mut before_first, mut asked) = (Instant::now() + Duration::from_secs(120), 0, None, false);
    let state = loop {
        assert!(Instant::now() < end, "the task did not end: {:?} {:?}", c.log, c.results);
        frames += 1;
        *h.tree.borrow_mut() = vec![node("button", "Save", 20, None), node("text", "Clock", 80, Some(frames.to_string()))];
        assert!(c.capture_once().unwrap());
        count.store(frames, Ordering::SeqCst);
        if !asked {
            c.send_text("save it").unwrap();
            asked = true;
        }
        let until = Instant::now() + Duration::from_millis(40);
        let mut ended = None;
        while ended.is_none() && Instant::now() < until {
            if let Some(BrainEvent::TaskUpdated(t)) = c.pump(until.saturating_duration_since(Instant::now())).unwrap()
                && (t.state == "done" || t.state == "stopped")
            {
                ended = Some(t.state);
            }
        }
        if !c.results.is_empty() {
            before_first.get_or_insert(frames);
        }
        if let Some(state) = ended {
            break state;
        }
    };
    assert_eq!(state, "done", "{:?} {:?}", c.log, c.results);
    assert!(before_first.unwrap() > 30, "the model must be slow: {before_first:?} frames");
    assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
    assert_eq!(h.acted.borrow().iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["Save"]);
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    for want in ["unicode 5 chars", "key_down tab", "mouse_down left"] {
        assert_eq!(posted.iter().filter(|e| *e == want).count(), 1, "{want}: {posted:?}");
    }
}
