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
use std::sync::mpsc;
use std::time::Duration;

/// How to start the brain.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BrainConfig {
    pub exe: PathBuf,
    /// Settings and keys, the brain's only copy of the keys.
    pub env: Vec<(String, String)>,
    pub log: PathBuf,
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
}

impl Supervisor {
    pub fn new(spawner: Box<dyn Spawner>) -> Supervisor {
        Supervisor { spawner, current: None, restarts: 0 }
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
        Ok(port)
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
        self._stdin.take(); // the brain exits when its stdin closes
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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

impl Spawner for ProcessSpawner {
    fn spawn(&self, cfg: &BrainConfig) -> Result<Box<dyn Running>, String> {
        let log = open_log(&cfg.log)?;
        let mut cmd = Command::new(&cfg.exe);
        cmd.args(["--port", "0", "--print-port"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log));
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashes up
        }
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
    use std::sync::{Arc, Mutex};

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
    fn the_port_line() {
        // Generous waits: the reader thread can start late on a busy machine.
        assert_eq!(read_port(&b"PORT 51234\n"[..], Duration::from_secs(10)).unwrap(), 51234);
        assert!(read_port(&b"oops\n"[..], Duration::from_secs(10)).is_err());
    }
}
