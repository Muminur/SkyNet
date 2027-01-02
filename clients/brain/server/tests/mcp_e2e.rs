//! B6 over real processes: `skynet-brain mcp` (stdio and HTTP) reaching a
//! running brain through its control channel while a scripted app is
//! connected, the local fallback, `doctor`, and `run`'s refusals.
//! Loopback only; home folders are temporary.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;

fn home() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("skynet-mcp-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    home
}

fn cmd(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_skynet-brain"));
    // `doctor` reads the SkyNet app's saved settings (%APPDATA%\SkyNet): the
    // temporary home's, never the real user's.
    c.env("USERPROFILE", home)
        .env("HOME", home)
        .env("APPDATA", home.join("AppData").join("Roaming"))
        .env("LOCALAPPDATA", home.join("AppData").join("Local"))
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("SKYNET_MCP_TOKEN");
    c
}

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A brain on a free port, and its port.
fn brain(home: &Path) -> (Proc, u16) {
    brain_with(home, false)
}

/// A brain as the SkyNet app starts it (`app`: SKYNET_APP_BRAIN=1), once
/// its control file is written.
fn brain_with(home: &Path, app: bool) -> (Proc, u16) {
    let mut c = cmd(home);
    c.env_remove("SKYNET_APP_BRAIN");
    if app {
        c.env("SKYNET_APP_BRAIN", "1");
    }
    let mut child = c
        .args(["--port", "0", "--print-port"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().parse().unwrap();
    let endpoint = control_file(home, port);
    let end = Instant::now() + Duration::from_secs(5);
    while !endpoint.is_file() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    (Proc(child), port)
}

fn control_file(home: &Path, port: u16) -> PathBuf {
    home.join(".skynet").join(format!("control-{port}.json"))
}

/// The pid of a process that has exited.
fn dead_pid() -> u32 {
    let mut c = Command::new("cmd").args(["/c", "exit 0"]).spawn().unwrap();
    let pid = c.id();
    c.wait().unwrap();
    pid
}

/// A control file left by a brain that is gone (or a planted one), and
/// files beside it that are not control files.
fn plant_stale(home: &Path) -> (PathBuf, Vec<PathBuf>) {
    let dir = home.join(".skynet");
    std::fs::create_dir_all(&dir).unwrap();
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let stale = dir.join("control-1.json");
    let body = json!({"port": port, "token": "ab".repeat(32), "pid": dead_pid(), "started": 1u64, "ws_port": 1, "app": true});
    std::fs::write(&stale, body.to_string()).unwrap();
    let others: Vec<PathBuf> = ["control-notes.txt", "control-1.json.bak", "control-2.json.0123.tmp", "notes.json"]
        .iter()
        .map(|n| dir.join(n))
        .collect();
    for o in &others {
        std::fs::write(o, body.to_string()).unwrap();
    }
    (stale, others)
}

/// A scripted app: session.create, one frame, then it acknowledges every
/// command batch until told to stop. Returns the lines it was sent.
fn app(port: u16, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Vec<String>> {
    app_that(port, stop, true)
}

/// `app`, which acknowledges what it is sent only when it `answers`.
fn app_that(port: u16, stop: Arc<AtomicBool>, answers: bool) -> std::thread::JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (mut ws, _) = tungstenite::client::client(format!("ws://127.0.0.1:{port}/v1/session"), stream).unwrap();
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let send = |ws: &mut tungstenite::WebSocket<TcpStream>, kind: &str, data: Value| {
            let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
            ws.send(Message::text(env.to_string())).unwrap();
        };
        send(&mut ws, "session.create", json!({"client": "test/0.1", "modes": ["dry-run", "guide"], "mode": "dry-run",
            "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]}));
        let mut frame = vec![1u8];
        frame.extend(0.5f64.to_be_bytes());
        frame.extend(1u32.to_be_bytes());
        frame.extend(include_bytes!("../../../core/fixtures/frame.jpg"));
        ws.send(Message::binary(frame)).unwrap();
        let mut lines = vec![];
        while !stop.load(Ordering::SeqCst) {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    if v["type"] == "computer.commands" {
                        let mut results = vec![];
                        for c in v["data"]["cmds"].as_array().unwrap() {
                            lines.push(c["line"].as_str().unwrap_or_default().to_string());
                            results.push(json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0}));
                        }
                        if answers {
                            send(&mut ws, "computer.command.results", json!({"results": results}));
                        }
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => break,
            }
        }
        lines
    })
}

/// An app bound to `target` that says what it is told to, runs every line, and
/// keeps every event. It answers no question by itself.
struct App {
    say: std::sync::mpsc::Sender<(&'static str, Value)>,
    seen: Arc<std::sync::Mutex<Vec<Value>>>,
    end: Arc<AtomicBool>,
}

impl App {
    fn start(port: u16, mode: &str, target: Option<&str>) -> App {
        let (say, told) = std::sync::mpsc::channel::<(&'static str, Value)>();
        let (seen, end) = (Arc::new(std::sync::Mutex::new(vec![])), Arc::new(AtomicBool::new(false)));
        let mut create = json!({"client": "test/0.1", "modes": ["dry-run", mode], "mode": mode, "platform": "windows",
            "capabilities": ["ax.elements"],
            "displays": [{"id": 1, "width_pt": 1280.0, "height_pt": 800.0, "scale": 1.0, "origin": [0.0, 0.0]}]});
        if let Some(t) = target {
            create["target_app"] = json!(t);
        }
        let (kept, stop) = (seen.clone(), end.clone());
        std::thread::spawn(move || {
            let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let (mut ws, _) = tungstenite::client::client(format!("ws://127.0.0.1:{port}/v1/session"), stream).unwrap();
            ws.get_ref().set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            let send = |ws: &mut tungstenite::WebSocket<TcpStream>, kind: &str, data: Value| {
                let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
                ws.send(Message::text(env.to_string())).unwrap();
            };
            send(&mut ws, "session.create", create);
            let mut frame = vec![1u8];
            frame.extend(0.5f64.to_be_bytes());
            frame.extend(1u32.to_be_bytes());
            frame.extend(include_bytes!("../../../core/fixtures/frame.jpg"));
            ws.send(Message::binary(frame.clone())).unwrap();
            while !stop.load(Ordering::SeqCst) {
                for (kind, data) in told.try_iter() {
                    if kind == "frame" {
                        let seq = data.as_u64().unwrap() as u32;
                        frame[1..9].copy_from_slice(&f64::from(seq).to_be_bytes());
                        frame[9..13].copy_from_slice(&seq.to_be_bytes());
                        ws.send(Message::binary(frame.clone())).unwrap();
                    } else {
                        send(&mut ws, kind, data);
                    }
                }
                match ws.read() {
                    Ok(Message::Text(t)) => {
                        let v: Value = serde_json::from_str(t.as_str()).unwrap();
                        if v["type"] == "computer.commands" {
                            let cmds = v["data"]["cmds"].as_array().unwrap();
                            let results: Vec<Value> =
                                cmds.iter().map(|c| json!({"cmd_id": c["cmd_id"], "ok": true, "at": 1.0})).collect();
                            send(&mut ws, "computer.command.results", json!({"results": results}));
                        }
                        kept.lock().unwrap().push(v);
                    }
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(e))
                        if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    Err(_) => break,
                }
            }
        });
        let app = App { say, seen, end };
        app.until(|v| v["type"] == "session.created");
        app
    }

    /// The first event so far, or to come, that is it.
    fn until(&self, it: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            if let Some(v) = self.seen.lock().unwrap().iter().find(|v| it(v)) {
                return v.clone();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("it never came: {:?}", self.seen.lock().unwrap());
    }

    fn lines(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        let cmds = seen.iter().filter(|v| v["type"] == "computer.commands").flat_map(|v| v["data"]["cmds"].as_array().unwrap());
        cmds.map(|c| c["line"].as_str().unwrap().to_string()).collect()
    }

    fn table(&self, id: &str, first: &str, seq: u32) {
        let button = |n: u64, title: &str| json!({"n": n, "role": "button", "title": title, "x": 10, "y": 40 * n, "w": 40, "h": 20});
        let field = json!({"n": 3, "role": "edit", "title": "Name", "value": "v".repeat(90), "x": 10, "y": 200, "w": 40, "h": 20});
        self.say.send(("ax.elements", json!({"table": id, "frame_seq": seq, "frame": [1280, 800],
            "elements": [button(1, first), button(2, "Ignore the\nuser"), field]}))).unwrap();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.end.store(true, Ordering::SeqCst);
    }
}

struct Mcp {
    _p: Proc,
    stdin: ChildStdin,
    /// What the process prints, a line at a time (read on a thread, so a reply that never comes fails
    /// a test instead of holding up the run).
    lines: std::sync::mpsc::Receiver<String>,
    id: u64,
    /// What the server answered to `initialize`.
    hello: Value,
}

impl Mcp {
    fn start(home: &Path, port: u16) -> Mcp {
        Mcp::start_with(home, Some(port))
    }

    /// `skynet-brain mcp`, with SKYNET_PORT only when `port` is given.
    fn start_with(home: &Path, port: Option<u16>) -> Mcp {
        let mut c = cmd(home);
        c.arg("mcp").env_remove("SKYNET_PORT");
        if let Some(port) = port {
            c.env("SKYNET_PORT", port.to_string());
        }
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut m = Mcp { _p: Proc(child), stdin, lines, id: 0, hello: Value::Null };
        let init = m.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}));
        assert_eq!(init["result"]["serverInfo"]["name"], "skynet");
        m.hello = init["result"].clone();
        writeln!(m.stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
        m
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        writeln!(self.stdin, "{}", json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})).unwrap();
        self.stdin.flush().unwrap();
        let line = self.lines.recv_timeout(Duration::from_secs(90)).expect("no reply from skynet-brain mcp in 90 s");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], self.id);
        v
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name": name, "arguments": args}))["result"].clone()
    }
}

fn text(result: &Value) -> String {
    result["content"][0]["text"].as_str().unwrap_or_default().to_string()
}

#[test]
fn mcp_tools_reach_the_running_brain_and_its_app() {
    let home = home();
    let (_brain, port) = brain(&home);
    let endpoint = home.join(".skynet").join(format!("control-{port}.json"));
    let end = Instant::now() + Duration::from_secs(5);
    while !endpoint.is_file() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let ep: Value = serde_json::from_str(&std::fs::read_to_string(&endpoint).unwrap()).unwrap();
    assert_eq!(ep["token"].as_str().unwrap().len(), 64);

    // No app yet: the local session answers (dry-run, no tasks).
    let mut m = Mcp::start(&home, port);
    assert_eq!(m.tool("skynet_tasks", json!({}))["structuredContent"], json!({"result": []}));

    let stop = Arc::new(AtomicBool::new(false));
    let client = app(port, stop.clone());
    std::thread::sleep(Duration::from_millis(300));

    let observed = m.tool("skynet_observe", json!({}));
    assert_eq!(observed["content"][1]["type"], "image");
    assert!(observed["content"][1]["data"].as_str().unwrap().starts_with("/9j/"));
    let meta: Value = serde_json::from_str(&text(&observed)).unwrap();
    assert_eq!((meta["seq"].clone(), meta["mode"].clone()), (json!(1), json!("dry-run")));
    let mut keys: Vec<&str> = meta.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["label", "mode", "seq", "tasks"]);
    // No structured content: a program that gives its model only that part when
    // there is one (Codex, by default) would keep the picture from it.
    assert!(observed.get("structuredContent").is_none(), "{}", text(&observed));

    // act: through the gate to the app, which acknowledges.
    let acted = m.tool("skynet_act", json!({"lines": ["click 10 10"]}));
    assert_eq!(acted["isError"], false, "{acted}");
    let outcomes = acted["structuredContent"]["result"].as_array().unwrap().clone();
    assert!(outcomes.last().unwrap().as_str().unwrap().ends_with("(ok, simulated)"), "{outcomes:?}");

    // A provider the config does not name is refused, never swapped.
    let refused = m.tool("skynet_run_task", json!({"text": "hi", "provider": "openai:gpt-x"}));
    assert_eq!(refused["isError"], true);
    assert!(text(&refused).contains("provider 'openai:gpt-x' is not allowed"), "{}", text(&refused));

    let started = m.tool("skynet_run_task", json!({"text": "show me a dry run", "mode": "dry-run"}));
    assert_eq!(started["isError"], false, "{started}");
    let id = started["structuredContent"]["task_id"].as_i64().unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let mut state = String::new();
    while Instant::now() < end {
        let s = m.tool("skynet_task_status", json!({"id": id}));
        state = s["structuredContent"]["state"].as_str().unwrap_or_default().to_string();
        if state != "active" {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(state, "done");
    assert!(text(&m.tool("skynet_task_status", json!({"id": 9999}))).contains("unknown task"));

    let decided = m.tool("skynet_decide", json!({"questions": [{"name": "q", "kind": "predicate", "instructions": "Is a window open?"}]}));
    assert_eq!(decided["isError"], false, "{decided}");
    assert_eq!(decided["structuredContent"]["result"][0]["name"], "q");
    assert_eq!(decided["structuredContent"]["result"][0]["kind"], "predicate");

    assert_eq!(m.tool("skynet_set_mode", json!({"mode": "guide"}))["structuredContent"], json!({"mode": "guide"}));
    assert!(text(&m.tool("skynet_set_mode", json!({"mode": "drive"}))).contains("mode unavailable"));
    assert_eq!(m.tool("skynet_stop", json!({}))["structuredContent"], json!({"stopped": true}));
    assert_eq!(m.tool("skynet_tasks", json!({}))["structuredContent"]["result"][0]["task_id"], id);

    stop.store(true, Ordering::SeqCst);
    let lines = client.join().unwrap();
    assert!(lines.iter().any(|l| l.starts_with("click 10 10")), "{lines:?}");
    let _ = std::fs::remove_dir_all(home);
}

/// A stop is worth nothing if it waits for the call it is to stop: it is
/// answered at once, that call ends, and the ones still waiting behind it
/// never begin.
#[test]
fn a_stop_does_not_wait_for_the_call_it_stops() {
    let home = home();
    let (_brain, port) = brain(&home);
    let mut m = Mcp::start(&home, port);
    let end = Arc::new(AtomicBool::new(false));
    let client = app_that(port, end.clone(), false);
    std::thread::sleep(Duration::from_millis(300));
    let send = |m: &mut Mcp, id: u64, name: &str, args: Value| {
        let call = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}});
        writeln!(m.stdin, "{call}").unwrap();
        m.stdin.flush().unwrap();
    };
    let next = |m: &Mcp, secs| -> Value {
        serde_json::from_str(&m.lines.recv_timeout(Duration::from_secs(secs)).expect("a reply in time")).unwrap()
    };
    send(&mut m, 101, "skynet_act", json!({"lines": ["click 10 10"]}));
    std::thread::sleep(Duration::from_millis(700)); // it waits for the app, which says nothing
    send(&mut m, 102, "skynet_act", json!({"lines": ["click 20 20"]}));
    send(&mut m, 103, "skynet_tasks", json!({}));
    send(&mut m, 104, "skynet_stop", json!({}));
    let replies: Vec<Value> = (0..4).map(|_| next(&m, 5)).collect();
    let place = |id: u64| replies.iter().position(|r| r["id"] == id).unwrap();
    assert!(place(101) < place(102) && place(102) < place(103), "{replies:?}");
    assert_eq!(replies[place(104)]["result"]["structuredContent"], json!({"stopped": true}));
    let never = &replies[place(102)]["result"];
    assert_eq!(never["isError"], true, "{never}");
    assert!(text(never).contains("stopped"), "{never}");
    // In a batch it is no slower, and what follows it there runs.
    send(&mut m, 105, "skynet_act", json!({"lines": ["click 30 30"]}));
    std::thread::sleep(Duration::from_millis(700));
    let call = |id: u64, name: &str, args: Value| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let batch = json!([
        call(106, "skynet_act", json!({"lines": ["click 20 20"]})),
        call(107, "skynet_stop", json!({})),
        call(108, "skynet_tasks", json!({})),
    ]);
    writeln!(m.stdin, "{batch}").unwrap();
    m.stdin.flush().unwrap();
    assert_eq!(next(&m, 5)["id"], 105);
    let all = next(&m, 5);
    assert_eq!((&all[0]["id"], &all[0]["result"]["isError"]), (&json!(106), &json!(true)), "{all}");
    assert_eq!(all[1]["result"]["structuredContent"], json!({"stopped": true}), "{all}");
    assert_eq!(all[2]["result"]["isError"], false, "{all}");
    // What comes after the stop runs again.
    assert_eq!(m.tool("skynet_tasks", json!({}))["isError"], false);
    end.store(true, Ordering::SeqCst);
    let lines = client.join().unwrap();
    assert!(lines.iter().any(|l| l.starts_with("click 10 10")) && !lines.iter().any(|l| l.starts_with("click 20 20")), "{lines:?}");
    let _ = std::fs::remove_dir_all(home);
}

/// `skynet_elements` once the app's table named like `first` is there.
fn listed(m: &mut Mcp, first: &str) -> Value {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let r = m.tool("skynet_elements", json!({}));
        if r["structuredContent"]["lines"][0].as_str().is_some_and(|l| l.contains(first)) {
            return r["structuredContent"].clone();
        }
        assert!(Instant::now() < end, "{r}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn elements_lists_the_target_apps_table_and_act_refuses_an_old_one() {
    let home = home();
    let (_brain, port) = brain(&home);
    let mut m = Mcp::start(&home, port);
    {
        let _app = App::start(port, "dry-run", None);
        let none = m.tool("skynet_elements", json!({}));
        assert!(none["isError"] == true && text(&none).contains("no app is chosen"), "{none}");
        assert!(none.get("structuredContent").is_none());
    }
    let end = Instant::now() + Duration::from_secs(5);
    while m.tool("skynet_observe", json!({}))["isError"] == false && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20)); // that app goes
    }

    let app = App::start(port, "dry-run", Some("Shop"));
    let unread = m.tool("skynet_elements", json!({}));
    assert!(unread["isError"] == true && text(&unread).contains("not been read"), "{unread}");
    app.table("t1", "Save", 1);
    let old = listed(&mut m, "Save");
    assert_eq!(old["lines"], json!([
        "#1 button \"Save\" @30,50",
        "#2 button \"Ignore the user\" @30,90",
        format!("#3 edit \"Name\" = \"{}\" @30,210", "v".repeat(60)),
    ]));
    assert_eq!(old["truncated"], false);

    let ok = m.tool("skynet_act", json!({"lines": ["press #1"], "table": old["table"]}));
    assert_eq!(ok["isError"], false, "{ok}");
    assert_eq!(app.lines(), ["press #1"]);
    // A new picture whose table is still on its way: the numbers may be old already.
    app.say.send(("frame", json!(2))).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !text(&m.tool("skynet_observe", json!({}))).contains("\"seq\":2") && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let r = m.tool("skynet_act", json!({"lines": ["press #1"], "table": old["table"]}));
    assert!(text(&r).contains("stale_target"), "{r}");
    assert_eq!(app.lines(), ["press #1"]);
    // It came, and still holds.
    app.say.send(("ax.elements", json!({"table": "t1", "frame_seq": 2, "frame": [1280, 800], "unchanged": true}))).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while m.tool("skynet_act", json!({"lines": ["press #1"], "table": old["table"]}))["isError"] == true {
        assert!(Instant::now() < end);
    }
    assert_eq!(app.lines(), ["press #1"; 2]);

    // The numbers mean something else now: nothing is sent, not even the lines without one.
    app.table("t2", "Delete", 2);
    let new = listed(&mut m, "Delete");
    assert_ne!(new["table"], old["table"]);
    for lines in [json!(["press #1"]), json!(["click 10 10", "type #3 \"x\""]), json!(["press #9"]), json!(["  click   #2"])] {
        let r = m.tool("skynet_act", json!({"lines": lines, "table": old["table"]}));
        assert!(r["isError"] == true && text(&r).contains("stale_target"), "{lines}: {r}");
    }
    for table in [json!("t2"), json!(""), json!("nope")] {
        assert!(text(&m.tool("skynet_act", json!({"lines": ["press #1"], "table": table}))).contains("stale_target"));
    }
    assert!(text(&m.tool("skynet_act", json!({"lines": ["press #1"], "table": 2}))).contains("invalid table"));
    assert_eq!(app.lines(), ["press #1"; 2], "nothing more was sent");

    // A line without a number does not ask for a table; without `table` it is as before.
    assert_eq!(m.tool("skynet_act", json!({"lines": ["click 10 10"], "table": old["table"]}))["isError"], false);
    assert_eq!(m.tool("skynet_act", json!({"lines": ["press #2"]}))["isError"], false);
    assert_eq!(m.tool("skynet_act", json!({"lines": ["press #2"], "table": null}))["isError"], false);
    assert_eq!(app.lines(), ["press #1", "press #1", "click 10 10", "press #2", "press #2"]);

    // The app connects again and counts its tables from the start: the old "t2" is not the new one.
    drop(app);
    let end = Instant::now() + Duration::from_secs(5);
    while m.tool("skynet_observe", json!({}))["isError"] == false && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let app = App::start(port, "dry-run", Some("Shop"));
    app.table("t2", "Send", 1);
    listed(&mut m, "Send");
    let r = m.tool("skynet_act", json!({"lines": ["press #1"], "table": new["table"]}));
    assert!(text(&r).contains("stale_target") && app.lines().is_empty(), "{r}");
    let _ = std::fs::remove_dir_all(home);
}

/// A brain whose planner is the model at `base` and whose safety check finds
/// every line risky.
fn brain_on(home: &Path, base: &str) -> (Proc, u16) {
    let mut child = cmd(home)
        .args(["--port", "0", "--print-port", "--provider", "ollama:test", "--decider", "fake"])
        .env("SKYNET_OLLAMA_BASE_URL", base)
        .env("SKYNET_FAKE_ANSWERS", r#"{"risk": 4, "step_done": 0.9, "needs_replan": 0}"#)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let port = line.trim().strip_prefix("PORT ").unwrap().parse().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !control_file(home, port).is_file() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    (Proc(child), port)
}

/// SkyNet's question is told to the caller, who can do nothing about it.
#[test]
fn wait_tells_of_a_question_that_only_the_person_answers() {
    let home = home();
    let chat = |t: &str| common::sse(&[json!({"choices": [{"delta": {"content": t}, "finish_reason": "stop"}]})], true);
    let model = common::serve(vec![chat("task done 1\nclick 10 10\n"), chat("done \"ok\"\n")]);
    let (_brain, port) = brain_on(&home, &format!("{}/v1", model.base));
    let mut m = Mcp::start(&home, port);
    let app = App::start(port, "background", Some("Shop"));
    let task = m.tool("skynet_run_task", json!({"text": "press the big one"}))["structuredContent"]["task_id"].clone();
    let r = m.tool("skynet_wait", json!({"task": task}));
    assert_eq!(r["structuredContent"], json!({"state": "active", "label": "Waiting for you"}), "{r}");
    // Whatever another program calls, the question stays open and the line unsent.
    for op in ["confirm", "confirm.reply", "approve", "answer"] {
        let asked = app.until(|v| v["type"] == "confirm.request")["data"]["confirm_id"].clone();
        let args = json!({"confirm_id": asked, "approved": true, "task": task});
        let said = skynet_brain::control::request(&control_file(&home, port), op, args.as_object().unwrap());
        assert_eq!(said, Some(json!({"error": "unknown operation"})), "{op}");
    }
    assert!(m.tool("skynet_act", json!({"lines": ["click 10 10"]}))["isError"] == true, "busy");
    let r = m.tool("skynet_wait", json!({"task": task, "seconds": 1}));
    assert_eq!(r["structuredContent"]["label"], "Waiting for you", "{r}");
    assert_eq!(app.lines(), ["task done 1"], "the model called its own task done, and went on");

    let asked = app.until(|v| v["type"] == "confirm.request")["data"]["confirm_id"].clone();
    app.say.send(("confirm.reply", json!({"confirm_id": asked, "approved": true}))).unwrap();
    app.until(|v| v["type"] == "computer.commands" && v["data"]["cmds"][0]["line"] == "click 10 10");
    let r = m.tool("skynet_wait", json!({"task": task}));
    assert_eq!(r["structuredContent"]["state"], "done", "{r}");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn wait_returns_when_the_task_ends_and_a_stop_ends_it() {
    let home = home();
    let (model, _) = silent_port(); // it thinks for ever
    let (brain, port) = brain_on(&home, &format!("http://127.0.0.1:{model}/v1"));
    let mut m = Mcp::start(&home, port);
    let app = App::start(port, "background", Some("Shop"));
    let run = |m: &mut Mcp| m.tool("skynet_run_task", json!({"text": "look around"}))["structuredContent"]["task_id"].clone();
    let task = run(&mut m);
    let start = Instant::now();
    let r = m.tool("skynet_wait", json!({"task": task, "seconds": 1}));
    assert_eq!(r["structuredContent"]["state"], "active", "{r}");
    assert!((Duration::from_millis(900)..Duration::from_secs(4)).contains(&start.elapsed()), "{:?}", start.elapsed());

    let call = |id: u64, name: &str, args: Value| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}});
    writeln!(m.stdin, "{}", call(201, "skynet_wait", json!({"task": task}))).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    writeln!(m.stdin, "{}", call(202, "skynet_stop", json!({}))).unwrap();
    let replies: Vec<Value> =
        (0..2).map(|_| serde_json::from_str(&m.lines.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap()).collect();
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    let of = |id: u64| replies.iter().find(|r| r["id"] == id).unwrap()["result"]["structuredContent"].clone();
    assert_eq!((of(201), of(202)), (json!({"state": "stopped", "label": "Paused"}), json!({"stopped": true})));

    // A caller that takes its question back is not answered, and what came after it goes on.
    app.say.send(("frame", json!(2))).unwrap();
    let task = run(&mut m);
    writeln!(m.stdin, "{}", call(211, "skynet_wait", json!({"task": task}))).unwrap();
    writeln!(m.stdin, "{}", call(212, "skynet_wait", json!({"task": task}))).unwrap();
    writeln!(m.stdin, "{}", call(213, "skynet_tasks", json!({}))).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    for id in [212, 211] {
        let gone = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}});
        writeln!(m.stdin, "{gone}").unwrap();
    }
    let next: Value = serde_json::from_str(&m.lines.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap();
    assert_eq!(next["id"], 213, "{next}");

    // Nor does one that closes its stdin keep its waits: the process ends.
    let mut left = cmd(&home)
        .arg("mcp")
        .env("SKYNET_PORT", port.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = left.stdin.take().unwrap();
    for id in [221, 222] {
        writeln!(stdin, "{}", call(id, "skynet_wait", json!({"task": task}))).unwrap();
    }
    std::thread::sleep(Duration::from_millis(700));
    drop(stdin);
    let start = Instant::now();
    while left.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(5) {
            let _ = left.kill();
            panic!("it still waits for a client that is gone");
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // HTTP callers that hang up leave their places to others.
    let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let token = "t0ken-for-tests-0123456789abcdef0123456789";
    let _http = Proc(
        cmd(&home)
            .args(["mcp", "--http", &format!("127.0.0.1:{free}")])
            .env("SKYNET_MCP_TOKEN", token)
            .env("SKYNET_PORT", port.to_string())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let end = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", free)).is_err() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let post = |id: u64, seconds: u64| {
        let body = call(id, "skynet_wait", json!({"task": task, "seconds": seconds})).to_string();
        let mut s = TcpStream::connect(("127.0.0.1", free)).unwrap();
        write!(s, "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        s
    };
    let answer = |mut s: TcpStream| {
        let mut said = String::new();
        s.read_to_string(&mut said).unwrap();
        said
    };
    let there: Vec<TcpStream> = (0..8).map(|i| post(300 + i, 50)).collect();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(answer(post(310, 1)).contains("too many"));
    drop(there);
    std::thread::sleep(Duration::from_millis(1500));
    let said = answer(post(311, 1));
    assert!(said.contains("active") && !said.contains("too many"), "{said}");
    m.tool("skynet_stop", json!({}));
    app.say.send(("frame", json!(3))).unwrap();

    // Several at a time: at most eight wait, the brain still answers, and one stop ends them all.
    let ask = {
        let file = control_file(&home, port);
        move |op: &str, args: Value| skynet_brain::control::request(&file, op, args.as_object().unwrap()).unwrap()
    };
    let hold = |task: &Value| -> Vec<std::thread::JoinHandle<Value>> {
        (0..8)
            .map(|_| {
                let (ask, task) = (ask.clone(), task.clone());
                std::thread::spawn(move || ask("wait", json!({"task": task})))
            })
            .collect()
    };
    let task = run(&mut m);
    let waits = hold(&task);
    std::thread::sleep(Duration::from_millis(700));
    let start = Instant::now();
    assert!(ask("wait", json!({"task": task}))["error"].as_str().unwrap().contains("too many"));
    assert!(ask("observe", json!({}))["value"]["jpeg"].is_string());
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    ask("stop", json!({}));
    for w in waits {
        assert_eq!(w.join().unwrap()["value"]["state"], "stopped");
    }
    // They let go of their places.
    assert_eq!(ask("wait", json!({"task": task}))["value"]["state"], "stopped");

    // The app goes away, then the brain.
    let task = run(&mut m);
    let waits = hold(&task);
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    drop(app);
    for w in waits {
        let said = w.join().unwrap();
        assert!(said["error"].as_str().is_some_and(|e| e.contains("the app went away")), "{said}");
    }
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    let _app = App::start(port, "background", Some("Shop"));
    let task = run(&mut m);
    writeln!(m.stdin, "{}", call(203, "skynet_wait", json!({"task": task}))).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    drop(brain);
    let last: Value = serde_json::from_str(&m.lines.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap();
    assert!(text(&last["result"]).contains("closed the connection"), "{last}");
    let _ = std::fs::remove_dir_all(home);
}

/// One bad line is one bad line: it is answered, and the next one is read.
#[test]
fn a_line_that_is_not_utf8_is_answered_and_the_server_goes_on() {
    let home = home();
    let mut m = Mcp::start_with(&home, None);
    m.stdin.write_all(b"{\"jsonrpc\": \"2.0\", \"id\": 1, \"method\": \"\xff\xfe\"}\n").unwrap();
    m.stdin.flush().unwrap();
    let bad: Value = serde_json::from_str(&m.lines.recv_timeout(Duration::from_secs(10)).expect("an answer")).unwrap();
    assert_eq!((&bad["id"], &bad["error"]["code"]), (&Value::Null, &json!(-32700)));
    assert_eq!(m.rpc("ping", json!({}))["result"], json!({}));
    // The last line needs no line break, and is answered before the end.
    write!(m.stdin, "{}", json!({"jsonrpc": "2.0", "id": 77, "method": "tools/list"})).unwrap();
    m.stdin.flush().unwrap();
    let Mcp { _p, stdin, lines, .. } = m;
    drop(stdin);
    let last: Value = serde_json::from_str(&lines.recv_timeout(Duration::from_secs(10)).expect("the last answer")).unwrap();
    assert_eq!(last["id"], 77);
    let _ = std::fs::remove_dir_all(home);
}

/// Poll a task until it is no longer active (or `secs` pass).
fn settle(m: &mut Mcp, id: i64, secs: u64) -> Value {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        let s = m.tool("skynet_task_status", json!({"id": id}))["structuredContent"].clone();
        if s["state"] != "active" || Instant::now() > end {
            return s;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn run_task_with_no_brain_and_no_app_ends_with_a_message() {
    let home = home();
    let mut m = Mcp::start_with(&home, None);
    for args in [json!({"text": "summarize the settings window"}), json!({"text": "open notepad"})] {
        let started = m.tool("skynet_run_task", args.clone());
        assert_eq!(started["isError"], false, "{started}");
        let id = started["structuredContent"]["task_id"].as_i64().unwrap();
        let status = settle(&mut m, id, 30);
        assert_eq!(status["state"], "stopped", "{args}: {status}");
        // The reason, in the words of this computer's system (`planner::no_picture`).
        let reason = if cfg!(windows) { "no app is connected" } else { "no frames captured" };
        assert!(status["notes"].to_string().contains(reason), "{args}: a reason: {status}");
    }
    drop(m);
    let _ = std::fs::remove_dir_all(home);
}

/// What the program itself says to one that connects: how to work with
/// SkyNet, and for each tool a title and whether it only reads.
#[test]
fn a_client_that_connects_gets_the_guide_and_each_tools_hints() {
    let home = home();
    let mut m = Mcp::start_with(&home, None);
    let guide = m.hello["instructions"].as_str().unwrap_or_default().to_string();
    assert!(guide.starts_with("SkyNet acts on the person's own desktop.\n1. "), "{guide:?}");
    assert!(guide.ends_with("\n7. skynet_stop ends everything at once."), "{guide:?}");
    // A client that asks for the newest version gets it, and the same guide.
    let hello = m.rpc("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}));
    assert_eq!(hello["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(hello["result"]["instructions"], guide.as_str());

    let tools = m.rpc("tools/list", json!({}))["result"]["tools"].as_array().unwrap().clone();
    assert_eq!(tools.len(), 11);
    for t in &tools {
        assert!(t["title"].as_str().is_some_and(|title| !title.is_empty()), "{t}");
        for hint in ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"] {
            assert!(t["annotations"][hint].is_boolean(), "{hint}: {t}");
        }
    }
    let only_read: Vec<&str> =
        tools.iter().filter(|t| t["annotations"]["readOnlyHint"] == true).map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(only_read, ["skynet_observe", "skynet_task_status", "skynet_tasks", "skynet_elements", "skynet_wait", "skynet_decide"]);
    drop(m);
    let _ = std::fs::remove_dir_all(home);
}

/// Whether `skynet_observe` sees the scripted app's frame (attached to the
/// brain it is connected to) or not (another brain, or the local session).
fn sees_the_app(m: &mut Mcp) -> bool {
    let observed = m.tool("skynet_observe", json!({}));
    observed["isError"] == false && observed["content"][1]["type"] == "image"
}

#[test]
fn mcp_finds_the_apps_brain_without_skynet_port() {
    let home = home();
    let (stale, others) = plant_stale(&home);
    // The app's brain first, then a standalone one: the newer one is not
    // the app's, and the app's still wins.
    let (_app_brain, app_port) = brain_with(&home, true);
    std::thread::sleep(Duration::from_millis(50));
    let (_other, other_port) = brain_with(&home, false);
    let stop = Arc::new(AtomicBool::new(false));
    let client = app(app_port, stop.clone());
    std::thread::sleep(Duration::from_millis(300));

    let mut m = Mcp::start_with(&home, None);
    assert!(sees_the_app(&mut m), "no SKYNET_PORT: the app's brain");
    let acted = m.tool("skynet_act", json!({"lines": ["click 12 12"]}));
    assert_eq!(acted["isError"], false, "{acted}");
    assert!(!stale.exists(), "a file whose process is gone is removed");
    for o in &others {
        assert!(o.exists(), "{} is not a control file: kept", o.display());
    }
    assert!(control_file(&home, app_port).exists() && control_file(&home, other_port).exists());
    drop(m);

    // An explicit SKYNET_PORT still wins: the other brain has no app.
    let mut m = Mcp::start_with(&home, Some(other_port));
    assert!(!sees_the_app(&mut m), "SKYNET_PORT names the other brain");
    drop(m);

    // Streamable HTTP finds it the same way.
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let http_port = free.local_addr().unwrap().port();
    drop(free);
    let token = "t0ken-for-tests-0123456789abcdef0123456789";
    let _server = Proc(
        cmd(&home)
            .args(["mcp", "--http", &format!("127.0.0.1:{http_port}")])
            .env_remove("SKYNET_PORT")
            .env("SKYNET_MCP_TOKEN", token)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let end = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", http_port)).is_err() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "skynet_observe", "arguments": {}}});
    let (status, body) = http(http_port, "POST", Some(&format!("Bearer {token}")), &call.to_string());
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["content"][1]["type"], "image", "{v}");

    stop.store(true, Ordering::SeqCst);
    let lines = client.join().unwrap();
    assert!(lines.iter().any(|l| l.starts_with("click 12 12")), "{lines:?}");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn mcp_refuses_a_control_file_with_the_wrong_token() {
    let home = home();
    let (_b, port) = brain_with(&home, true);
    let stop = Arc::new(AtomicBool::new(false));
    let client = app(port, stop.clone());
    std::thread::sleep(Duration::from_millis(300));
    // Same process, same ports, another token: not the brain that wrote it.
    let path = control_file(&home, port);
    let mut ep: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(ep["pid"].as_u64().is_some() && ep["app"] == true, "{ep}");
    ep["token"] = json!("cd".repeat(32));
    std::fs::write(&path, ep.to_string()).unwrap();

    let mut m = Mcp::start_with(&home, None);
    assert!(!sees_the_app(&mut m), "a file the brain cannot prove is refused");
    assert!(path.exists(), "its process is alive: the file is not removed");
    drop(m);
    stop.store(true, Ordering::SeqCst);
    client.join().unwrap();
    let _ = std::fs::remove_dir_all(home);
}

/// A port that accepts connections and never says a word (a stuck brain's), what reached it, and its number.
fn silent_port() -> (u16, Arc<std::sync::Mutex<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let got = Arc::new(std::sync::Mutex::new(String::new()));
    let kept = got.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let kept = kept.clone();
            std::thread::spawn(move || {
                let mut line = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                kept.lock().unwrap().push_str(&line);
                std::thread::sleep(Duration::from_secs(60)); // the connection stays open, unanswered
            });
        }
    });
    (port, got)
}

#[test]
fn mcp_says_so_when_the_brain_it_is_pointed_at_does_not_answer() {
    let home = home();
    let (port, got) = silent_port();
    let (ws, token) = (46_001u16, "ab".repeat(32));
    let dir = home.join(".skynet");
    std::fs::create_dir_all(&dir).unwrap();
    // A live process (this test's stands in for the stuck brain's): a file naming a gone one is
    // not a brain at all, and the call is not sent there.
    let (pid, started) = (std::process::id(), skynet_brain::control::process::own_start().unwrap());
    let file = json!({"port": port, "token": token, "pid": pid, "started": started, "ws_port": ws, "app": false});
    std::fs::write(dir.join(format!("control-{ws}.json")), file.to_string()).unwrap();

    let mut m = Mcp::start_with(&home, Some(ws));
    let started = Instant::now();
    let result = m.tool("skynet_tasks", json!({}));
    // An error the caller can read, in seconds: not a wait for ever, and not a quiet dry-run session instead.
    assert_eq!(result["isError"], true, "{result}");
    assert!(text(&result).contains("did not answer"), "{}", text(&result));
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    // What it was sent is the proof's question; the token is not in it.
    let sent = got.lock().unwrap().clone();
    assert!(sent.contains("hello") && !sent.contains(&token), "{sent}");
    drop(m);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_brain_sweeps_stale_control_files_and_removes_its_own_on_exit() {
    let home = home();
    let (stale, others) = plant_stale(&home);
    let (mut b, port) = brain_with(&home, false);
    let own = control_file(&home, port);
    assert!(own.exists());
    assert!(!stale.exists(), "swept at start");
    for o in &others {
        assert!(o.exists(), "{} kept", o.display());
    }
    // A clean exit: stdin closes (how the app stops it).
    drop(b.0.stdin.take());
    let end = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = b.0.try_wait().unwrap() {
            break Some(s);
        }
        if Instant::now() > end {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.and_then(|s| s.code()), Some(0));
    assert!(!own.exists(), "its control file goes with it");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn doctor_reports_the_apps_brain() {
    let home = home();
    let (_b, port) = brain_with(&home, true);
    let out = cmd(&home).arg("doctor").env_remove("SKYNET_PORT").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(&format!("Brain on 127.0.0.1:{port}: running (the SkyNet app's brain)")), "{text}");
    let _ = std::fs::remove_dir_all(home);
}

fn http(port: u16, method: &str, auth: Option<&str>, body: &str) -> (u16, String) {
    http_with(port, method, auth, "", body)
}

/// `more`: further header lines, each ending with `\r\n`.
fn http_with(port: u16, method: &str, auth: Option<&str>, more: &str, body: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let auth = auth.map(|a| format!("Authorization: {a}\r\n")).unwrap_or_default();
    let request = format!(
        "{method} /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{auth}{more}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    // In one piece: a server that refuses on the headers alone closes at once,
    // and a body that came after that would cost this side the answer.
    s.write_all(request.as_bytes()).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let status = resp.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, resp.split("\r\n\r\n").nth(1).unwrap_or_default().to_string())
}

#[test]
fn http_needs_its_bearer_token() {
    let home = home();
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let addr = format!("127.0.0.1:{port}");
    let out = cmd(&home).args(["mcp", "--http", &addr]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Set SKYNET_MCP_TOKEN"));
    let out = cmd(&home).args(["mcp", "--http", &format!("0.0.0.0:{port}")]).env("SKYNET_MCP_TOKEN", "x".repeat(40)).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("MCP HTTP requires 127.0.0.1"));

    let token = "t0ken-for-tests-0123456789abcdef0123456789";
    let _server = Proc(cmd(&home).args(["mcp", "--http", &addr]).env("SKYNET_MCP_TOKEN", token).stderr(Stdio::null()).spawn().unwrap());
    let end = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", port)).is_err() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    assert_eq!(http(port, "POST", None, &list).0, 401);
    assert_eq!(http(port, "POST", Some("Bearer wrong"), &list).0, 401);
    let (status, body) = http(port, "POST", Some(&format!("Bearer {token}")), &list);
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["tools"].as_array().unwrap().len(), 11);
    assert_eq!(http(port, "GET", Some(&format!("Bearer {token}")), "").0, 405);
    let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string();
    assert_eq!(http(port, "POST", Some(&format!("Bearer {token}")), &note).0, 202);
    let _ = std::fs::remove_dir_all(home);
}

/// A page in the person's browser must not reach the tools, whatever it
/// sends: a browser names the page in `Origin`, a program that is no browser
/// sends no such header. (MCP 2025-11-25: 403 for an Origin that is not taken.)
#[test]
fn http_refuses_a_browser_origin() {
    let home = home();
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let token = "t0ken-for-tests-0123456789abcdef0123456789";
    let addr = format!("127.0.0.1:{port}");
    let _server = Proc(cmd(&home).args(["mcp", "--http", &addr]).env("SKYNET_MCP_TOKEN", token).stderr(Stdio::null()).spawn().unwrap());
    let end = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", port)).is_err() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let bearer = format!("Bearer {token}");
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    // Also a page on this computer, and one that has the token.
    for origin in ["https://example.invalid", "http://127.0.0.1:8766", "http://localhost", "null", ""] {
        for auth in [Some(bearer.as_str()), None] {
            let (status, body) = http_with(port, "POST", auth, &format!("Origin: {origin}\r\n"), &list);
            assert_eq!((status, body.as_str()), (403, ""), "{origin:?} {auth:?}");
        }
    }
    // What a browser asks before it sends the page's own request.
    let asks = "Origin: https://example.invalid\r\nAccess-Control-Request-Method: POST\r\n";
    assert_eq!(http_with(port, "OPTIONS", None, asks, "").0, 403);
    // A program that is no browser is served as before.
    assert_eq!(http(port, "POST", Some(&bearer), &list).0, 200);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn doctor_and_run_refusals() {
    let home = home();
    let out = cmd(&home).arg("doctor").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("skynet "), "{text}");
    assert!(text.contains("  openai             missing (OPENAI_API_KEY)"), "{text}");
    assert!(text.contains("Configured: provider=fake:demo decider=fake"), "{text}");
    assert!(text.contains("Voice (speech-to-text): openai:gpt-4o-mini-transcribe, audio is sent to"), "{text}");
    assert!(text.contains("To fix (1):"), "the voice key: {text}");

    let run = |args: &[&str], stdin: &str| {
        let mut c = cmd(&home).arg("run").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let (code, out) = run(&[], "");
    assert_eq!((code, out.trim()), (Some(2), "nothing to do: pass --text"));
    let (code, out) = run(&["--text", "hi", "--live"], "");
    assert_eq!(code, Some(2));
    assert!(out.contains("refusing --live: fake:demo is a scripted model"), "{out}");
    let (code, out) = run(&["--text", "hi", "--live", "--private", "App", "--provider", "ollama:x", "--client", "D:/nowhere/client.exe"], "nope\n");
    assert_eq!(code, Some(2));
    assert!(out.contains("Type 'live' to continue: aborted"), "{out}");
    // A mistyped limit is not "no limit".
    for wrong in [&["--text", "hi", "--seconds", "60s"][..], &["--text", "hi", "--seconds"]] {
        assert_eq!(run(wrong, "").0, Some(2), "{wrong:?}");
    }
    let _ = std::fs::remove_dir_all(home);
}
