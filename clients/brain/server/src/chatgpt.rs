//! ChatGPT plan provider (`providers/chatgpt.py`): plans through the user's
//! own Codex CLI, in app-server mode over stdio (JSON-RPC, one JSON object
//! per line). People with a ChatGPT plan can run SkyNet without an API key.
//!
//! As in Python:
//!
//! - `codex` is looked for in the usual install folders, then absolute PATH
//!   folders (never empty, relative or current-folder entries), or taken from
//!   an absolute `codex_bin` / SKYNET_CODEX_BIN. The file and its folder must
//!   be owned by root or the user and not writable by others. It is never
//!   installed or downloaded, and every Codex command runs with that one path,
//!   a trimmed environment (no API keys) and the home or an empty folder as
//!   its working folder. Trust rests on POSIX owners and mode bits. On
//!   Windows (where the Python brain trusts no Codex) the rule is in
//!   `codex_trust`: `codex.exe` and every folder up to the drive root must be
//!   owned and changeable only by the user, SYSTEM, Administrators or
//!   TrustedInstaller; an npm `codex.cmd` / `codex.ps1` shim is read, never
//!   run, and stands for the native `codex.exe` its package ships.
//! - The user's Codex credentials are never read; sign-in state comes from
//!   the protocol's `account/read` or from `codex login status`, whose output
//!   is classified and never printed.
//! - Codex runs locked down: its tools are disabled on the command line,
//!   every configured MCP server is turned off (and the running app-server
//!   must report none on), the sandbox is read-only, approvals are never
//!   granted, threads are ephemeral and the working folder is empty. The
//!   model gets exactly one tool, `skynet_commands`, whose lines go through
//!   the same parser, gate and mode as every other provider's text. Any other
//!   tool stops the step (fail closed).
//!
//! One app-server process is shared per command line (Python: per event loop
//! and command line). It is started when a session that plans with it opens
//! (`warm_up`), and replaced while it says that nobody is signed in: Codex
//! reads who is when it starts. A stream that ends early (stopped, an error)
//! interrupts the Codex turn, fire and forget.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::http::CallError;
use crate::provider::{Delta, Image, Message, Provider, Request, Stream};
use crate::redact::redact;

pub const TOOL_NAME: &str = "skynet_commands";
pub const MAX_LINES_PER_CALL: usize = 24;
pub const MAX_LINE_CHARS: usize = 2000;

pub const TOOL_DESCRIPTION: &str = "Hand SkyNet the next command lines to run on the user's Mac. Each string is one \
     command in the SkyNet grammar from your instructions (for example: press cmd+t, click 412 230, type \"hello\", \
     done \"summary\"). SkyNet checks every line with its safety gate before anything happens.";

/// `TOOL_SPEC`: the one dynamic tool a SkyNet thread has.
pub fn tool_spec() -> Value {
    json!({
        "type": "function",
        "name": TOOL_NAME,
        "description": TOOL_DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "lines": {
                    "type": "array",
                    "items": {"type": "string"},
                    "minItems": 1,
                    "maxItems": MAX_LINES_PER_CALL,
                    "description": "Command lines, in order, one command per string.",
                }
            },
            "required": ["lines"],
            "additionalProperties": false,
        },
    })
}

pub const TOOL_PREAMBLE: &str = "You are running inside SkyNet through the Codex CLI. You have exactly one tool, \
     skynet_commands. Deliver this turn's command lines by calling skynet_commands once with all of them, then end \
     your turn. Do not write the commands as chat text and do not use any other tool.\n\n";

/// Codex features turned off for the SkyNet process, when this Codex version
/// has them (an unknown `--disable` name makes Codex refuse to start).
pub const DISABLE_FEATURES: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "apps",
    "plugins",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "in_app_browser",
    "image_generation",
    "view_image",
    "multi_agent",
    "multi_agent_v2",
    "memories",
    "hooks",
    "goals",
    "sleep_tool",
    "tool_suggest",
    "web_search_request",
    "web_search_cached",
    "standalone_web_search",
    "skill_mcp_dependency_install",
    "request_permissions_tool",
];
/// Fail closed: refuse to run a Codex that cannot turn these off.
pub const REQUIRED_DISABLED: &[&str] = &["shell_tool"];
/// Thread items a SkyNet turn may contain. Anything else means Codex used a
/// tool it should not have: the turn is interrupted and the step fails.
pub const ALLOWED_ITEMS: &[&str] =
    &["userMessage", "agentMessage", "reasoning", "plan", "dynamicToolCall", "contextCompaction"];
const V1_APPROVALS: &[&str] = &["execCommandApproval", "applyPatchApproval"];
const V2_APPROVALS: &[&str] = &["item/commandExecution/requestApproval", "item/fileChange/requestApproval"];

pub const SIGN_IN_HINT: &str = "Run `codex login` in Terminal and choose Sign in with ChatGPT.";
pub const INSTALL_HINT: &str = "SkyNet could not find a trusted Codex CLI. Install it yourself (see \
     developers.openai.com/codex), run `codex login`, or set codex_bin / SKYNET_CODEX_BIN to its absolute path.";
pub const MCP_LIST_FAILED: &str = "could not list Codex MCP servers, so SkyNet cannot turn them off";
const NOT_SUPPORTED: &str = "not supported by SkyNet";

fn bare_key(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Python's `str[:n]`.
fn take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Python's `str(x or default)` for the JSON values Codex sends.
/// A message of Codex as an error shows it: scrubbed first, then cut, for half
/// a key would not be known as one.
fn shown(message: &str) -> String {
    take(&redact(message, &[]), 200)
}

/// The end of what Codex wrote to stderr: scrubbed first, then cut, too.
fn tail(joined: &str) -> String {
    let chars: Vec<char> = redact(joined, &[]).chars().collect();
    chars[chars.len().saturating_sub(400)..].iter().collect()
}

fn text_or(v: Option<&Value>, default: &str) -> String {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => default.into(),
        Some(Value::String(s)) if s.is_empty() => default.into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => default.into(),
        Some(Value::Array(a)) if a.is_empty() => default.into(),
        Some(Value::Object(o)) if o.is_empty() => default.into(),
        Some(other) => other.to_string(),
    }
}

/// `x.get(key)` when `x` is a JSON object (Python's `(x or {}).get(key)`).
fn field<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(Value::as_object).and_then(|m| m.get(key))
}

// ------------------------------------------------------------------ finding the CLI

/// Groups whose members can already act as root (macOS): a folder they may
/// write to is as trusted as a root-owned one (wheel, admin).
#[cfg(unix)]
const TRUSTED_GIDS: &[u32] = &[0, 80];
const SYSTEM_PATH: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
#[cfg(unix)]
const PATH_SEP: char = ':';
#[cfg(not(unix))]
const PATH_SEP: char = ';';

/// Where `codex` usually lives. Searched before PATH, so an earlier PATH
/// folder cannot shadow a normal install.
pub fn candidate_dirs(home: &Path) -> Vec<String> {
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    if cfg!(windows) {
        // npm's default global folder (%APPDATA%\npm), then Cargo and
        // ~/.local/bin.
        return vec![
            s(home.join("AppData").join("Roaming").join("npm")),
            s(home.join(".cargo").join("bin")),
            s(home.join(".local").join("bin")),
        ];
    }
    let mut dirs = vec![
        s(home.join(".local/bin")),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
        s(home.join(".npm-global/bin")),
        s(home.join(".bun/bin")),
        s(home.join(".volta/bin")),
        s(home.join(".cargo/bin")),
    ];
    // glob(home/.nvm/versions/node/*/bin), newest name first.
    let mut nvm: Vec<String> = std::fs::read_dir(home.join(".nvm/versions/node"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path().join("bin"))
        .filter(|p| p.exists())
        .map(s)
        .collect();
    nvm.sort();
    nvm.reverse();
    dirs.extend(nvm);
    dirs
}

/// Why no Codex can be trusted on this platform (neither POSIX nor Windows:
/// no ownership check), or None.
pub fn ownership_issue() -> Option<&'static str> {
    if cfg!(any(unix, windows)) {
        None
    } else {
        Some(
            "SkyNet could not find a trusted Codex CLI because file ownership checks are unavailable on this \
             platform. Choose another provider.",
        )
    }
}

#[cfg(unix)]
mod posix {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    unsafe extern "C" {
        fn getuid() -> u32;
        fn access(path: *const c_char, mode: c_int) -> c_int;
    }

    pub fn uid() -> u32 {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { getuid() }
    }

    /// `os.access(path, os.X_OK)`.
    pub fn executable(path: &Path) -> bool {
        let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return false };
        // SAFETY: a valid NUL-terminated path; X_OK is 1 on every POSIX system.
        unsafe { access(c.as_ptr(), 1) == 0 }
    }
}

/// Owned by root or this user, not writable by others (or by a group that is
/// not wheel/admin).
#[cfg(unix)]
pub fn safe_owner(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(st) = std::fs::metadata(path) else { return false };
    if !(st.uid() == 0 || st.uid() == posix::uid()) || st.mode() & 0o002 != 0 {
        return false;
    }
    st.mode() & 0o020 == 0 || TRUSTED_GIDS.contains(&st.gid())
}

/// Windows: the folder and every folder above it pass `codex_trust`.
#[cfg(windows)]
pub fn safe_owner(path: &Path) -> bool {
    crate::codex_trust::folder(path).is_ok()
}

#[cfg(not(any(unix, windows)))]
pub fn safe_owner(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    posix::executable(path)
}

fn parent(p: &Path) -> PathBuf {
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => p.to_path_buf(),
    }
}

/// `path` itself (absolute, unresolved) when it is an executable file that
/// nobody but root, admins or this user can replace: the file, its folder,
/// and the file and folder a symlink points to. Else None.
///
/// Windows: the resolved `codex.exe` (for an npm shim, the one its package
/// ships) when it passes `codex_trust`.
pub fn trusted_executable(path: &Path) -> Option<String> {
    vet(path).ok()
}

/// `trusted_executable`, with why not on Windows (elsewhere the reason is
/// None, as in Python).
#[cfg(windows)]
fn vet(path: &Path) -> Result<String, Option<String>> {
    crate::codex_trust::resolve(path).map_err(Some)
}

#[cfg(not(any(unix, windows)))]
fn vet(_path: &Path) -> Result<String, Option<String>> {
    Err(None)
}

#[cfg(unix)]
fn vet(path: &Path) -> Result<String, Option<String>> {
    posix_trusted_executable(path).ok_or(None)
}

#[cfg(unix)]
fn posix_trusted_executable(path: &Path) -> Option<String> {
    if ownership_issue().is_some() || !path.is_absolute() {
        return None;
    }
    let real = std::fs::canonicalize(path).ok()?;
    if !real.is_file() || !executable(&real) {
        return None;
    }
    let checks = [parent(path), real.clone(), parent(&real)];
    checks
        .iter()
        .all(|p| safe_owner(p))
        .then(|| path.to_string_lossy().into_owned())
}

/// PATH folders that may be searched: absolute only, never empty, relative
/// or the current folder.
pub fn path_dirs(path: &str) -> Vec<String> {
    let cwd = std::env::current_dir().ok().and_then(|d| std::fs::canonicalize(d).ok());
    path.split(PATH_SEP)
        .filter(|e| !e.is_empty() && Path::new(e).is_absolute())
        .filter(|e| {
            let real = std::fs::canonicalize(e).unwrap_or_else(|_| PathBuf::from(e));
            Some(real) != cwd
        })
        .map(str::to_string)
        .collect()
}

fn expanduser(p: &str, home: &Path) -> String {
    if p == "~" {
        return home.to_string_lossy().into_owned();
    }
    match p.strip_prefix("~/") {
        Some(rest) => home.join(rest).to_string_lossy().into_owned(),
        None => p.to_string(),
    }
}

/// Absolute path to the user's Codex CLI, or None. Looks only; never installs.
///
/// An explicit `codex_bin` / SKYNET_CODEX_BIN must be an absolute path to a
/// trusted executable, and nothing else is tried. Otherwise the usual install
/// folders come first, then absolute PATH folders. Every candidate must pass
/// `trusted_executable`. `env` reads the environment (SKYNET_CODEX_BIN, PATH).
pub fn find_codex(codex_bin: &str, env: &dyn Fn(&str) -> Option<String>, home: &Path) -> Option<String> {
    locate(codex_bin, env, home).ok()
}

/// `find_codex`, with why the first Codex it found was refused (Windows
/// only; Err(None) when none was found, and always on POSIX).
pub fn locate(codex_bin: &str, env: &dyn Fn(&str) -> Option<String>, home: &Path) -> Result<String, Option<String>> {
    if ownership_issue().is_some() {
        return Err(None);
    }
    let explicit = if codex_bin.is_empty() { env("SKYNET_CODEX_BIN").unwrap_or_default() } else { codex_bin.into() };
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        let p = expanduser(explicit, home);
        return if Path::new(&p).is_absolute() { vet(Path::new(&p)) } else { Err(None) };
    }
    let mut seen = HashSet::new();
    let mut why = None;
    let path = env("PATH").unwrap_or_default();
    for folder in candidate_dirs(home).into_iter().chain(path_dirs(&path)) {
        if seen.contains(&folder) {
            continue;
        }
        if cfg!(windows) {
            // The file PATH would run (codex.exe before the npm shims); its
            // check covers this folder and every one above it.
            seen.insert(folder.clone());
            let Some(file) = CODEX_NAMES.iter().map(|n| Path::new(&folder).join(n)).find(|p| p.is_file()) else {
                continue;
            };
            match vet(&file) {
                Ok(found) => return Ok(found),
                Err(e) => why = why.or(e),
            }
            continue;
        }
        if !safe_owner(Path::new(&folder)) {
            continue;
        }
        seen.insert(folder.clone());
        if let Ok(found) = vet(&Path::new(&folder).join("codex")) {
            return Ok(found);
        }
    }
    Err(why)
}

/// What `codex` is on a Windows PATH, in PATHEXT order (.bat and .com are
/// not taken).
const CODEX_NAMES: &[&str] = &["codex.exe", "codex.cmd", "codex.ps1"];

/// `find_codex` with the config and this process's environment and home.
pub fn find_codex_for(cfg: &Config) -> Option<String> {
    locate_for(cfg).ok()
}

/// `locate` with the config and this process's environment and home.
pub fn locate_for(cfg: &Config) -> Result<String, Option<String>> {
    locate(&cfg.codex_bin, &|k| std::env::var(k).ok(), &crate::config::home())
}

/// Environment the Codex CLI gets: what it needs to run and reach the
/// network, never the brain's API keys or anything else.
pub const ENV_KEEP: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "TERM",
    "CODEX_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "all_proxy",
    "__CF_USER_TEXT_ENCODING",
];

/// Also kept on Windows (names compared without case): what a Windows
/// program needs to start, find the profile and reach the network.
pub const WINDOWS_ENV_KEEP: &[&str] = &[
    "SYSTEMROOT",
    "WINDIR",
    "SYSTEMDRIVE",
    "USERPROFILE",
    "USERNAME",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "TEMP",
    "TMP",
    "COMPUTERNAME",
    "PATHEXT",
    "OS",
    "PROCESSOR_ARCHITECTURE",
];

fn keep_env(k: &str) -> bool {
    if cfg!(windows) {
        let up = k.to_ascii_uppercase();
        up != "PATH" && (ENV_KEEP.contains(&k) || WINDOWS_ENV_KEEP.contains(&up.as_str()) || k.starts_with("LC_"))
    } else {
        k != "PATH" && (ENV_KEEP.contains(&k) || k.starts_with("LC_"))
    }
}

/// A trimmed environment for Codex. PATH holds only trusted folders: where
/// `codex` was found, where it really lives (an npm install runs
/// `#!/usr/bin/env node`), the usual install folders and the system ones.
pub fn child_env(codex: &str, env: impl IntoIterator<Item = (String, String)>, home: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = env.into_iter().filter(|(k, _)| keep_env(k)).collect();
    let real = std::fs::canonicalize(codex).unwrap_or_else(|_| PathBuf::from(codex));
    let mut folders = vec![parent(Path::new(codex)).to_string_lossy().into_owned(), parent(&real).to_string_lossy().into_owned()];
    folders.extend(candidate_dirs(home));
    if cfg!(windows) {
        // canonicalize's \\?\ form is the same folder as the plain one.
        folders.retain(|f| !f.starts_with(r"\\?\"));
        let root = out
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("SYSTEMROOT"))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| r"C:\Windows".into());
        folders.extend([Path::new(&root).join("System32").to_string_lossy().into_owned(), root]);
    } else {
        folders.extend(SYSTEM_PATH.iter().map(|s| s.to_string()));
    }
    let mut path: Vec<String> = vec![];
    for f in folders {
        if !path.contains(&f) && Path::new(&f).is_dir() && safe_owner(Path::new(&f)) {
            path.push(f);
        }
    }
    out.push(("PATH".into(), path.join(&PATH_SEP.to_string())));
    out
}

fn process_env(codex: &str) -> Vec<(String, String)> {
    child_env(codex, std::env::vars(), &crate::config::home())
}

/// A finished CLI command.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// How Codex CLI commands are run (`_run`); tests pass their own.
pub type Run<'a> = &'a dyn Fn(&[String]) -> Option<Output>;

/// Run a Codex CLI command: trimmed environment, home folder as the working
/// folder (no project config from wherever the brain was started), stdin
/// closed, 15 s at most. None when it cannot start or takes too long, and
/// when the job it is for is over (`cancel::over`).
pub fn run(argv: &[String]) -> Option<Output> {
    run_with_timeout(argv, Duration::from_secs(15))
}

pub fn run_with_timeout(argv: &[String], timeout: Duration) -> Option<Output> {
    let (exe, args) = argv.split_first()?;
    let mut child = Command::new(exe)
        .args(args)
        .env_clear()
        .envs(process_env(exe))
        .current_dir(crate::config::home())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = vec![];
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline && !crate::cancel::over() => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    Some(Output {
        code: status.code().unwrap_or(-1),
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// "chatgpt", "api-key", "signed-out" or "unknown". Runs `codex login status`
/// and classifies its words; the output itself is never returned or printed.
pub fn login_status(codex: &str, run: Run) -> &'static str {
    let Some(r) = run(&[codex.into(), "login".into(), "status".into()]) else { return "unknown" };
    let text = format!("{}\n{}", r.stdout, r.stderr).to_lowercase();
    if r.code != 0 || text.contains("not logged in") {
        "signed-out"
    } else if text.contains("chatgpt") {
        "chatgpt"
    } else if text.contains("api key") {
        "api-key"
    } else {
        "unknown"
    }
}

pub fn available_features(codex: &str, run: Run) -> HashSet<String> {
    match run(&[codex.into(), "features".into(), "list".into()]) {
        Some(r) if r.code == 0 => r.stdout.lines().filter_map(|l| skynet_pycompat::text::split(l).first().copied()).map(str::to_string).collect(),
        _ => HashSet::new(),
    }
}

/// Names of every MCP server in the user's Codex config (only the names are
/// kept), or None when the list cannot be read completely. `flags` are the
/// app-server's `--disable` flags: with plugins off, plugin servers are
/// gone, and an override for a server Codex does not have makes it refuse to
/// start.
pub fn mcp_server_names(codex: &str, run: Run, flags: &[String]) -> Option<Vec<String>> {
    let mut argv = vec![codex.to_string()];
    argv.extend(flags.iter().cloned());
    argv.extend(["mcp", "list", "--json"].map(String::from));
    let r = run(&argv).filter(|r| r.code == 0)?;
    let data: Value = serde_json::from_str(&r.stdout).ok()?;
    let mut names = vec![];
    for s in data.as_array()? {
        // An entry we cannot name is a server we cannot turn off.
        match s.get("name") {
            Some(Value::String(n)) if !n.is_empty() => names.push(n.clone()),
            _ => return None,
        }
    }
    Some(names)
}

/// The locked-down `codex app-server` command line. Errs when this Codex
/// cannot be locked down (fail closed).
pub fn launch_argv(codex: &str, run: Run) -> Result<Vec<String>, String> {
    let features = available_features(codex, run);
    let missing: Vec<&str> = REQUIRED_DISABLED.iter().copied().filter(|f| !features.contains(*f)).collect();
    if !missing.is_empty() {
        return Err(format!(
            "this Codex CLI cannot turn off {}, so SkyNet will not run it. Update Codex (`codex --version`) and try \
             again.",
            missing.join(", ")
        ));
    }
    let flags: Vec<String> = DISABLE_FEATURES
        .iter()
        .filter(|f| features.contains(**f))
        .flat_map(|f| ["--disable".to_string(), f.to_string()])
        .collect();
    let names = mcp_server_names(codex, run, &flags).ok_or(MCP_LIST_FAILED)?;
    let mut argv = vec![codex.to_string(), "app-server".into()];
    argv.extend(flags);
    argv.extend(["-c".to_string(), "web_search=\"disabled\"".to_string()]);
    // Every server, also those already off: the override is what we can prove.
    for name in names {
        if !bare_key(&name) {
            return Err(format!(
                "cannot turn off the Codex MCP server {} for SkyNet; rename or disable it in ~/.codex/config.toml",
                skynet_pycompat::text::repr(&name)
            ));
        }
        argv.extend(["-c".to_string(), format!("mcp_servers.{name}.enabled=false")]);
    }
    Ok(argv)
}

/// When a file was written and how long it is, to see that it changed. None
/// when there is no such file.
type Stamp = Option<(std::time::SystemTime, u64)>;

fn stamp(file: &Path) -> Stamp {
    let m = std::fs::metadata(file).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// The command line `launch_argv` found, by Codex, and the stamps of that Codex
/// and of its config at the time.
type Known = std::collections::BTreeMap<String, ([Stamp; 2], Vec<String>)>;
static KNOWN: Mutex<Known> = Mutex::new(Known::new());

/// `launch_argv`, which runs Codex twice (seconds), but not again while the
/// app-server it was found for is `running` and neither the Codex nor its
/// `config` file changed. What starts an app-server is always found anew: an
/// upgrade may not show in the file (a version manager's shim), and a new
/// Codex can have new tools to turn off.
fn known_argv(codex: &str, config: &Path, run: Run, running: &dyn Fn(&[String]) -> bool) -> Result<Vec<String>, String> {
    let mut known = lock_in_time(&KNOWN)?;
    let now = [stamp(Path::new(codex)), stamp(config)];
    if let Some((then, argv)) = known.get(codex)
        && now[0].is_some()
        && *then == now
        && running(argv)
    {
        return Ok(argv.clone());
    }
    known.remove(codex);
    let argv = launch_argv(codex, run)?;
    known.insert(codex.to_string(), (now, argv.clone()));
    Ok(argv)
}

/// Whether a signed-in app-server for `argv` runs.
fn running(argv: &[String]) -> bool {
    lock_in_time(clients()).is_ok_and(|all| all.get(argv).is_some_and(|c| !c.closed() && c.signed_in()))
}

/// Codex's own config file.
fn codex_config() -> PathBuf {
    let home = std::env::var_os("CODEX_HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    home.unwrap_or_else(|| crate::config::home().join(".codex")).join("config.toml")
}

/// The MCP server names `launch_argv` turned off.
pub fn disabled_mcp_servers(argv: &[String]) -> HashSet<String> {
    argv.iter()
        .filter_map(|a| a.strip_prefix("mcp_servers.")?.strip_suffix(".enabled=false"))
        .map(str::to_string)
        .collect()
}

/// Ask the running app-server which MCP servers it has. Every one must be a
/// server SkyNet turned off, with no tools. Anything else, or no answer,
/// stops the provider before any thread starts (fail closed).
pub fn verify_no_mcp(client: &CodexClient, disabled: &HashSet<String>) -> Result<(), String> {
    let mut cursor: Option<Value> = None;
    for _ in 0..50 {
        let mut params = json!({"detail": "toolsAndAuthOnly"});
        if let Some(c) = &cursor {
            params["cursor"] = c.clone();
        }
        let page = client.request("mcpServerStatus/list", params, Duration::from_secs(30)).map_err(|e| {
            format!("could not confirm that Codex MCP servers are off ({e}), so SkyNet will not use this Codex")
        })?;
        let Some(data) = page.get("data").and_then(Value::as_array) else {
            return Err("could not confirm that Codex MCP servers are off (unexpected answer)".into());
        };
        for server in data {
            let name = server.get("name");
            let off = matches!(name, Some(Value::String(n)) if disabled.contains(n));
            if !off || truthy(server.get("tools")) {
                let shown = match name {
                    Some(Value::String(n)) => skynet_pycompat::text::repr(n),
                    _ => "None".into(),
                };
                return Err(format!(
                    "the Codex MCP server {shown} is still on, so SkyNet will not use this Codex. Disable it in \
                     ~/.codex/config.toml"
                ));
            }
        }
        cursor = page.get("nextCursor").filter(|c| truthy(Some(c))).cloned();
        if cursor.is_none() {
            return Ok(());
        }
    }
    Err("could not confirm that Codex MCP servers are off (too many pages)".into())
}

/// Python truthiness of a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `cli.chatgpt_plan_check`: (status line, fix or None) for "Use my ChatGPT
/// plan". Runs only `codex login status` and reports its category: never a
/// token, never the CLI's own output, and no credential file is opened.
pub fn plan_check(cfg: &Config, codex: Option<String>, status: Run) -> (String, Option<String>) {
    plan_check_why(cfg, codex.ok_or(None), status)
}

/// `plan_check` with `locate`'s answer: on Windows, why the Codex it found
/// is not trusted.
pub fn plan_check_why(cfg: &Config, codex: Result<String, Option<String>>, status: Run) -> (String, Option<String>) {
    let (vendor, _) = crate::config::split_spec(&cfg.provider);
    let selected = vendor == "chatgpt" || vendor == "codex";
    let codex = match codex {
        Ok(c) => Some(c),
        Err(Some(why)) => {
            let line =
                "Codex CLI found but not trusted (optional: lets SkyNet use your ChatGPT plan, provider chatgpt:)";
            return (line.into(), selected.then(|| untrusted_message(&why)));
        }
        Err(None) => None,
    };
    let Some(codex) = codex else {
        if ownership_issue().is_some() {
            let line = "Codex CLI lookup skipped (file ownership checks unavailable on this platform)";
            let fix = "SkyNet cannot verify Codex CLI file ownership. Choose another provider.";
            return (line.into(), selected.then(|| fix.into()));
        }
        return (
            "Codex CLI not found (optional: lets SkyNet use your ChatGPT plan, provider chatgpt:)".into(),
            selected.then(|| INSTALL_HINT.into()),
        );
    };
    let state = login_status(&codex, status);
    let words = match state {
        "chatgpt" => "signed in with ChatGPT",
        "api-key" => "signed in with an API key (not a ChatGPT plan)",
        "signed-out" => "not signed in",
        _ => "sign-in state unknown",
    };
    let tail = if selected { "; selected" } else { "; use it with --provider chatgpt:" };
    let line = format!("Codex CLI at {codex}, {words}{tail}");
    let fix = (selected && (state == "signed-out" || state == "unknown"))
        .then(|| format!("The ChatGPT plan is selected but the Codex CLI is {words}. {SIGN_IN_HINT}"));
    (line, fix)
}

/// Why SkyNet will not run the Codex it found, and the rule.
pub fn untrusted_message(why: &str) -> String {
    format!("SkyNet will not run the Codex CLI it found: {why}. {}", crate::codex_trust::RULE)
}

// ---------------------------------------------------------------------- transport

/// One JSON-RPC peer: newline-delimited JSON objects.
pub trait Transport: Send + Sync {
    fn send(&self, msg: &Value) -> Result<(), String>;
    /// The next message, or None when the peer is gone. Only the client's
    /// reader thread calls it.
    fn recv(&self) -> Option<Map<String, Value>>;
    fn close(&self);
    fn stderr_tail(&self) -> String {
        String::new()
    }
}

/// Makes the transport for a command line and working folder (tests: an
/// in-memory peer).
pub type TransportFactory = Arc<dyn Fn(&[String], Option<&Path>) -> Result<Arc<dyn Transport>, String> + Send + Sync>;

/// The longest line read from Codex; a longer one is skipped.
const MAX_LINE: usize = 32 * 1024 * 1024;

/// Runs the Codex CLI as a child process and speaks JSON-RPC on its stdio.
pub struct ProcessTransport {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<BufReader<std::process::ChildStdout>>,
    err: Arc<Mutex<VecDeque<String>>>,
}

impl ProcessTransport {
    /// Start `argv` in `cwd` with `env` (None: the trimmed Codex environment).
    pub fn start(argv: &[String], cwd: Option<&Path>, env: Option<Vec<(String, String)>>) -> Result<ProcessTransport, String> {
        let (exe, args) = argv.split_first().ok_or("the Codex CLI is not running")?;
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .env_clear()
            .envs(env.unwrap_or_else(|| process_env(exe)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        let mut child = cmd.spawn().map_err(|e| {
            let text = e.to_string();
            let text = text.split(" (os error").next().unwrap_or_default().to_string();
            format!("could not start the Codex CLI ({text})")
        })?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or("the Codex CLI is not running")?;
        let err = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            let err = err.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    let mut q = err.lock().unwrap_or_else(|e| e.into_inner());
                    if q.len() == 20 {
                        q.pop_front();
                    }
                    q.push_back(line.trim_end().to_string());
                }
            });
        }
        Ok(ProcessTransport {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            stdout: Mutex::new(BufReader::new(stdout)),
            err,
        })
    }
}

impl Transport for ProcessTransport {
    fn send(&self, msg: &Value) -> Result<(), String> {
        let mut guard = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let stdin = guard.as_mut().ok_or("the Codex CLI is not running")?;
        let mut line = msg.to_string();
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|_| "the Codex CLI closed its input".to_string())
    }

    fn recv(&self) -> Option<Map<String, Value>> {
        let mut out = self.stdout.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let mut buf = vec![];
            let n = (&mut *out).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf).ok()?;
            if n == 0 {
                return None;
            }
            if buf.len() > MAX_LINE && !buf.ends_with(b"\n") {
                // An oversized line: skip the rest of it rather than stall.
                loop {
                    let mut rest = vec![];
                    let m = (&mut *out).take(1 << 20).read_until(b'\n', &mut rest).ok()?;
                    if m == 0 || rest.ends_with(b"\n") {
                        break;
                    }
                }
                continue;
            }
            if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&buf) {
                return Some(m);
            }
        }
    }

    fn close(&self) {
        drop(self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take());
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                _ => break,
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn stderr_tail(&self) -> String {
        let q = self.err.lock().unwrap_or_else(|e| e.into_inner());
        let joined = q.iter().skip(q.len().saturating_sub(3)).cloned().collect::<Vec<_>>().join(" | ");
        tail(&joined)
    }
}

// ------------------------------------------------------------------ JSON-RPC client

type Reply = Result<Map<String, Value>, String>;

/// JSON-RPC client for `codex app-server`. Routes server requests and
/// notifications to the thread they belong to.
pub struct CodexClient {
    t: Arc<dyn Transport>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Sender<Reply>>>,
    #[allow(clippy::type_complexity)]
    threads: Mutex<HashMap<String, Sender<Option<Map<String, Value>>>>>,
    closed: AtomicBool,
    pub account: Mutex<Option<Value>>,
}

impl CodexClient {
    /// A client on `t` with its reader thread running (no handshake yet).
    pub fn new(t: Arc<dyn Transport>) -> Arc<CodexClient> {
        let client = Arc::new(CodexClient {
            t,
            next: AtomicU64::new(0),
            pending: Mutex::new(HashMap::new()),
            threads: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            account: Mutex::new(None),
        });
        let reader = client.clone();
        std::thread::Builder::new()
            .name("skynet-codex".into())
            .spawn(move || reader.read_loop())
            .expect("spawn the Codex reader");
        client
    }

    /// `initialize`, `initialized` and `account/read`.
    pub fn start(&self) -> Result<(), String> {
        self.request(
            "initialize",
            json!({
                "clientInfo": {"name": "skynet", "title": "SkyNet", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi": true},
            }),
            Duration::from_secs(30),
        )?;
        self.t.send(&json!({"method": "initialized"}))?;
        let acct = self.request("account/read", json!({}), Duration::from_secs(30))?;
        *self.account.lock().unwrap_or_else(|e| e.into_inner()) = acct.get("account").cloned();
        Ok(())
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn signed_in(&self) -> bool {
        truthy(self.account.lock().unwrap_or_else(|e| e.into_inner()).as_ref())
    }

    pub fn stderr_tail(&self) -> String {
        self.t.stderr_tail()
    }

    fn gone(&self) -> String {
        let tail = self.t.stderr_tail();
        if tail.is_empty() { "the Codex CLI stopped".into() } else { format!("the Codex CLI stopped: {tail}") }
    }

    fn read_loop(&self) {
        while let Some(msg) = self.t.recv() {
            if msg.contains_key("method") {
                let tid = field(msg.get("params"), "threadId").and_then(Value::as_str).filter(|t| !t.is_empty());
                let q = tid.and_then(|t| self.threads.lock().unwrap_or_else(|e| e.into_inner()).get(t).cloned());
                match q {
                    Some(q) => {
                        let _ = q.send(Some(msg));
                    }
                    // A server request for no thread we run: refuse it.
                    None if msg.contains_key("id") => {
                        self.reply(&msg, None, Some(json!({"code": -32601, "message": NOT_SUPPORTED})));
                    }
                    None => {}
                }
            } else if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                let waiter = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                if let Some(w) = waiter {
                    let _ = w.send(Ok(msg));
                }
            }
        }
        self.closed.store(true, Ordering::SeqCst);
        let gone = self.gone();
        for (_, w) in self.pending.lock().unwrap_or_else(|e| e.into_inner()).drain() {
            let _ = w.send(Err(gone.clone()));
        }
        for q in self.threads.lock().unwrap_or_else(|e| e.into_inner()).values() {
            let _ = q.send(None);
        }
    }

    /// Send a request and wait for its answer: the `result`, or an error.
    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if self.closed() {
            return Err("the Codex CLI is not running".into());
        }
        let rid = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(rid, tx);
        if self.closed() {
            // The reader ended between the check and the registration.
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&rid);
            return Err(self.gone());
        }
        if let Err(e) = self.t.send(&json!({"method": method, "id": rid, "params": params})) {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&rid);
            return Err(e);
        }
        let msg = match crate::cancel::recv(&rx, timeout, &crate::cancel::current()) {
            Ok(Some(r)) => r?,
            Ok(None) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&rid);
                return Err(crate::cancel::STOPPED.into());
            }
            Err(_) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&rid);
                return Err(format!("the Codex CLI did not answer {method} in {:.0} s", timeout.as_secs_f64()));
            }
        };
        if let Some(err) = msg.get("error") {
            let message = text_or(field(Some(err), "message"), "error");
            return Err(format!("Codex {method} failed: {}", shown(&message)));
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Answer a request from Codex with a result or an error.
    pub fn reply(&self, request: &Map<String, Value>, result: Option<Value>, error: Option<Value>) {
        let mut body = json!({"id": request.get("id").cloned().unwrap_or(Value::Null)});
        match error {
            Some(e) => body["error"] = e,
            None => body["result"] = result.unwrap_or(Value::Null),
        }
        let _ = self.t.send(&body);
    }

    pub fn subscribe(&self, thread_id: &str) -> Receiver<Option<Map<String, Value>>> {
        let (tx, rx) = mpsc::channel();
        if self.closed() {
            let _ = tx.send(None);
        }
        self.threads.lock().unwrap_or_else(|e| e.into_inner()).insert(thread_id.into(), tx);
        rx
    }

    pub fn unsubscribe(&self, thread_id: &str) {
        self.threads.lock().unwrap_or_else(|e| e.into_inner()).remove(thread_id);
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.t.close();
    }
}

/// One app-server per command line. Held while one starts, so two planners
/// never start two.
fn clients() -> &'static Mutex<HashMap<Vec<String>, Arc<CodexClient>>> {
    static CLIENTS: OnceLock<Mutex<HashMap<Vec<String>, Arc<CodexClient>>>> = OnceLock::new();
    CLIENTS.get_or_init(Default::default)
}

/// A lock for a job: another one may hold it while Codex starts, which takes
/// seconds, and a stop or the job's deadline ends the wait for it.
fn lock_in_time<T>(lock: &Mutex<T>) -> Result<MutexGuard<'_, T>, String> {
    loop {
        match lock.try_lock() {
            Ok(all) => return Ok(all),
            Err(TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
            Err(TryLockError::WouldBlock) if crate::cancel::is_set(&crate::cancel::current()) => {
                return Err(crate::cancel::STOPPED.into());
            }
            Err(TryLockError::WouldBlock) if crate::cancel::over() => return Err("the Codex CLI did not start in time".into()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// The running app-server for `argv`, started (and checked: handshake, no MCP
/// server on) when there is none, or none that anyone is signed in to.
pub fn shared_client(argv: &[String], cwd: Option<&Path>, factory: Option<&TransportFactory>) -> Result<Arc<CodexClient>, String> {
    let mut all = lock_in_time(clients())?;
    if let Some(c) = all.get(argv).filter(|c| !c.closed()) {
        if c.signed_in() {
            return Ok(c.clone());
        }
        // `codex login` may have run since: only a new one would know. No
        // turn runs on this one, so it goes, and nobody waits for that.
        let old = c.clone();
        std::thread::spawn(move || old.close());
        all.remove(argv);
    }
    let transport: Arc<dyn Transport> = match factory {
        Some(f) => f(argv, cwd)?,
        None => Arc::new(ProcessTransport::start(argv, cwd, None)?),
    };
    let client = CodexClient::new(transport);
    if let Err(e) = client.start().and_then(|_| verify_no_mcp(&client, &disabled_mcp_servers(argv))) {
        drop(all); // the next one need not wait until this one has gone
        client.close();
        return Err(e);
    }
    all.insert(argv.to_vec(), client.clone());
    Ok(client)
}

/// Stop the app-server for `argv`, if one runs.
pub fn close(argv: &[String]) {
    let c = clients().lock().unwrap_or_else(|e| e.into_inner()).remove(argv);
    if let Some(c) = c {
        c.close();
    }
}

/// Stop every app-server this process started (tests, shutdown).
pub fn close_all() {
    let all: Vec<Arc<CodexClient>> = clients().lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, c)| c).collect();
    for c in all {
        c.close();
    }
}

// ------------------------------------------------------------------------ provider

/// Tool arguments -> clean command lines (strings only, no blank lines, capped).
pub fn split_lines(raw: &Value) -> Vec<String> {
    let items = match raw {
        Value::Object(m) => m.get("lines").cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    let items = match items {
        Value::String(s) => vec![Value::String(s)],
        Value::Array(a) => a,
        _ => return vec![],
    };
    let mut out = vec![];
    for item in items.iter().take(MAX_LINES_PER_CALL) {
        let Some(item) = item.as_str() else { continue };
        for line in item.replace('\r', "\n").split('\n') {
            let line = skynet_pycompat::text::strip(line);
            if !line.is_empty() {
                out.push(take(line, MAX_LINE_CHARS));
            }
        }
    }
    out.truncate(MAX_LINES_PER_CALL);
    out
}

/// (instructions, turn input). Images go inline as data URLs, never to disk.
pub fn build_input(messages: &[Message], images: &[Image]) -> (String, Vec<Value>) {
    let system: Vec<&str> = messages
        .iter()
        .filter(|m| m.role == "system" && !m.content.is_empty())
        .map(|m| m.content.as_str())
        .collect();
    let convo: Vec<&Message> = messages.iter().filter(|m| m.role != "system" && !m.content.is_empty()).collect();
    let text = if convo.len() == 1 {
        convo[0].content.clone()
    } else {
        convo.iter().map(|m| format!("[{}]\n{}", m.role, m.content)).collect::<Vec<_>>().join("\n\n")
    };
    let mut items: Vec<Value> = images.iter().map(|f| json!({"type": "image", "url": f.data_url()})).collect();
    let text = if text.is_empty() { "Look at the screen and choose the next commands.".to_string() } else { text };
    items.push(json!({"type": "text", "text": text, "text_elements": []}));
    (format!("{TOOL_PREAMBLE}{}", system.join("\n\n")), items)
}

/// Plans with the user's ChatGPT plan through their own Codex CLI.
#[derive(Clone)]
pub struct ChatGPTProvider {
    pub model: String,
    name: String,
    pub codex_bin: Option<String>,
    /// Why the Codex that was found is not trusted (Windows).
    pub untrusted: Option<String>,
    pub workdir: Option<PathBuf>,
    pub effort: String,
    argv: Option<Vec<String>>,
    factory: Option<TransportFactory>,
    /// Set when the session this one works for closes.
    closed: Option<Arc<AtomicBool>>,
    pub turn_timeout: Duration,
    /// The last turn's token counts (`thread/tokenUsage/updated`).
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
}

/// How long a start that failed (nobody signed in, say) stands for the checks
/// that follow it: a start takes seconds, and each risky line has a check. A
/// task itself always tries.
const FAILED_FOR: Duration = Duration::from_secs(5);

/// One start of the app-server for calls with little time: they all wait for
/// the same one.
struct Start {
    /// The session it is for closed.
    closed: Arc<AtomicBool>,
    #[allow(clippy::type_complexity)]
    done: Mutex<Option<(Instant, Result<Arc<CodexClient>, String>)>>,
}

static STARTS: Mutex<BTreeMap<String, Arc<Start>>> = Mutex::new(BTreeMap::new());

impl Start {
    /// Whether another call may take this one for its own.
    fn counts(&self) -> bool {
        match &*self.done.lock().unwrap_or_else(|e| e.into_inner()) {
            None => !self.closed.load(Ordering::SeqCst),
            Some((at, Err(e))) => e != crate::cancel::STOPPED && at.elapsed() < FAILED_FOR,
            Some((_, Ok(_))) => false,
        }
    }
}

impl ChatGPTProvider {
    pub fn new(model: &str) -> ChatGPTProvider {
        let model = if model.is_empty() || model == "default" { "" } else { model };
        ChatGPTProvider {
            model: model.into(),
            name: format!("chatgpt:{}", if model.is_empty() { "default" } else { model }),
            codex_bin: None,
            untrusted: None,
            workdir: None,
            effort: "low".into(),
            argv: None,
            factory: None,
            closed: None,
            turn_timeout: Duration::from_secs(90),
            input_tokens: None,
            output_tokens: None,
        }
    }

    /// A provider for a known command line and transport (tests).
    pub fn with_transport(model: &str, argv: Vec<String>, factory: TransportFactory) -> ChatGPTProvider {
        let mut p = ChatGPTProvider::new(model);
        p.argv = Some(argv);
        p.factory = Some(factory);
        p
    }

    /// `create`: the Codex found for this config, `<data_dir>/chatgpt-workdir`.
    pub fn from_config(model: &str, cfg: &Config) -> ChatGPTProvider {
        let mut p = ChatGPTProvider::new(model);
        match locate_for(cfg) {
            Ok(c) => p.codex_bin = Some(c),
            Err(why) => p.untrusted = why,
        }
        let data_dir = expanduser(&cfg.data_dir, &crate::config::home());
        p.workdir = Some(Path::new(&data_dir).join("chatgpt-workdir"));
        p.effort = cfg.codex_effort.clone();
        p.closed = cfg.session_closed.clone();
        #[cfg(test)]
        if let Some((argv, factory)) = tests::STAND_INS.lock().unwrap().get(&cfg.codex_bin) {
            (p.argv, p.factory, p.workdir) = (Some(argv.clone()), Some(factory.clone()), None);
        }
        p
    }

    fn launch(&mut self) -> Result<Vec<String>, String> {
        if self.argv.is_none() {
            let Some(codex) = &self.codex_bin else {
                if let Some(why) = &self.untrusted {
                    return Err(untrusted_message(why));
                }
                return Err(ownership_issue().unwrap_or(INSTALL_HINT).into());
            };
            self.argv = Some(known_argv(codex, &codex_config(), &run, &running)?);
        }
        Ok(self.argv.clone().unwrap_or_default())
    }

    /// The running app-server. A caller with a `cancel::deadline` waits no
    /// longer than that, but the start goes on without it (`Start`): ended
    /// with each such call, it would never be done for the next one.
    fn client(&mut self) -> Result<Arc<CodexClient>, String> {
        if crate::cancel::left().is_none() {
            return self.client_here();
        }
        let mut start = self.start()?;
        loop {
            let done = start.done.lock().unwrap_or_else(|e| e.into_inner()).clone();
            match done {
                // Another session's, which closed: this one still wants Codex.
                Some((_, Err(e))) if e == crate::cancel::STOPPED && !crate::cancel::is_set(&self.closed) => {
                    start = self.start()?;
                }
                Some((_, r)) => return r,
                None => {}
            }
            if crate::cancel::is_set(&crate::cancel::current()) {
                return Err(crate::cancel::STOPPED.into());
            }
            if crate::cancel::over() {
                return Err("the Codex CLI did not start in time".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The start that is on its way, or failed a moment ago; else a new one.
    /// It ends when the session it is for closes.
    fn start(&self) -> Result<Arc<Start>, String> {
        let mut all = STARTS.lock().unwrap_or_else(|e| e.into_inner());
        let of = self.which();
        if let Some(s) = all.get(&of).filter(|s| s.counts()) {
            return Ok(s.clone());
        }
        let start = Arc::new(Start { closed: self.closed.clone().unwrap_or_default(), done: Mutex::new(None) });
        let (mut me, mine) = (self.clone(), start.clone());
        std::thread::Builder::new()
            .name("skynet-codex-start".into())
            .spawn(move || {
                let _until = crate::cancel::scope(mine.closed.clone());
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match crate::cancel::over() {
                    true => Err(crate::cancel::STOPPED.into()),
                    false => me.client_here(),
                }))
                .unwrap_or_else(|_| Err("the Codex CLI could not be started".into()))
                // Whatever the end of the session made of it.
                .map_err(|e| if mine.closed.load(Ordering::SeqCst) { crate::cancel::STOPPED.into() } else { e });
                *mine.done.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), r));
            })
            .map_err(|e| e.to_string())?;
        all.insert(of, start.clone());
        Ok(start)
    }

    /// The Codex this provider starts.
    fn which(&self) -> String {
        self.codex_bin.clone().unwrap_or_else(|| format!("{:?}", self.argv))
    }

    fn client_here(&mut self) -> Result<Arc<CodexClient>, String> {
        let which = self.which();
        let argv = self.launch()?;
        if let Some(dir) = &self.workdir {
            make_private_dir(dir);
        }
        let client = shared_client(&argv, self.workdir.as_deref(), self.factory.as_ref())?;
        if !client.signed_in() {
            return Err(format!("the Codex CLI is not signed in. {SIGN_IN_HINT}"));
        }
        // It works now, whatever a check found a moment ago.
        let mut all = STARTS.lock().unwrap_or_else(|e| e.into_inner());
        if all.get(&which).is_some_and(|s| s.done.lock().unwrap_or_else(|e| e.into_inner()).is_some()) {
            all.remove(&which);
        }
        drop(all);
        Ok(client)
    }

    /// Start the shared app-server now (no thread, no turn, nothing about the
    /// screen), so the first request does not wait for it.
    pub fn warm(&mut self) -> Result<(), String> {
        self.client().map(|_| ())
    }

    fn thread_params(&self, instructions: &str) -> Value {
        let mut p = json!({
            "baseInstructions": instructions,
            "sandbox": "read-only",
            "approvalPolicy": "never",
            "ephemeral": true,
            "dynamicTools": [tool_spec()],
            "config": {"web_search": "disabled"},
            "serviceName": "skynet",
        });
        if let Some(d) = &self.workdir {
            p["cwd"] = json!(d.to_string_lossy());
        }
        if !self.model.is_empty() {
            p["model"] = json!(self.model);
        }
        p
    }
}

/// Start the shared app-server for a session that has just opened, on a thread
/// of its own, when the person chose it to plan with or to decide with
/// (`structured:chatgpt:`): the first task then need not wait seconds for it.
/// Nothing is asked of a model. Ends when the session closes. A failure is for
/// the first task to report, which meets it again.
pub fn warm_up(cfg: &Config) {
    let decider = match crate::config::split_spec(&cfg.decider) {
        (kind, spec) if kind == "structured" => spec,
        _ => String::new(),
    };
    let chosen = [&cfg.provider, &decider].map(|spec| crate::config::split_spec(spec));
    let Some((_, model)) = chosen.into_iter().find(|(vendor, _)| vendor == "chatgpt" || vendor == "codex") else {
        return;
    };
    let cfg = cfg.clone();
    let _ = std::thread::Builder::new().name("skynet-codex-warm".into()).spawn(move || {
        let _job = cfg.session_closed.clone().map(crate::cancel::scope);
        let _ = ChatGPTProvider::from_config(&model, &cfg).warm();
    });
}

/// `mkdir(mode=0o700, parents=True, exist_ok=True)`.
fn make_private_dir(dir: &Path) {
    if dir.is_dir() {
        return;
    }
    if let Some(p) = dir.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    let _ = b.create(dir);
}

impl Provider for ChatGPTProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&mut self, req: &Request) -> Result<Stream<'_>, CallError> {
        self.input_tokens = None;
        self.output_tokens = None;
        let client = {
            // A check with a limit does not start Codex for itself (`Start`).
            let _limit = req.timeout.map(crate::cancel::deadline);
            self.client().map_err(|e| redact(&e, &[]))?
        };
        let (instructions, items) = build_input(&req.messages, &req.images);
        let started = client
            .request("thread/start", self.thread_params(&instructions), Duration::from_secs(60))
            .map_err(|e| redact(&e, &[]))?;
        let thread_id = text_or(field(field(Some(&started), "thread"), "id"), "");
        if thread_id.is_empty() {
            return Err("Codex thread/start returned no thread id".into());
        }
        let queue = client.subscribe(&thread_id);
        let mut s = CodexStream {
            client,
            thread_id,
            turn_id: String::new(),
            queue,
            deadline: Instant::now(),
            timeout: self.turn_timeout,
            finished: false,
            cleaned: false,
            done: false,
            sent_lines: 0,
            text: vec![],
            calls_seen: HashSet::new(),
            attempt: 0,
            attempt_len: 0,
            out: VecDeque::new(),
            input_tokens: &mut self.input_tokens,
            output_tokens: &mut self.output_tokens,
        };
        let mut turn_params = json!({"threadId": s.thread_id, "input": items});
        if !self.effort.is_empty() {
            turn_params["effort"] = json!(self.effort);
        }
        let turn = s.client.request("turn/start", turn_params, Duration::from_secs(60));
        let turn = match turn {
            Ok(t) => t,
            Err(e) => {
                s.cleanup();
                return Err(redact(&e, &[]).into());
            }
        };
        s.turn_id = text_or(field(field(Some(&turn), "turn"), "id"), "");
        s.deadline = Instant::now() + s.timeout;
        Ok(Box::new(s))
    }
}

/// One Codex turn as text deltas.
struct CodexStream<'a> {
    client: Arc<CodexClient>,
    thread_id: String,
    turn_id: String,
    queue: Receiver<Option<Map<String, Value>>>,
    deadline: Instant,
    timeout: Duration,
    finished: bool,
    cleaned: bool,
    done: bool,
    sent_lines: usize,
    text: Vec<String>,
    // Each tool call runs once: Codex can deliver a call again (the same
    // callId), also after a retry (an `error` with willRetry), which
    // continues the reply rather than writing it again. The lines go out as
    // Deltas at their offset in the reply, so the brain passes on only what
    // did not already run (stream_guard.rs).
    calls_seen: HashSet<String>,
    attempt: u32,
    attempt_len: usize,
    out: VecDeque<Delta>,
    input_tokens: &'a mut Option<i64>,
    output_tokens: &'a mut Option<i64>,
}

impl CodexStream<'_> {
    /// Stop listening; a turn that did not complete (stopped, an error) is
    /// interrupted, fire and forget, so a stop is never held up.
    fn cleanup(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        self.client.unsubscribe(&self.thread_id);
        if !self.turn_id.is_empty() && !self.finished && !self.client.closed() {
            let client = self.client.clone();
            let params = json!({"threadId": self.thread_id, "turnId": self.turn_id});
            let _ = std::thread::Builder::new().name("skynet-codex-interrupt".into()).spawn(move || {
                let _ = client.request("turn/interrupt", params, Duration::from_secs(5));
            });
        }
    }

    fn fail(&mut self, msg: String) -> Option<Result<Delta, CallError>> {
        self.done = true;
        self.cleanup();
        Some(Err(redact(&msg, &[]).into()))
    }

    fn deny(&self, msg: &Map<String, Value>) {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
        if V2_APPROVALS.contains(&method) {
            self.client.reply(msg, Some(json!({"decision": "cancel"})), None);
        } else if V1_APPROVALS.contains(&method) {
            self.client.reply(msg, Some(json!({"decision": "abort"})), None);
        } else {
            self.client.reply(msg, None, Some(json!({"code": -32601, "message": NOT_SUPPORTED})));
        }
    }
}

impl Iterator for CodexStream<'_> {
    type Item = Result<Delta, CallError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(d) = self.out.pop_front() {
                return Some(Ok(d));
            }
            if self.done {
                return None;
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            let msg = match crate::cancel::recv(&self.queue, left, &crate::cancel::current()) {
                Ok(Some(Some(m))) => m,
                Ok(None) => return self.fail(crate::cancel::STOPPED.into()),
                Ok(Some(None)) | Err(RecvTimeoutError::Disconnected) => {
                    let tail = self.client.stderr_tail();
                    let tail = if tail.is_empty() { String::new() } else { format!(": {tail}") };
                    return self.fail(format!("the Codex CLI stopped mid-turn{tail}"));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return self
                        .fail(format!("the Codex turn took longer than {:.0} s", self.timeout.as_secs_f64()));
                }
            };
            let method = msg.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
            let empty = Value::Object(Map::new());
            let params = msg.get("params").filter(|p| truthy(Some(p))).unwrap_or(&empty);
            if msg.contains_key("id") {
                // A request from Codex.
                if method == "item/tool/call"
                    && params.get("tool").and_then(Value::as_str) == Some(TOOL_NAME)
                    && !truthy(params.get("namespace"))
                {
                    let call = text_or(params.get("callId"), "");
                    let mut lines = split_lines(params.get("arguments").unwrap_or(&Value::Null));
                    let repeat = !call.is_empty() && self.calls_seen.contains(&call);
                    self.calls_seen.insert(call);
                    if repeat {
                        lines.clear(); // already queued: answer again, run nothing
                    }
                    let text = format!(
                        "SkyNet received {} line(s). Each one goes through its safety gate; you will see the result \
                         in the next screenshot. End your turn now.",
                        lines.len()
                    );
                    self.client.reply(
                        &msg,
                        Some(json!({"success": true, "contentItems": [{"type": "inputText", "text": text}]})),
                        None,
                    );
                    for line in lines {
                        self.sent_lines += 1;
                        let n = line.chars().count();
                        self.out.push_back(Delta::at(format!("{line}\n"), self.attempt_len, self.attempt));
                        self.attempt_len += n + 1;
                    }
                    continue;
                }
                self.deny(&msg);
                let what = if method.is_empty() { "a tool".to_string() } else { method };
                return self.fail(format!("Codex asked for {what}, which SkyNet does not allow; the step was stopped"));
            }
            match method.as_str() {
                "item/started" => {
                    let item = params.get("item");
                    let kind = field(item, "type");
                    let tool = field(item, "tool").and_then(Value::as_str);
                    let kind_name = kind.and_then(Value::as_str);
                    let allowed = kind_name.is_some_and(|k| ALLOWED_ITEMS.contains(&k));
                    if !allowed || (kind_name == Some("dynamicToolCall") && tool != Some(TOOL_NAME)) {
                        let shown = match kind {
                            None | Some(Value::Null) => "None".to_string(),
                            Some(Value::String(s)) => s.clone(),
                            Some(other) => other.to_string(),
                        };
                        return self
                            .fail(format!("Codex started a {shown} step, which SkyNet does not allow; the step was stopped"));
                    }
                }
                "item/agentMessage/delta" => self.text.push(text_or(params.get("delta"), "")),
                "thread/tokenUsage/updated" => {
                    let last = field(params.get("tokenUsage"), "last");
                    if let Some(n) = field(last, "inputTokens").and_then(Value::as_i64) {
                        *self.input_tokens = Some(n);
                    }
                    if let Some(n) = field(last, "outputTokens").and_then(Value::as_i64) {
                        *self.output_tokens = Some(n);
                    }
                }
                "error" if !truthy(params.get("willRetry")) => {
                    let message = text_or(field(params.get("error"), "message"), "unknown");
                    return self.fail(format!("Codex error: {}", shown(&message)));
                }
                // Codex retries the request but continues the reply: a tool
                // call it finished was saved before it ran, so the retry does
                // not write those lines again. Only the failed attempt's chat
                // text is dropped; the lines already sent keep their place.
                "error" => self.text.clear(),
                "turn/completed" => {
                    self.finished = true;
                    let t = params.get("turn");
                    if field(t, "status").and_then(Value::as_str) == Some("failed") {
                        let message = text_or(field(field(t, "error"), "message"), "unknown");
                        return self.fail(format!("Codex turn failed: {}", shown(&message)));
                    }
                    self.done = true;
                    self.cleanup();
                    let joined = self.text.concat();
                    let said = skynet_pycompat::text::strip(&joined);
                    if self.sent_lines == 0 && !said.is_empty() {
                        // The model wrote its lines as chat text: the parser
                        // and the gate decide what they are.
                        self.out.push_back(Delta::plain(format!("{said}\n")));
                    }
                }
                _ => {}
            }
        }
    }
}

impl Drop for CodexStream<'_> {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::session::Session;

    /// What `from_config` takes instead of a real Codex, by `codex_bin`.
    pub(super) static STAND_INS: Mutex<std::collections::BTreeMap<String, (Vec<String>, TransportFactory)>> =
        Mutex::new(std::collections::BTreeMap::new());

    /// An app-server in memory that takes `slow` to answer `initialize`.
    struct Slow {
        slow: Duration,
        asked: Arc<Mutex<Vec<String>>>,
        closed: Arc<AtomicUsize>,
        signed_out: Arc<AtomicBool>,
        tx: Mutex<Sender<Option<Value>>>,
        rx: Mutex<Receiver<Option<Value>>>,
    }

    impl Transport for Slow {
        fn send(&self, msg: &Value) -> Result<(), String> {
            let method = msg["method"].as_str().unwrap_or_default().to_string();
            let result = match method.as_str() {
                "account/read" if self.signed_out.load(Ordering::SeqCst) => json!({"account": null}),
                "account/read" => json!({"account": {"type": "chatgpt"}}),
                "mcpServerStatus/list" => json!({"data": [], "nextCursor": null}),
                _ => json!({}),
            };
            let wait = if method == "initialize" { self.slow } else { Duration::ZERO };
            self.asked.lock().unwrap().push(method);
            let (tx, id) = (self.tx.lock().unwrap().clone(), msg["id"].clone());
            std::thread::spawn(move || {
                std::thread::sleep(wait);
                let _ = tx.send(Some(json!({"id": id, "result": result})));
            });
            Ok(())
        }

        fn recv(&self) -> Option<Map<String, Value>> {
            match self.rx.lock().unwrap().recv() {
                Ok(Some(Value::Object(m))) => Some(m),
                _ => None,
            }
        }

        fn close(&self) {
            self.closed.fetch_add(1, Ordering::SeqCst);
            let _ = self.tx.lock().unwrap().send(None);
        }
    }

    struct Stub {
        cfg: Config,
        argv: Vec<String>,
        starts: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
        asked: Arc<Mutex<Vec<String>>>,
        signed_out: Arc<AtomicBool>,
    }

    impl Stub {
        fn new(provider: &str, slow: Duration) -> Stub {
            Stub::with(provider, slow, false)
        }

        fn with(provider: &str, slow: Duration, signed_out: bool) -> Stub {
            let name = format!("stand-in-{}", crate::ids::hex128());
            let argv = vec!["codex".to_string(), name.clone()];
            let signed_out = Arc::new(AtomicBool::new(signed_out));
            let (starts, closed, asked) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::default());
            let s = Stub {
                cfg: Config { provider: provider.into(), codex_bin: name.clone(), ..Default::default() },
                argv: argv.clone(),
                starts: starts.clone(),
                closed: closed.clone(),
                asked: Arc::clone(&asked),
                signed_out: signed_out.clone(),
            };
            let factory: TransportFactory = Arc::new(move |_: &[String], _: Option<&Path>| {
                starts.fetch_add(1, Ordering::SeqCst);
                let (tx, rx) = mpsc::channel();
                let (asked, closed, signed_out) = (asked.clone(), closed.clone(), signed_out.clone());
                Ok(Arc::new(Slow { slow, asked, closed, signed_out, tx: Mutex::new(tx), rx: Mutex::new(rx) }) as Arc<dyn Transport>)
            });
            STAND_INS.lock().unwrap().insert(name, (argv, factory));
            s
        }

        fn starts(&self) -> usize {
            self.starts.load(Ordering::SeqCst)
        }

        /// A session as an app opens it, and how long that took.
        fn session(&self) -> (Arc<Session>, Duration) {
            let session = Session::new(self.cfg.clone(), Default::default(), mpsc::channel().0);
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(self.starts(), 0, "nothing before the session is opened");
            let t0 = Instant::now();
            session.create(json!({"client": "t/0", "modes": ["dry-run"], "mode": "dry-run"})).unwrap();
            (session, t0.elapsed())
        }
    }

    impl Drop for Stub {
        fn drop(&mut self) {
            close(&self.argv);
        }
    }

    fn soon(what: &str, is: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !is() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_command_line_is_found_once_for_a_codex_and_its_config() {
        let dir = std::env::temp_dir().join(format!("skynet-codex-known-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        let (codex, config) = (dir.join("codex"), dir.join("config.toml"));
        let runs = AtomicUsize::new(0);
        let run = |argv: &[String]| {
            runs.fetch_add(1, Ordering::SeqCst);
            let features: String = REQUIRED_DISABLED.iter().map(|f| format!("{f} stable true\n")).collect();
            let stdout = if argv.iter().any(|a| a == "features") { features } else { "[]".into() };
            Some(Output { code: 0, stdout, stderr: String::new() })
        };
        let up = AtomicBool::new(true);
        let find = || {
            known_argv(&codex.to_string_lossy(), &config, &run, &|_| up.load(Ordering::SeqCst)).unwrap();
            runs.swap(0, Ordering::SeqCst)
        };
        assert!(find() > 0 && find() > 0, "a Codex that cannot be looked at is asked each time");
        std::fs::write(&codex, "one").unwrap();
        assert!(find() > 0);
        assert_eq!((find(), find()), (0, 0));
        std::fs::write(&config, "[mcp_servers.x]").unwrap();
        assert!(find() > 0, "a config that came");
        assert_eq!(find(), 0);
        std::fs::write(&config, "[mcp_servers.other]").unwrap();
        assert!(find() > 0, "a config that changed");
        std::fs::write(&codex, "another").unwrap();
        assert!(find() > 0, "another Codex");
        assert_eq!(find(), 0);
        up.store(false, Ordering::SeqCst);
        assert!(find() > 0, "a new app-server never starts with an old command line");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// These hold the one lock there is while an app-server starts.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    #[test]
    fn a_session_that_opens_starts_codex_and_the_first_task_finds_it_running() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        for provider in ["chatgpt:", "codex:some-model"] {
            let stub = Stub::new(provider, Duration::from_secs(4));
            let (session, took) = stub.session();
            assert!(took < Duration::from_secs(3), "the session does not wait for it: {took:?}");
            let running = || clients().try_lock().is_ok_and(|all| all.contains_key(&stub.argv));
            soon("Codex was not started", running);
            assert!(!stub.asked.lock().unwrap().iter().any(|m| m.contains("thread") || m.contains("turn")), "nothing is asked of it");
            ChatGPTProvider::from_config("", &stub.cfg).client().unwrap();
            session.close();
            assert_eq!((stub.starts(), stub.closed.load(Ordering::SeqCst)), (1, 0), "kept for the next session");
        }
        // Chosen for the quick questions only.
        let mut stub = Stub::new("fake:demo", Duration::ZERO);
        stub.cfg.decider = "structured:chatgpt:".into();
        let (session, _) = stub.session();
        soon("Codex was not started", || stub.starts() == 1);
        session.close();
        // Nothing for a person who chose another provider.
        for provider in ["fake:demo", "ollama:chatgpt", "openai:codex"] {
            let stub = Stub::new(provider, Duration::ZERO);
            let (session, _) = stub.session();
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(stub.starts(), 0, "{provider}");
            session.close();
        }
    }

    /// A safety check has little time: it gives up on a start that takes
    /// longer, and the start goes on for the next one.
    #[test]
    fn a_check_out_of_time_leaves_the_start_to_the_next_one() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let stub = Stub::new("fake:demo", Duration::from_secs(4));
        let check = |ms| {
            let _d = crate::cancel::deadline(Duration::from_millis(ms));
            ChatGPTProvider::from_config("", &stub.cfg).client().map(|_| ())
        };
        let t0 = Instant::now();
        assert_eq!(check(100), Err("the Codex CLI did not start in time".into()));
        assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
        soon("the start did not go on", || running(&stub.argv));
        assert_eq!(check(20_000), Ok(()));
        assert_eq!((stub.starts(), stub.closed.load(Ordering::SeqCst)), (1, 0));
    }

    #[test]
    fn a_start_nobody_waits_for_any_more_ends_and_holds_nobody_up() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let stub = Stub::new("chatgpt:", Duration::from_secs(60));
        let (session, _) = stub.session();
        soon("Codex was not started", || stub.starts() == 1);
        // A task that waits for it is stopped.
        let stop = Arc::new(AtomicBool::new(false));
        let (cfg, flag) = (stub.cfg.clone(), stop.clone());
        let task = std::thread::spawn(move || {
            let _job = crate::cancel::scope(flag);
            ChatGPTProvider::from_config("", &cfg).client().err()
        });
        std::thread::sleep(Duration::from_millis(100));
        let t0 = Instant::now();
        stop.store(true, Ordering::SeqCst);
        assert_eq!(task.join().unwrap().as_deref(), Some(crate::cancel::STOPPED));
        // The session closes: so does what was started for it.
        session.close();
        soon("Codex was not stopped", || stub.closed.load(Ordering::SeqCst) == 1);
        assert!(lock_in_time(clients()).is_ok());
        assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
        assert_eq!(stub.starts(), 1);
    }

    /// Each risky line has a check, and each finds that nobody is signed in:
    /// one start tells them all, and the session's end ends it.
    #[test]
    fn many_checks_share_one_start_which_ends_with_the_session() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let check = |cfg: &Config, ms| {
            let _d = crate::cancel::deadline(Duration::from_millis(ms));
            ChatGPTProvider::from_config("", cfg).client().map(|_| ())
        };
        let stub = Stub::with("fake:demo", Duration::from_millis(300), true);
        for _ in 0..3 {
            let _ = check(&stub.cfg, 20);
        }
        for _ in 0..10 {
            assert!(check(&stub.cfg, 20_000).unwrap_err().contains("not signed in"));
        }
        assert_eq!(stub.starts(), 1);
        // A check that only says how long it may take is one too.
        let mut p = ChatGPTProvider::from_config("", &stub.cfg);
        let mut req = Request { messages: vec![], images: vec![], max_tokens: 9, timeout: Some(Duration::from_secs(20)) };
        assert!(p.stream(&req).err().unwrap().text.contains("not signed in"));
        assert_eq!(stub.starts(), 1);
        // A task looks for itself.
        req.timeout = None;
        assert!(p.stream(&req).is_err());
        assert_eq!(stub.starts(), 2);
        // Once it found somebody signed in, the checks know as well.
        stub.signed_out.store(false, Ordering::SeqCst);
        assert!(ChatGPTProvider::from_config("", &stub.cfg).client().is_ok());
        assert_eq!((check(&stub.cfg, 20_000), stub.starts()), (Ok(()), 3));

        let stub = Stub::with("fake:demo", Duration::from_secs(60), true);
        let (session, _) = stub.session();
        for _ in 0..5 {
            assert_eq!(check(&session.cfg, 50), Err("the Codex CLI did not start in time".into()));
        }
        soon("no start", || stub.starts() == 1);
        session.close();
        soon("the start goes on", || stub.closed.load(Ordering::SeqCst) == 1);
        assert_eq!(check(&session.cfg, 20_000), Err(crate::cancel::STOPPED.into()));
        assert_eq!(stub.starts(), 1);

        // A check of another session that waited for the same start gets one
        // of its own.
        let stub = Stub::new("fake:demo", Duration::from_secs(2));
        let ((first, _), (second, _)) = (stub.session(), stub.session());
        let _ = check(&first.cfg, 20);
        let cfg = second.cfg.clone();
        let waits = std::thread::spawn(move || {
            let _d = crate::cancel::deadline(Duration::from_secs(30));
            ChatGPTProvider::from_config("", &cfg).client().map(|_| ())
        });
        soon("no start", || stub.starts() == 1);
        std::thread::sleep(Duration::from_millis(200));
        first.close();
        assert_eq!((waits.join().unwrap(), stub.starts()), (Ok(()), 2));
    }

    #[test]
    fn a_key_at_the_cut_of_a_message_is_not_left_half() {
        let message = format!("{} sk-abcdefghijklmnopqrstuvwxyz", "x".repeat(190));
        assert!(!shown(&message).contains("sk-a"), "{}", shown(&message));
        assert_eq!(shown(&"y".repeat(300)).len(), 200);
        let written = format!("sk-{}{}", "a1".repeat(20), " y".repeat(190));
        assert!(!tail(&written).contains("a1"), "{}", tail(&written));
    }
}
