//! Keys into a password field, end to end over the wire: the client (a
//! scripted socket standing in for the Windows executor) sees that the keys
//! of a line would reach a password field the line was not confirmed for,
//! refuses it with `SECURE_FIELD_KEYS` and posts nothing. The brain then asks
//! the user in the confirm pill on every path that runs lines: the planner,
//! an instant command and MCP `skynet_act`, in Background and in Drive. No
//! sends the line nowhere; yes sends it again with `secure_ok`. A client that
//! reports the focus as a password field (macOS `ax_focus`) is asked before
//! the line goes out. The text typed there is never shown or kept by the
//! brain: the pill, the run log, the brain's own log, what the model is told
//! next and what MCP returns hold `type "•••••••"`; only the command to the
//! client, once confirmed, carries it. A task stopped by a failed or denied
//! command says which command and why. The model is a local mock
//! (`ollama:`); every URL is loopback.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use common::{Mock, Reply, serve, sse};
use serde_json::{Value, json};
use skynet_protocol::{CONFIRM_SECURE_UNCHECKED, FOCUS_CHANGED, FOCUS_MOVED, NOT_SECURE_FIELD, SECURE_FIELD_ELEMENT, SECURE_FIELD_KEYS};
use tungstenite::{Message, WebSocket};

const SECURE_ENTRY: &str = "enters text into a password field";
/// The password field's centre in the frame: it is never in the element table.
const PASSWORD_AT: &str = "click 260 73";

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
    let d = std::env::temp_dir().join(format!("skynet-secure-{}-{t}-{n}", std::process::id()));
    std::fs::create_dir_all(d.join(".skynet")).unwrap();
    d
}

fn env(cmd: &mut Command, home: &Path) {
    cmd.env("USERPROFILE", home).env("HOME", home).env_remove("SKYNET_DATA_DIR").env_remove("SKYNET_MCP_TOKEN");
}

fn brain(m: &Mock) -> Brain {
    brain_with(m, false, 0.9)
}

/// `brain` with a run log (`<home>/runs`) and the brain's own log
/// (`<home>/brain.log`, what it prints on stderr) kept in its home. A task
/// is not finished early by the screen, so the model is asked again after
/// the lines that ran, and told what they were.
fn brain_logged(m: &Mock) -> Brain {
    brain_with(m, true, 0.1)
}

fn brain_with(m: &Mock, logged: bool, step_done: f64) -> Brain {
    brain_risk(m, logged, step_done, 0.0)
}

fn brain_risk(m: &Mock, logged: bool, step_done: f64, risk: f64) -> Brain {
    let home = home();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    cmd.args(["--port", "0", "--print-port", "--provider", "ollama:test", "--decider", "fake"]);
    env(&mut cmd, &home);
    cmd.env("SKYNET_OLLAMA_BASE_URL", format!("{}/v1", m.base));
    // Every risk score 0 (unless a test says otherwise): nothing asks but what this test is about.
    cmd.env("SKYNET_FAKE_ANSWERS", format!(r#"{{"needs_replan": 0.1, "step_done": {step_done}, "risk": {risk}}}"#));
    cmd.env("SKYNET_DRIVE_ALLOWED", "1").env("SKYNET_APP_RESPONSE_TIMEOUT_S", "0.5");
    let stderr = if logged {
        cmd.arg("--runs-dir").arg(home.join("runs"));
        Stdio::from(std::fs::File::create(home.join("brain.log")).unwrap())
    } else {
        Stdio::inherit()
    };
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(stderr).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
    Brain { child, port, home }
}

impl Brain {
    /// Everything the brain wrote down: its run logs and its own log.
    fn written(&self) -> String {
        let mut all = std::fs::read_to_string(self.home.join("brain.log")).unwrap_or_default();
        for f in std::fs::read_dir(self.home.join("runs")).into_iter().flatten().flatten() {
            all.push_str(&std::fs::read_to_string(f.path()).unwrap_or_default());
        }
        all
    }
}

/// The client: the password field has the keyboard focus after a click at
/// its point, so it refuses keys and text on a line without `secure_ok`,
/// as the Windows executor does, and answers the confirm pill with `yes`.
struct Client {
    ws: WebSocket<TcpStream>,
    seq: u32,
    seen: Vec<Value>,
    yes: bool,
    /// Every line sent, with its `secure_ok`, and whether it was posted.
    lines: Vec<(String, bool, bool)>,
    /// A secure field has the focus: after a click at PASSWORD_AT.
    focus_secure: bool,
    /// Lines starting with the first word fail with the second as the error.
    fail: Vec<(&'static str, &'static str)>,
    /// A client with `focus.kind`: what it answers when asked for the focus kind.
    kind: Option<&'static str>,
    /// Answers used once each, before anything else: the line sent (exactly) and its
    /// `secure_ok`, then the error and `observed.typed` of the result.
    once: Vec<(&'static str, bool, &'static str, u64)>,
    /// Answers to the confirm pills, in order, before `yes` answers the rest.
    answers: Vec<bool>,
    /// Every line sent with an `expect_focus`, and that.
    expected: Vec<(String, String)>,
    /// After each line the client says what has the focus (`focus.id`), as the
    /// Windows app does: this; null, it cannot tell.
    reports: Option<Value>,
}

impl Client {
    fn connect(b: &Brain, mode: &str, yes: bool) -> Client {
        Client::connect_with(b, mode, yes, None)
    }

    /// `kind`: a client with the `focus.kind` capability, answering this kind.
    fn connect_with(b: &Brain, mode: &str, yes: bool, kind: Option<&'static str>) -> Client {
        Client::connect_as(b, mode, yes, kind, false)
    }

    /// `ids`: and with `focus.id`.
    fn connect_as(b: &Brain, mode: &str, yes: bool, kind: Option<&'static str>, ids: bool) -> Client {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", b.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let url = format!("ws://127.0.0.1:{}/v1/session", b.port);
        let ws = tungstenite::client::client(url, stream).unwrap().0;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let mut c = Client { ws, seq: 0, seen: vec![], yes, lines: vec![], focus_secure: false, fail: vec![], kind, once: vec![], answers: vec![], expected: vec![], reports: None };
        let capabilities = match kind {
            Some(_) if ids => json!(["ax.query", "ax.elements", "focus.kind", "focus.id"]),
            Some(_) => json!(["ax.query", "ax.elements", "focus.kind"]),
            None => json!(["ax.query", "ax.elements"]),
        };
        c.send("session.create", json!({"client": "test/0.1", "modes": ["dry-run", mode], "mode": mode,
            "target_app": "Fixture", "platform": "windows", "drive_consent": mode == "drive", "capture": "app",
            "capabilities": capabilities,
            "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]}));
        c.run(|m| m["type"] == "session.created").expect("session.created");
        c.frame();
        c
    }

    fn send(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
        self.ws.send(Message::text(env.to_string())).unwrap();
    }

    /// `client.state` with this focus, read after the command `after`.
    fn tell(&mut self, mut focus: Value, after: Option<&str>) {
        let mut state = json!({"held": [], "frontmost_app": "Fixture"});
        if focus.is_object() {
            if let Some(id) = after {
                focus["after_cmd"] = json!(id);
            }
            state["ax_focus"] = focus;
        }
        self.send("client.state", state);
    }

    /// A frame and its element table: the Name field only (a password field
    /// is never listed).
    fn frame(&mut self) {
        self.seq += 1;
        let mut bin = vec![1u8];
        bin.extend((self.seq as f64 * 0.1).to_be_bytes());
        bin.extend(self.seq.to_be_bytes());
        bin.extend(include_bytes!("../../../core/fixtures/frame.jpg"));
        self.ws.send(Message::binary(bin)).unwrap();
        self.send("media.frame.meta", json!({"seq": self.seq, "width": 1280, "height": 800, "display": 1, "scale": 1.0}));
        self.send("ax.elements", json!({"table": format!("t{}", self.seq), "frame_seq": self.seq, "frame": [1280, 800],
            "elements": [{"n": 1, "role": "field", "title": "Name", "x": 120, "y": 20, "w": 280, "h": 24}]}));
    }

    /// Answer the brain until `until` holds for an event (or 20 s pass).
    fn run(&mut self, until: impl Fn(&Value) -> bool) -> Option<Value> {
        let end = Instant::now() + Duration::from_secs(20);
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
                    let mut results = vec![];
                    for c in msg["data"]["cmds"].as_array().unwrap() {
                        let line = c["line"].as_str().unwrap_or_default().to_string();
                        let ok = c["secure_ok"] == json!(true);
                        if let Some(id) = c["expect_focus"].as_str() {
                            self.expected.push((line.clone(), id.to_string()));
                        }
                        if let Some(i) = self.once.iter().position(|(l, s, _, _)| *l == line && *s == ok) {
                            let (_, _, error, typed) = self.once.remove(i);
                            // Posted only what it says it typed.
                            self.lines.push((line.clone(), ok, typed > 0));
                            results.push(json!({"cmd_id": c["cmd_id"], "ok": false, "at": 1.0, "error": error,
                                "observed": {"typed": typed}}));
                            continue;
                        }
                        let keys = line.starts_with("type ") || line.starts_with("press ");
                        let refused = keys && self.focus_secure && !ok;
                        self.lines.push((line.clone(), ok, !refused));
                        if line.starts_with("click ") {
                            self.focus_secure = line == PASSWORD_AT;
                        }
                        let failed = self.fail.iter().find(|(start, _)| line.starts_with(start));
                        results.push(if refused {
                            json!({"cmd_id": c["cmd_id"], "ok": false, "at": 1.0, "error": SECURE_FIELD_KEYS})
                        } else if let Some((_, error)) = failed {
                            json!({"cmd_id": c["cmd_id"], "ok": false, "at": 1.0, "error": error})
                        } else {
                            json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0, "observed": {"via": "pid-events"}})
                        });
                    }
                    self.send("computer.command.results", json!({"results": results}));
                    if let Some(focus) = self.reports.clone() {
                        self.tell(focus, msg["data"]["cmds"][0]["cmd_id"].as_str());
                    }
                }
                "confirm.request" => {
                    let yes = if self.answers.is_empty() { self.yes } else { self.answers.remove(0) };
                    self.send("confirm.reply", json!({"confirm_id": msg["data"]["confirm_id"], "approved": yes}));
                }
                "ax.query" if msg["data"]["focus"] == true => {
                    if let Some(kind) = self.kind {
                        self.send("ax.result", json!({"query_id": msg["data"]["query_id"], "elements": [], "focus": kind}));
                    }
                }
                _ => {}
            }
            if until(&msg) {
                return Some(msg);
            }
        }
        None
    }

    /// The confirm pills shown: (summary, the gate's reason for that line).
    fn asked(&self) -> Vec<(String, String)> {
        self.seen
            .iter()
            .filter(|m| m["type"] == "confirm.request")
            .map(|m| {
                let id = &m["data"]["cmd_id"];
                let why = self
                    .seen
                    .iter()
                    .rev()
                    .find(|e| e["type"] == "computer.safety.finished" && e["data"]["cmd_id"] == *id && e["data"]["outcome"] == "confirm")
                    .and_then(|e| e["data"]["reason"].as_str())
                    .unwrap_or_default()
                    .to_string();
                (m["data"]["summary"].as_str().unwrap_or_default().to_string(), why)
            })
            .collect()
    }

    /// Lines that typed something into the app (posted keys or text).
    fn typed(&self) -> Vec<(String, bool)> {
        self.lines
            .iter()
            .filter(|(l, _, posted)| *posted && (l.starts_with("type ") || l.starts_with("press ")))
            .map(|(l, ok, _)| (l.clone(), *ok))
            .collect()
    }
}

fn chat(text: &str) -> Reply {
    sse(&[json!({"choices": [{"delta": {"content": text}}]})], true)
}

fn ended(m: &Value) -> bool {
    m["type"] == "task.updated" && (m["data"]["state"] == "done" || m["data"]["state"] == "stopped")
}

/// What the brain shows and keeps for text typed into a password field.
const MASKED: &str = "type \"•••••••\"";

/// The pill asked once, for the typed line (its text masked), with the password reason.
fn asked_once_for_the_password(c: &Client, what: &str) {
    let asked = c.asked();
    assert_eq!(asked.len(), 1, "{what}: {asked:?}");
    assert_eq!(asked[0].0, MASKED, "{what}: {asked:?}");
    assert_eq!(asked[0].1, SECURE_ENTRY, "{what}: {asked:?}");
}

#[test]
fn the_planner_asks_before_typing_into_a_password_field_clicked_by_position() {
    for mode in ["background", "drive"] {
        for yes in [false, true] {
            let what = format!("{mode}, answer {yes}");
            let m = serve(vec![chat(&format!("{PASSWORD_AT}\ntype \"pw-test\"\n")), chat("done \"signed in\"\n")]);
            let b = brain(&m);
            let mut c = Client::connect(&b, mode, yes);
            c.send("input.text.append", json!({"text": "sign in to the fixture"}));
            let end = c.run(ended).unwrap_or_else(|| panic!("{what}: the task never ended: {:?}", c.seen));
            asked_once_for_the_password(&c, &what);
            if yes {
                assert_eq!(c.typed(), [("type \"pw-test\"".to_string(), true)], "{what}: typed once, confirmed");
                assert_eq!(end["data"]["state"], "done", "{what}: {:?}", c.seen);
            } else {
                assert!(c.typed().is_empty(), "{what}: nothing typed: {:?}", c.lines);
                assert_eq!(end["data"]["state"], "stopped", "{what}: {:?}", c.seen);
                assert!(!c.lines.iter().any(|(_, ok, _)| *ok), "{what}: never sent as confirmed");
            }
        }
    }
}

#[test]
fn an_instant_command_asks_before_typing_into_a_password_field() {
    for yes in [false, true] {
        let m = serve(vec![chat("done \"never asked\"\n")]);
        let b = brain(&m);
        let mut c = Client::connect(&b, "background", yes);
        c.focus_secure = true; // the person clicked into the password field
        c.send("input.text.append", json!({"text": "type \"pw-test\""}));
        let end = c.run(ended).unwrap_or_else(|| panic!("the instant command never ended: {:?}", c.seen));
        assert_eq!(m.requests.lock().unwrap().len(), 0, "no model call");
        asked_once_for_the_password(&c, "instant");
        // The person's own words named the task before the brain knew where they went:
        // once it does, the task is listed under the masked line.
        assert_eq!(end["data"]["title"], MASKED, "{:?}", end);
        // Retitled before the question, so nothing kept while the pill waits holds it.
        let asked = c.seen.iter().position(|e| e["type"] == "confirm.request").unwrap();
        let before = c.seen[..asked].iter().rev().find(|e| e["type"] == "task.updated").unwrap();
        assert_eq!(before["data"]["title"], MASKED, "{before}");
        if !yes {
            let error = c.seen.iter().find(|e| e["type"] == "error").expect("said why it did not run");
            assert!(!error.to_string().contains("pw-test"), "{error}");
        }
        if yes {
            assert_eq!(c.typed(), [("type \"pw-test\"".to_string(), true)]);
        } else {
            assert!(c.typed().is_empty(), "{:?}", c.lines);
        }
    }
}

#[test]
fn typing_into_an_ordinary_field_asks_nothing_more() {
    let m = serve(vec![chat("click 260 30\ntype \"Ada\"\n"), chat("done \"typed\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect(&b, "background", false);
    c.send("input.text.append", json!({"text": "type my name"}));
    let end = c.run(ended).unwrap();
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    assert!(c.asked().is_empty(), "{:?}", c.asked());
    assert_eq!(c.typed(), [("type \"Ada\"".to_string(), false)]);
}

#[test]
fn a_client_that_reports_a_password_focus_is_asked_before_the_line_goes_out() {
    // macOS reports the focused element (`ax_focus`): the gate asks first.
    let m = serve(vec![chat("type \"pw-test\"\n"), chat("done \"signed in\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect(&b, "background", true);
    // A report counts once it is newer than the session's last focus move
    // by the client's report lag (1.2 s of the session clock).
    std::thread::sleep(Duration::from_millis(1300));
    c.send("client.state", json!({"held": [], "pointer": {"x": 1.0, "y": 1.0},
        "ax_focus": {"role": "AXSecureTextField", "title": "Password"}}));
    c.send("input.text.append", json!({"text": "sign in"}));
    let end = c.run(ended).unwrap();
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    asked_once_for_the_password(&c, "ax_focus");
    // Confirmed before it went out: sent once, with secure_ok.
    let sent: Vec<&(String, bool, bool)> = c.lines.iter().filter(|(l, _, _)| l.starts_with("type ")).collect();
    assert_eq!(sent.len(), 1, "{:?}", c.lines);
    assert!(sent[0].1, "{:?}", c.lines);
}

/// With the focus told (`client.state` of the Windows app), Return in an
/// ordinary field asks nobody; not told, it still asks.
#[test]
fn return_where_the_focus_is_known_to_be_an_ordinary_field_asks_nothing() {
    for (focus, asks) in [
        (json!({"role": "field", "title": "Name", "id": "f_1"}), 0),
        // One the client cannot check when it posts: asked, as for an unknown one.
        (json!({"role": "field", "title": "Name"}), 1),
        (Value::Null, 1),
        (json!({"role": "button", "title": "Delete account", "id": "f_1"}), 1),
    ] {
        let m = serve(vec![chat("press return\n"), chat("done \"entered\"\n")]);
        let b = brain(&m);
        let mut c = Client::connect_as(&b, "background", true, Some("plain"), true);
        c.tell(focus.clone(), None);
        c.send("input.text.append", json!({"text": "enter it"}));
        let end = c.run(ended).unwrap();
        assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
        assert_eq!(c.asked().len(), asks, "{focus}: {:?}", c.asked());
        assert_eq!(c.typed(), [("press return".to_string(), false)], "{focus}");
        if focus.is_null() || focus.get("id").is_none() {
            assert_eq!(c.asked()[0].1, "the focused element is unknown");
        }
        // The client is told what the line counts on, only when nobody was asked.
        let want = if asks == 0 { vec![("press return".to_string(), "f_1".to_string())] } else { vec![] };
        assert_eq!(c.expected, want, "{focus}");
    }
}

fn name_field() -> Value {
    json!({"role": "field", "title": "Name", "id": "f_1"})
}

/// A client with `focus.id` that tells of an ordinary field with the focus.
fn focused_client(b: &Brain, yes: bool) -> Client {
    let mut c = Client::connect_as(b, "background", yes, Some("plain"), true);
    c.tell(name_field(), None);
    c
}

/// The usual way to fill in a field: click it, type, Return. The client says
/// after each line what has the focus, so nobody is asked, in one turn or in
/// three; and each line that presses it names what it counts on.
#[test]
fn clicking_typing_and_return_ask_nothing_while_the_client_tells_the_field() {
    let lines = ["click 260 30\n", "type \"Ada Lovelace\"\n", "press return\n"];
    let done = chat("done \"entered\"\n");
    for replies in [
        vec![chat(&lines.concat()), done.clone()],
        lines.iter().map(|l| chat(l)).chain([done.clone()]).collect(),
        vec![chat("type #1 \"Ada Lovelace\"\npress return\n"), done.clone()],
    ] {
        let turns = replies.len();
        let m = serve(replies);
        let b = brain_logged(&m); // not finished early: every turn runs
        let mut c = focused_client(&b, true);
        c.reports = Some(name_field());
        c.send("input.text.append", json!({"text": "enter my name"}));
        c.run(ended).unwrap();
        assert!(c.typed().iter().any(|(l, _)| l == "press return"), "{turns}: {:?}", c.lines);
        assert!(c.asked().is_empty(), "{turns}: {:?}", c.asked());
        assert!(c.expected.iter().any(|(l, id)| l == "press return" && id == "f_1"), "{turns}: {:?}", c.expected);
    }
}

/// What the brain planned itself does not count for a client that tells the
/// focus: the app opened "Delete all?" after the field was filled in, the
/// client cannot say what has the focus, and Return is asked about.
#[test]
fn a_field_the_brain_remembers_does_not_vouch_when_the_client_cannot_tell() {
    for first in ["type #1 \"x\"\n", "focus #1\n", "click 260 30\n"] {
        for one_turn in [true, false] {
            let replies = if one_turn {
                vec![chat(&format!("{first}press return\n")), chat("done \"entered\"\n")]
            } else {
                vec![chat(first), chat("press return\n"), chat("done \"entered\"\n")]
            };
            let m = serve(replies);
            let b = brain_logged(&m);
            let mut c = focused_client(&b, true);
            c.reports = Some(Value::Null);
            c.send("input.text.append", json!({"text": "enter it"}));
            c.run(ended).unwrap();
            let asked = c.asked();
            let of_return: Vec<_> = asked.iter().filter(|a| a.0.contains("press return")).collect();
            assert_eq!(of_return.len(), 1, "{first} {one_turn}: {asked:?}");
            assert_eq!(of_return[0].1, "the focused element is unknown", "{first} {one_turn}");
            assert!(c.expected.is_empty(), "{:?}", c.expected);
        }
    }
}

/// A client that does not tell the focus (Linux): the clicked field counts for
/// what follows in the same turn, up to the first Return.
#[test]
fn without_a_client_that_tells_the_focus_a_clicked_field_counts_up_to_return() {
    for (lines, asks) in [
        ("click 260 30\ntype \"a b\"\npress return\n", 0),
        ("click 260 30\npress return\npress return\n", 1),
        // (Text with a line break is always asked about.)
        ("click 260 30\ntype \"a b\\n\"\npress return\n", 2),
        ("type #1 \"a b\"\npress return\n", 0),
        ("type #1 \"a b\"\npress return\npress return\n", 1),
    ] {
        let m = serve(vec![chat(lines), chat("done \"entered\"\n")]);
        let b = brain(&m);
        let mut c = Client::connect(&b, "background", true);
        c.send("input.text.append", json!({"text": "enter it"}));
        let end = c.run(ended).unwrap();
        assert_eq!(end["data"]["state"], "done", "{lines}: {:?}", c.seen);
        assert_eq!(c.asked().len(), asks, "{lines}: {:?}", c.asked());
    }
}

/// The focus moved while Drive typed: part of the text is in the app. The task
/// ends, as after any line that failed in Drive, and the user hears that, not
/// that nothing was done; the text is not typed a second time.
#[test]
fn text_that_stopped_part_way_is_said_to_be_partly_typed() {
    let m = serve(vec![chat("type \"hello big world\"\n"), chat("done \"typed\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_as(&b, "drive", true, Some("plain"), true);
    c.tell(name_field(), None);
    c.once = vec![("type \"hello big world\"", false, FOCUS_MOVED, 6)];
    c.send("input.text.append", json!({"text": "greet"}));
    let end = c.run(ended).unwrap();
    assert_eq!(end["data"]["state"], "stopped", "{end}");
    assert!(c.asked().is_empty() && c.lines.len() == 1, "{:?} {:?}", c.asked(), c.lines);
    let said = c.seen.iter().find(|e| e["type"] == "error").expect("said why")["data"]["message"].to_string();
    assert!(said.contains("only a part of it was typed"), "{said}");
}

/// What a client without `focus.id` reports is no reason not to ask: it may be
/// old, and that client does not look again when it posts.
#[test]
fn a_report_that_nobody_can_check_does_not_vouch() {
    let m = serve(vec![chat("press return\n"), chat("done \"entered\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("plain"));
    std::thread::sleep(Duration::from_millis(1300)); // the report lag, as below
    c.tell(name_field(), None);
    c.send("input.text.append", json!({"text": "enter it"}));
    c.run(ended).unwrap();
    assert_eq!(c.asked().len(), 1, "{:?}", c.asked());
}

/// A line the brain refuses itself (here: an element that is not listed any
/// more) never reaches the client, so what the client told still counts.
#[test]
fn a_line_that_was_never_sent_leaves_the_told_focus_as_it_is() {
    let m = serve(vec![chat("click #7\n"), chat("press return\n"), chat("done \"entered\"\n")]);
    let b = brain(&m);
    let mut c = focused_client(&b, true);
    c.send("input.text.append", json!({"text": "enter it"}));
    let end = c.run(ended).unwrap();
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    assert!(c.asked().is_empty(), "{:?}", c.asked());
    assert_eq!(c.typed(), [("press return".to_string(), false)]);
}

/// The app opened its own "Delete all?" between the report and the key: the
/// client posts nothing, and the person is asked as for an unknown focus.
#[test]
fn a_focus_that_moved_since_it_was_told_is_asked_about() {
    for yes in [true, false] {
        let m = serve(vec![chat("press return\n"), chat("done \"entered\"\n")]);
        let b = brain(&m);
        let mut c = focused_client(&b, yes);
        c.once = vec![("press return", false, FOCUS_CHANGED, 0)];
        c.send("input.text.append", json!({"text": "enter it"}));
        let end = c.run(ended).unwrap();
        assert_eq!(end["data"]["state"], if yes { "done" } else { "stopped" }, "{:?}", c.seen);
        let asked = c.asked();
        assert_eq!((asked.len(), asked[0].1.as_str()), (1, "the focused element is unknown"), "{asked:?}");
        assert_eq!(c.expected.len(), 1, "a line the person confirmed needs no check: {:?}", c.expected);
        let posted = if yes { vec![("press return".to_string(), false)] } else { vec![] };
        assert_eq!(c.typed(), posted);
    }
}

/// The client lets go of what it holds when it refuses a line, so a chord or a
/// Shift+Return is not sent again as something else.
#[test]
fn a_line_refused_with_a_key_held_is_not_sent_again_without_it() {
    let m = serve(vec![chat("hold shift\npress return\n"), chat("done \"entered\"\n")]);
    let b = brain(&m);
    let mut c = focused_client(&b, true);
    c.once = vec![("press return", false, FOCUS_CHANGED, 0)];
    c.send("input.text.append", json!({"text": "a new line"}));
    let end = c.run(ended).unwrap();
    assert_eq!(c.expected.len(), 1, "{:?}", c.lines);
    assert!(c.typed().is_empty(), "{:?}", c.lines);
    // Nobody is asked: the task ends and says why.
    assert!(c.asked().is_empty() && end["data"]["state"] == "stopped", "{end}");
    let said = c.seen.iter().find(|e| e["type"] == "error").expect("said why it ended")["data"]["message"].to_string();
    assert!(said.contains("the keyboard focus is not known to be where it was"), "{said}");
}

/// Yes to "could not check", then no password field after all: the focus told
/// before all that is no answer any more, and the line is asked about once more.
#[test]
fn a_focus_told_before_a_password_question_does_not_vouch_after_it() {
    let m = serve(vec![chat("type \"hello world\"\n"), chat("done \"typed\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_as(&b, "background", true, Some("unknown"), true);
    c.tell(name_field(), None);
    c.once = vec![("type \"hello world\"", true, NOT_SECURE_FIELD, 0)];
    c.send("input.text.append", json!({"text": "greet"}));
    let end = c.run(ended).unwrap();
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    assert_eq!(c.typed(), [("type \"hello world\"".to_string(), false)]);
    let asked = c.asked();
    assert_eq!((asked.len(), asked[1].1.as_str()), (2, "the focused element is unknown"), "{asked:?}");
    assert!(c.expected.is_empty());
}

/// One report vouches for one line: not for text that goes on after a key
/// that may move the focus, nor for the line after a Return.
#[test]
fn a_told_focus_does_not_vouch_for_what_comes_after_a_key_that_moves_it() {
    for (lines, asks, counted) in [
        ("type \"a b\"\n", 0, vec!["type \"a b\""]),
        ("type \"a b\\nc d\"\n", 1, vec![]),
        ("type \"a b\\tc d\"\n", 1, vec![]),
        ("type \"a b\\n\"\n", 1, vec![]),
        ("type \"a b\u{2028}c\"\n", 1, vec![]),
        ("type \"a b\u{b}c\"\n", 1, vec![]),
        ("press return\npress return\n", 1, vec!["press return"]),
    ] {
        let m = serve(vec![chat(lines), chat("done \"entered\"\n")]);
        let b = brain(&m);
        let mut c = focused_client(&b, true);
        c.send("input.text.append", json!({"text": "enter it"}));
        let end = c.run(ended).unwrap();
        assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
        assert_eq!(c.asked().len(), asks, "{lines}: {:?}", c.asked());
        assert_eq!(c.expected.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), counted, "{lines}");
    }
}

#[test]
fn a_dry_run_plan_shows_text_for_a_password_field_as_dots() {
    // Dry-run asks nothing and posts nothing, and nobody said yes to this text: the plan the
    // client shows (and keeps in its history) holds dots, never the password.
    let m = serve(vec![chat("type \"pw-test\"\n"), chat("done \"planned\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect(&b, "dry-run", true);
    std::thread::sleep(Duration::from_millis(1300));
    c.send("client.state", json!({"held": [], "pointer": {"x": 1.0, "y": 1.0},
        "ax_focus": {"role": "AXSecureTextField", "title": "Password"}}));
    c.send("input.text.append", json!({"text": "sign in"}));
    let end = c.run(ended).unwrap();
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    assert!(c.asked().is_empty(), "dry-run asks nothing: {:?}", c.asked());
    let sent: Vec<&str> = c.lines.iter().map(|(l, _, _)| l.as_str()).filter(|l| l.starts_with("type ")).collect();
    assert_eq!(sent, [MASKED], "{:?}", c.lines);
    assert!(!c.seen.iter().any(|m| m.to_string().contains("pw-test")), "the password reached the client: {:?}", c.seen);
}

// ------------------------------------------------------------------ MCP skynet_act

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
        env(&mut cmd, &b.home);
        let mut child = cmd
            .arg("mcp")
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
        self.id += 1;
        writeln!(self.stdin, "{}", json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})).unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

/// `skynet_act` with `lines` on another thread, while the client answers.
fn act(c: &mut Client, mut mcp: Mcp, lines: &[&str]) -> Value {
    let lines: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    let (tx, rx): (_, Receiver<Value>) = channel();
    let t = std::thread::spawn(move || {
        let r = mcp.rpc("tools/call", json!({"name": "skynet_act", "arguments": {"lines": lines}}));
        let _ = tx.send(r["result"].clone());
        mcp
    });
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(r) = rx.try_recv() {
            drop(t.join());
            return r;
        }
        assert!(Instant::now() < end, "skynet_act never answered: {:?}", c.seen);
        c.run(|_| true);
    }
}

#[test]
fn mcp_act_asks_before_typing_into_a_password_field_clicked_by_position() {
    for mode in ["background", "drive"] {
        for yes in [false, true] {
            let what = format!("{mode}, answer {yes}");
            let m = serve(vec![chat("done \"never asked\"\n")]);
            let b = brain(&m);
            let ep = b.home.join(".skynet").join(format!("control-{}.json", b.port));
            let end = Instant::now() + Duration::from_secs(5);
            while !ep.is_file() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            let mut c = Client::connect(&b, mode, yes);
            let mcp = Mcp::start(&b);
            let r = act(&mut c, mcp, &[PASSWORD_AT, "type \"pw-test\""]);
            assert_eq!(r["isError"], false, "{what}: {r}");
            let out: Vec<String> =
                r["structuredContent"]["result"].as_array().unwrap().iter().map(|l| l.as_str().unwrap().to_string()).collect();
            assert_eq!(out.len(), 2, "{what}: {out:?}");
            assert!(out[0].ends_with("(ok)"), "{what}: clicking the field stays allowed: {out:?}");
            asked_once_for_the_password(&c, &what);
            // What MCP gets back holds the masked line, never the text.
            assert!(out.iter().all(|l| !l.contains("pw-test")), "{what}: {out:?}");
            if yes {
                assert_eq!(out[1], format!("{MASKED} (ok)"), "{what}: {out:?}");
                assert_eq!(c.typed(), [("type \"pw-test\"".to_string(), true)], "{what}");
            } else {
                assert_eq!(out[1], format!("{MASKED} (error: denied: {SECURE_ENTRY} (not confirmed))"), "{what}: {out:?}");
                assert!(c.typed().is_empty(), "{what}: nothing typed: {:?}", c.lines);
            }
        }
    }
}

// ------------------------------------------------------------------ what the brain keeps

#[test]
fn the_password_is_masked_in_the_pill_the_logs_and_what_the_model_is_told_next() {
    for yes in [true, false] {
        let what = format!("answer {yes}");
        let m = serve(vec![chat(&format!("{PASSWORD_AT}\ntype \"pw-test\"\n")), chat("done \"signed in\"\n")]);
        let b = brain_logged(&m);
        let mut c = Client::connect(&b, "background", yes);
        c.send("input.text.append", json!({"text": "sign in to the fixture"}));
        c.run(ended).unwrap_or_else(|| panic!("{what}: the task never ended: {:?}", c.seen));
        asked_once_for_the_password(&c, &what);
        // The command itself is the one place the text goes: posted only once confirmed.
        if yes {
            assert_eq!(c.typed(), [("type \"pw-test\"".to_string(), true)], "{what}");
        } else {
            assert!(c.typed().is_empty(), "{what}: {:?}", c.lines);
        }
        // Nothing else the brain told the client holds it: the pill, notes, errors, labels.
        for e in c.seen.iter().filter(|e| e["type"] != "computer.commands") {
            assert!(!e.to_string().contains("pw-test"), "{what}: {e}");
        }
        // Nor does anything the brain wrote down (run log, its own log), and the masked line is there.
        let written = b.written();
        assert!(!written.contains("pw-test"), "{what}: {written}");
        assert!(written.contains(MASKED.replace('"', "\\\"").as_str()), "{what}: the masked line is kept: {written}");
        // Nor does what the model is told next about the lines that ran.
        for r in m.requests.lock().unwrap().iter() {
            assert!(!r.body.contains("pw-test"), "{what}: {}", r.body);
        }
        if yes {
            let second = m.requests.lock().unwrap()[1].body.clone();
            assert!(second.contains(&MASKED.replace('"', "\\\"")), "{what}: it is told the masked line: {second}");
        }
    }
}

#[test]
fn a_stopped_task_says_which_command_failed_or_was_denied_and_why() {
    let generic = "Task stopped: command failed or denied";
    // The client reports an error that ends the task.
    let m = serve(vec![chat("click 10 10\n"), chat("done \"never\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect(&b, "background", true);
    c.fail = vec![("click", "uia: the target app exited")];
    c.send("input.text.append", json!({"text": "click the button"}));
    let stop = c.run(|m| m["type"] == "error").unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(stop["data"]["code"], "stopped");
    assert_eq!(stop["data"]["message"], format!("{generic}: click 10 10: uia: the target app exited"));
    drop(b);

    // The safety gate denies the line.
    let m = serve(vec![chat("type \"sudo ls\"\n"), chat("done \"never\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect(&b, "background", true);
    c.send("input.text.append", json!({"text": "list the files"}));
    let stop = c.run(|m| m["type"] == "error").unwrap_or_else(|| panic!("{:?}", c.seen));
    // A line that enters keys and never ran is named masked: it may have been a password.
    assert_eq!(stop["data"]["message"], format!("{generic}: {MASKED}: denied: dangerous shell text"));
    drop(b);

    // The user says no to typing into a password field: the line is named masked.
    let m = serve(vec![chat(&format!("{PASSWORD_AT}\ntype \"pw-test\"\n")), chat("done \"never\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect(&b, "background", false);
    c.send("input.text.append", json!({"text": "sign in to the fixture"}));
    let stop = c.run(|m| m["type"] == "error").unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(
        stop["data"]["message"],
        format!("{generic}: {MASKED}: denied: {SECURE_ENTRY} (not confirmed)")
    );
}

// ------------------------------------------------------------------ the focus kind (`focus.kind`)

/// Everything the brain sent the client but the commands themselves.
fn told(c: &Client) -> String {
    c.seen.iter().filter(|e| e["type"] != "computer.commands").map(Value::to_string).collect::<Vec<_>>().join("\n")
}

/// The body of the model request `n` (0: the first).
fn request(m: &Mock, n: usize) -> String {
    m.requests.lock().unwrap().get(n).map(|r| r.body.clone()).unwrap_or_default()
}

#[test]
fn a_denied_typing_line_leaves_its_text_nowhere() {
    let m = serve(vec![chat("type \"sudo ls\"\n"), chat("done \"never\"\n")]);
    let b = brain_logged(&m);
    let mut c = Client::connect(&b, "background", true);
    c.send("input.text.append", json!({"text": "list the files"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["state"], "stopped", "{:?}", c.seen);
    assert!(c.lines.is_empty(), "{:?}", c.lines);
    // Not in the notes, the error, the gate's words or anything the brain wrote down.
    assert!(!told(&c).contains("sudo ls"), "{}", told(&c));
    let written = b.written();
    assert!(!written.contains("sudo ls"), "{written}");
    // A client without `focus.kind` is never asked for it.
    assert!(!c.seen.iter().any(|e| e["type"] == "ax.query" && e["data"]["focus"] == true), "{:?}", c.seen);
}

#[test]
fn keys_into_a_focus_the_client_could_not_check_ask_first_and_no_model_hears_of_them() {
    let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"signed in with hunter2x\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("unknown"));
    c.send("input.text.append", json!({"text": "sign in with hunter2x"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    let asked = c.asked();
    assert_eq!(asked, [(MASKED.to_string(), CONFIRM_SECURE_UNCHECKED.to_string())], "{asked:?}");
    assert_eq!(c.typed(), [("type \"hunter2x\"".to_string(), true)], "{:?}", c.lines);
    // Asked before any risk call: the gate's verdict carries no score.
    let verdicts: Vec<&Value> = c.seen.iter().filter(|e| e["type"] == "computer.safety.finished").collect();
    assert!(verdicts.iter().all(|v| v["data"].get("risk").is_none()), "{verdicts:?}");
    // Typed with the yes, into a field nobody could check: for this task the text may be a
    // password, so the person's words that named the task, and the model's own words after
    // it, are masked from then on.
    assert_eq!(end["data"]["title"], "sign in with •••••••", "{end}");
    let typed_at = c
        .seen
        .iter()
        .position(|e| e["type"] == "computer.commands" && e.to_string().contains("type \\\"hunter2x\\\""))
        .unwrap();
    for e in c.seen[typed_at..].iter().filter(|e| e["type"] != "computer.commands") {
        assert!(!e.to_string().contains("hunter2x"), "{e}");
    }
}

/// Nothing of this line is text, so it is shown; but not what the model wrote
/// after it, as if SkyNet had found that.
#[test]
fn a_key_into_a_focus_the_client_could_not_check_is_asked_about_without_the_models_note() {
    let m = serve(vec![chat("press enter (button \"Cancel\")\n"), chat("done \"ok\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", false, Some("unknown"));
    c.send("input.text.append", json!({"text": "close the question"}));
    c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    let asked = c.asked();
    assert!(!asked.is_empty() && asked.iter().all(|(line, _)| line == "press enter"), "{asked:?}");
}

/// Typed with a yes to "could not check": what is learned holds for this
/// task only. The next task in the same session is told as it came.
#[test]
fn text_typed_after_could_not_check_is_masked_for_its_own_task_only() {
    let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"signed in\"\n"), chat("done \"noted\"\n"), chat("done \"noted\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("unknown"));
    c.send("input.text.append", json!({"text": "sign in with hunter2x"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["title"], "sign in with •••••••", "{end}");
    c.send("input.text.append", json!({"text": "write down hunter2x was the old one"}));
    let next = c.run(|e| ended(e) && e["data"]["task_id"] != end["data"]["task_id"]).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(next["data"]["title"], "write down hunter2x was the old one", "{next}");
}

#[test]
fn a_password_field_the_client_reports_masks_the_persons_words_too() {
    // Known to be a password field: the text is a secret, scrubbed from the task's title too.
    let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"signed in\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("password"));
    c.send("input.text.append", json!({"text": "sign in with hunter2x"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    asked_once_for_the_password(&c, "password focus");
    assert_eq!(end["data"]["title"], "sign in with •••••••", "{end}");
    // From the question on (before it, nobody knew), nothing told holds it.
    let asked = c.seen.iter().position(|e| e["type"] == "confirm.request").unwrap();
    for e in c.seen[asked..].iter().filter(|e| e["type"] != "computer.commands") {
        assert!(!e.to_string().contains("hunter2x"), "{e}");
    }
}

/// The confirmed line the client found going into an ordinary field
/// (`NOT_SECURE_FIELD`) after a yes to "could not check": its text was never
/// shown and never risk-checked, so it goes through the gate again, the focus
/// now known plain: the risk check runs, a pill (if it asks) shows the text,
/// and only a pass or a yes there types it. Once typed it is kept as ordinary
/// typed text is.
#[test]
fn a_could_not_check_line_on_a_plain_field_goes_through_the_gate_again() {
    let sent = |c: &Client| -> Vec<(String, bool)> {
        c.lines.iter().filter(|(l, _, _)| l.starts_with("type ")).map(|(l, ok, _)| (l.clone(), *ok)).collect()
    };
    let line = "type \"hunter2x\"".to_string();
    // The risk check passes it: nothing more is asked, it is typed plain.
    let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"typed\"\n")]);
    let b = brain_logged(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("unknown"));
    c.once = vec![("type \"hunter2x\"", true, NOT_SECURE_FIELD, 0)];
    c.send("input.text.append", json!({"text": "type the code"}));
    c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(sent(&c), [(line.clone(), true), (line.clone(), false)]);
    assert_eq!(c.asked(), [(MASKED.to_string(), CONFIRM_SECURE_UNCHECKED.to_string())]);
    let typing = c
        .seen
        .iter()
        .filter(|e| e["type"] == "computer.commands")
        .flat_map(|e| e["data"]["cmds"].as_array().unwrap().clone())
        .find(|cmd| cmd["line"] == json!(line))
        .map(|cmd| cmd["cmd_id"].clone())
        .unwrap();
    let scored: Vec<&Value> = c
        .seen
        .iter()
        .filter(|e| e["type"] == "computer.safety.finished" && e["data"]["cmd_id"] == typing && e["data"].get("risk").is_some())
        .collect();
    assert_eq!(scored.len(), 1, "the risk check ran once, for the plain field: {:?}", c.seen);
    let next = request(&m, 1);
    assert!(next.contains("type \\\"hunter2x\\\" (ok"), "kept as ordinary typed text: {next}");
    drop(b);

    // The risk check asks: a pill that shows the text; only a yes types it.
    for second in [true, false] {
        let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"typed\"\n")]);
        // The top of the risk scale (0..4): the gate asks.
        let b = brain_risk(&m, false, 0.9, 4.0);
        let mut c = Client::connect_with(&b, "background", true, Some("unknown"));
        c.once = vec![("type \"hunter2x\"", true, NOT_SECURE_FIELD, 0)];
        c.answers = vec![true, second];
        c.send("input.text.append", json!({"text": "type the code"}));
        let end = c.run(ended).unwrap_or_else(|| panic!("{second}: {:?}", c.seen));
        let asked = c.asked();
        assert_eq!(asked.len(), 2, "{second}: {asked:?}");
        // Both pills are for the same command: their reasons, in order.
        let reasons: Vec<String> = c
            .seen
            .iter()
            .filter(|e| e["type"] == "computer.safety.finished" && e["data"]["outcome"] == "confirm")
            .map(|e| e["data"]["reason"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(reasons.len(), 2, "{second}: {reasons:?}");
        assert_eq!((asked[0].0.as_str(), reasons[0].as_str()), (MASKED, CONFIRM_SECURE_UNCHECKED), "{second}");
        assert!(asked[1].0.starts_with(&line), "{second}: the text is shown: {asked:?}");
        assert!(reasons[1].starts_with("risk "), "{second}: the risk check asked: {reasons:?}");
        if second {
            assert_eq!(sent(&c), [(line.clone(), true), (line.clone(), false)], "{second}");
            assert_eq!(end["data"]["state"], "done", "{second}: {:?}", c.seen);
        } else {
            assert_eq!(sent(&c), [(line.clone(), true)], "{second}: never typed");
            assert_eq!(end["data"]["state"], "stopped", "{second}: {:?}", c.seen);
        }
    }
}

#[test]
fn keys_into_a_field_the_client_says_is_plain_are_shown_as_written() {
    // A risky line asks, and its pill names the text: the client checked the focus.
    let m = serve(vec![chat("type \"hello there\"\n"), chat("done \"typed\"\n")]);
    let b = brain_risk(&m, false, 0.9, 0.95);
    let mut c = Client::connect_with(&b, "background", true, Some("plain"));
    c.send("input.text.append", json!({"text": "say hello"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    let asked = c.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].0.starts_with("type \"hello there\""), "{asked:?}");
    assert!(asked[0].1 != SECURE_ENTRY && asked[0].1 != CONFIRM_SECURE_UNCHECKED, "{asked:?}");
    assert_eq!(c.typed(), [("type \"hello there\"".to_string(), false)], "{:?}", c.lines);
}

#[test]
fn a_line_refused_part_way_sends_only_what_was_not_typed_once_confirmed() {
    let m = serve(vec![chat("click 260 30\ntype \"user hunter2x\"\n"), chat("done \"signed in\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("plain"));
    // "user " went out; then the focus moved to a password field.
    c.once = vec![("type \"user hunter2x\"", false, SECURE_FIELD_KEYS, 5)];
    c.send("input.text.append", json!({"text": "sign in"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    asked_once_for_the_password(&c, "partial");
    let sent: Vec<(String, bool)> = c.lines.iter().filter(|(l, _, _)| l.starts_with("type ")).map(|(l, ok, _)| (l.clone(), *ok)).collect();
    assert_eq!(
        sent,
        [("type \"user hunter2x\"".to_string(), false), ("type \"hunter2x\"".to_string(), true)],
        "the rest only, confirmed"
    );
    assert!(!told(&c).contains("hunter2x"), "{}", told(&c));
    assert!(!request(&m, 1).contains("hunter2x"), "{}", request(&m, 1));
}

#[test]
fn a_password_field_typed_by_element_is_never_confirmed_and_the_model_is_told_to_click_it() {
    let m = serve(vec![chat("type #1 \"hunter2x\"\n"), chat("done \"stopped\"\n")]);
    let b = brain_logged(&m);
    let mut c = Client::connect(&b, "background", true);
    c.fail = vec![("type #1", SECURE_FIELD_ELEMENT)];
    c.send("input.text.append", json!({"text": "sign in"}));
    // Not stopped by the refusal: the model is asked again (the logged brain never takes its "done").
    c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert!(c.asked().is_empty(), "no pill: {:?}", c.asked());
    assert_eq!(c.lines.iter().filter(|(l, _, _)| l.starts_with("type ")).count(), 1, "never sent again: {:?}", c.lines);
    let next = request(&m, 1);
    assert!(next.contains("that element is a password field"), "{next}");
    assert!(next.contains("type #1 \\\"•••••••\\\""), "{next}");
    assert!(!next.contains("hunter2x"), "{next}");
    assert!(!told(&c).contains("hunter2x"), "{}", told(&c));
    assert!(!b.written().contains("hunter2x"), "{}", b.written());
}

#[test]
fn the_same_keys_again_are_named_masked_when_skipped() {
    // The model presses the same key three times on an unchanged screen: the third is skipped
    // and the task ends stuck. Its words name the line as it may be shown (masked), and the
    // feedback to the model too.
    let m = serve(vec![chat("press q\n"), chat("press q\n"), chat("press q\n"), chat("press q\n")]);
    let b = brain_logged(&m);
    let mut c = Client::connect(&b, "background", true);
    c.send("input.text.append", json!({"text": "quit it"}));
    c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    let end = c.seen.iter().find(|e| e["type"] == "error").expect("stopped");
    assert_eq!(end["data"]["code"], "stuck", "{end}");
    // What the run log keeps of it.
    let written = b.written();
    assert!(written.contains("skipped a third attempt at the same actions: press \u{2022}"), "{written}");
    assert!(!written.contains("same actions: press q"), "{written}");
    let feedback = request(&m, 2);
    assert!(feedback.contains("exactly the same actions as last turn: press \u{2022}"), "{feedback}");
}

#[test]
fn a_pill_for_typing_into_an_element_never_shows_the_text() {
    // The element may have turned into a password field since its table was read: only the
    // client can tell, when it acts. The pill names the element, never the text.
    let m = serve(vec![chat("type #1 \"hunter2x\"\n"), chat("done \"typed\"\n")]);
    let b = brain_risk(&m, false, 0.9, 4.0);
    let mut c = Client::connect(&b, "background", true);
    c.send("input.text.append", json!({"text": "fill the name"}));
    c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    let asked = c.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].0.starts_with("type #1 \"•••••••\""), "{asked:?}");
    assert!(asked[0].0.contains("Name"), "the element is named: {asked:?}");
    assert!(!told(&c).contains("hunter2x"), "{}", told(&c));
    assert_eq!(c.typed(), [("type #1 \"hunter2x\"".to_string(), false)], "the client gets the text itself");
}

#[test]
fn a_focus_that_is_no_password_field_after_all_is_typed_once_more_only_after_could_not_check() {
    // Said yes to "could not check", and nothing was typed: the line goes once more, plain.
    let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"typed\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("unknown"));
    c.once = vec![("type \"hunter2x\"", true, NOT_SECURE_FIELD, 0)];
    c.send("input.text.append", json!({"text": "please enter hunter2x for me"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    let sent: Vec<(String, bool)> = c.lines.iter().filter(|(l, _, _)| l.starts_with("type ")).map(|(l, ok, _)| (l.clone(), *ok)).collect();
    assert_eq!(sent, [("type \"hunter2x\"".to_string(), true), ("type \"hunter2x\"".to_string(), false)]);
    assert_eq!(c.asked().len(), 1, "{:?}", c.asked());
    // It went into an ordinary field: nothing is learned, the person's words stay as written.
    assert_eq!(end["data"]["title"], "please enter hunter2x for me", "{end}");

    // Said yes to "a password field": never typed again; the model is told to look first.
    let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"stopped\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("password"));
    c.once = vec![("type \"hunter2x\"", true, NOT_SECURE_FIELD, 0)];
    c.send("input.text.append", json!({"text": "sign in"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["state"], "done", "{:?}", c.seen);
    asked_once_for_the_password(&c, "password, then not");
    assert_eq!(c.lines.iter().filter(|(l, _, _)| l.starts_with("type ")).count(), 1, "{:?}", c.lines);
    let next = request(&m, 1);
    assert!(next.contains("not a password field any more"), "{next}");
    assert!(!next.contains("hunter2x"), "{next}");
}

#[test]
fn a_dry_run_keeps_typing_lines_masked_in_what_it_writes_down_and_tells_the_model() {
    let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"planned\"\n")]);
    let b = brain_logged(&m);
    let mut c = Client::connect(&b, "dry-run", true);
    c.send("input.text.append", json!({"text": "type the code"}));
    c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    let written = b.written();
    assert!(!written.contains("hunter2x"), "{written}");
    assert!(written.contains(MASKED.replace('"', "\\\"").as_str()), "{written}");
    assert!(!request(&m, 1).contains("hunter2x"), "{}", request(&m, 1));
    assert!(!told(&c).contains("hunter2x"), "{}", told(&c));
}

/// A Return the person said yes to as "could not check", which the client
/// then finds going into an ordinary field: it is judged as it would have
/// been before it ran, the whole line typed in pieces before it included.
#[test]
fn a_return_gated_again_on_a_plain_field_checks_the_whole_typed_line() {
    // Into the Name field (clicked): a Return there is no unknown focus to the risk check.
    let m = serve(vec![chat("click 260 30\ntype \"skynet run --text hi\"\npress return\n"), chat("done \"ran\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("unknown"));
    c.once = vec![("press return", true, NOT_SECURE_FIELD, 0)];
    // Yes to "could not check" for the text and for the Return; no to anything after.
    c.answers = vec![true, true, false];
    c.send("input.text.append", json!({"text": "start it"}));
    c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    let reasons: Vec<String> = c
        .seen
        .iter()
        .filter(|e| e["type"] == "computer.safety.finished" && e["data"]["outcome"] == "confirm")
        .map(|e| e["data"]["reason"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(reasons.len(), 3, "{reasons:?}");
    assert!(reasons[2].starts_with("starts another SkyNet agent"), "{reasons:?}");
    let returns: Vec<&(String, bool, bool)> = c.lines.iter().filter(|(l, _, _)| l == "press return").collect();
    assert_eq!(returns.len(), 1, "never sent again after the no: {:?}", c.lines);
}

/// After a yes to "could not check" the client found an ordinary field, and
/// the line sent again plain was then refused for a password field (the
/// focus moved meanwhile): the line is a password entry after all, so its
/// text is masked in the task's title and the stop that names it.
#[test]
fn a_password_refusal_of_the_line_sent_again_masks_it_as_a_password() {
    let m = serve(vec![chat("type \"hunter2x\"\n"), chat("done \"never\"\n")]);
    let b = brain(&m);
    let mut c = Client::connect_with(&b, "background", true, Some("unknown"));
    c.once = vec![("type \"hunter2x\"", true, NOT_SECURE_FIELD, 0), ("type \"hunter2x\"", false, SECURE_FIELD_KEYS, 0)];
    c.send("input.text.append", json!({"text": "sign in with hunter2x"}));
    let end = c.run(ended).unwrap_or_else(|| panic!("{:?}", c.seen));
    assert_eq!(end["data"]["state"], "stopped", "{:?}", c.seen);
    assert_eq!(end["data"]["title"], "sign in with •••••••", "{end}");
    let stop = c.seen.iter().find(|e| e["type"] == "error").expect("said why it stopped");
    assert!(!stop.to_string().contains("hunter2x"), "{stop}");
    assert!(stop["data"]["message"].as_str().unwrap_or_default().contains(MASKED), "{stop}");
}
