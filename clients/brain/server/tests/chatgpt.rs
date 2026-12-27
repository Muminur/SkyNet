//! `chatgpt:` provider (`providers/chatgpt.py`, `tests/test_chatgpt_provider.py`):
//! the user's own Codex CLI in app-server mode.
//!
//! Never runs the real Codex CLI or a model. Pure parts are checked against
//! what the Python module returns (`fixtures/python.json`); the JSON-RPC
//! client runs against an in-memory Codex, and once against a child process
//! (this test binary re-run as a Codex stand-in, like `tests/codex_stub.py`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use skynet_brain::chatgpt::{
    self, ChatGPTProvider, Output, ProcessTransport, Transport, TransportFactory, build_input, child_env,
    disabled_mcp_servers, launch_argv, login_status, mcp_server_names, split_lines, tool_spec,
};
use skynet_brain::provider::{Image, Message, Provider, Request};

const JPEG: &[u8] = b"\xff\xd8fake-jpeg\xff\xd9";

fn fixtures() -> Value {
    let all: Value = serde_json::from_str(include_str!("fixtures/python.json")).unwrap();
    all["chatgpt"].clone()
}

fn image() -> Image {
    Image {
        jpeg: Arc::new(JPEG.to_vec()),
        width: 1280,
        height: 720,
    }
}

fn request() -> Request {
    Request {
        messages: vec![Message::new("system", "SYSTEM PROMPT"), Message::new("user", "Task: open a new Safari tab")],
        images: vec![image()],
        max_tokens: 800,
        timeout: None,
    }
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
}

/// `codex features list` and `codex mcp list --json` as codex_stub.py answers
/// them: `servers` None fails the list; the plugin's server is gone with
/// `--disable plugins`.
fn codex_run(features: Vec<String>, servers: Option<Vec<String>>) -> impl Fn(&[String]) -> Option<Output> {
    move |argv: &[String]| {
        let args = &argv[1..];
        let disabled: Vec<&String> = args.windows(2).filter(|w| w[0] == "--disable").map(|w| &w[1]).collect();
        if args.ends_with(&["features".to_string(), "list".to_string()]) {
            let stdout = features.iter().map(|f| format!("{f:<40} stable             true\n")).collect();
            return Some(Output { code: 0, stdout, stderr: String::new() });
        }
        if args.ends_with(&["mcp".into(), "list".into(), "--json".into()]) {
            let Some(servers) = &servers else {
                return Some(Output { code: 1, stdout: String::new(), stderr: "config error".into() });
            };
            let names: Vec<Value> = servers
                .iter()
                .filter(|s| !(*s == "plugin-server" && disabled.iter().any(|d| *d == "plugins")))
                .map(|n| json!({"name": n, "enabled": true}))
                .collect();
            return Some(Output { code: 0, stdout: Value::Array(names).to_string(), stderr: String::new() });
        }
        None
    }
}

// ------------------------------------------------------------------ parity with Python

#[test]
fn pure_parts_match_python() {
    let f = fixtures();
    assert_eq!(tool_spec(), f["tool_spec"]);
    assert_eq!(chatgpt::TOOL_PREAMBLE, f["tool_preamble"].as_str().unwrap());
    assert_eq!(chatgpt::SIGN_IN_HINT, f["sign_in_hint"].as_str().unwrap());
    assert_eq!(chatgpt::INSTALL_HINT, f["install_hint"].as_str().unwrap());
    for case in f["split_lines"].as_array().unwrap() {
        assert_eq!(json!(split_lines(&case[0])), case[1], "{}", case[0]);
    }
    for case in f["build_input"].as_array().unwrap() {
        let messages: Vec<Message> = case["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| Message::new(m[0].as_str().unwrap(), m[1].as_str().unwrap()))
            .collect();
        let images: Vec<Image> = (0..case["images"].as_u64().unwrap()).map(|_| image()).collect();
        let (instructions, items) = build_input(&messages, &images);
        assert_eq!(json!([instructions, items]), case["out"], "{case}");
    }
    for case in f["launch"].as_array().unwrap() {
        let servers = case["servers"].as_array().map(|_| strs(&case["servers"]));
        let run = codex_run(strs(&case["features"]), servers);
        match launch_argv("/x/codex", &run) {
            Ok(argv) => assert_eq!(json!(argv), case["argv"], "{case}"),
            Err(e) => assert_eq!(json!(e), case["error"], "{case}"),
        }
    }
    for case in f["login_status"].as_array().unwrap() {
        let (code, text) = (case[0].as_i64().unwrap() as i32, case[1].as_str().unwrap().to_string());
        let run = move |_: &[String]| Some(Output { code, stdout: text.clone(), stderr: String::new() });
        assert_eq!(login_status("/x/codex", &run), case[2].as_str().unwrap(), "{case}");
    }
    assert_eq!(login_status("/x/codex", &|_| None), "unknown");
    for case in f["mcp_names"].as_array().unwrap() {
        let (stdout, code) = (case[0].as_str().unwrap().to_string(), case[1].as_i64().unwrap() as i32);
        let run = move |_: &[String]| Some(Output { code, stdout: stdout.clone(), stderr: String::new() });
        assert_eq!(json!(mcp_server_names("/x/codex", &run, &[])), case[2], "{case}");
    }
    assert_eq!(mcp_server_names("/x/codex", &|_| None, &[]), None);
}

#[test]
fn launch_turns_off_tools_and_every_mcp_server() {
    let features = ["shell_tool", "unified_exec", "apps", "plugins", "web_search_request", "fast_mode"];
    let servers = ["demo-server", "already-off", "plugin-server"];
    let seen = Arc::new(Mutex::new(vec![]));
    let inner = codex_run(features.map(String::from).to_vec(), Some(servers.map(String::from).to_vec()));
    let log = seen.clone();
    let run = move |argv: &[String]| {
        log.lock().unwrap().push(argv.to_vec());
        inner(argv)
    };
    let argv = launch_argv("/x/codex", &run).unwrap();
    assert_eq!(&argv[..2], ["/x/codex", "app-server"]);
    let disabled: HashSet<&str> = argv.windows(2).filter(|w| w[0] == "--disable").map(|w| w[1].as_str()).collect();
    assert_eq!(disabled, HashSet::from(["shell_tool", "unified_exec", "apps", "plugins", "web_search_request"]));
    assert!(argv.contains(&"web_search=\"disabled\"".to_string()));
    // Off in the config is not proof: overridden too. Listed with the
    // app-server's own --disable flags, so the plugin's server is not named.
    assert_eq!(disabled_mcp_servers(&argv), HashSet::from(["demo-server".to_string(), "already-off".to_string()]));
    let mcp = seen.lock().unwrap().iter().find(|a| a.contains(&"mcp".to_string())).cloned().unwrap();
    assert!(mcp.ends_with(&["mcp".into(), "list".into(), "--json".into()]) && mcp.contains(&"plugins".to_string()));
    assert!(!argv.iter().any(|a| a.contains("plugin-server")));
}

#[test]
fn codex_gets_a_trimmed_environment_and_no_api_keys() {
    let env = [
        ("OPENAI_API_KEY", "sk-test-not-for-codex-0000"),
        ("OPENROUTER_API_KEY", "sk-or-test-0000"),
        ("SKYNET_APP_KEYS", "OPENAI_API_KEY"),
        ("PATH", ".:/somewhere"),
        ("HOME", "/home/u"),
        ("LC_ALL", "en_US.UTF-8"),
        ("HTTPS_PROXY", "http://127.0.0.1:3128"),
        ("CODEX_HOME", "/home/u/.codex"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()));
    let out = child_env("/nonexistent/codex", env, Path::new("/nonexistent-home"));
    let keys: HashSet<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, HashSet::from(["PATH", "HOME", "LC_ALL", "HTTPS_PROXY", "CODEX_HOME"]));
    let path = &out.iter().find(|(k, _)| k == "PATH").unwrap().1;
    // Only folders that exist and are trusted; never the caller's PATH.
    assert!(!path.contains("somewhere") && !path.split([':', ';']).any(|d| d == "."), "{path}");
    #[cfg(unix)]
    assert!(path.split(':').all(|d| d.starts_with('/')), "{path}");
}

#[test]
fn chatgpt_needs_no_api_key_and_no_model() {
    let cfg = skynet_brain::Config { codex_bin: "/nonexistent/codex".into(), ..Default::default() };
    assert_eq!(skynet_brain::config::key_vendor("chatgpt:"), None);
    assert_eq!(skynet_brain::config::key_vendor("codex:gpt-5"), None);
    let p = skynet_brain::provider::get_provider("chatgpt:", &cfg).unwrap();
    assert_eq!((p.name(), p.coordinate_space()), ("chatgpt:default", "pixels"));
    assert_eq!(skynet_brain::provider::get_provider("codex:some-model", &cfg).unwrap().name(), "chatgpt:some-model");
    assert_eq!(ChatGPTProvider::from_config("", &cfg).codex_bin, None);
    // Not found (or, without ownership checks, not trusted): plain words.
    let err = run(&mut ChatGPTProvider::from_config("", &cfg)).unwrap_err();
    let want = if cfg!(any(unix, windows)) { "could not find a trusted Codex CLI" } else { "ownership" };
    assert!(err.contains(want), "{err}");
}

#[cfg(not(any(unix, windows)))]
#[test]
fn without_posix_ownership_checks_no_codex_is_trusted() {
    let dir = std::env::temp_dir().join(format!("skynet-codex-{}", skynet_brain::ids::hex128()));
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("codex");
    std::fs::write(&exe, "#!/bin/sh\n").unwrap();
    let path = dir.to_string_lossy().into_owned();
    let env = move |k: &str| (k == "PATH").then(|| path.clone());
    assert!(chatgpt::ownership_issue().unwrap().contains("ownership"));
    assert_eq!(chatgpt::find_codex("", &env, &dir), None);
    assert_eq!(chatgpt::find_codex(&exe.to_string_lossy(), &env, &dir), None);
    assert_eq!(chatgpt::trusted_executable(&exe), None);
    let cfg = skynet_brain::Config { codex_bin: exe.to_string_lossy().into(), ..Default::default() };
    let err = run(&mut ChatGPTProvider::from_config("", &cfg)).unwrap_err();
    assert!(err.contains("ownership") && err.contains("Choose another provider"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Windows: the lookup takes codex.exe or an npm shim, never runs either,
/// and says why a Codex it found is refused. The trust rule itself is
/// tested on a descriptor model in `tests/codex_trust.rs`.
#[cfg(windows)]
mod windows {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("skynet-codex-{}", skynet_brain::ids::hex128()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_shim_without_its_native_binary_is_refused_with_a_reason() {
        let t = tmp();
        let npm = t.join("npm");
        std::fs::create_dir_all(&npm).unwrap();
        std::fs::write(npm.join("codex.cmd"), "\"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n").unwrap();
        let dir = npm.to_string_lossy().into_owned();
        let env = move |k: &str| (k == "PATH").then(|| dir.clone());
        let nobody = t.join("nobody");
        assert_eq!(chatgpt::find_codex("", &env, &nobody), None);
        let why = chatgpt::locate("", &env, &nobody).unwrap_err().unwrap();
        assert!(why.contains("npm shim") && why.contains("no native codex.exe"), "{why}");
        let shim = npm.join("codex.cmd").to_string_lossy().into_owned();
        let why = chatgpt::locate(&shim, &|_: &str| None, &nobody).unwrap_err().unwrap();
        assert!(why.contains("no native codex.exe"), "{why}");
        // The provider and doctor say why, and the rule.
        let cfg = skynet_brain::Config { codex_bin: shim, provider: "chatgpt:".into(), ..Default::default() };
        let err = run(&mut ChatGPTProvider::from_config("", &cfg)).unwrap_err();
        assert!(err.contains("will not run the Codex CLI it found") && err.contains("TrustedInstaller"), "{err}");
        let unexpected = |_: &[String]| -> Option<Output> { panic!("doctor must not run an untrusted Codex") };
        let (line, fix) = chatgpt::plan_check_why(&cfg, chatgpt::locate_for(&cfg), &unexpected);
        assert!(line.contains("not trusted"), "{line}");
        assert!(fix.unwrap().contains("no native codex.exe"));
        // Relative choices and other names are not taken.
        assert_eq!(chatgpt::locate("codex.cmd", &|_: &str| None, &nobody), Err(None));
        std::fs::remove_file(npm.join("codex.cmd")).unwrap();
        std::fs::write(npm.join("codex.bat"), "@echo off\r\n").unwrap();
        assert_eq!(chatgpt::locate("", &env, &nobody), Err(None));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn the_codex_environment_keeps_what_windows_needs() {
        let env = [
            ("SystemRoot", r"C:\Windows"),
            ("USERPROFILE", r"C:\Users\u"),
            ("Path", r"C:\evil"),
            ("OPENAI_API_KEY", "sk-test-0000"),
            ("Temp", r"C:\t"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let out = child_env(r"C:\nonexistent\codex.exe", env, Path::new(r"C:\nonexistent-home"));
        let keys: HashSet<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, HashSet::from(["SystemRoot", "USERPROFILE", "Temp", "PATH"]));
        let path = &out.iter().find(|(k, _)| k == "PATH").unwrap().1;
        assert!(!path.contains("evil") && !path.contains("nonexistent"), "{path}");
    }
}

#[cfg(unix)]
mod posix {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn make_exe(path: &Path, mode: u32) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        path.to_path_buf()
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("skynet-codex-{}", skynet_brain::ids::hex128()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::canonicalize(d).unwrap()
    }

    fn env(path: &str) -> impl Fn(&str) -> Option<String> {
        let path = path.to_string();
        move |k| (k == "PATH").then(|| path.clone())
    }

    #[test]
    fn find_codex_uses_trusted_folders_and_never_installs() {
        let t = tmp();
        let home = t.join("home");
        let exe = make_exe(&home.join(".local/bin/codex"), 0o755);
        let s = exe.to_string_lossy().into_owned();
        assert_eq!(chatgpt::find_codex("", &env("/usr/bin:/bin"), &home), Some(s.clone()));
        assert_eq!(chatgpt::find_codex(&s, &env(""), &home), Some(s.clone()));
        let missing = t.join("missing").to_string_lossy().into_owned();
        assert_eq!(chatgpt::find_codex(&missing, &env(""), &home), None);
        let via_env = |k: &str| (k == "SKYNET_CODEX_BIN").then(|| s.clone());
        assert_eq!(chatgpt::find_codex("", &via_env, &t.join("x")), Some(s.clone()));
        // Usual install folders win over an earlier PATH folder.
        let shadow = make_exe(&t.join("early/codex"), 0o755);
        let shadow_dir = shadow.parent().unwrap().to_string_lossy().into_owned();
        assert_eq!(chatgpt::find_codex("", &env(&shadow_dir), &home), Some(s));
        // A relative explicit choice is refused.
        assert_eq!(chatgpt::find_codex("codex", &env(""), &t.join("nobody")), None);
        assert_eq!(chatgpt::find_codex("./codex", &env(""), &t.join("nobody")), None);
        // Relative and empty PATH entries are skipped; absolute ones are fine.
        let other = make_exe(&t.join("tools/codex"), 0o755);
        let other_dir = other.parent().unwrap().to_string_lossy().into_owned();
        for path in [".", "", ":", "./", "tools", "bin:."] {
            assert_eq!(chatgpt::find_codex("", &env(path), &t.join("nobody")), None, "{path}");
        }
        let both = format!(".:{other_dir}");
        assert_eq!(chatgpt::find_codex("", &env(&both), &t.join("nobody")), Some(other.to_string_lossy().into()));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn codex_others_can_replace_is_refused() {
        let t = tmp();
        let file = make_exe(&t.join("a/codex"), 0o757);
        let folder = make_exe(&t.join("b/codex"), 0o755);
        std::fs::set_permissions(t.join("b"), std::fs::Permissions::from_mode(0o777)).unwrap();
        let target = make_exe(&t.join("shared/codex.js"), 0o755);
        std::fs::set_permissions(t.join("shared"), std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::create_dir_all(t.join("c")).unwrap();
        let link = t.join("c/codex");
        symlink(&target, &link).unwrap();
        for exe in [&file, &folder, &link] {
            assert_eq!(chatgpt::trusted_executable(exe), None, "{}", exe.display());
            let dir = exe.parent().unwrap().to_string_lossy().into_owned();
            assert_eq!(chatgpt::find_codex("", &env(&dir), &t.join("nobody")), None);
            assert_eq!(chatgpt::find_codex(&exe.to_string_lossy(), &env(""), &t.join("nobody")), None);
        }
        for d in ["b", "shared"] {
            std::fs::set_permissions(t.join(d), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let good = make_exe(&t.join("d/codex"), 0o755);
        std::fs::create_dir_all(t.join("e")).unwrap();
        let good_link = t.join("e/codex");
        symlink(&good, &good_link).unwrap();
        // The path found is kept, not its target.
        assert_eq!(chatgpt::trusted_executable(&good_link), Some(good_link.to_string_lossy().into()));
        let _ = std::fs::remove_dir_all(&t);
    }
}

// ----------------------------------------------------------- in-memory Codex

/// Codex on the other end of two channels, driven by a test thread.
struct Memory {
    sent: Mutex<Vec<Value>>,
    to_codex: Mutex<Sender<Value>>,
    from_codex: Mutex<Receiver<Option<Value>>>,
    back: Sender<Option<Value>>,
}

impl Transport for Memory {
    fn send(&self, msg: &Value) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg.clone());
        let _ = self.to_codex.lock().unwrap().send(msg.clone());
        Ok(())
    }

    fn recv(&self) -> Option<Map<String, Value>> {
        match self.from_codex.lock().unwrap().recv() {
            Ok(Some(Value::Object(m))) => Some(m),
            _ => None,
        }
    }

    fn close(&self) {
        let _ = self.back.send(None);
    }
}

type OnTurn = Arc<dyn Fn(&Sender<Option<Value>>) + Send + Sync>;

#[derive(Clone)]
struct Fake {
    /// Who is signed in, as an app-server finds it when it starts.
    account: Arc<Mutex<Value>>,
    mcp: Value,
    on_turn: OnTurn,
}

impl Fake {
    fn new(on_turn: impl Fn(&Sender<Option<Value>>) + Send + Sync + 'static) -> Fake {
        Fake {
            account: Arc::new(Mutex::new(plus())),
            mcp: json!({"result": {"data": [], "nextCursor": null}}),
            on_turn: Arc::new(on_turn),
        }
    }
}

fn plus() -> Value {
    json!({"type": "chatgpt", "planType": "plus"})
}

fn fake_codex(fake: Fake, rx: Receiver<Value>, tx: Sender<Option<Value>>) {
    let account = fake.account.lock().unwrap().clone();
    while let Ok(msg) = rx.recv() {
        let (m, rid) = (msg["method"].as_str().unwrap_or_default(), msg["id"].clone());
        let answer = |body: Value| {
            let mut out = body;
            out["id"] = rid.clone();
            let _ = tx.send(Some(out));
        };
        match m {
            "initialize" => answer(json!({"result": {}})),
            "account/read" => answer(json!({"result": {"account": account}})),
            "mcpServerStatus/list" => answer(fake.mcp.clone()),
            "thread/start" => answer(json!({"result": {"thread": {"id": "T"}}})),
            "turn/start" => {
                answer(json!({"result": {"turn": {"id": "U", "status": "inProgress", "items": []}}}));
                (fake.on_turn)(&tx);
            }
            "turn/interrupt" => answer(json!({"result": {}})),
            _ => {}
        }
    }
}

struct Rig {
    provider: ChatGPTProvider,
    argv: Vec<String>,
    transports: Arc<Mutex<Vec<Arc<Memory>>>>,
    starts: Arc<AtomicUsize>,
}

impl Rig {
    fn new(name: &str, fake: Fake) -> Rig {
        let argv: Vec<String> = ["codex", "app-server", name].map(String::from).to_vec();
        let transports: Arc<Mutex<Vec<Arc<Memory>>>> = Arc::default();
        let starts = Arc::new(AtomicUsize::new(0));
        let (ts, n) = (transports.clone(), starts.clone());
        let factory: TransportFactory = Arc::new(move |_argv: &[String], _cwd: Option<&Path>| {
            n.fetch_add(1, Ordering::SeqCst);
            let (to_codex, codex_in) = mpsc::channel();
            let (back, from_codex) = mpsc::channel();
            let t = Arc::new(Memory {
                sent: Mutex::default(),
                to_codex: Mutex::new(to_codex),
                from_codex: Mutex::new(from_codex),
                back: back.clone(),
            });
            let f = fake.clone();
            std::thread::spawn(move || fake_codex(f, codex_in, back));
            ts.lock().unwrap().push(t.clone());
            Ok(t as Arc<dyn Transport>)
        });
        Rig {
            provider: ChatGPTProvider::with_transport("", argv.clone(), factory),
            argv,
            transports,
            starts,
        }
    }

    fn sent(&self) -> Vec<Value> {
        self.transports.lock().unwrap().iter().flat_map(|t| t.sent.lock().unwrap().clone()).collect()
    }

    /// Wait (briefly) for a fire-and-forget message to go out.
    fn wait_sent(&self, pred: impl Fn(&Value) -> bool) -> bool {
        for _ in 0..200 {
            if self.sent().iter().any(&pred) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        chatgpt::close(&self.argv);
    }
}

fn note(method: &str, params: Value) -> Value {
    let mut p = json!({"threadId": "T", "turnId": "U"});
    for (k, v) in params.as_object().unwrap() {
        p[k] = v.clone();
    }
    json!({"method": method, "params": p})
}

fn with_id(id: u64, mut msg: Value) -> Value {
    msg["id"] = json!(id);
    msg
}

fn tool_call(id: u64, call: &str, lines: &[&str]) -> Value {
    with_id(id, note("item/tool/call", json!({"callId": call, "tool": "skynet_commands", "arguments": {"lines": lines}})))
}

fn completed() -> Value {
    note("turn/completed", json!({"turn": {"id": "U", "status": "completed"}}))
}

fn run(p: &mut dyn Provider) -> Result<String, String> {
    let mut out = String::new();
    for piece in p.stream(&request())? {
        out.push_str(&piece?.text);
    }
    Ok(out)
}

fn is_interrupt(m: &Value) -> bool {
    m["method"] == "turn/interrupt" && m["params"] == json!({"threadId": "T", "turnId": "U"})
}

#[test]
fn tool_call_lines_stream_out_and_codex_gets_an_answer() {
    let mut rig = Rig::new("lines", Fake::new(|tx| {
        let _ = tx.send(Some(note("item/started", json!({"item": {"type": "reasoning", "id": "r"}}))));
        let _ = tx.send(Some(tool_call(7, "c", &["press cmd+t", "done \"ok\""])));
        let _ = tx.send(Some(note("item/agentMessage/delta", json!({"itemId": "a", "delta": "All queued."}))));
        let usage = json!({"tokenUsage": {"last": {"inputTokens": 1200, "outputTokens": 30}}});
        let _ = tx.send(Some(note("thread/tokenUsage/updated", usage)));
        let _ = tx.send(Some(completed()));
    }));
    let deltas: Vec<_> = rig.provider.stream(&request()).unwrap().map(Result::unwrap).collect();
    // The chat text after the tool call is not a command.
    let texts: Vec<&str> = deltas.iter().map(|d| d.text.as_str()).collect();
    assert_eq!(texts, ["press cmd+t\n", "done \"ok\"\n"]);
    assert_eq!((deltas[0].offset, deltas[1].offset), (Some(0), Some(12)));
    assert_eq!((rig.provider.input_tokens, rig.provider.output_tokens), (Some(1200), Some(30)));
    let sent = rig.sent();
    let answer = sent.iter().find(|m| m["id"] == 7).unwrap();
    assert_eq!(answer["result"]["success"], true);
    assert_eq!(answer["result"]["contentItems"][0]["type"], "inputText");
    assert!(answer["result"]["contentItems"][0]["text"].as_str().unwrap().starts_with("SkyNet received 2 line(s)."));
    let start = &sent.iter().find(|m| m["method"] == "thread/start").unwrap()["params"];
    assert_eq!((&start["sandbox"], &start["approvalPolicy"], &start["ephemeral"]), (&json!("read-only"), &json!("never"), &json!(true)));
    assert_eq!(start["dynamicTools"], json!([tool_spec()]));
    assert_eq!(start["config"], json!({"web_search": "disabled"}));
    assert!(start["baseInstructions"].as_str().unwrap().ends_with("SYSTEM PROMPT"));
    let init = &sent.iter().find(|m| m["method"] == "initialize").unwrap()["params"];
    assert_eq!(init["capabilities"], json!({"experimentalApi": true}));
    let methods: Vec<&str> = sent.iter().filter_map(|m| m["method"].as_str()).collect();
    assert_eq!(methods, ["initialize", "initialized", "account/read", "mcpServerStatus/list", "thread/start", "turn/start"]);
    let turn = &sent.iter().find(|m| m["method"] == "turn/start").unwrap()["params"];
    assert_eq!(turn["effort"], "low");
    assert_eq!(turn["input"][0], json!({"type": "image", "url": image().data_url()}));
    std::thread::sleep(Duration::from_millis(50));
    assert!(!rig.sent().iter().any(is_interrupt), "completed turns are not interrupted");
}

#[test]
fn any_other_tool_stops_the_step_and_interrupts_codex() {
    for (i, item) in [
        json!({"type": "commandExecution", "id": "c", "command": "ls"}),
        json!({"type": "webSearch", "id": "w", "query": "x"}),
        json!({"type": "mcpToolCall", "id": "m", "server": "s", "tool": "t"}),
        json!({"type": "dynamicToolCall", "id": "d", "tool": "something_else"}),
    ]
    .into_iter()
    .enumerate()
    {
        let kind = item["type"].as_str().unwrap().to_string();
        let mut rig = Rig::new(&format!("other-tool-{i}"), Fake::new(move |tx| {
            let _ = tx.send(Some(note("item/started", json!({"item": item}))));
        }));
        let err = run(&mut rig.provider).unwrap_err();
        assert!(err.contains("does not allow") && err.contains(&kind), "{err}");
        assert!(rig.wait_sent(is_interrupt));
    }
}

#[test]
fn approval_requests_are_cancelled_and_unknown_requests_refused() {
    let mut rig = Rig::new("approval", Fake::new(|tx| {
        let _ = tx.send(Some(with_id(9, note("item/commandExecution/requestApproval", json!({"itemId": "c", "command": "rm"})))));
    }));
    let err = run(&mut rig.provider).unwrap_err();
    assert!(err.contains("Codex asked for item/commandExecution/requestApproval, which SkyNet does not allow"), "{err}");
    assert!(rig.sent().contains(&json!({"id": 9, "result": {"decision": "cancel"}})));
    let mut rig = Rig::new("approval-v1", Fake::new(|tx| {
        let _ = tx.send(Some(with_id(4, note("execCommandApproval", json!({})))));
    }));
    assert!(run(&mut rig.provider).is_err());
    assert!(rig.sent().contains(&json!({"id": 4, "result": {"decision": "abort"}})));
    let mut rig = Rig::new("other-request", Fake::new(|tx| {
        // A request for a thread SkyNet does not run is refused by the client.
        let _ = tx.send(Some(json!({"id": 5, "method": "item/tool/call", "params": {"threadId": "other"}})));
        let _ = tx.send(Some(tool_call(6, "c", &["wait 1"])));
        let _ = tx.send(Some(completed()));
    }));
    assert_eq!(run(&mut rig.provider).unwrap(), "wait 1\n");
    let refused = json!({"id": 5, "error": {"code": -32601, "message": "not supported by SkyNet"}});
    assert!(rig.wait_sent(|m| *m == refused));
}

#[test]
fn stopping_mid_turn_interrupts_codex() {
    let mut rig = Rig::new("stop", Fake::new(|tx| {
        let _ = tx.send(Some(tool_call(7, "c", &["press cmd+t"])));
    }));
    {
        let mut stream = rig.provider.stream(&request()).unwrap();
        assert_eq!(stream.next().unwrap().unwrap().text, "press cmd+t\n");
        // Esc twice: the brain drops the stream while Codex still thinks.
    }
    assert!(rig.wait_sent(is_interrupt));
}

#[test]
fn a_repeated_call_runs_once_and_a_retry_keeps_the_lines() {
    let mut rig = Rig::new("repeat", Fake::new(|tx| {
        let _ = tx.send(Some(note("item/agentMessage/delta", json!({"delta": "stale text"}))));
        let _ = tx.send(Some(tool_call(7, "c", &["press tab"])));
        let _ = tx.send(Some(note("error", json!({"willRetry": true, "error": {"message": "overloaded"}}))));
        let _ = tx.send(Some(tool_call(8, "c", &["press tab"])));
        let _ = tx.send(Some(tool_call(9, "d", &["press tab", "done \"x\""])));
        let _ = tx.send(Some(completed()));
    }));
    let deltas: Vec<_> = rig.provider.stream(&request()).unwrap().map(Result::unwrap).collect();
    let got: Vec<(&str, Option<usize>)> = deltas.iter().map(|d| (d.text.as_str(), d.offset)).collect();
    // A deliberate second "press tab" (a new call) still runs.
    assert_eq!(got, [("press tab\n", Some(0)), ("press tab\n", Some(10)), ("done \"x\"\n", Some(20))]);
    let second = rig.sent().into_iter().find(|m| m["id"] == 8).unwrap();
    assert!(second["result"]["contentItems"][0]["text"].as_str().unwrap().starts_with("SkyNet received 0 line(s)."));
}

#[test]
fn lines_written_as_text_still_go_to_the_parser() {
    let mut rig = Rig::new("text", Fake::new(|tx| {
        for chunk in ["press cmd", "+t\n", "done \"typed as text\"  "] {
            let _ = tx.send(Some(note("item/agentMessage/delta", json!({"itemId": "a1", "delta": chunk}))));
        }
        let _ = tx.send(Some(completed()));
    }));
    assert_eq!(run(&mut rig.provider).unwrap(), "press cmd+t\ndone \"typed as text\"\n");
}

#[test]
fn codex_errors_end_the_turn() {
    let mut rig = Rig::new("error", Fake::new(|tx| {
        let _ = tx.send(Some(note("error", json!({"error": {"message": "usage limit reached"}}))));
    }));
    assert_eq!(run(&mut rig.provider).unwrap_err(), "Codex error: usage limit reached");
    let mut rig = Rig::new("failed", Fake::new(|tx| {
        let _ = tx.send(Some(note("turn/completed", json!({"turn": {"id": "U", "status": "failed", "error": {}}}))));
    }));
    assert_eq!(run(&mut rig.provider).unwrap_err(), "Codex turn failed: unknown");
    std::thread::sleep(Duration::from_millis(50));
    assert!(!rig.sent().iter().any(is_interrupt), "a finished turn is not interrupted");
}

#[test]
fn a_hung_turn_times_out_and_is_interrupted() {
    let mut rig = Rig::new("hang", Fake::new(|_| {}));
    rig.provider.turn_timeout = Duration::from_millis(300);
    let err = run(&mut rig.provider).unwrap_err();
    assert_eq!(err, "the Codex turn took longer than 0 s");
    assert!(rig.wait_sent(is_interrupt));
}

#[test]
fn signed_out_codex_fails_with_the_sign_in_hint() {
    let fake = Fake::new(|_| {});
    *fake.account.lock().unwrap() = Value::Null;
    let mut rig = Rig::new("signed-out", fake);
    let err = run(&mut rig.provider).unwrap_err();
    assert!(err.contains("not signed in") && err.contains("codex login"), "{err}");
    assert!(!rig.sent().iter().any(|m| m["method"] == "thread/start"));
}

/// The app-server that was running before `codex login` goes on saying that
/// nobody is signed in: the next task asks a new one, not the person to
/// restart SkyNet.
#[test]
fn a_sign_in_is_noticed_by_the_next_task() {
    let fake = Fake::new(|tx| {
        let _ = tx.send(Some(tool_call(7, "c", &["wait 1"])));
        let _ = tx.send(Some(completed()));
    });
    *fake.account.lock().unwrap() = Value::Null;
    let account = fake.account.clone();
    let mut rig = Rig::new("signs-in", fake);
    assert!(run(&mut rig.provider).unwrap_err().contains("not signed in"));
    *account.lock().unwrap() = plus();
    assert_eq!(run(&mut rig.provider).as_deref(), Ok("wait 1\n"));
    assert_eq!(run(&mut rig.provider).as_deref(), Ok("wait 1\n"));
    assert_eq!(rig.starts.load(Ordering::SeqCst), 2, "one that is signed in is kept");
}

#[test]
fn app_server_must_prove_no_mcp_server_is_on() {
    let still_on = json!({"result": {"data": [{"name": "plugin-server", "tools": {"send": {"name": "send"}}}], "nextCursor": null}});
    let unsupported = json!({"error": {"code": -32601, "message": "unknown method"}});
    let garbage = json!({"result": {"items": []}});
    for (i, (mcp, want)) in [
        (still_on, "the Codex MCP server 'plugin-server' is still on"),
        (unsupported, "could not confirm that Codex MCP servers are off (Codex mcpServerStatus/list failed: unknown method)"),
        (garbage, "could not confirm that Codex MCP servers are off (unexpected answer)"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut fake = Fake::new(|_| {});
        fake.mcp = mcp;
        let mut rig = Rig::new(&format!("mcp-{i}"), fake);
        let err = run(&mut rig.provider).unwrap_err();
        assert!(err.contains(want), "{err}");
        let methods: Vec<Value> = rig.sent().iter().map(|m| m["method"].clone()).collect();
        assert!(methods.contains(&json!("mcpServerStatus/list")) && !methods.contains(&json!("thread/start")));
    }
}

#[test]
fn mcp_servers_turned_off_pass_over_two_pages() {
    let argv: Vec<String> =
        ["codex", "app-server", "-c", "mcp_servers.a.enabled=false", "-c", "mcp_servers.b.enabled=false"]
            .map(String::from)
            .to_vec();
    let (to_codex, codex_in) = mpsc::channel::<Value>();
    let (back, from_codex) = mpsc::channel();
    let t = Arc::new(Memory { sent: Mutex::default(), to_codex: Mutex::new(to_codex), from_codex: Mutex::new(from_codex), back: back.clone() });
    std::thread::spawn(move || {
        while let Ok(msg) = codex_in.recv() {
            let page = match msg["params"]["cursor"].as_str() {
                None => json!({"data": [{"name": "a", "tools": {}}], "nextCursor": "p2"}),
                Some(_) => json!({"data": [{"name": "b", "tools": {}}], "nextCursor": null}),
            };
            let _ = back.send(Some(json!({"id": msg["id"], "result": page})));
        }
    });
    let client = chatgpt::CodexClient::new(t.clone());
    chatgpt::verify_no_mcp(&client, &disabled_mcp_servers(&argv)).unwrap();
    let only_a: HashSet<String> = HashSet::from(["a".to_string()]);
    let err = chatgpt::verify_no_mcp(&client, &only_a).unwrap_err();
    assert!(err.contains("'b' is still on"), "{err}");
    client.close();
}

#[test]
fn one_codex_process_serves_many_turns() {
    let mut rig = Rig::new("many", Fake::new(|tx| {
        let _ = tx.send(Some(tool_call(7, "c", &["wait 1"])));
        let _ = tx.send(Some(completed()));
    }));
    for _ in 0..3 {
        assert_eq!(run(&mut rig.provider).unwrap(), "wait 1\n");
    }
    assert_eq!(rig.starts.load(Ordering::SeqCst), 1);
}

#[test]
fn a_codex_that_stops_mid_turn_fails_the_step() {
    let mut rig = Rig::new("dies", Fake::new(|tx| {
        let _ = tx.send(None);
    }));
    let err = run(&mut rig.provider).unwrap_err();
    assert_eq!(err, "the Codex CLI stopped mid-turn");
}

// ---------------------------------------------------------------- a real child process

/// This test binary as a Codex app-server stand-in (`codex_stub.py`): it
/// checks SkyNet's lockdown on the wire and logs every message it gets.
#[test]
fn codex_stub_main() {
    if std::env::var_os("CODEX_STUB_RUN").is_none() {
        return;
    }
    stub::serve();
    std::process::exit(0);
}

mod stub {
    use std::io::{BufRead, Write};

    use serde_json::{Value, json};

    fn out(msg: Value) {
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{msg}");
        let _ = o.flush();
    }

    pub fn serve() {
        let mode = std::env::var("CODEX_STUB_MODE").unwrap_or_else(|_| "lines".into());
        let log = std::env::var("CODEX_STUB_LOG").ok();
        let argv: Vec<String> = serde_json::from_str(&std::env::var("CODEX_STUB_ARGV").unwrap_or_default()).unwrap_or_default();
        if !argv.windows(2).any(|w| w[0] == "--disable" && w[1] == "shell_tool") {
            eprintln!("stub: refusing to start without --disable shell_tool");
            std::process::exit(3);
        }
        out(json!(null)); // a line apart from the test harness's own output
        let off: Vec<String> = argv
            .iter()
            .filter_map(|a| a.strip_prefix("mcp_servers.")?.strip_suffix(".enabled=false"))
            .map(str::to_string)
            .collect();
        let mut turn_no = 0;
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();
        while let Some(Ok(line)) = lines.next() {
            let msg: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            if let Some(l) = &log {
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(l).unwrap();
                let _ = writeln!(f, "{}", json!({"in": msg}));
            }
            let (method, rid, params) = (msg["method"].as_str().unwrap_or_default(), msg["id"].clone(), &msg["params"]);
            if rid.is_null() {
                continue;
            }
            match method {
                "initialize" => out(json!({"id": rid, "result": {"userAgent": "codex-stub/0.0"}})),
                "account/read" => {
                    let account = if mode == "signed-out" { Value::Null } else { json!({"type": "chatgpt", "planType": "plus"}) };
                    out(json!({"id": rid, "result": {"account": account}}));
                }
                "mcpServerStatus/list" => {
                    let data: Vec<Value> = off.iter().map(|n| json!({"name": n, "tools": {}})).collect();
                    if params.get("cursor").is_none() && data.len() > 1 {
                        out(json!({"id": rid, "result": {"data": data[..1], "nextCursor": "p2"}}));
                    } else {
                        let rest = if params.get("cursor").is_some() { data[1..].to_vec() } else { data };
                        out(json!({"id": rid, "result": {"data": rest, "nextCursor": null}}));
                    }
                }
                "thread/start" => {
                    let tools = params["dynamicTools"].as_array().cloned().unwrap_or_default();
                    let locked = params["sandbox"] == "read-only"
                        && params["approvalPolicy"] == "never"
                        && params["ephemeral"] == true
                        && tools.len() == 1
                        && tools[0]["name"] == "skynet_commands"
                        && params["config"]["web_search"] == "disabled";
                    if locked {
                        out(json!({"id": rid, "result": {"thread": {"id": "thr_1"}}}));
                    } else {
                        out(json!({"id": rid, "error": {"code": -32600, "message": "stub: thread is not locked down"}}));
                    }
                }
                "turn/start" => {
                    turn_no += 1;
                    let (tid, turn) = (params["threadId"].clone(), format!("turn_{turn_no}"));
                    let base = |extra: Value| {
                        let mut p = json!({"threadId": tid, "turnId": turn});
                        for (k, v) in extra.as_object().unwrap() {
                            p[k] = v.clone();
                        }
                        p
                    };
                    out(json!({"id": rid, "result": {"turn": {"id": turn, "status": "inProgress"}}}));
                    out(json!({"method": "item/started", "params": base(json!({"item": {"type": "userMessage", "id": "u1"}}))}));
                    match mode.as_str() {
                        "hang" => continue,
                        "shell" => {
                            let item = json!({"item": {"type": "commandExecution", "id": "c1", "command": "ls"}});
                            out(json!({"method": "item/started", "params": base(item)}));
                            continue;
                        }
                        _ => {}
                    }
                    let cmds = json!(["press cmd+t", "done \"opened a new Safari tab\""]);
                    out(json!({"id": 1001, "method": "item/tool/call", "params": base(json!({"callId": "call_1", "tool": "skynet_commands", "arguments": {"lines": cmds}}))}));
                    // Wait for SkyNet's answer to the tool call.
                    while let Some(Ok(reply)) = lines_next(&mut lines) {
                        if let Some(l) = &log {
                            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(l).unwrap();
                            let _ = writeln!(f, "{}", json!({"in": reply}));
                        }
                        if reply["id"] == 1001 && reply.get("method").is_none() {
                            break;
                        }
                    }
                    out(json!({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn, "status": "completed"}}}));
                }
                "turn/interrupt" => {
                    out(json!({"id": rid, "result": {}}));
                }
                _ => out(json!({"id": rid, "error": {"code": -32601, "message": format!("stub: {method} not supported")}})),
            }
        }
    }

    fn lines_next(lines: &mut std::io::Lines<std::io::StdinLock<'_>>) -> Option<Result<Value, ()>> {
        let line = lines.next()?.ok()?;
        Some(serde_json::from_str(&line).map_err(|_| ()))
    }
}

fn stub_provider(name: &str, mode: &str) -> (ChatGPTProvider, PathBuf, Vec<String>) {
    let dir = std::env::temp_dir().join(format!("skynet-codex-stub-{name}-{}", skynet_brain::ids::hex128()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("codex.jsonl");
    let argv: Vec<String> = [
        "codex", "app-server", "--disable", "shell_tool", "-c", "web_search=\"disabled\"", "-c",
        "mcp_servers.demo-server.enabled=false", "-c", "mcp_servers.already-off.enabled=false", name,
    ]
    .map(String::from)
    .to_vec();
    let (mode, log_path, key) = (mode.to_string(), log.clone(), argv.clone());
    let factory: TransportFactory = Arc::new(move |argv: &[String], cwd: Option<&Path>| {
        let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let real = [exe.as_str(), "codex_stub_main", "--exact", "--nocapture", "-q", "--test-threads=1"].map(String::from);
        let mut env = vec![
            ("CODEX_STUB_RUN".to_string(), "1".to_string()),
            ("CODEX_STUB_MODE".into(), mode.clone()),
            ("CODEX_STUB_LOG".into(), log_path.to_string_lossy().into_owned()),
            ("CODEX_STUB_ARGV".into(), json!(argv).to_string()),
        ];
        for k in ["SYSTEMROOT", "PATH", "HOME", "USERPROFILE"] {
            if let Ok(v) = std::env::var(k) {
                env.push((k.into(), v));
            }
        }
        Ok(Arc::new(ProcessTransport::start(&real, cwd, Some(env))?) as Arc<dyn Transport>)
    });
    let mut p = ChatGPTProvider::with_transport("", key.clone(), factory);
    p.workdir = Some(dir.join("data").join("chatgpt-workdir"));
    (p, dir, key)
}

fn logged(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("codex.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|e| e["in"].clone())
        .collect()
}

#[test]
fn stub_process_round_trip_is_locked_down_on_the_wire() {
    let (mut p, dir, argv) = stub_provider("round-trip", "lines");
    assert_eq!(run(&mut p).unwrap(), "press cmd+t\ndone \"opened a new Safari tab\"\n");
    let sent = logged(&dir);
    let methods: Vec<&str> = sent.iter().filter_map(|m| m["method"].as_str()).collect();
    // The MCP check (two pages) passes before any thread starts.
    assert_eq!(
        methods[..6],
        ["initialize", "initialized", "account/read", "mcpServerStatus/list", "mcpServerStatus/list", "thread/start"]
    );
    let start = &sent.iter().find(|m| m["method"] == "thread/start").unwrap()["params"];
    let workdir = dir.join("data").join("chatgpt-workdir");
    assert_eq!(PathBuf::from(start["cwd"].as_str().unwrap()), workdir);
    assert!(workdir.is_dir() && std::fs::read_dir(&workdir).unwrap().next().is_none(), "an empty folder");
    let answers: Vec<&Value> = sent.iter().filter(|m| m["result"]["contentItems"].is_array()).collect();
    assert_eq!(answers.len(), 1);
    chatgpt::close(&argv);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stub_process_failures_fail_closed() {
    let (mut p, dir, argv) = stub_provider("shell", "shell");
    let err = run(&mut p).unwrap_err();
    assert!(err.contains("Codex started a commandExecution step"), "{err}");
    assert!(
        (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            logged(&dir).iter().any(|m| m["method"] == "turn/interrupt")
        }),
        "the turn is interrupted"
    );
    chatgpt::close(&argv);
    let (mut p, dir2, argv2) = stub_provider("signed-out", "signed-out");
    let err = run(&mut p).unwrap_err();
    assert!(err.contains("not signed in") && err.contains("codex login"), "{err}");
    chatgpt::close(&argv2);
    for d in [dir, dir2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn doctor_reports_presence_and_sign_in_without_tokens() {
    let cfg = |provider: &str| skynet_brain::Config { provider: provider.into(), ..Default::default() };
    let answer = |code: i32, text: &'static str| move |_: &[String]| Some(Output { code, stdout: text.into(), stderr: String::new() });
    let unexpected = |_: &[String]| -> Option<Output> { panic!("doctor must not probe Codex login status") };
    let (line, fix) = chatgpt::plan_check(&cfg("chatgpt:"), Some("/x/codex".into()), &answer(0, "Logged in using ChatGPT"));
    assert_eq!((line.as_str(), fix), ("Codex CLI at /x/codex, signed in with ChatGPT; selected", None));
    let (line, _) =
        chatgpt::plan_check(&cfg("fake:demo"), Some("/x/codex".into()), &answer(0, "Logged in using an API key - sk-stub***1234"));
    assert!(line.contains("API key") && !line.contains("sk-") && !line.contains("1234"), "{line}");
    assert!(line.ends_with("; use it with --provider chatgpt:"));
    let (line, fix) = chatgpt::plan_check(&cfg("codex:"), Some("/x/codex".into()), &answer(1, "Not logged in"));
    assert!(line.contains("not signed in") && fix.unwrap().contains("codex login"));
    for provider in ["fake:demo", "chatgpt:", "codex:"] {
        let (line, fix) = chatgpt::plan_check(&cfg(provider), None, &unexpected);
        if chatgpt::ownership_issue().is_some() {
            assert!(line.contains("lookup skipped") && line.contains("ownership") && !line.contains("not found"));
            assert_eq!(fix.is_some(), provider != "fake:demo");
            assert!(fix.is_none_or(|f| f.contains("Choose another provider") && !f.contains("could not find")));
        } else {
            assert!(line.contains("Codex CLI not found") && !line.contains("ownership"));
            assert_eq!(fix.as_deref(), (provider != "fake:demo").then_some(chatgpt::INSTALL_HINT));
        }
        // A Codex found but refused (Windows): why, and the rule.
        let why = Err(Some("Users can change the folder C:\\x".into()));
        let (line, fix) = chatgpt::plan_check_why(&cfg(provider), why, &unexpected);
        assert!(line.contains("found but not trusted") && !line.contains("not found"), "{line}");
        assert_eq!(fix.is_some(), provider != "fake:demo");
        assert!(fix.is_none_or(|f| f.contains("Users can change the folder") && f.contains("TrustedInstaller")));
    }
}
