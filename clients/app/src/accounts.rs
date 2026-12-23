//! Agent CLIs signed in on this PC ("Signed in on this PC"), for the model
//! step. Runs each CLI's own status command, all at once, each with its own
//! deadline: `codex login status`, `claude auth status`, `agy login --status`.
//! Same rules as the Python brain's `skynet/accounts.py` and the Mac app's
//! `AgentAccounts.swift`:
//!
//! - The CLI is found in the usual per-user install folders, then absolute
//!   PATH folders (never empty, relative or current-folder entries). Only a
//!   native `.exe` that passes the brain's Windows trust rule
//!   ([`crate::cli_trust`]) is started, never a `.cmd`, `.bat` or `.ps1`; an
//!   npm shim is read and mapped to the `.exe` it starts. When the check
//!   fails the CLI counts as missing (no card). It runs with a trimmed
//!   environment (no API keys), the home folder as working folder, no
//!   console window and no input.
//! - SkyNet never reads, copies or opens another tool's credential files or
//!   tokens; the CLI keeps its own state. The output is reduced to a category
//!   and dropped (it can hold an email address or a masked key).
//!
//! Only a ChatGPT sign-in can be used as a model (`chatgpt:`). Anthropic's
//! terms do not let other apps route requests through a Claude Free, Pro, Max
//! or Ultra plan, so a signed-in Claude Code leads to an Anthropic API key
//! instead. There is no Antigravity route yet: a Gemini key is the nearest.
//!
//! Running is behind [`Runner`], so the tests use a fake one.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use crate::cli_trust;

/// Per status command.
pub const TIMEOUT: Duration = Duration::from_secs(5);
/// Past the deadline, how long [`detect`] still waits for a slow probe.
pub const GRACE: Duration = Duration::from_secs(3);
/// Bytes of output read, at most.
pub const LIMIT: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cli {
    Codex,
    Claude,
    Antigravity,
}

/// What a signed-in CLI leads to in SkyNet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The ChatGPT plan through the Codex CLI: provider `chatgpt:`, no key.
    ChatGpt,
    /// An API key for this provider (its label on the model step).
    Key(&'static str),
}

/// A status command's answer, reduced to a category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    SignedIn,
    /// Codex signed in with an API key, not a ChatGPT plan.
    ApiKeyOnly,
    SignedOut,
    Unknown,
    TimedOut,
    Missing,
}

impl Cli {
    pub const ALL: [Cli; 3] = [Cli::Codex, Cli::Claude, Cli::Antigravity];

    /// The executable's name (a trusted `.exe` is run on Windows; an npm
    /// `.cmd` / `.ps1` shim is only read to find it).
    pub fn binary(self) -> &'static str {
        match self {
            Cli::Codex => "codex",
            Cli::Claude => "claude",
            Cli::Antigravity => "agy",
        }
    }

    /// The CLI's own sign-in check. Never a login, never an interactive prompt.
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Cli::Codex => &["login", "status"],
            Cli::Claude => &["auth", "status"],
            Cli::Antigravity => &["login", "--status"],
        }
    }

    /// What the account is called on its card.
    pub fn account(self) -> &'static str {
        match self {
            Cli::Codex => "ChatGPT",
            Cli::Claude => "Claude",
            Cli::Antigravity => "Antigravity",
        }
    }

    pub fn route(self) -> Route {
        match self {
            Cli::Codex => Route::ChatGpt,
            Cli::Claude => Route::Key("Anthropic"),
            Cli::Antigravity => Route::Key("Gemini"),
        }
    }

    /// The card's line under the account's name.
    pub fn card_line(self) -> &'static str {
        match self {
            Cli::Codex => "Your ChatGPT plan through the Codex CLI. No API key.",
            Cli::Claude => "Anthropic lets only its own apps use a Claude plan. Add an Anthropic API key instead.",
            Cli::Antigravity => "SkyNet cannot use Antigravity yet. A Gemini API key works today.",
        }
    }

    /// The card's button.
    pub fn button(self) -> &'static str {
        match self {
            Cli::Codex => "Use ChatGPT",
            Cli::Claude => "Add Anthropic key",
            Cli::Antigravity => "Add Gemini key",
        }
    }

    /// Status output to a category. The text itself is never kept.
    pub fn classify(self, code: i32, text: &str) -> Account {
        match self {
            Cli::Codex => {
                let t = text.to_lowercase();
                if code != 0 || t.contains("not logged in") {
                    Account::SignedOut
                } else if t.contains("chatgpt") {
                    Account::SignedIn
                } else if t.contains("api key") {
                    Account::ApiKeyOnly
                } else {
                    Account::Unknown
                }
            }
            Cli::Claude => {
                if code != 0 {
                    return Account::SignedOut;
                }
                // The JSON object in the output; anything else is unknown.
                let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else { return Account::Unknown };
                if end < start {
                    return Account::Unknown;
                }
                match serde_json::from_str::<serde_json::Value>(&text[start..=end]) {
                    Ok(v) => match v.get("loggedIn") {
                        Some(serde_json::Value::Bool(true)) => Account::SignedIn,
                        Some(serde_json::Value::Bool(false)) => Account::SignedOut,
                        _ => Account::Unknown,
                    },
                    Err(_) => Account::Unknown,
                }
            }
            Cli::Antigravity => {
                if code == 0 {
                    Account::SignedIn
                } else {
                    Account::SignedOut
                }
            }
        }
    }
}

/// Finds and runs the CLIs. [`System`] for real, a fake in tests.
pub trait Runner: Send + Sync {
    /// The CLI's absolute path, or None. Looks only; never installs.
    fn find(&self, binary: &str) -> Option<PathBuf>;
    /// (exit code, output) or None when it could not start or ran past `timeout`.
    fn run(&self, exe: &Path, args: &[&str], timeout: Duration) -> Option<(i32, String)>;
}

/// One CLI's category.
pub fn check(r: &dyn Runner, cli: Cli, timeout: Duration) -> Account {
    let Some(exe) = r.find(cli.binary()) else { return Account::Missing };
    match r.run(&exe, cli.args(), timeout) {
        Some((code, text)) => cli.classify(code, &text),
        None => Account::TimedOut,
    }
}

/// Every CLI at once, each with its own `timeout`; returns when all answered
/// or `grace` past the deadline (what has not answered by then timed out).
pub fn detect(r: Arc<dyn Runner>, timeout: Duration, grace: Duration) -> Vec<(Cli, Account)> {
    let (tx, rx) = channel();
    for cli in Cli::ALL {
        let (r, tx) = (r.clone(), tx.clone());
        let _ = std::thread::Builder::new()
            .name(format!("skynet-account-{}", cli.binary()))
            .spawn(move || {
                let _ = tx.send((cli, check(r.as_ref(), cli, timeout)));
            });
    }
    drop(tx);
    let end = Instant::now() + timeout + grace;
    let mut found: Vec<(Cli, Account)> = Cli::ALL.iter().map(|c| (*c, Account::TimedOut)).collect();
    let mut left = Cli::ALL.len();
    while left > 0 {
        match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok((cli, a)) => {
                if let Some(slot) = found.iter_mut().find(|(c, _)| *c == cli) {
                    slot.1 = a;
                }
                left -= 1;
            }
            Err(_) => break,
        }
    }
    found
}

/// The signed-in CLIs, in a fixed order.
pub fn signed_in(found: &[(Cli, Account)]) -> Vec<Cli> {
    Cli::ALL.into_iter().filter(|c| found.iter().any(|(f, a)| f == c && *a == Account::SignedIn)).collect()
}

// ------------------------------------------------------------------ the real runner

/// Environment the CLIs get: what they need to start and reach the network,
/// never API keys or anything else. Compared without case (Windows names).
const ENV_KEEP: &[&str] = &[
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "SYSTEMDRIVE",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "HOME",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "TEMP",
    "TMP",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "LANG",
    "TERM",
    // Where a CLI keeps its own settings; never a key.
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
];

/// The real runner: this user's environment and home folder.
pub struct System {
    pub env: Vec<(String, String)>,
    pub home: PathBuf,
    pub cwd: Option<PathBuf>,
}

impl System {
    pub fn new() -> System {
        let env: Vec<(String, String)> = std::env::vars().collect();
        let get = |k: &str| env.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
        let home = get("USERPROFILE").or_else(|| get("HOME")).map(PathBuf::from).unwrap_or_default();
        System { cwd: std::env::current_dir().ok(), env, home }
    }

    fn var(&self, k: &str) -> Option<&str> {
        self.env.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
    }

    /// Where these CLIs usually live, searched before PATH so an earlier PATH
    /// folder cannot shadow a normal install.
    pub fn candidate_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.home.join(".local").join("bin")];
        if let Some(a) = self.var("APPDATA") {
            dirs.push(Path::new(a).join("npm"));
        }
        if let Some(l) = self.var("LOCALAPPDATA") {
            dirs.push(Path::new(l).join("pnpm"));
            dirs.push(Path::new(l).join("Microsoft").join("WinGet").join("Links"));
        }
        for d in [".bun", ".volta", ".cargo"] {
            dirs.push(self.home.join(d).join("bin"));
        }
        dirs.into_iter().filter(|d| d.is_absolute()).collect()
    }

    /// PATH folders that may be searched: absolute only, never empty,
    /// relative or the current folder.
    pub fn path_dirs(&self) -> Vec<PathBuf> {
        let cwd = self.cwd.as_ref().and_then(|c| c.canonicalize().ok());
        std::env::split_paths(self.var("PATH").unwrap_or(""))
            .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
            .filter(|p| cwd.is_none() || p.canonicalize().ok() != cwd)
            .collect()
    }

    /// The CLI's trusted native `.exe` (the brain's rule, [`cli_trust`]):
    /// in each folder, the usual install folders then [`System::path_dirs`],
    /// the file PATH would run (`.exe`, then an npm `.cmd` / `.ps1` shim,
    /// read and never run); never a `.bat`. Err(why the first one found was
    /// refused), Err(None) when there was none.
    pub fn locate(&self, binary: &str) -> Result<PathBuf, Option<String>> {
        let folders: Vec<PathBuf> = self.candidate_dirs().into_iter().chain(self.path_dirs()).collect();
        cli_trust::locate(&folders, binary)
    }

    /// The trimmed environment for a CLI found at `exe`.
    pub fn child_env(&self, exe: &Path) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .env
            .iter()
            .filter(|(k, _)| {
                let up = k.to_ascii_uppercase();
                ENV_KEEP.contains(&up.as_str()) || up.starts_with("LC_")
            })
            .cloned()
            .collect();
        // Its own folder first, then the PATH folders that may be searched.
        let mut path: Vec<PathBuf> = exe.parent().map(Path::to_path_buf).into_iter().collect();
        for d in self.path_dirs() {
            if !path.contains(&d) {
                path.push(d);
            }
        }
        if let Ok(p) = std::env::join_paths(path) {
            out.push(("PATH".into(), p.to_string_lossy().into_owned()));
        }
        out
    }
}

impl Default for System {
    fn default() -> Self {
        System::new()
    }
}

impl Runner for System {
    /// Only a native `.exe` that passes [`cli_trust`]; an npm shim is read
    /// and mapped to the `.exe` it starts. Nothing found or trusted: None.
    fn find(&self, binary: &str) -> Option<PathBuf> {
        self.locate(binary).ok()
    }

    fn run(&self, exe: &Path, args: &[&str], timeout: Duration) -> Option<(i32, String)> {
        // Never a script (a `.cmd` or `.bat` would start through cmd.exe):
        // only an absolute native `.exe`, as `find` returns.
        if cfg!(windows) && !(exe.is_absolute() && exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))) {
            return None;
        }
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .env_clear()
            .envs(self.child_env(exe))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.home.is_dir() {
            cmd.current_dir(&self.home);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().ok()?;
        // Both streams, each read on its own thread: a child the CLI left
        // behind may hold a pipe open, and is not waited for.
        let (tx, rx) = channel::<(u8, Vec<u8>)>();
        for (i, pipe) in [
            child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
            child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .enumerate()
        {
            let Some(pipe) = pipe else { continue };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut buf = vec![];
                let _ = pipe.take(LIMIT as u64).read_to_end(&mut buf);
                let _ = tx.send((i as u8, buf));
            });
        }
        drop(tx);
        let end = Instant::now() + timeout;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code().unwrap_or(-1),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(25)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        let mut parts: [Vec<u8>; 2] = [vec![], vec![]];
        while let Ok((i, buf)) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            parts[i as usize & 1] = buf;
        }
        let mut out = parts.concat();
        out.truncate(LIMIT);
        Some((code, String::from_utf8_lossy(&out).into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::*;

    /// A fake runner: per binary, what its status command answers (None: it
    /// hangs past the deadline), and an optional delay. Records what ran.
    #[derive(Default)]
    struct Fake {
        answers: BTreeMap<&'static str, Option<(i32, &'static str)>>,
        delay: BTreeMap<&'static str, Duration>,
        ran: Mutex<Vec<String>>,
        /// When each probe started and ended (parallel or in turn).
        spans: Mutex<Vec<(Instant, Instant)>>,
    }

    impl Fake {
        fn with(mut self, bin: &'static str, answer: Option<(i32, &'static str)>) -> Self {
            self.answers.insert(bin, answer);
            self
        }
    }

    impl Runner for Fake {
        fn find(&self, binary: &str) -> Option<PathBuf> {
            self.answers.contains_key(binary).then(|| PathBuf::from(format!(r"C:\fake\{binary}.exe")))
        }
        fn run(&self, exe: &Path, args: &[&str], timeout: Duration) -> Option<(i32, String)> {
            let bin = exe.file_stem()?.to_str()?.to_string();
            self.ran.lock().unwrap().push(format!("{bin} {}", args.join(" ")));
            let began = Instant::now();
            if let Some(d) = self.delay.get(bin.as_str()) {
                std::thread::sleep(*d);
            }
            let answer = match self.answers.get(bin.as_str())? {
                Some((c, t)) => Some((*c, t.to_string())),
                None => {
                    std::thread::sleep(timeout);
                    None
                }
            };
            self.spans.lock().unwrap().push((began, Instant::now()));
            answer
        }
    }

    /// For probes that answer at once: `detect` returns when all have, so a
    /// long limit costs nothing and a busy machine does not run into it.
    fn run(f: Fake) -> (Vec<(Cli, Account)>, Vec<String>) {
        let f = Arc::new(f);
        let found = detect(f.clone(), Duration::from_secs(10), Duration::from_secs(10));
        let mut ran = f.ran.lock().unwrap().clone();
        ran.sort();
        (found, ran)
    }

    #[test]
    fn signed_in_signed_out_and_missing() {
        let (found, ran) = run(Fake::default()
            .with("codex", Some((0, "Logged in using ChatGPT")))
            .with("claude", Some((0, "{\"loggedIn\": false}"))));
        assert_eq!(
            found,
            [(Cli::Codex, Account::SignedIn), (Cli::Claude, Account::SignedOut), (Cli::Antigravity, Account::Missing)]
        );
        assert_eq!(ran, ["claude auth status", "codex login status"], "only status commands, never a login");
        assert_eq!(signed_in(&found), [Cli::Codex]);
    }

    #[test]
    fn every_status_command() {
        let (found, ran) = run(Fake::default()
            .with("codex", Some((0, "Logged in using an API key - sk-***")))
            .with("claude", Some((0, "note\n{\"loggedIn\": true, \"subscriptionType\": \"max\"}")))
            .with("agy", Some((0, ""))));
        assert_eq!(
            found,
            [(Cli::Codex, Account::ApiKeyOnly), (Cli::Claude, Account::SignedIn), (Cli::Antigravity, Account::SignedIn)]
        );
        assert_eq!(ran, ["agy login --status", "claude auth status", "codex login status"]);
        assert_eq!(signed_in(&found), [Cli::Claude, Cli::Antigravity]);
    }

    #[test]
    fn a_hanging_cli_times_out_without_holding_up_the_others() {
        let mut f = Fake::default().with("codex", None).with("claude", None).with("agy", Some((0, "")));
        // Long enough for the others to start meanwhile on a busy machine.
        f.delay.insert("agy", Duration::from_millis(500));
        let f = Arc::new(f);
        // A wide timeout: a busy machine must not time out the answering one.
        let found = detect(f.clone(), Duration::from_millis(1500), Duration::from_millis(2000));
        assert_eq!(
            found,
            [(Cli::Codex, Account::TimedOut), (Cli::Claude, Account::TimedOut), (Cli::Antigravity, Account::SignedIn)]
        );
        // In parallel, not in turn: all three had started before any ended
        // (by overlap, not wall time, so a busy machine cannot fail it).
        let spans = f.spans.lock().unwrap().clone();
        assert_eq!(spans.len(), 3);
        let last_start = spans.iter().map(|s| s.0).max().unwrap();
        let first_end = spans.iter().map(|s| s.1).min().unwrap();
        assert!(last_start < first_end, "probes ran in turn: {spans:?}");
    }

    #[test]
    fn a_probe_past_the_grace_counts_as_timed_out() {
        let mut f = Fake::default().with("agy", Some((0, "")));
        f.delay.insert("agy", Duration::from_secs(3));
        let start = Instant::now();
        let found = detect(Arc::new(f), Duration::from_millis(200), Duration::from_millis(500));
        assert_eq!(found[2], (Cli::Antigravity, Account::TimedOut));
        assert!(start.elapsed() < Duration::from_secs(2), "detect never waits on a stuck probe");
    }

    #[test]
    fn classify_keeps_a_category_only() {
        assert_eq!(Cli::Claude.classify(0, "{\"loggedIn\": true}"), Account::SignedIn);
        assert_eq!(Cli::Claude.classify(0, "not json"), Account::Unknown);
        assert_eq!(Cli::Claude.classify(0, "} {"), Account::Unknown);
        assert_eq!(Cli::Claude.classify(0, "{\"loggedIn\": \"yes\"}"), Account::Unknown);
        assert_eq!(Cli::Claude.classify(0, "[1] {nope}"), Account::Unknown);
        assert_eq!(Cli::Claude.classify(1, "{\"loggedIn\": true}"), Account::SignedOut);
        assert_eq!(Cli::Codex.classify(1, "Not logged in"), Account::SignedOut);
        assert_eq!(Cli::Codex.classify(0, "Not logged in"), Account::SignedOut);
        assert_eq!(Cli::Codex.classify(0, "something else"), Account::Unknown);
        assert_eq!(Cli::Antigravity.classify(2, ""), Account::SignedOut);
    }

    #[test]
    fn routes_follow_the_rules() {
        assert_eq!(Cli::Codex.route(), Route::ChatGpt);
        assert_eq!(Cli::Claude.route(), Route::Key("Anthropic"), "a Claude plan is never used as a model");
        assert_eq!(Cli::Antigravity.route(), Route::Key("Gemini"));
    }

    fn system(env: &[(&str, &str)], home: &Path) -> System {
        System {
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            home: home.to_path_buf(),
            cwd: None,
        }
    }

    #[test]
    fn the_child_gets_no_keys() {
        let home = std::env::temp_dir();
        let path = std::env::join_paths([home.join("bin"), PathBuf::from("relative")]).unwrap();
        let path = path.to_string_lossy().into_owned();
        let s = system(
            &[
                ("OPENAI_API_KEY", "sk-test"),
                ("Anthropic_Api_Key", "sk-ant-test"),
                ("SKYNET_PROVIDER", "openai:x"),
                ("SystemRoot", r"C:\Windows"),
                ("CODEX_HOME", r"C:\codex"),
                ("LC_ALL", "C"),
                ("Path", &path),
            ],
            &home,
        );
        let env = s.child_env(&home.join("tools").join("codex.exe"));
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["SystemRoot", "CODEX_HOME", "LC_ALL", "PATH"]);
        let p = &env.last().unwrap().1;
        assert!(!env.iter().any(|(_, v)| v.contains("sk-")));
        assert!(p.contains("tools") && p.contains("bin") && !p.contains("relative"), "{p}");
    }

    #[test]
    fn only_absolute_path_folders_are_searched() {
        let home = std::env::temp_dir().join(format!("skynet-app-accounts-{}", std::process::id()));
        let bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // A native program only (checked, never run): a `.cmd` that is not an
        // npm shim of a native program is never found.
        std::fs::write(bin.join("agy.cmd"), "").unwrap();
        assert_eq!(system(&[], &home).find("agy"), None, "a script is never taken");
        let name = if cfg!(windows) { "agy.exe" } else { "agy" };
        std::fs::write(bin.join(name), "").unwrap();
        let path = std::env::join_paths([PathBuf::from(""), PathBuf::from("."), PathBuf::from("bin")]).unwrap();
        let s = system(&[("PATH", &path.to_string_lossy())], &home);
        assert!(s.path_dirs().is_empty(), "empty, relative and current-folder entries are skipped");
        // Only Windows can check who may change the file; elsewhere nothing is trusted.
        let real = cli_trust::plain_path(&std::fs::canonicalize(bin.join(name)).unwrap()).ok();
        let want = if cfg!(windows) { real } else { None };
        assert_eq!(s.find("agy"), want);
        assert_eq!(s.find("codex"), None);
        let elsewhere = system(&[("PATH", &path.to_string_lossy())], &home.join("nobody"));
        assert_eq!(elsewhere.find("agy"), None);
        let _ = std::fs::remove_dir_all(&home);
    }
}
