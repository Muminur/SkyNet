//! Runs the brain (`skynet-brain`) for the app: started with the user's
//! settings and keys in its environment only, on a free loopback port it
//! prints, its stderr appended to `%LOCALAPPDATA%\SkyNet\Logs\brain.log`.
//! On Windows it runs in a Job Object that kills it when the app goes, and
//! it also exits when its stdin (held by the app) closes. A change of keys
//! or model restarts it.

use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

/// How to start the brain.
#[derive(Clone, PartialEq, Eq)]
pub struct BrainConfig {
    pub exe: PathBuf,
    /// Settings and keys, the brain's only copy of the keys.
    pub env: Vec<(String, String)>,
    pub log: PathBuf,
    /// The app's owner token (`owner_token`), given to the brain as
    /// SKYNET_OWNER_TOKEN and sent back in session.create: the brain then
    /// lets this app open Drive sessions. Never in the fingerprint (it is
    /// the same for the whole app run) nor in debug output.
    pub owner: Option<String>,
}

impl Hash for BrainConfig {
    /// What the brain reads at start, the owner token aside.
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.exe.hash(h);
        self.env.hash(h);
        self.log.hash(h);
    }
}

/// The variable the brain reads the owner's token from.
pub const OWNER_TOKEN_ENV: &str = "SKYNET_OWNER_TOKEN";

/// This app run's owner token: 64 hex characters from the system's random
/// generator, made once. "" when no random bytes could be had (the app then
/// is not the owner, and Drive stays closed).
pub fn owner_token() -> &'static str {
    static TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TOKEN.get_or_init(|| {
        let mut bytes = [0u8; 32];
        if !random(&mut bytes) {
            return String::new();
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// `buf` filled from the system's random generator. False when it failed.
#[cfg(windows)]
fn random(buf: &mut [u8]) -> bool {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    // SAFETY: no algorithm handle with the system-preferred flag; `buf` is
    // a valid, writable buffer for its whole length.
    unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_ok()
}

#[cfg(not(windows))]
fn random(buf: &mut [u8]) -> bool {
    use std::io::Read;
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(buf)).is_ok()
}

impl std::fmt::Debug for BrainConfig {
    /// Names only: values may be keys.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("BrainConfig").field("exe", &self.exe).field("env", &names).finish()
    }
}

impl BrainConfig {
    /// Changes when anything the brain reads at start changes (in memory only).
    pub fn fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}

/// The brain's file name. The installer puts it next to `skynet.exe`
/// (`installer/skynet.wxs`).
pub const BRAIN_NAME: &str = if cfg!(windows) { "skynet-brain.exe" } else { "skynet-brain" };

/// The brain next to this program (`skynet-brain.exe`), or SKYNET_BRAIN.
pub fn brain_exe() -> PathBuf {
    brain_exe_from(std::env::var_os("SKYNET_BRAIN"), std::env::current_exe().ok())
}

/// `brain_exe` with the override and this program's path given; an empty
/// override counts as unset.
pub fn brain_exe_from(over: Option<std::ffi::OsString>, exe: Option<PathBuf>) -> PathBuf {
    if let Some(p) = over.filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    exe.and_then(|e| e.parent().map(|d| d.join(BRAIN_NAME))).unwrap_or_else(|| PathBuf::from(BRAIN_NAME))
}

pub trait Running: Send {
    fn port(&self) -> u16;
    fn alive(&mut self) -> bool;
    fn stop(&mut self);
}

pub trait Spawner: Send {
    fn spawn(&self, cfg: &BrainConfig) -> Result<Box<dyn Running>, String>;
}

/// Keeps one brain running for the current config.
pub struct Supervisor {
    spawner: Box<dyn Spawner>,
    current: Option<(u64, Box<dyn Running>)>,
    pub restarts: u32,
    /// The running brain's death was already reported by `crashed`.
    reported: bool,
}

impl Supervisor {
    pub fn new(spawner: Box<dyn Spawner>) -> Supervisor {
        Supervisor { spawner, current: None, restarts: 0, reported: false }
    }

    /// The brain's port for `cfg`: the running one when nothing changed and
    /// it is alive, else a fresh one (the old one is stopped first).
    pub fn ensure(&mut self, cfg: &BrainConfig) -> Result<u16, String> {
        let fp = cfg.fingerprint();
        if let Some((have, run)) = self.current.as_mut()
            && *have == fp
            && run.alive()
        {
            return Ok(run.port());
        }
        if let Some((_, mut old)) = self.current.take() {
            old.stop();
            self.restarts += 1;
        }
        let run = self.spawner.spawn(cfg)?;
        let port = run.port();
        self.current = Some((fp, run));
        self.reported = false;
        Ok(port)
    }

    /// A brain is up now.
    pub fn running(&mut self) -> bool {
        self.current.as_mut().is_some_and(|(_, run)| run.alive())
    }

    /// True once when the brain this supervisor started has exited by
    /// itself (one it stopped never counts). The next `ensure` starts it again.
    pub fn crashed(&mut self) -> bool {
        let dead = self.current.as_mut().is_some_and(|(_, run)| !run.alive());
        if dead && !self.reported {
            self.reported = true;
            return true;
        }
        false
    }

    /// The brain at `url` does not answer: when it is the one this supervisor
    /// started (its child, at its port), it is stopped, and killed if it does
    /// not go; the next `ensure` starts another. Any other brain, and one
    /// started since, is left alone. Whether it was stopped.
    pub fn hung(&mut self, url: &str) -> bool {
        let mine = self.current.as_ref().is_some_and(|(_, run)| {
            skynet_client_core::transport::loopback_addr(url).is_ok_and(|a| a.port() == run.port())
        });
        if mine {
            self.stop();
            self.restarts += 1;
        }
        mine
    }

    pub fn stop(&mut self) {
        if let Some((_, mut run)) = self.current.take() {
            run.stop();
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The supervisor, unless a brain is being started right now (which holds it
/// for up to 20 s). A panic under the lock leaves it usable.
pub fn free(sup: &Mutex<Supervisor>) -> Option<std::sync::MutexGuard<'_, Supervisor>> {
    match sup.try_lock() {
        Ok(s) => Some(s),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// What the session told, before it tries to connect again: a brain that does
/// not answer is stopped (`Supervisor::hung`), so that try gets a new one.
/// None: another event. Otherwise whether it was stopped.
pub fn heard(sup: &Mutex<Supervisor>, e: &crate::session::Event) -> Option<bool> {
    let crate::session::Event::BrainSilent(url) = e else { return None };
    Some(sup.lock().unwrap_or_else(|e| e.into_inner()).hung(url))
}

/// How long to wait before starting a brain that died by itself again: at
/// once the first time, then 2, 4, 8 … up to 30 s while it keeps dying within
/// a minute of the last death.
#[derive(Default)]
pub struct Watchdog {
    deaths: u32,
    last: Option<std::time::Instant>,
}

impl Watchdog {
    pub const CALM: Duration = Duration::from_secs(60);
    pub const MAX: Duration = Duration::from_secs(30);

    /// A death seen at `now`: the wait before the restart.
    pub fn died(&mut self, now: std::time::Instant) -> Duration {
        let again = self.last.is_some_and(|t| now.duration_since(t) < Self::CALM);
        self.deaths = if again { self.deaths + 1 } else { 0 };
        self.last = Some(now);
        if self.deaths == 0 { Duration::ZERO } else { Duration::from_secs(1u64 << self.deaths.min(5)).min(Self::MAX) }
    }
}

/// What the watchdog does once its wait is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Again {
    /// A start is in progress: look again.
    Wait,
    /// Nothing to do: it is up again (the session was first), or nothing may
    /// run (`agreed`: the disclosure is accepted).
    Leave,
    Start,
}

/// `running`: a brain is up; None while the supervisor is starting one.
pub fn again(agreed: bool, running: Option<bool>) -> Again {
    match running {
        _ if !agreed => Again::Leave,
        None => Again::Wait,
        Some(true) => Again::Leave,
        Some(false) => Again::Start,
    }
}

/// Start the real brain process.
pub struct ProcessSpawner;

struct Proc {
    child: Child,
    _stdin: Option<ChildStdin>,
    port: u16,
    #[cfg(windows)]
    _job: Option<job::Job>,
}

impl Running for Proc {
    fn port(&self) -> u16 {
        self.port
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn stop(&mut self) {
        // The brain exits when its stdin closes, removing its control file
        // first; it is killed only when it has not gone within the grace.
        stop_child(&mut self.child, self._stdin.take(), STOP_GRACE);
    }
}

/// How long a brain gets to exit by itself once its stdin closes.
const STOP_GRACE: Duration = Duration::from_secs(2);

/// Close `stdin`, wait up to `grace` for `child` to exit, then kill it.
/// The exit status, when there is one.
pub fn stop_child(child: &mut Child, stdin: Option<ChildStdin>, grace: Duration) -> Option<std::process::ExitStatus> {
    drop(stdin);
    let end = std::time::Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if std::time::Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => break,
        }
    }
    let _ = child.kill();
    child.wait().ok()
}

impl Drop for Proc {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Append to the log, starting over past 5 MB.
fn open_log(path: &Path) -> Result<std::fs::File, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > 5 << 20) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("cannot open the log {}: {e}", path.display()))
}

/// Read `PORT <n>` from the brain's first stdout line, within `wait`.
pub fn read_port(stdout: impl std::io::Read + Send + 'static, wait: Duration) -> Result<u16, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let r = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = tx.send(r);
    });
    let line = rx
        .recv_timeout(wait)
        .map_err(|_| "the brain did not start in time".to_string())?
        .map_err(|e| format!("the brain did not start: {e}"))?;
    line.trim()
        .strip_prefix("PORT ")
        .and_then(|p| p.parse().ok())
        .ok_or_else(|| "the brain did not start (see the log)".to_string())
}

/// Set to `1` in the brain this app starts: the brain marks its control
/// file as the app's, so `skynet-brain mcp` finds it without SKYNET_PORT.
pub const APP_BRAIN_ENV: &str = "SKYNET_APP_BRAIN";

/// The brain's command line and environment (stdio is the caller's).
pub fn brain_command(cfg: &BrainConfig) -> Command {
    let mut cmd = Command::new(&cfg.exe);
    cmd.args(["--port", "0", "--print-port"]);
    crate::providers::forget_inherited(&mut cmd);
    for (k, v) in &cfg.env {
        cmd.env(k, v);
    }
    cmd.env(APP_BRAIN_ENV, "1");
    // The app's own token, or none: a token inherited from whoever started
    // the app never makes it the owner.
    match cfg.owner.as_deref().filter(|t| !t.is_empty()) {
        Some(t) => cmd.env(OWNER_TOKEN_ENV, t),
        None => cmd.env_remove(OWNER_TOKEN_ENV),
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashes up
    }
    cmd
}

impl Spawner for ProcessSpawner {
    fn spawn(&self, cfg: &BrainConfig) -> Result<Box<dyn Running>, String> {
        let log = open_log(&cfg.log)?;
        let mut cmd = brain_command(cfg);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::from(log));
        let mut child = cmd.spawn().map_err(|e| format!("cannot start {}: {e}", cfg.exe.display()))?;
        #[cfg(windows)]
        let job = job::Job::kill_on_close().and_then(|j| j.assign(&child).map(|_| j)).ok();
        let stdout = child.stdout.take().ok_or("no brain output")?;
        let stdin = child.stdin.take();
        let port = match read_port(stdout, Duration::from_secs(20)) {
            Ok(p) => p,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        Ok(Box::new(Proc {
            child,
            _stdin: stdin,
            port,
            #[cfg(windows)]
            _job: job,
        }))
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    /// A Job Object that kills its processes when its last handle closes
    /// (the app exits, even by a crash).
    pub struct Job(HANDLE);

    // SAFETY: a job handle may be used and closed from any thread.
    unsafe impl Send for Job {}

    impl Job {
        pub fn kill_on_close() -> Result<Job, String> {
            // SAFETY: a new unnamed job; the handle is owned by Job.
            let h = unsafe { CreateJobObjectW(None, None) }.map_err(|e| e.to_string())?;
            let job = Job(h);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `info` is the structure this information class takes.
            unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            }
            .map_err(|e| e.to_string())?;
            Ok(job)
        }

        pub fn assign(&self, child: &std::process::Child) -> Result<(), String> {
            let process = HANDLE(child.as_raw_handle());
            // SAFETY: both handles are valid for the call.
            unsafe { AssignProcessToJobObject(self.0, process) }.map_err(|e| e.to_string())
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: owned handle, closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    struct FakeRun {
        port: u16,
        alive: Arc<Mutex<bool>>,
        log: Log,
    }

    impl Running for FakeRun {
        fn port(&self) -> u16 {
            self.port
        }
        fn alive(&mut self) -> bool {
            *self.alive.lock().unwrap()
        }
        fn stop(&mut self) {
            self.log.0.lock().unwrap().push(format!("stop {}", self.port));
        }
    }

    struct FakeSpawner {
        next: Mutex<u16>,
        alive: Arc<Mutex<bool>>,
        log: Log,
    }

    impl Spawner for FakeSpawner {
        fn spawn(&self, cfg: &BrainConfig) -> Result<Box<dyn Running>, String> {
            let mut n = self.next.lock().unwrap();
            *n += 1;
            let names: Vec<&str> = cfg.env.iter().map(|(k, _)| k.as_str()).collect();
            self.log.0.lock().unwrap().push(format!("spawn {} {}", *n, names.join(",")));
            *self.alive.lock().unwrap() = true;
            Ok(Box::new(FakeRun { port: *n, alive: self.alive.clone(), log: self.log.clone() }))
        }
    }

    fn cfg(env: &[(&str, &str)]) -> BrainConfig {
        BrainConfig {
            exe: "skynet-brain".into(),
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            log: "brain.log".into(),
            owner: None,
        }
    }

    #[test]
    fn a_crash_is_reported_once_and_a_stop_never() {
        let alive = Arc::new(Mutex::new(false));
        let spawner = FakeSpawner { next: Mutex::new(9000), alive: alive.clone(), log: Log::default() };
        let mut s = Supervisor::new(Box::new(spawner));
        assert!(!s.crashed(), "no brain yet");
        let a = cfg(&[("SKYNET_PROVIDER", "fake:demo")]);
        s.ensure(&a).unwrap();
        assert!(!s.crashed());
        *alive.lock().unwrap() = false;
        assert!(s.crashed());
        assert!(!s.crashed(), "said once");
        assert_eq!(s.ensure(&a).unwrap(), 9002);
        assert!(!s.crashed(), "started again");
        assert!(s.running());
        *alive.lock().unwrap() = false;
        assert!(s.crashed(), "a second death is news again");
        s.stop();
        assert!(!s.crashed(), "a brain it stopped is no crash");
    }

    /// A brain that hangs is alive, so `ensure` alone would go on handing out
    /// its port for ever.
    #[test]
    fn a_hung_brain_is_replaced_and_only_the_apps_own() {
        let log = Log::default();
        let alive = Arc::new(Mutex::new(false));
        let mut s = Supervisor::new(Box::new(FakeSpawner { next: Mutex::new(9000), alive, log: log.clone() }));
        let a = cfg(&[("SKYNET_PROVIDER", "fake:demo")]);
        let url = |port: u16| format!("ws://127.0.0.1:{port}/v1/session");
        assert!(!s.hung(&url(9001)), "none was started");
        assert_eq!(s.ensure(&a).unwrap(), 9001);
        assert!(!s.hung(&url(8765)) && !s.hung("ws://10.0.0.2:9001/v1/session"), "somebody else's");
        assert_eq!(s.ensure(&a).unwrap(), 9001, "left alone");
        assert!(s.hung(&url(9001)));
        assert!(!s.running() && !s.crashed(), "no crash to tell as well");
        assert_eq!(s.ensure(&a).unwrap(), 9002);
        assert!(!s.hung(&url(9001)), "told late: the new one stays");
        assert!(s.running());
        assert_eq!(*log.0.lock().unwrap(), ["spawn 9001 SKYNET_PROVIDER", "stop 9001", "spawn 9002 SKYNET_PROVIDER"]);
    }

    #[test]
    fn only_a_silent_brain_is_stopped_for_what_the_session_tells() {
        use crate::session::Event;
        let log = Log::default();
        let alive = Arc::new(Mutex::new(false));
        let s = Mutex::new(Supervisor::new(Box::new(FakeSpawner { next: Mutex::new(9000), alive, log: log.clone() })));
        s.lock().unwrap().ensure(&cfg(&[("SKYNET_PROVIDER", "fake:demo")])).unwrap();
        assert_eq!(heard(&s, &Event::Disconnected("lost".into())), None);
        assert_eq!(heard(&s, &Event::BrainSilent("ws://127.0.0.1:8765/v1/session".into())), Some(false));
        assert!(s.lock().unwrap().running());
        assert_eq!(heard(&s, &Event::BrainSilent("ws://127.0.0.1:9001/v1/session".into())), Some(true));
        assert!(!s.lock().unwrap().running());
    }

    /// A panic while the brain was started: the watchdog goes on all the same.
    #[test]
    fn a_panic_under_the_lock_does_not_switch_the_watchdog_off() {
        let alive = Arc::new(Mutex::new(false));
        let s = Arc::new(Mutex::new(Supervisor::new(Box::new(FakeSpawner { next: Mutex::new(9000), alive, log: Log::default() }))));
        let s2 = s.clone();
        let failed = std::thread::spawn(move || {
            let _held = s2.lock().unwrap();
            assert!(free(&s2).is_none(), "a start in progress");
            panic!("a panic this test asked for");
        });
        assert!(failed.join().is_err() && s.is_poisoned());
        assert!(free(&s).is_some_and(|mut s| !s.running()));
    }

    #[test]
    fn the_watchdog_backs_off_while_the_brain_keeps_dying() {
        let mut w = Watchdog::default();
        let t = std::time::Instant::now();
        let s = Duration::from_secs;
        assert_eq!(w.died(t), Duration::ZERO, "the first death: at once");
        assert_eq!(w.died(t + s(5)), s(2));
        assert_eq!(w.died(t + s(10)), s(4));
        assert_eq!(w.died(t + s(20)), s(8));
        assert_eq!(w.died(t + s(30)), s(16));
        assert_eq!(w.died(t + s(40)), s(30), "capped");
        assert_eq!(w.died(t + s(50)), s(30));
        assert_eq!(w.died(t + s(200)), Duration::ZERO, "up a while: at once again");
    }

    #[test]
    fn the_watchdog_starts_nothing_twice_and_nothing_unagreed() {
        assert_eq!(again(true, Some(false)), Again::Start);
        assert_eq!(again(true, Some(true)), Again::Leave, "the session was first");
        assert_eq!(again(true, None), Again::Wait, "the session is starting it");
        for running in [None, Some(true), Some(false)] {
            assert_eq!(again(false, running), Again::Leave, "nothing before the disclosure");
        }
    }

    #[test]
    fn restarts_only_on_a_change_or_a_crash() {
        let log = Log::default();
        let alive = Arc::new(Mutex::new(false));
        let mut s = Supervisor::new(Box::new(FakeSpawner { next: Mutex::new(9000), alive: alive.clone(), log: log.clone() }));
        let a = cfg(&[("SKYNET_PROVIDER", "fake:demo")]);
        assert_eq!(s.ensure(&a).unwrap(), 9001);
        assert_eq!(s.ensure(&a).unwrap(), 9001, "same settings: same brain");
        let b = cfg(&[("SKYNET_PROVIDER", "fake:demo"), ("OPENAI_API_KEY", "sk-1")]);
        assert_eq!(s.ensure(&b).unwrap(), 9002, "a new key restarts it");
        *alive.lock().unwrap() = false;
        assert_eq!(s.ensure(&b).unwrap(), 9003, "a dead brain is started again");
        drop(s);
        assert_eq!(
            *log.0.lock().unwrap(),
            ["spawn 9001 SKYNET_PROVIDER", "stop 9001", "spawn 9002 SKYNET_PROVIDER,OPENAI_API_KEY", "stop 9002",
             "spawn 9003 SKYNET_PROVIDER,OPENAI_API_KEY", "stop 9003"]
        );
        assert!(!format!("{b:?}").contains("sk-1"), "keys never in debug output");
    }

    #[test]
    fn the_brain_sits_next_to_the_app() {
        // Where the MSI puts both (installer/skynet.wxs).
        let dir = Path::new(r"C:\Users\u\AppData\Local\Programs\SkyNet");
        let app = || Some(dir.join("skynet.exe"));
        assert_eq!(brain_exe_from(None, app()), dir.join(BRAIN_NAME));
        assert_eq!(brain_exe_from(Some("".into()), app()), dir.join(BRAIN_NAME), "empty: unset");
        let own = r"D:\b\skynet-brain.exe";
        assert_eq!(brain_exe_from(Some(own.into()), app()), PathBuf::from(own), "SKYNET_BRAIN wins");
        assert_eq!(brain_exe_from(None, None), PathBuf::from(BRAIN_NAME));
    }

    #[test]
    fn the_brain_knows_it_is_the_apps() {
        // `skynet-brain mcp` prefers the brain whose control file says so.
        let c = brain_command(&cfg(&[("SKYNET_PROVIDER", "fake:demo")]));
        let envs: Vec<(String, Option<String>)> = c
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
            .collect();
        assert!(envs.contains(&(APP_BRAIN_ENV.to_string(), Some("1".to_string()))), "{envs:?}");
        assert!(envs.contains(&("SKYNET_PROVIDER".to_string(), Some("fake:demo".to_string()))));
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["--port", "0", "--print-port"]);
    }

    #[test]
    fn a_key_the_app_does_not_hold_is_not_inherited() {
        let c = brain_command(&cfg(&[("OPENAI_API_KEY", "sk-saved")]));
        let env = |name: &str| c.get_envs().find(|(k, _)| *k == name).map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
        assert_eq!(env("OPENAI_API_KEY"), Some(Some("sk-saved".into())), "a saved key goes to the brain");
        for name in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "ANTHROPIC_API_KEY", "CLAUDE_API_KEY", "DASHSCOPE_API_KEY"] {
            assert_eq!(env(name), Some(None), "{name} of this PC's environment is taken out");
        }
        assert_eq!(env("SKYNET_DEXTER_KEY"), None, "the app keeps no such key: only the environment has it");
    }

    /// The app is the brain's owner (Drive): one random token per app
    /// run, given to the brain it starts and nowhere else. The token never
    /// restarts a brain, nor shows in debug output; a token this app did not
    /// make (inherited from whoever started it) never reaches the brain.
    #[test]
    fn the_brain_gets_the_apps_owner_token() {
        let t = owner_token();
        assert_eq!(t.len(), 64, "{}", t.len());
        assert!(t.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(owner_token(), t, "one per app run");
        assert_ne!(t, "0".repeat(64));
        let envs = |c: &Command| -> Vec<(String, Option<String>)> {
            c.get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
                .collect()
        };
        let plain = cfg(&[("SKYNET_PROVIDER", "fake:demo")]);
        let owned = BrainConfig { owner: Some(t.to_string()), ..plain.clone() };
        assert!(envs(&brain_command(&owned)).contains(&(OWNER_TOKEN_ENV.to_string(), Some(t.to_string()))));
        assert!(
            envs(&brain_command(&plain)).contains(&(OWNER_TOKEN_ENV.to_string(), None)),
            "an inherited token is removed"
        );
        // A brain started by someone with a token in this app's environment.
        let mut inherited = cfg(&[("SKYNET_PROVIDER", "fake:demo"), (OWNER_TOKEN_ENV, "not-ours")]);
        inherited.owner = Some(t.to_string());
        let e = envs(&brain_command(&inherited));
        assert!(e.contains(&(OWNER_TOKEN_ENV.to_string(), Some(t.to_string()))) && !format!("{e:?}").contains("not-ours"), "{e:?}");
        assert_eq!(owned.fingerprint(), plain.fingerprint(), "the token never restarts the brain");
        assert_eq!(format!("{owned:?}"), format!("{plain:?}"));
        assert!(!format!("{owned:?}").contains(t));
    }

    #[cfg(windows)]
    #[test]
    fn stop_lets_the_brain_exit_on_its_own_first() {
        // `sort` exits 0 when its stdin closes, as the brain does (after it
        // removes its control file); a kill would end it with code 1.
        let mut child = Command::new("sort").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        let stdin = child.stdin.take();
        let t0 = std::time::Instant::now();
        let status = stop_child(&mut child, stdin, Duration::from_secs(10));
        assert_eq!(status.and_then(|s| s.code()), Some(0), "exited by itself, not killed");
        assert!(t0.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_port_line() {
        // Generous waits: the reader thread can start late on a busy machine.
        assert_eq!(read_port(&b"PORT 51234\n"[..], Duration::from_secs(10)).unwrap(), 51234);
        assert!(read_port(&b"oops\n"[..], Duration::from_secs(10)).is_err());
    }
}
