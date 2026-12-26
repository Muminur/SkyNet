//! This app's session (`session::run`, with the core client and fake OS
//! backends) against the real brain (`skynet-brain.exe`, built in the same
//! target folder), started the way the supervisor starts it
//! (`supervisor::brain_command`): what the pair does that neither does
//! alone. The brain gets a temporary home and no keys; its model is the
//! scripted `fake:` one, so nothing leaves this computer, and nothing on
//! this PC is clicked or typed into (the input records what it would post).
//!
//! The brain is `SKYNET_BRAIN_EXE`, else `skynet-brain.exe` next to the test
//! binary's folder (built when the brain's tests are built in the same run:
//! `cargo test -p skynet-app -p skynet-brain`). It must be this workspace's
//! build: its version, and built after every brain source. Without one (or
//! with another build) these tests say so and pass, unless
//! SKYNET_REQUIRE_BRAIN=1, when they fail.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use skynet_client_core::backend::Input;
use skynet_client_core::fakes;
use skynet_client_core::displays::DisplayRule;
use skynet_client_core::plan::PlannedEvent;
use skynet_client_core::privacy::TargetBinding;
use skynet_client_core::protocol::{FocusKind, Mode};
use skynet_client_core::transport::{Pings, WsTransport};

use crate::session::{Cmd, Event, Notify, Parts, Target, run};
use crate::supervisor::{BrainConfig, brain_command, owner_token, read_port};

const APP: TargetBinding = TargetBinding { pid: 4242, start_time: 1 };
const DEMO_ONLY: &str = "The Demo model only shows a plan. Pick a model in Settings to act.";

/// Set to 1: a missing or stale brain fails the tests instead of skipping them.
const REQUIRE_BRAIN: &str = "SKYNET_REQUIRE_BRAIN";

/// The brain to test against, when it is this workspace's build: `Err` says
/// why not (none found, another version, or older than a brain source).
fn workspace_brain() -> Result<PathBuf, String> {
    let exe = brain_exe().ok_or("no skynet-brain.exe next to the tests (build skynet-brain, or set SKYNET_BRAIN_EXE)")?;
    let out = std::process::Command::new(&exe)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{} --version: {e}", exe.display()))?;
    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let want = format!("skynet-brain {}", env!("CARGO_PKG_VERSION"));
    if said != want {
        return Err(format!("{} says {said:?}, not {want:?}: another build", exe.display()));
    }
    let built = std::fs::metadata(&exe).and_then(|m| m.modified()).map_err(|e| format!("{}: {e}", exe.display()))?;
    if let Some((newer, _)) = newer_source(built) {
        return Err(format!("{} is older than {}: rebuild skynet-brain", exe.display(), newer.display()));
    }
    Ok(exe)
}

/// A source of the brain (its crate and the workspace crates it builds
/// from) changed after `built`, when one did.
fn newer_source(built: std::time::SystemTime) -> Option<(PathBuf, std::time::SystemTime)> {
    fn walk(dir: &Path, built: std::time::SystemTime) -> Option<(PathBuf, std::time::SystemTime)> {
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Some(found) = walk(&p, built) {
                    return Some(found);
                }
            } else if let Ok(m) = e.metadata().and_then(|m| m.modified())
                && m > built
            {
                return Some((p, m));
            }
        }
        None
    }
    let clients = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    ["brain/server/src", "brain/server/Cargo.toml", "brain/gate/src", "brain/lines/src", "brain/pycompat/src", "protocol/src"]
        .iter()
        .map(|d| clients.join(d))
        .find_map(|p| if p.is_dir() { walk(&p, built) } else { walk_file(&p, built) })
}

fn walk_file(p: &Path, built: std::time::SystemTime) -> Option<(PathBuf, std::time::SystemTime)> {
    let m = std::fs::metadata(p).and_then(|m| m.modified()).ok()?;
    (m > built).then(|| (p.to_path_buf(), m))
}

/// `workspace_brain`, or (said) None to skip; with SKYNET_REQUIRE_BRAIN=1 a
/// missing or stale brain fails the test.
fn required_brain(require: bool, found: Result<PathBuf, String>) -> Option<PathBuf> {
    match found {
        Ok(exe) => Some(exe),
        Err(why) if require => panic!("{REQUIRE_BRAIN}=1: {why}"),
        Err(why) => {
            eprintln!("skipped: {why}");
            None
        }
    }
}

fn brain_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("SKYNET_BRAIN_EXE").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    // target/<profile>/deps/skynet_app-<hash>.exe, or deeper under
    // target/<profile>/build/: the brain is in target/<profile>.
    let exe = std::env::current_exe().ok()?;
    exe.ancestors().skip(1).take(5).map(|d| d.join(crate::supervisor::BRAIN_NAME)).find(|p| p.is_file())
}

struct TestBrain {
    child: Child,
    stdin: Option<ChildStdin>,
    port: u16,
    home: PathBuf,
    exe: PathBuf,
}

impl Drop for TestBrain {
    fn drop(&mut self) {
        crate::supervisor::stop_child(&mut self.child, self.stdin.take(), Duration::from_secs(2));
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl TestBrain {
    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}/v1/session", self.port)
    }

    /// Everything the brain wrote: its log, its run logs, its home.
    fn written(&self) -> Vec<(PathBuf, String)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push((p.clone(), String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default()).into_owned()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.home, &mut out);
        out
    }
}

fn scratch(what: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("skynet-app-pair-{what}-{}-{}-{n}", std::process::id(), crate::history::now_ms()));
    std::fs::create_dir_all(d.join(".skynet")).unwrap();
    d
}

/// The brain as the supervisor starts it (`brain_command`: the settings'
/// environment and the owner token), with a home of its own, no keys and
/// nothing else inherited from this process's SKYNET_ variables.
fn start_brain(env: Vec<(String, String)>, owner: Option<String>, args: &[&str]) -> Option<TestBrain> {
    let require = std::env::var(REQUIRE_BRAIN).is_ok_and(|v| v == "1");
    let exe = required_brain(require, workspace_brain())?;
    let home = scratch("home");
    let set: Vec<String> = env.iter().map(|(k, _)| k.clone()).collect();
    let cfg = BrainConfig { exe: exe.clone(), env, log: home.join("brain.log"), owner };
    let mut cmd = brain_command(&cfg);
    cmd.args(args);
    for (k, _) in std::env::vars() {
        let inherited_skynet = k.starts_with("SKYNET_") && !set.contains(&k) && k != crate::supervisor::OWNER_TOKEN_ENV;
        if inherited_skynet || k.to_ascii_uppercase().contains("API_KEY") {
            cmd.env_remove(&k);
        }
    }
    cmd.env("USERPROFILE", &home).env("HOME", &home);
    cmd.env("APPDATA", home.join("Roaming")).env("LOCALAPPDATA", home.join("Local"));
    let log = std::fs::File::create(home.join("brain.log")).unwrap();
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::from(log)).spawn().unwrap();
    let stdin = child.stdin.take();
    let port = read_port(child.stdout.take().unwrap(), Duration::from_secs(20)).unwrap();
    Some(TestBrain { child, stdin, port, home, exe })
}

/// An input whose keyboard focus is a password field: the core's floor
/// (`safety::secure_entry`) decides, as the Windows backend does. Records
/// what it would type; posts nothing.
#[derive(Clone, Default)]
struct PasswordFocus {
    typed: Arc<Mutex<Vec<String>>>,
    posted: Arc<Mutex<usize>>,
    tells: bool,
    confirmed: bool,
}

impl Input for PasswordFocus {
    fn name(&self) -> &'static str {
        "password-focus"
    }
    fn confirm_secure_entry(&mut self, confirmed: bool) {
        self.confirmed = confirmed;
    }
    fn tells_focus_kind(&self) -> bool {
        self.tells
    }
    fn focus_kind(&mut self, _mode: Mode, _t: Option<TargetBinding>) -> FocusKind {
        FocusKind::Password
    }
    fn post(&mut self, events: &[PlannedEvent], _mode: Mode, _t: Option<TargetBinding>) -> Result<&'static str, String> {
        if skynet_client_core::safety::enters_keys(events) {
            skynet_client_core::safety::secure_entry(FocusKind::Password, self.confirmed)?;
        }
        *self.posted.lock().unwrap() += events.len();
        for e in events {
            if let PlannedEvent::Unicode { text } = e {
                self.typed.lock().unwrap().push(text.clone());
            }
        }
        Ok("pid-events")
    }
}

/// One app session on `brain`, its events fed to a Journal (history.json and
/// memory.json in `dir`, read after each event) as the app feeds it.
struct AppRun {
    tx: std::sync::mpsc::Sender<Cmd>,
    seen: Arc<Mutex<Vec<Event>>>,
    files: Arc<Mutex<Vec<String>>>,
    pill: crate::pill::Pill,
    session: Option<std::thread::JoinHandle<()>>,
    dir: PathBuf,
}

impl AppRun {
    fn start(brain: &TestBrain, target: Target, input: PasswordFocus, binding: Option<TargetBinding>) -> AppRun {
        Self::start_watched(brain, target, input, binding, None)
    }

    /// `start`, with a brain that hangs found out by `pings`.
    fn start_watched(
        brain: &TestBrain,
        target: Target,
        input: PasswordFocus,
        binding: Option<TargetBinding>,
        pings: Option<Pings>,
    ) -> AppRun {
        let dir = scratch("app");
        let journal = Arc::new(Mutex::new(crate::journal::Journal::new(
            Some(dir.join("history.json")),
            crate::memory::MemoryStore::open(&dir.join("memory.json")),
            true,
        )));
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let files: Arc<Mutex<Vec<String>>> = Arc::default();
        let (s2, f2, j2, d2) = (seen.clone(), files.clone(), journal.clone(), dir.clone());
        let notify: Notify = Arc::new(move |e| {
            j2.lock().unwrap().on_event(&e, crate::history::now_ms());
            for f in ["history.json", "memory.json"] {
                f2.lock().unwrap().push(std::fs::read_to_string(d2.join(f)).unwrap_or_default());
            }
            s2.lock().unwrap().push(e);
        });
        let pill = crate::pill::Pill::default();
        let (tx, rx) = channel();
        let p2 = pill.clone();
        let url = brain.url();
        let session = std::thread::spawn(move || {
            run(rx, notify, p2, move |_t| {
                let transport = WsTransport::connect_watched(&url, Duration::from_secs(5), pings)?;
                let (mut backends, _) = fakes::backends(binding);
                backends.input = Box::new(input.clone());
                Ok(Parts { transport, backends, monitor: None, binding, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(Target { url: brain.url(), ..target })).unwrap();
        AppRun { tx, seen, files, pill, session: Some(session), dir }
    }

    /// Wait (at most 30 s) until an event told so far holds `done`;
    /// meanwhile the pill is answered with `answer` (None: never, its
    /// countdown runs out).
    fn until(&self, answer: Option<bool>, done: impl Fn(&[Event]) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            if done(&self.seen.lock().unwrap()) {
                return true;
            }
            if let (Some(yes), Some(shown)) = (answer, self.pill.shown()) {
                self.pill.answer(shown.id, yes);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn quit(&mut self) -> Vec<Event> {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(s) = self.session.take() {
            s.join().unwrap();
        }
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for AppRun {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(s) = self.session.take() {
            let _ = s.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn target(mode: Mode) -> Target {
    Target {
        url: String::new(),
        mode,
        app: None,
        countdown_s: 1.0,
        drive_consent: mode == Mode::Drive,
        display: DisplayRule::Fixed,
    }
}

fn ended(all: &[Event]) -> bool {
    all.iter().any(|e| matches!(e, Event::Task(t) if t.state == "done" || t.state == "stopped"))
}

/// This crate's unit tests log to their own app.log (`applog::log_path`).
fn test_log() -> String {
    std::fs::read_to_string(std::env::temp_dir().join("skynet-app-unit-tests").join("app.log")).unwrap_or_default()
}

/// With the real brain: the model clicks a password
/// field and types the password in one reply. With a client that reports
/// the focus kind and with one that reports nothing; the person says no,
/// lets the countdown run out, or says yes. The password is typed only on
/// yes, and it is never in an event told to the app, history.json,
/// memory.json, app.log, nor anything the brain wrote (its log, run logs,
/// home).
#[test]
fn a_password_after_a_click_is_never_shown_or_kept_by_the_app_or_the_brain() {
    for tells in [true, false] {
        for answer in [Some(false), None, Some(true)] {
            let what = format!("tells {tells}, answer {answer:?}");
            let secret = format!("Hunter2-{}-{tells}-{answer:?}-{}", std::process::id(), crate::history::now_ms());
            let script_dir = scratch("script");
            let script = script_dir.join("script.txt");
            std::fs::write(&script, format!("click 260 73\ntype \"{secret}\"\n---\ndone \"signed in\"\n")).unwrap();
            let env = vec![
                ("SKYNET_PROVIDER".to_string(), "fake:script".to_string()),
                ("SKYNET_DECIDER".to_string(), "fake".to_string()),
                ("SKYNET_FAKE_SCRIPT_FILE".to_string(), script.display().to_string()),
                ("SKYNET_FAKE_ANSWERS".to_string(), r#"{"needs_replan": 0.1, "step_done": 0.9, "risk": 0.0}"#.to_string()),
                ("SKYNET_APP_RESPONSE_TIMEOUT_S".to_string(), "0.5".to_string()),
            ];
            let runs = script_dir.join("runs");
            let Some(brain) = start_brain(env, Some(owner_token().to_string()), &["--runs-dir", &runs.display().to_string()]) else {
                return;
            };
            let input = PasswordFocus { tells, ..PasswordFocus::default() };
            let t = Target { app: Some("FixtureApp".into()), ..target(Mode::Background) };
            let mut app = AppRun::start(&brain, t, input.clone(), Some(APP));
            app.tx.send(Cmd::Ask("sign me in".into())).unwrap();
            assert!(app.until(answer, ended), "{what}: no end: {:?}", app.seen.lock().unwrap());
            std::thread::sleep(Duration::from_millis(500)); // the brain's last words
            let seen = app.quit();
            for e in &seen {
                assert!(!format!("{e:?}").contains(&secret), "{what}: told the app {e:?}");
            }
            for (i, f) in app.files.lock().unwrap().iter().enumerate() {
                assert!(!f.contains(&secret), "{what}: on disk after event {i}: {f}");
            }
            assert!(!test_log().contains(&secret), "{what}: app.log holds it");
            let mut written = brain.written();
            let mut run_logs = Vec::new();
            fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
                for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    out.push((e.path(), std::fs::read_to_string(e.path()).unwrap_or_default()));
                }
            }
            walk(&runs, &mut run_logs);
            assert!(!run_logs.is_empty(), "{what}: the brain kept a run log");
            written.extend(run_logs);
            for (p, text) in written {
                assert!(!text.contains(&secret), "{what}: the brain wrote it to {}:\n{text}", p.display());
            }
            let typed = input.typed.lock().unwrap().clone();
            let state = seen.iter().rev().find_map(|e| if let Event::Task(t) = e { Some(t.state.clone()) } else { None });
            if answer == Some(true) {
                assert_eq!(typed, std::slice::from_ref(&secret), "{what}: yes types it, once");
                assert_eq!(state.as_deref(), Some("done"), "{what}");
            } else {
                assert!(typed.is_empty(), "{what}: typed {typed:?}");
                assert_eq!(state.as_deref(), Some("stopped"), "{what}");
            }
            assert!(seen.contains(&Event::Confirm), "{what}: the pill was shown");
            let _ = std::fs::remove_dir_all(&script_dir);
        }
    }
}

/// The brain answers pings while a task waits for its model: a model that
/// takes longer than a hung brain is waited for never costs the connection.
/// (Here the model is a local server that takes the request and says nothing.)
#[test]
fn a_brain_that_waits_for_its_model_is_no_hung_brain() {
    let model = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", model.local_addr().unwrap());
    let (asked, was_asked) = channel();
    std::thread::spawn(move || {
        let mut open = Vec::new();
        while let Ok((c, _)) = model.accept() {
            open.push(c);
            if asked.send(()).is_err() {
                return;
            }
        }
    });
    let dir = scratch("slow-model");
    let config = dir.join("config.toml");
    std::fs::write(&config, format!("[base_urls]\nollama = \"{url}\"\n")).unwrap();
    let env = vec![
        ("SKYNET_PROVIDER".to_string(), "ollama:slow".to_string()),
        ("SKYNET_DECIDER".to_string(), "fake".to_string()),
    ];
    let args = ["--config", &config.display().to_string()];
    let Some(brain) = start_brain(env, Some(owner_token().to_string()), &args) else { return };
    let limit = Duration::from_secs(10); // (a busy PC stops nobody for that long)
    let pings = Pings { every: Duration::from_millis(200), limit };
    let mut app = AppRun::start_watched(&brain, target(Mode::DryRun), PasswordFocus::default(), None, Some(pings));
    // (Not one of the commands that run without a model.)
    app.tx.send(Cmd::Ask("compare the two tables on this page".into())).unwrap();
    assert!(was_asked.recv_timeout(Duration::from_secs(20)).is_ok(), "the model was never asked: {:?}", app.seen.lock().unwrap());
    std::thread::sleep(limit + Duration::from_secs(3));
    let seen = app.quit();
    assert!(!seen.iter().any(|e| matches!(e, Event::Disconnected(_))), "{seen:?}");
    assert!(!ended(&seen), "the task still waits for its model: {seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Drive opens between this app and the brain it started: the session
/// presents the app's owner token (`supervisor::owner_token`, given to the
/// brain by `brain_command`). A brain started without it (or with another
/// one) closes a Drive session: SKYNET_DRIVE_ALLOWED is set for neither.
#[test]
fn the_apps_session_opens_drive_only_with_the_brain_it_owns() {
    let env = crate::Settings::default().brain_env();
    let Some(owned) = start_brain(env.clone(), Some(owner_token().to_string()), &[]) else { return };
    let mut app = AppRun::start(&owned, target(Mode::Drive), PasswordFocus::default(), None);
    let connected = |all: &[Event]| all.iter().any(|e| matches!(e, Event::Connected { .. }));
    assert!(app.until(None, connected), "Drive with the owner token: {:?}", app.seen.lock().unwrap());
    let seen = app.quit();
    assert!(!seen.iter().any(|e| matches!(e, Event::Disconnected(_))), "{seen:?}");

    for owner in [None, Some("0".repeat(64))] {
        let Some(other) = start_brain(env.clone(), owner.clone(), &[]) else { return };
        let mut app = AppRun::start(&other, target(Mode::Drive), PasswordFocus::default(), None);
        let refused = |all: &[Event]| all.iter().any(|e| matches!(e, Event::Disconnected(_)));
        assert!(app.until(None, refused), "{owner:?}: {:?}", app.seen.lock().unwrap());
        let seen = app.quit();
        assert!(!seen.iter().any(|e| matches!(e, Event::Connected { .. })), "{owner:?}: Drive opened: {seen:?}");
        // The same app session in Dry-run is welcome.
        let mut app = AppRun::start(&other, target(Mode::DryRun), PasswordFocus::default(), None);
        assert!(app.until(None, connected), "{owner:?}: dry-run: {:?}", app.seen.lock().unwrap());
        app.quit();
    }
}

/// `skynet-brain mcp` against `brain` (its control file in the brain's home).
fn mcp_act(brain: &TestBrain, lines: &[&str]) -> serde_json::Value {
    let control = brain.home.join(".skynet").join(format!("control-{}.json", brain.port));
    let end = Instant::now() + Duration::from_secs(5);
    while !control.is_file() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut child = std::process::Command::new(&brain.exe)
        .arg("mcp")
        .env("USERPROFILE", &brain.home)
        .env("HOME", &brain.home)
        .env_remove("SKYNET_DATA_DIR")
        .env_remove("SKYNET_MCP_TOKEN")
        .env("SKYNET_PORT", brain.port.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id: u64, method: &str, params: serde_json::Value| -> serde_json::Value {
        let req = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let init = rpc(1, "initialize", serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "skynet", "{init}");
    let r = rpc(2, "tools/call", serde_json::json!({"name": "skynet_act", "arguments": {"lines": lines}}));
    let _ = child.kill();
    let _ = child.wait();
    r["result"].clone()
}

/// With the Demo model chosen (the settings' default), the app's own brain
/// acts neither on an instant command nor on an MCP `skynet_act`, in
/// Background or Drive: the app is told why, and its input posts nothing.
#[test]
fn with_the_demo_chosen_no_instant_command_or_mcp_act_acts() {
    let settings = crate::Settings::default();
    assert_eq!(settings.provider, "fake:demo");
    for mode in [Mode::Background, Mode::Drive] {
        let Some(brain) = start_brain(settings.brain_env(), Some(owner_token().to_string()), &[]) else { return };
        let input = PasswordFocus::default();
        let (t, binding) = match mode {
            Mode::Background => (Target { app: Some("FixtureApp".into()), ..target(mode) }, Some(APP)),
            _ => (target(mode), None),
        };
        let mut app = AppRun::start(&brain, t, input.clone(), binding);
        let connected = |all: &[Event]| all.iter().any(|e| matches!(e, Event::Connected { .. }));
        assert!(app.until(None, connected), "{mode:?}: {:?}", app.seen.lock().unwrap());
        app.tx.send(Cmd::Ask("click 10 10".into())).unwrap();
        let refused = |all: &[Event]| all.iter().any(|e| matches!(e, Event::Error(m) if m.contains(DEMO_ONLY)));
        assert!(app.until(None, refused), "{mode:?}: instant: {:?}", app.seen.lock().unwrap());
        let r = mcp_act(&brain, &["click 10 10", "type \"hello\""]);
        assert_eq!(r["isError"], true, "{mode:?}: {r}");
        assert!(r.to_string().contains(DEMO_ONLY), "{mode:?}: {r}");
        std::thread::sleep(Duration::from_millis(500));
        let seen = app.quit();
        assert_eq!(*input.posted.lock().unwrap(), 0, "{mode:?}: the input posted something");
        assert!(!seen.iter().any(|e| matches!(e, Event::Step { .. })), "{mode:?}: a line ran: {seen:?}");
    }
}

/// Live with cloud speech to text: the app tells its brain which companies
/// the person agreed to (SKYNET_LIVE_AGREED), and the brain starts no other
/// one's Live, owner or not. Agreed to Gemini only, OpenAI Realtime is
/// refused with the agreement words; agreed to it, it gets past that (and
/// stops at the missing key: nothing is contacted).
#[test]
fn live_needs_the_company_agreed_to_in_the_app() {
    let mut s = crate::Settings::default();
    assert!(!s.stt.starts_with("whisper-local") && !s.stt.starts_with("parakeet"), "cloud speech to text: {}", s.stt);
    s.live_provider = "openai-realtime:gpt-realtime".into();
    s.agree_live(crate::live::Company::Gemini);
    let env = s.brain_env();
    assert!(env.contains(&(crate::settings::LIVE_AGREED_ENV.to_string(), "gemini".to_string())), "{env:?}");
    let Some(brain) = start_brain(env, Some(owner_token().to_string()), &[]) else { return };
    let mut app = AppRun::start(&brain, target(Mode::DryRun), PasswordFocus::default(), None);
    app.tx.send(Cmd::Live { on: true, speak: false }).unwrap();
    let off = |all: &[Event]| all.iter().any(|e| matches!(e, Event::Live { on: false, error: Some(_) }));
    assert!(app.until(None, off), "{:?}", app.seen.lock().unwrap());
    let seen = app.quit();
    let error = seen.iter().find_map(|e| if let Event::Live { on: false, error: Some(e) } = e { Some(e.clone()) } else { None }).unwrap();
    assert!(error.starts_with("OpenAI Realtime is off until you agree to it"), "{error}");
    assert!(!seen.iter().any(|e| matches!(e, Event::Live { on: true, .. })), "{seen:?}");

    s.agree_live(crate::live::Company::OpenAi);
    let Some(brain) = start_brain(s.brain_env(), Some(owner_token().to_string()), &[]) else { return };
    let mut app = AppRun::start(&brain, target(Mode::DryRun), PasswordFocus::default(), None);
    app.tx.send(Cmd::Live { on: true, speak: false }).unwrap();
    assert!(app.until(None, off), "{:?}", app.seen.lock().unwrap());
    let seen = app.quit();
    let error = seen.iter().find_map(|e| if let Event::Live { on: false, error: Some(e) } = e { Some(e.clone()) } else { None }).unwrap();
    assert!(!error.contains("agree"), "agreed: {error}");
    assert!(error.contains("API key"), "it stops at the missing key: {error}");
}

/// A fresh install: SKYNET_LIVE_AGREED is set and empty (nothing agreed to
/// yet). The real brain refuses Live with the agreement words, before any
/// key is looked for.
#[test]
fn on_a_fresh_install_live_is_refused_until_agreed() {
    let s = crate::Settings::default();
    let env = s.brain_env();
    assert!(env.contains(&(crate::settings::LIVE_AGREED_ENV.to_string(), String::new())), "{env:?}");
    let Some(brain) = start_brain(env, Some(owner_token().to_string()), &[]) else { return };
    let mut app = AppRun::start(&brain, target(Mode::DryRun), PasswordFocus::default(), None);
    app.tx.send(Cmd::Live { on: true, speak: false }).unwrap();
    let off = |all: &[Event]| all.iter().any(|e| matches!(e, Event::Live { on: false, error: Some(_) }));
    assert!(app.until(None, off), "{:?}", app.seen.lock().unwrap());
    let seen = app.quit();
    let error = seen.iter().find_map(|e| if let Event::Live { on: false, error: Some(e) } = e { Some(e.clone()) } else { None }).unwrap();
    assert!(error.starts_with("Gemini Live is off until you agree to it"), "{error}");
    assert!(!error.contains("API key"), "refused before the key: {error}");
    assert!(!seen.iter().any(|e| matches!(e, Event::Live { on: true, .. })), "{seen:?}");
}

/// SKYNET_REQUIRE_BRAIN=1: a missing or stale brain fails the pair tests;
/// otherwise they say why and skip. A brain built before a source changed is
/// another build.
#[test]
fn a_required_brain_that_is_missing_or_stale_fails() {
    assert_eq!(required_brain(false, Err("gone".into())), None);
    let exe = PathBuf::from("skynet-brain.exe");
    assert_eq!(required_brain(true, Ok(exe.clone())), Some(exe));
    let failed = std::panic::catch_unwind(|| required_brain(true, Err("gone".into())));
    let why = *failed.unwrap_err().downcast::<String>().unwrap();
    assert_eq!(why, "SKYNET_REQUIRE_BRAIN=1: gone");
    assert!(newer_source(std::time::SystemTime::UNIX_EPOCH).is_some(), "every source is newer than 1970");
    let later = std::time::SystemTime::now() + Duration::from_secs(86_400);
    assert_eq!(newer_source(later), None);
}
