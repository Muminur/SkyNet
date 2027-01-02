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

    /// `skynet-brain mcp`, with SKYNET_PORT only when `port` is given, after
    /// the handshake of the revisions that have one.
    fn start_with(home: &Path, port: Option<u16>) -> Mcp {
        let mut m = Mcp::open(home, port);
        let init = m.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}));
        assert_eq!(init["result"]["serverInfo"]["name"], "skynet");
        m.hello = init["result"].clone();
        writeln!(m.stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
        m
    }

    /// `skynet-brain mcp` as it starts: nothing has been said to it yet.
    fn open(home: &Path, port: Option<u16>) -> Mcp {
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
        Mcp { _p: Proc(child), stdin, lines, id: 0, hello: Value::Null }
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
    http_as(port, "Host: 127.0.0.1\r\n", method, auth, more, body)
}

/// `http_with`, with the `Host` lines as given (none, one or several).
fn http_as(port: u16, host: &str, method: &str, auth: Option<&str>, more: &str, body: &str) -> (u16, String) {
    let auth = auth.map(|a| format!("Authorization: {a}\r\n")).unwrap_or_default();
    let request = format!(
        "{method} /mcp HTTP/1.1\r\n{host}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{auth}{more}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    http_raw(port, &request)
}

/// The status and the body of the answer to `request`, sent as it is.
fn http_raw(port: u16, request: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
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

// ---------------------------------------------------------------- MCP 2026-07-28

const TOKEN: &str = "t0ken-for-tests-0123456789abcdef0123456789";
/// The revision without a handshake, and the key under which a request names its revision.
const NEW: &str = "2026-07-28";
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
/// What the server speaks, the newest first.
const EVERY_VERSION: [&str; 5] = ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// `skynet-brain mcp --http` on a free port, with no brain: a local session answers.
fn http_server(home: &Path) -> (Proc, u16) {
    let (server, port, _) = http_server_heard(home, Stdio::null());
    (server, port)
}

/// `http_server`, and what the program writes to stderr when that is `Stdio::piped()`.
fn http_server_heard(home: &Path, stderr: Stdio) -> (Proc, u16, Option<std::process::ChildStderr>) {
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let addr = format!("127.0.0.1:{port}");
    let mut server = cmd(home);
    server.args(["mcp", "--http", &addr]).env_remove("SKYNET_PORT").env("SKYNET_MCP_TOKEN", TOKEN).stderr(stderr);
    let mut server = server.spawn().unwrap();
    let heard = server.stderr.take();
    let end = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", port)).is_err() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    (Proc(server), port, heard)
}

/// A request of revision 2026-07-28: it says by itself which revision it is
/// of and what its sender can do, in `_meta`.
fn modern(id: u64, method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        VERSION_KEY: NEW,
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// The header lines that revision wants beside the body: its number, the
/// method and, for a tool call, the tool's name.
fn mirrored(version: &str, method: &str, name: Option<&str>) -> String {
    let name = name.map(|n| format!("Mcp-Name: {n}\r\n")).unwrap_or_default();
    format!("MCP-Protocol-Version: {version}\r\nMcp-Method: {method}\r\n{name}")
}

/// POST `body` with the token and the header lines `more`: the status, and the answer (Null for none).
fn post(port: u16, more: &str, body: &Value) -> (u16, Value) {
    let (status, text) = http_with(port, "POST", Some(&format!("Bearer {TOKEN}")), more, &body.to_string());
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn call(id: u64, name: &str, args: Value) -> Value {
    modern(id, "tools/call", json!({"name": name, "arguments": args}))
}

/// ChatGPT through OpenAI's tunnel asks in revision 2026-07-28, which has no
/// handshake; Claude Code, Codex and Muse Code shake hands. One address
/// serves both.
#[test]
fn http_answers_a_modern_client_and_a_legacy_one_at_the_same_address() {
    let home = home();
    let (_server, port) = http_server(&home);
    // The new revision: the first request may ask what the server speaks.
    let (status, found) = post(port, &mirrored(NEW, "server/discover", None), &modern(1, "server/discover", json!({})));
    assert_eq!((status, &found["id"], &found["result"]["resultType"]), (200, &json!(1), &json!("complete")), "{found}");
    assert_eq!(found["result"]["supportedVersions"], json!(EVERY_VERSION));
    assert!(found["result"]["instructions"].as_str().is_some_and(|g| g.starts_with("SkyNet acts on the person's own desktop.")));
    assert_eq!(found["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "skynet");
    // Or it asks for the tools at once, and calls one.
    let (status, list) = post(port, &mirrored(NEW, "tools/list", None), &modern(2, "tools/list", json!({})));
    assert_eq!((status, list["result"]["tools"].as_array().map(Vec::len)), (200, Some(11)), "{list}");
    assert_eq!(list["result"]["resultType"], "complete");
    assert!(list["result"]["ttlMs"].is_u64() && list["result"]["cacheScope"] == "private", "{list}");
    let (status, tasks) = post(port, &mirrored(NEW, "tools/call", Some("skynet_tasks")), &call(3, "skynet_tasks", json!({})));
    assert_eq!((status, &tasks["result"]["resultType"], &tasks["result"]["isError"]), (200, &json!("complete"), &json!(false)), "{tasks}");
    // A name may come in base64, between `=?base64?` and `?=`.
    let (status, tasks) = post(port, &mirrored(NEW, "tools/call", Some("=?base64?c2t5bmV0X3Rhc2tz?=")), &call(4, "skynet_tasks", json!({})));
    assert_eq!((status, &tasks["result"]["structuredContent"]), (200, &json!({"result": []})), "{tasks}");
    // A method that revision does not have is 404, and the body tells it from any other 404.
    let (status, none) = post(port, &mirrored(NEW, "ping", None), &modern(5, "ping", json!({})));
    assert_eq!((status, &none["error"]["code"], &none["id"]), (404, &json!(-32601), &json!(5)), "{none}");
    // A tool the server does not have is an answer to the request, not a refusal of it.
    let (status, unknown) = post(port, &mirrored(NEW, "tools/call", Some("skynet_nope")), &call(6, "skynet_nope", json!({})));
    assert_eq!((status, &unknown["error"]["code"]), (200, &json!(-32602)), "{unknown}");
    // A request that names the revision in its header and not in its body, and one that does not say what its sender can do.
    let bare = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list"});
    let (status, said) = post(port, &mirrored(NEW, "tools/list", None), &bare);
    assert_eq!((status, &said["error"]["code"], &said["id"]), (400, &json!(-32602), &json!(7)), "{said}");
    let mut half = modern(8, "tools/list", json!({}));
    half["params"]["_meta"].as_object_mut().unwrap().remove("io.modelcontextprotocol/clientCapabilities");
    let (status, said) = post(port, &mirrored(NEW, "tools/list", None), &half);
    assert_eq!((status, &said["error"]["code"]), (400, &json!(-32602)), "{said}");
    // One message a POST.
    let two = json!([modern(9, "tools/list", json!({})), modern(10, "tools/list", json!({}))]);
    let (status, said) = post(port, &mirrored(NEW, "tools/list", None), &two);
    assert_eq!((status, &said["error"]["code"]), (400, &json!(-32600)), "{said}");
    // A notification is taken without an answer, as before.
    let note = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3}});
    assert_eq!(post(port, &mirrored(NEW, "notifications/cancelled", None), &note), (202, Value::Null));

    // A client that shakes hands, at the same address, is answered as it always was.
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}});
    for more in ["", "MCP-Protocol-Version: 2025-06-18\r\n"] {
        let (status, said) = post(port, more, &hello);
        assert_eq!((status, &said["result"]["protocolVersion"]), (200, &json!("2025-06-18")), "{more:?}: {said}");
        assert!(said["result"].get("resultType").is_none() && said["result"]["instructions"].is_string(), "{said}");
    }
    // With the header of its revision, and without one (before 2025-06-18 there was none).
    let plain = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    for more in ["MCP-Protocol-Version: 2025-11-25\r\n", "MCP-Protocol-Version: 2024-11-05\r\n", ""] {
        let (status, list) = post(port, more, &plain);
        let keys: Vec<&str> = list["result"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!((status, keys), (200, vec!["tools"]), "{more:?}");
    }
    let ping = json!({"jsonrpc": "2.0", "id": 3, "method": "ping"});
    assert_eq!(post(port, "MCP-Protocol-Version: 2025-06-18\r\n", &ping).1["result"], json!({}));
    // Several messages in one POST, as the oldest of those revisions allowed.
    let (status, both) = post(port, "", &json!([plain, ping]));
    assert_eq!((status, both.as_array().map(Vec::len)), (200, Some(2)), "{both}");
    let _ = std::fs::remove_dir_all(home);
}

/// Something between the caller and SkyNet (a tunnel, a gateway) may decide
/// by the headers what to let through: what the headers say and what the
/// body says must be the same, or nothing runs.
#[test]
fn http_refuses_a_version_header_that_differs_from_the_body() {
    let home = home();
    let (_server, port) = http_server(&home);
    let refused = |more: &str, body: &Value| {
        let (status, said) = post(port, more, body);
        assert_eq!((status, &said["error"]["code"], &said["id"]), (400, &json!(-32020), &body["id"]), "{more:?}: {said}");
        said["error"]["message"].as_str().unwrap().to_string()
    };
    let list = modern(1, "tools/list", json!({}));
    // The header names one revision and the body another.
    let why = refused(&mirrored("2025-06-18", "tools/list", None), &list);
    assert!(why.contains("MCP-Protocol-Version") && why.contains("2025-06-18") && why.contains(NEW), "{why}");
    // The body names the new revision and no header does; or the header is there twice.
    refused("Mcp-Method: tools/list\r\n", &list);
    refused(&format!("MCP-Protocol-Version: {NEW}\r\n{}", mirrored(NEW, "tools/list", None)), &list);
    // The method: another one, or none.
    let why = refused(&mirrored(NEW, "tools/call", None), &list);
    assert!(why.contains("Mcp-Method"), "{why}");
    refused(&format!("MCP-Protocol-Version: {NEW}\r\n"), &list);
    // The tool: another one, none, one that is no base64 where it says so, and one in other letters.
    let run = call(2, "skynet_run_task", json!({"text": "open notepad"}));
    let why = refused(&mirrored(NEW, "tools/call", Some("skynet_tasks")), &run);
    assert!(why.contains("Mcp-Name"), "{why}");
    refused(&mirrored(NEW, "tools/call", None), &run);
    refused(&mirrored(NEW, "tools/call", Some("=?base64?not base64?=")), &run);
    refused(&mirrored(NEW, "tools/call", Some("=?base64?c2t5bmV0X3Rhc2tz?=")), &run);
    refused(&mirrored(NEW, "tools/call", Some("SKYNET_RUN_TASK")), &run);
    // A client of an older revision sends no such headers. One that does must mean them.
    let old = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "skynet_run_task", "arguments": {"text": "open notepad"}}});
    refused("Mcp-Method: tools/list\r\n", &old);
    refused("MCP-Protocol-Version: 2025-06-18\r\nMcp-Method: tools/call\r\nMcp-Name: skynet_tasks\r\n", &old);
    // Nothing of what was refused ran: no task was started.
    let (status, tasks) = post(port, &mirrored(NEW, "tools/call", Some("skynet_tasks")), &call(4, "skynet_tasks", json!({})));
    assert_eq!((status, &tasks["result"]["structuredContent"]), (200, &json!({"result": []})), "{tasks}");
    // The names of headers are read whatever their case, as HTTP has it.
    let (status, said) = post(port, &format!("mcp-protocol-version: {NEW}\r\nMCP-METHOD: tools/list\r\n"), &list);
    assert_eq!(status, 200, "{said}");
    let _ = std::fs::remove_dir_all(home);
}

/// A client that asks in a revision the server does not speak learns which
/// ones it does, and can ask again in one of them.
#[test]
fn an_unsupported_version_names_the_supported_ones() {
    let home = home();
    let (_server, port) = http_server(&home);
    let unsupported = |requested: &str| {
        json!({"code": -32022, "message": "Unsupported protocol version",
            "data": {"supported": EVERY_VERSION, "requested": requested}})
    };
    let mut ask = modern(1, "tools/list", json!({}));
    ask["params"]["_meta"][VERSION_KEY] = json!("1900-01-01");
    let (status, said) = post(port, &mirrored("1900-01-01", "tools/list", None), &ask);
    assert_eq!((status, &said["id"], &said["error"]), (400, &json!(1), &unsupported("1900-01-01")), "{said}");
    // Named in the body alone.
    let (status, said) = post(port, "", &ask);
    assert_eq!((status, &said["error"]), (400, &unsupported("1900-01-01")), "{said}");
    // Named in the header alone (a rule since revision 2025-06-18), whatever the request: also a
    // handshake, and a notification, which has no id to answer to.
    let plain = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    let hello = json!({"jsonrpc": "2.0", "id": 3, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}});
    let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    for body in [&plain, &hello, &note] {
        let (status, said) = post(port, "MCP-Protocol-Version: 2099-01-01\r\n", body);
        let id = body.get("id").cloned().unwrap_or(Value::Null);
        assert_eq!((status, &said["id"], &said["error"]), (400, &id, &unsupported("2099-01-01")), "{body}: {said}");
    }
    // The first one it names is spoken.
    let newest = said_first(port, &ask);
    assert_eq!(newest, NEW);
    ask["params"]["_meta"][VERSION_KEY] = json!(NEW);
    let (status, list) = post(port, &mirrored(NEW, "tools/list", None), &ask);
    assert_eq!((status, &list["result"]["resultType"]), (200, &json!("complete")), "{list}");
    let _ = std::fs::remove_dir_all(home);
}

/// The first revision the server names when it refuses `ask`.
fn said_first(port: u16, ask: &Value) -> String {
    let (_, said) = post(port, "", ask);
    said["error"]["data"]["supported"][0].as_str().expect("a revision").to_string()
}

/// A page whose name was pointed at this computer (DNS rebinding) sends that
/// name in `Host`. Only a request for this computer itself is served.
#[test]
fn http_refuses_a_host_that_is_not_this_computer() {
    let home = home();
    let (server, port, heard) = http_server_heard(&home, Stdio::piped());
    let bearer = format!("Bearer {TOKEN}");
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    let ask = |host: &str, auth: Option<&str>| http_as(port, host, "POST", auth, "", &list);
    let own_port = format!("evil.example:{port}");
    let others = [
        "evil.example", "evil.example:8766", own_port.as_str(), "127.0.0.1.evil.example", "localhost.evil.example:8766",
        "192.168.1.5:8766", "0.0.0.0", "127.0.0.2", "[::ffff:127.0.0.1]", "::1", "localhost.", "127.0.0.1:", "127.0.0.1:80a",
        "127.0.0.1:8766:1", "localhost:99999999", "user@127.0.0.1", "127.0.0.1 evil.example", "",
    ];
    for host in others {
        // With the token and without it: the answer is the same, and it is not the token's.
        for auth in [Some(bearer.as_str()), None] {
            let (status, body) = ask(&format!("Host: {host}\r\n"), auth);
            assert_eq!((status, body.as_str()), (421, ""), "{host:?} {auth:?}");
        }
    }
    // No name at all, and two of them.
    assert_eq!(ask("", Some(&bearer)).0, 421);
    assert_eq!(ask("Host: 127.0.0.1\r\nHost: evil.example\r\n", Some(&bearer)).0, 421);
    assert_eq!(ask("Host: 127.0.0.1\r\nHost: 127.0.0.1\r\n", Some(&bearer)).0, 421);
    // This computer's own names, with a port or without one, in any case of letters.
    let with_port = format!("127.0.0.1:{port}");
    for host in ["127.0.0.1", with_port.as_str(), "127.0.0.1:8766", "localhost", "localhost:8766", "LocalHost:8766", "[::1]", "[::1]:8766"] {
        assert_eq!(ask(&format!("Host: {host}\r\n"), Some(&bearer)).0, 200, "{host:?}");
        assert_eq!(ask(&format!("Host: {host}\r\n"), None).0, 401, "{host:?}");
    }
    assert_eq!(ask(&format!("host:{with_port}\r\n"), Some(&bearer)).0, 200, "the header's name in small letters");
    // Whoever put a tunnel or a proxy in front learns why nothing answers: the program says so, once,
    // and without the name that was sent.
    drop(server);
    let mut said = String::new();
    heard.unwrap().read_to_string(&mut said).unwrap();
    assert_eq!(said.matches(skynet_brain::mcp::FOREIGN_HOST).count(), 1, "{said}");
    assert!(!said.contains("evil.example"), "{said}");
    let _ = std::fs::remove_dir_all(home);
}

/// What the HTTP server checks, in its order: the first check that fails
/// answers (the table in the README).
#[test]
fn http_answers_each_wrong_request_in_its_own_way() {
    let home = home();
    let (_server, port) = http_server(&home);
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    let token = format!("Authorization: Bearer {TOKEN}\r\n");
    let ask = |method: &str, path: &str, lines: &str, body: &str| {
        http_raw(port, &format!("{method} {path} HTTP/1.1\r\n{lines}Content-Length: {}\r\n\r\n{body}", body.len())).0
    };
    let ours = "Host: 127.0.0.1\r\n";
    // A page before a wrong name, a wrong name before a wrong token, a wrong token before a wrong path,
    // a wrong path before a wrong method.
    assert_eq!(ask("GET", "/other", "Origin: null\r\nHost: evil.example\r\n", ""), 403);
    assert_eq!(ask("GET", "/other", "Host: evil.example\r\n", ""), 421);
    assert_eq!(ask("GET", "/other", ours, ""), 401);
    assert_eq!(ask("GET", "/other", &format!("{ours}{token}"), ""), 404);
    for method in ["GET", "DELETE", "PUT"] {
        assert_eq!(ask(method, "/mcp", &format!("{ours}{token}"), ""), 405, "{method}");
    }
    // The path with a stroke at its end, and with a question after it, is the same path.
    for path in ["/mcp", "/mcp/", "/mcp?x=1"] {
        assert_eq!(ask("POST", path, &format!("{ours}{token}"), &list), 200, "{path}");
    }
    // `Accept` and `Content-Type` are not looked at: a client that sends neither, or odd ones, is served.
    let odd = format!("{ours}{token}Accept: text/html\r\nContent-Type: text/plain\r\n");
    assert_eq!(ask("POST", "/mcp", &odd, &list), 200);
    // A body that is no JSON is answered, with the error that says so.
    let (status, said) = http_raw(port, &format!("POST /mcp HTTP/1.1\r\n{ours}{token}Content-Length: 5\r\n\r\n{{nope"));
    assert_eq!((status, serde_json::from_str::<Value>(&said).unwrap()["error"]["code"].clone()), (200, json!(-32700)), "{said}");
    // A body of more than 16 MiB is refused when it is announced, before it is read.
    let big = format!("POST /mcp HTTP/1.1\r\n{ours}{token}Content-Length: {}\r\n\r\n", (16 << 20) + 1);
    assert_eq!(http_raw(port, &big).0, 413);
    // Headers of more than 64 KiB: 66 lines of 1000 bytes, and the answer comes with the last of them.
    let line = format!("X-Pad: {}\r\n", "a".repeat(1000 - "X-Pad: \r\n".len()));
    assert_eq!(line.len(), 1000);
    assert_eq!(http_raw(port, &format!("POST /mcp HTTP/1.1\r\n{}", line.repeat(66))).0, 431);
    let _ = std::fs::remove_dir_all(home);
}

/// Over stdio there are no headers: a request says in its body which
/// revision it is of. One program serves a client that shakes hands (Claude
/// Code, Codex, Muse Code today) and one that does not.
#[test]
fn stdio_answers_a_modern_client_and_a_legacy_one() {
    let home = home();
    // A modern client: nothing is said before `server/discover`, its way to find out what the server speaks.
    let mut m = Mcp::open(&home, None);
    let found = m.rpc("server/discover", modern(0, "", json!({}))["params"].clone());
    assert_eq!(found["result"]["resultType"], "complete", "{found}");
    assert_eq!(found["result"]["supportedVersions"], json!(EVERY_VERSION));
    assert!(found["result"]["instructions"].as_str().is_some_and(|g| g.ends_with("skynet_stop ends everything at once.")), "{found}");
    assert!(found["result"]["ttlMs"].is_u64() && found["result"]["cacheScope"] == "private", "{found}");
    let list = m.rpc("tools/list", modern(0, "", json!({}))["params"].clone());
    assert_eq!((&list["result"]["resultType"], list["result"]["tools"].as_array().map(Vec::len)), (&json!("complete"), Some(11)), "{list}");
    let tasks = m.rpc("tools/call", call(0, "skynet_tasks", json!({}))["params"].clone());
    assert_eq!(tasks["result"]["resultType"], "complete", "{tasks}");
    assert_eq!(tasks["result"]["structuredContent"], json!({"result": []}));
    // A revision the server does not speak: it names the ones it does.
    let mut params = modern(0, "", json!({}))["params"].clone();
    params["_meta"][VERSION_KEY] = json!("2099-01-01");
    let newer = m.rpc("tools/list", params);
    assert_eq!(newer["error"]["code"], -32022, "{newer}");
    assert_eq!(newer["error"]["data"], json!({"supported": EVERY_VERSION, "requested": "2099-01-01"}));

    // A client that shakes hands, to the same program: answered as it always was.
    let hello = m.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}));
    assert_eq!(hello["result"]["protocolVersion"], "2025-06-18", "{hello}");
    assert!(hello["result"].get("resultType").is_none(), "{hello}");
    writeln!(m.stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
    let list = m.rpc("tools/list", json!({}));
    let keys: Vec<&str> = list["result"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["tools"], "{list}");
    assert_eq!(m.rpc("ping", json!({}))["result"], json!({}));
    let tasks = m.tool("skynet_tasks", json!({}));
    assert!(tasks.get("resultType").is_none() && tasks["isError"] == false, "{tasks}");
    drop(m);

    // And one that starts with its handshake, as every client did until now.
    let mut old = Mcp::start_with(&home, None);
    assert_eq!(old.hello["protocolVersion"], "2025-06-18");
    assert_eq!(old.rpc("tools/list", json!({}))["result"]["tools"].as_array().map(Vec::len), Some(11));
    drop(old);
    let _ = std::fs::remove_dir_all(home);
}
