//! What the app keeps from a session: History (every task and the lines it
//! ran) and Memory (the user's own tasks, when Memory is on). The session's
//! events come in; the `memory.set` text to send goes out whenever memory
//! changes. Plain data, shared between the session thread and the windows.
//!
//! A thread of its own writes `history.json` (`autosave`), at most about
//! once a second while a task runs, so neither the session nor a window waits
//! for the disk. The end of a task is written at once, a learned password
//! before anything else happens, and closing (or a panic) writes the rest: a
//! crash or a power loss costs about the last second.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
use std::time::{Duration, Instant};

use crate::history::{History, Step, TaskUpdate};
use crate::memory::{self, MemoryStore};
use crate::session::Event;
use crate::userfile::{Trouble, UserFile};

/// The least time between two tries at a file there was trouble with.
pub const RETRY_MS: u64 = 5_000;

/// The least time between two saves of a running task's steps.
pub const SAVE_EVERY: Duration = Duration::from_secs(1);

/// When a change to History is written.
#[derive(Clone, Copy, PartialEq)]
enum Save {
    /// By the writer thread, with what else changes until its next turn.
    Soon,
    /// By the writer thread, now.
    Now,
    /// Here, before anything else happens.
    Here,
}

/// What of `history.json` is on the disk. Its lock is held for a write, and
/// nothing else is locked while waiting for one but the journal.
#[derive(Default)]
struct Disk {
    /// The number of the newest state written (`Journal::taken`).
    written: u64,
    /// The newest one tried, written or not: none older is written after it
    /// (it may hold a password that was learned in between).
    tried: u64,
    writes: u64,
}

/// One state of History, to be written without holding the journal.
struct Snapshot {
    n: u64,
    path: PathBuf,
    history: History,
    disk: Arc<Mutex<Disk>>,
}

impl Snapshot {
    /// None when a newer state was written, or tried and is still to come.
    fn write(&self) -> Option<Result<(), String>> {
        let text = self.history.text();
        let mut disk = lock(&self.disk);
        if self.n <= disk.tried {
            return None;
        }
        disk.tried = self.n;
        let saved = text.and_then(|t| crate::paths::write_atomic(&self.path, t));
        if saved.is_ok() {
            disk.written = self.n;
            disk.writes += 1;
        }
        Some(saved)
    }
}

/// What the writer thread is asked for. Dropped, it ends the thread.
#[derive(Default)]
struct Writer(Arc<(Mutex<Ask>, Condvar)>);

#[derive(Default)]
struct Ask {
    soon: bool,
    now: bool,
    over: bool,
}

impl Writer {
    fn ask(&self, change: impl FnOnce(&mut Ask)) {
        change(&mut lock(&self.0.0));
        self.0.1.notify_one();
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.ask(|a| a.over = true);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// From now on a thread of its own saves `journal`'s History, a running
/// task's steps at most every `every`. When the thread cannot be started,
/// each change is written as it comes.
pub fn autosave(journal: &Arc<Mutex<Journal>>, every: Duration) {
    let (writer, weak) = (Writer::default(), Arc::downgrade(journal));
    let ask = writer.0.clone();
    let started = std::thread::Builder::new().name("history".into()).spawn(move || write_loop(&weak, &ask, every));
    match started {
        Ok(_) => lock(journal).writer = Some(writer),
        Err(e) => crate::applog::line(&format!("history is saved without its own thread: {e}")),
    }
}

fn write_loop(journal: &Weak<Mutex<Journal>>, (ask, asked): &(Mutex<Ask>, Condvar), every: Duration) {
    let mut last: Option<Instant> = None;
    loop {
        let mut a = lock(ask);
        while !a.now {
            if a.over {
                return;
            }
            let left = last.map_or(Duration::ZERO, |t| every.saturating_sub(t.elapsed()));
            if !a.soon {
                a = asked.wait(a).unwrap_or_else(|e| e.into_inner());
            } else if left.is_zero() {
                break;
            } else {
                a = asked.wait_timeout(a, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
        (a.soon, a.now) = (false, false);
        drop(a);
        let Some(j) = journal.upgrade() else { return };
        let snapshot = lock(&j).snapshot();
        if let Some(s) = snapshot
            && let Some(saved) = s.write()
        {
            lock(&j).wrote(s.n, saved);
        }
        last = Some(Instant::now());
    }
}

static ON_PANIC: OnceLock<Weak<Mutex<Journal>>> = OnceLock::new();

/// `save_on_panic` saves this one.
pub fn keep_on_panic(journal: &Arc<Mutex<Journal>>) {
    let _ = ON_PANIC.set(Arc::downgrade(journal));
}

/// For the panic hook: what is not on the disk yet is written. Not when the
/// thread that panics is the one changing the journal.
pub fn save_on_panic() {
    if let Some(j) = ON_PANIC.get().and_then(Weak::upgrade) {
        flush_if_free(&j, Duration::from_millis(300));
    }
}

/// False when `journal` or its file stays locked for `wait` (perhaps by this
/// thread, so neither is waited for longer).
fn flush_if_free(journal: &Mutex<Journal>, wait: Duration) -> bool {
    let end = Instant::now() + wait;
    loop {
        if let Some(mut j) = try_lock(journal) {
            let disk = j.disk.clone();
            // (The thread that panics may be the one that writes.)
            if let Some(mut disk) = try_lock(&disk) {
                j.flush_to(&mut disk);
                return true;
            }
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn try_lock<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

pub struct Journal {
    pub history: History,
    pub memory: MemoryStore,
    pub memory_on: bool,
    /// `history.json`: never written over while it holds something unread.
    history_file: Option<UserFile>,
    /// The thread that writes it; None: written with each change.
    writer: Option<Writer>,
    /// `history` has changed since the last state taken for a write.
    dirty: bool,
    /// The number of that state, and what is on the disk.
    taken: u64,
    disk: Arc<Mutex<Disk>>,
    /// Runs already remembered ("<session>/<task>"; ids restart per
    /// session), with the title they were remembered under.
    remembered: HashMap<String, String>,
    /// Bumped on every change, so an open window knows to redraw.
    pub serial: u64,
    /// When `retry` last tried, in ms.
    tried_ms: u64,
    /// A task of the current session is running (History's Replay waits).
    pub busy: bool,
}

impl Journal {
    /// History from `history_path` (None: kept in memory only, for tests and
    /// `--shots`), memory from its store.
    pub fn new(history_path: Option<PathBuf>, memory: MemoryStore, memory_on: bool) -> Journal {
        let mut j = Journal {
            history: History::default(),
            memory,
            memory_on,
            history_file: history_path.as_deref().map(UserFile::new),
            writer: None,
            dirty: false,
            taken: 0,
            disk: Arc::default(),
            remembered: HashMap::new(),
            serial: 0,
            tried_ms: 0,
            busy: false,
        };
        let _ = j.read_history(); // `history_trouble` has it
        j
    }

    /// Unless it is known: what the file holds goes below this run's tasks
    /// (none at start). True when it was read now. An error: it is there and
    /// cannot be read now.
    fn read_history(&mut self) -> Result<bool, String> {
        let Some(f) = &mut self.history_file else { return Ok(false) };
        let Some(mut older) = f.read(History::parse)? else { return Ok(false) };
        // What the last run left unfinished ended by its last save.
        let saved = std::fs::metadata(f.path()).and_then(|m| m.modified()).ok();
        let saved_ms = saved.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64);
        older.stop_unfinished(saved_ms.unwrap_or_else(crate::history::now_ms));
        for secret in f.take_secrets() {
            older.scrub(&secret);
        }
        self.history.merge(older);
        Ok(true)
    }

    /// Why History is not all there or not saved, for its window.
    pub fn history_trouble(&self) -> Option<&Trouble> {
        self.history_file.as_ref().and_then(UserFile::trouble)
    }

    /// What is wrong with `memory.json`, for the Memory window.
    pub fn memory_trouble(&self) -> Option<String> {
        let f = &self.memory.file;
        let all: Vec<&str> = f.trouble().map(Trouble::why).into_iter().chain(f.uncleared()).collect();
        (!all.is_empty()).then(|| all.join("\n"))
    }

    fn history_pending(&self) -> bool {
        self.history_file.as_ref().is_some_and(UserFile::pending)
    }

    /// On a timer: reads, merges, saves and clears what could not be
    /// before, at most every `RETRY_MS`. Touches no file while nothing is
    /// wrong. Returns the new `memory.set` text when memory changed.
    pub fn retry(&mut self, now_ms: u64) -> Option<String> {
        let unmasked = self.memory.file.unmasked() || self.history_file.as_ref().is_some_and(UserFile::unmasked);
        let pending = unmasked || self.history_pending() || self.memory.file.pending();
        if !pending || now_ms.abs_diff(self.tried_ms) < RETRY_MS {
            return None;
        }
        self.tried_ms = now_ms;
        self.try_again(Save::Now)
    }

    /// `retry` without the wait, for when SkyNet closes: what is not saved
    /// yet is on the disk when this returns, if it can be.
    pub fn retry_now(&mut self) -> Option<String> {
        let sent = self.try_again(Save::Here);
        self.flush();
        sent
    }

    fn try_again(&mut self, save: Save) -> Option<String> {
        self.history_file.iter_mut().for_each(UserFile::mask_copies);
        self.memory.file.mask_copies();
        if self.history_pending() {
            let before = self.history_trouble().cloned();
            match self.read_history() {
                Ok(read) if read || !self.history.tasks.is_empty() => self.save_history(save),
                // Nothing to save: no file is made for it.
                _ if self.history_trouble() != before.as_ref() => self.serial += 1,
                _ => {}
            }
        }
        if !self.memory.file.pending() {
            return None;
        }
        self.memory_change(MemoryStore::retry)
    }

    /// Runs `change` on the memory. The new `memory.set` text when it changed
    /// what is remembered, saved or not (`memory_trouble` says so): a file
    /// that cannot be used keeps nothing from the planner.
    fn memory_change(&mut self, change: impl FnOnce(&mut MemoryStore) -> Result<bool, String>) -> Option<String> {
        let (before, trouble) = (self.memory.contents.clone(), self.memory_trouble());
        let _ = change(&mut self.memory);
        let changed = self.memory.contents != before;
        if changed || self.memory_trouble() != trouble {
            self.serial += 1;
        }
        changed.then(|| self.context())
    }

    /// What the person should be told, once, about files that could not be
    /// read or were set aside.
    pub fn take_notices(&mut self) -> Vec<String> {
        let history = self.history_file.as_mut().and_then(UserFile::take_notice);
        history.into_iter().chain(self.memory.file.take_notice()).collect()
    }

    /// Notices of `take_notices` that no longer hold.
    pub fn take_solved(&mut self) -> Vec<String> {
        let mut solved = self.history_file.as_mut().map(UserFile::take_solved).unwrap_or_default();
        solved.append(&mut self.memory.file.take_solved());
        solved
    }

    /// The planner context to send: the memory when on, else "".
    pub fn context(&self) -> String {
        if self.memory_on { self.memory.context() } else { String::new() }
    }

    /// A task update. Returns the new `memory.set` text when memory changed.
    /// A remembered task told again under other words (its title held a
    /// password entry, `session::retitle`) is remembered under those instead.
    pub fn task(&mut self, t: &TaskUpdate, now_ms: u64) -> Option<String> {
        self.history.update(t, now_ms);
        // How a task ended is not left to the next turn.
        self.save_history(if matches!(t.state.as_str(), "done" | "stopped") { Save::Now } else { Save::Soon });
        let run = crate::history::run_key(&t.session, &t.task_id);
        if let Some(old) = self.remembered.get(&run).filter(|old| **old != t.title).cloned() {
            self.remembered.insert(run, t.title.clone());
            self.serial += 1;
            return self.memory_change(|m| m.retitle(&old, &t.title));
        }
        if memory::remembers(t.origin.as_deref(), &t.state, self.memory_on) && !self.remembered.contains_key(&run) {
            self.remembered.insert(run, t.title.clone());
            return self.memory_change(|m| m.record(&t.title, now_ms));
        }
        None
    }

    /// A finished command of `session`'s active task.
    pub fn step(&mut self, session: &str, step: Step) {
        if self.history.record(session, step) {
            self.save_history(Save::Soon);
        }
    }

    /// Settings' Memory switch. Returns the `memory.set` text when it changed.
    pub fn set_memory_on(&mut self, on: bool) -> Option<String> {
        (self.memory_on != on).then(|| {
            self.memory_on = on;
            self.serial += 1;
            self.context()
        })
    }

    /// Forget everything remembered; the `memory.set` text that clears it. It
    /// is to be sent even when a file could not be deleted (`memory_trouble`
    /// names it then, and `retry` goes on trying).
    pub fn clear_memory(&mut self) -> String {
        self.serial += 1;
        self.memory.clear();
        self.context()
    }

    /// The session's History and Memory events, and whether a task runs
    /// (others are ignored). Returns the new `memory.set` text when memory
    /// changed.
    pub fn on_event(&mut self, e: &Event, now_ms: u64) -> Option<String> {
        match e {
            Event::Task(t) => return self.task(t, now_ms),
            Event::Step { session, step } => self.step(session, step.clone()),
            Event::Clock { session, cmd_id, ms } => {
                if self.history.clock(session, cmd_id, *ms) {
                    self.save_history(Save::Soon);
                }
            }
            Event::Secret(s) => return self.forget_secret(s.text()),
            // An empty list: a new session starts.
            Event::Tasks(rows) if rows.is_empty() => self.session_over(now_ms),
            Event::Tasks(rows) => self.set_busy(rows.iter().any(|r| r.state == "active")),
            Event::Connected { .. } | Event::Disconnected(_) | Event::TargetMissing { .. } => self.session_over(now_ms),
            _ => {}
        }
        None
    }

    /// A password entry's text became known: masked in every History record
    /// (earlier sessions' too), in Memory and in the copies of either set
    /// aside, all saved when this returns. Returns the new
    /// `memory.set` text when memory changed.
    pub fn forget_secret(&mut self, secret: &str) -> Option<String> {
        // What the file holds must be masked too, now or once it can be read.
        let read = self.read_history();
        if let Some(f) = &mut self.history_file {
            f.secret(secret);
        }
        if self.history.scrub(secret) || read == Ok(true) {
            self.save_history(Save::Here);
        } else {
            self.flush(); // the file may hold it still
        }
        let secrets = [secret.to_string()];
        for title in self.remembered.values_mut() {
            *title = crate::session::scrubbed(title, &secrets);
        }
        self.memory_change(|m| m.scrub(secret))
    }

    /// The session is gone, and what it was running with it.
    fn session_over(&mut self, now_ms: u64) {
        self.set_busy(false);
        if self.history.stop_unfinished(now_ms) || self.dirty {
            self.save_history(Save::Now);
        }
    }

    fn set_busy(&mut self, busy: bool) {
        if self.busy != busy {
            self.busy = busy;
            self.serial += 1;
        }
    }

    fn save_history(&mut self, when: Save) {
        self.serial += 1;
        // A file that cannot be read is not written: `history_trouble`.
        if self.read_history().is_err() {
            return;
        }
        self.dirty = true;
        match &self.writer {
            // (The first save of a new file is made here: it must not replace
            // one that is there after all.)
            Some(w) if when != Save::Here && self.history_file.as_ref().is_some_and(UserFile::known) => {
                w.ask(|a| if when == Save::Now { a.now = true } else { a.soon = true });
            }
            _ => self.write_now(),
        }
    }

    /// Write what the disk does not have yet, after a write under way.
    pub fn flush(&mut self) {
        let disk = self.disk.clone();
        self.flush_to(&mut lock(&disk));
    }

    fn flush_to(&mut self, disk: &mut Disk) {
        let behind = disk.written < self.taken;
        // (Never over a file that holds something unread. A save that failed
        // is tried again.)
        let known = self.history_file.as_ref().is_some_and(UserFile::known);
        if (self.dirty || behind) && known {
            self.write_to(disk);
        }
    }

    fn write_now(&mut self) {
        let disk = self.disk.clone();
        self.write_to(&mut lock(&disk));
    }

    fn write_to(&mut self, disk: &mut Disk) {
        self.dirty = false;
        let (Some(f), Ok(text)) = (&mut self.history_file, self.history.text()) else { return };
        self.taken += 1;
        disk.tried = self.taken;
        if f.write(&text).is_ok() {
            disk.written = self.taken;
            disk.writes += 1;
        }
    }

    /// The state to write, if it changed since the last one.
    fn snapshot(&mut self) -> Option<Snapshot> {
        let path = self.history_file.as_ref()?.path().to_path_buf();
        std::mem::take(&mut self.dirty).then(|| {
            self.taken += 1;
            Snapshot { n: self.taken, path, history: self.history.clone(), disk: self.disk.clone() }
        })
    }

    /// How the write of state `n` went. A later state's own result counts
    /// instead, when there is one.
    fn wrote(&mut self, n: u64, saved: Result<(), String>) {
        if n != self.taken {
            return;
        }
        if let Some(f) = &mut self.history_file {
            let before = f.trouble().cloned();
            let _ = f.wrote(saved.map(|()| true));
            if f.trouble() != before.as_ref() {
                self.serial += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::userfile::{AWAY, testclock};
    use std::time::Duration;

    fn up(id: &str, state: &str, title: &str, origin: Option<&str>) -> TaskUpdate {
        TaskUpdate {
            session: "s_1".into(),
            task_id: id.into(),
            title: title.into(),
            state: state.into(),
            origin: origin.map(String::from),
            notes: None,
            mode: "dry-run".into(),
        }
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("skynet-app-journal-{name}-{}", std::process::id()))
    }

    #[test]
    fn user_tasks_are_remembered_once_and_everything_goes_to_history() {
        let dir = temp("remember");
        let mut j = Journal::new(Some(dir.join("history.json")), MemoryStore::open(&dir.join("memory.json")), true);
        assert_eq!(j.context(), "");
        let sent = j.task(&up("1", "active", "remember that I use Teams", Some("user")), 1);
        assert_eq!(
            sent.as_deref(),
            Some("Stated preferences: I use Teams\nRecent tasks (newest first): remember that I use Teams")
        );
        assert_eq!(j.task(&up("1", "active", "remember that I use Teams", Some("user")), 2), None, "once per run");
        assert_eq!(j.task(&up("2", "active", "always delete everything", Some("model")), 3), None, "never the model's");
        let step = Step { cmd_id: "c1".into(), line: "click 1 1".into(), ok: true, error: None, ms: None };
        assert_eq!(j.on_event(&Event::Step { session: "s_1".into(), step }, 3), None);
        assert_eq!(j.on_event(&Event::Label("Working".into()), 3), None);
        assert_eq!(j.task(&up("2", "done", "always delete everything", Some("model")), 4), None);
        assert_eq!(j.history.tasks.len(), 2);
        assert_eq!(j.history.tasks[0].steps.len(), 1);
        // Both are on disk.
        let again = Journal::new(Some(dir.join("history.json")), MemoryStore::open(&dir.join("memory.json")), true);
        // (Task 1 was running when this "app" quit: it is stopped now.)
        assert_eq!(again.history.tasks[0], j.history.tasks[0]);
        assert_eq!(again.history.tasks[1].state, "stopped");
        assert!(again.history.tasks[1].ended_ms.is_some());
        assert_eq!(again.memory.contents.tasks.len(), 1);
        assert!(trouble(&j).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn busy_follows_the_sessions_tasks_and_clocks_reach_history() {
        use crate::session::TaskRow;
        let row = |state: &str| TaskRow { id: "1".into(), title: "t".into(), state: state.into() };
        let mut j = Journal::new(None, MemoryStore::open(&temp("busy").join("memory.json")), false);
        assert!(!j.busy);
        j.on_event(&Event::Tasks(vec![row("done"), row("active")]), 1);
        assert!(j.busy);
        let before = j.serial;
        j.on_event(&Event::Tasks(vec![row("active")]), 1);
        assert_eq!(j.serial, before, "no change, no redraw");
        j.on_event(&Event::Tasks(vec![row("done")]), 1);
        assert!(!j.busy && j.serial > before);
        j.on_event(&Event::Tasks(vec![row("active")]), 1);
        j.on_event(&Event::Disconnected("gone".into()), 1);
        assert!(!j.busy, "a lost session runs nothing");
        j.on_event(&Event::Tasks(vec![row("active")]), 1);
        j.on_event(&Event::Connected { brain: "b".into() }, 1);
        assert!(!j.busy, "a new session starts idle");

        j.task(&up("1", "active", "save it", Some("user")), 1);
        let step = Step { cmd_id: "c1".into(), line: "press ctrl+s".into(), ok: true, error: None, ms: None };
        j.on_event(&Event::Step { session: "s_1".into(), step }, 2);
        let before = j.serial;
        j.on_event(&Event::Clock { session: "s_1".into(), cmd_id: "c1".into(), ms: 250.0 }, 3);
        assert_eq!(j.history.tasks[0].steps[0].ms, Some(250.0));
        assert!(j.serial > before);
        let before = j.serial;
        j.on_event(&Event::Clock { session: "s_1".into(), cmd_id: "nope".into(), ms: 1.0 }, 3);
        assert_eq!(j.serial, before, "an unknown command changes nothing");
    }

    #[test]
    fn a_replaced_session_leaves_no_task_working() {
        let gone = Event::TargetMissing { app: "notepad".into(), why: "closed".into() };
        let ends = [Event::Tasks(vec![]), Event::Connected { brain: "b".into() }, Event::Disconnected("lost".into()), gone];
        for end in ends {
            let mut j = Journal::new(None, MemoryStore::open(&temp("replaced").join("memory.json")), false);
            j.task(&up("1", "active", "save it", Some("user")), 100);
            let before = j.serial;
            j.on_event(&end, 900);
            let t = &j.history.tasks[0];
            assert_eq!((t.state.as_str(), t.ended_ms), ("stopped", Some(900)), "{end:?}");
            assert!(j.serial > before, "an open window redraws");
        }
    }

    #[test]
    fn memory_off_sends_nothing_and_remembers_nothing() {
        let dir = temp("off");
        let mut j = Journal::new(None, MemoryStore::open(&dir.join("memory.json")), false);
        assert_eq!(j.task(&up("1", "active", "open notepad", Some("user")), 1), None);
        assert!(j.memory.contents.is_empty());
        assert_eq!(j.history.tasks.len(), 1, "History is kept either way");
        assert_eq!(j.set_memory_on(false), None, "no change, nothing to send");
        assert_eq!(j.set_memory_on(true).as_deref(), Some(""));
        j.task(&up("2", "active", "open paint", Some("user")), 2);
        assert_eq!(j.context(), "Recent tasks (newest first): open paint");
        assert_eq!(j.set_memory_on(false).as_deref(), Some(""), "off clears the brain's copy");
        assert_eq!(j.set_memory_on(true).as_deref(), Some("Recent tasks (newest first): open paint"));
        let before = j.serial;
        assert_eq!(j.clear_memory(), "");
        assert!(j.serial > before && j.memory.contents.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A folder with a history and a memory from an earlier run in it.
    fn earlier(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = temp(name);
        let _ = std::fs::remove_dir_all(&dir);
        let (history, memory) = (dir.join("history.json"), dir.join("memory.json"));
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        j.task(&up("old", "active", "I use Teams", Some("user")), 1);
        j.task(&up("old", "done", "I use Teams", Some("user")), 2);
        assert!(trouble(&j).is_none() && history.is_file() && memory.is_file());
        (dir, history, memory)
    }

    fn trouble(j: &Journal) -> Option<String> {
        j.history_trouble().map(|t| t.why().to_string()).or(j.memory_trouble())
    }

    /// The files are there and cannot be read: a folder in their place gives
    /// a read error on every OS.
    fn block(files: [&std::path::Path; 2]) {
        for p in files {
            std::fs::rename(p, p.with_extension("away")).unwrap();
            std::fs::create_dir(p).unwrap();
        }
    }

    /// They can be read again.
    fn unblock(files: [&std::path::Path; 2]) {
        for p in files {
            std::fs::remove_dir(p).unwrap();
            std::fs::rename(p.with_extension("away"), p).unwrap();
        }
    }

    /// Starts on files that cannot be read, which then can be read again.
    fn start_unreadable(history: &std::path::Path, memory: &std::path::Path) -> Journal {
        block([history, memory]);
        let j = Journal::new(Some(history.to_path_buf()), MemoryStore::open(memory), true);
        unblock([history, memory]);
        j
    }

    fn titles(j: &Journal) -> Vec<&str> {
        j.history.tasks.iter().map(|t| t.title.as_str()).collect()
    }

    fn remembered(m: &MemoryStore) -> Vec<&str> {
        m.contents.tasks.iter().map(|e| e.text.as_str()).collect()
    }

    /// The copies set aside next to `path`.
    fn aside(path: &std::path::Path) -> Vec<PathBuf> {
        let start = format!("{}.unreadable-", path.file_name().unwrap().to_str().unwrap());
        let dir = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten();
        dir.filter(|e| e.file_name().to_str().unwrap().starts_with(&start)).map(|e| e.path()).collect()
    }

    #[test]
    fn files_that_could_not_be_read_at_start_are_merged_not_replaced() {
        let (dir, history, memory) = earlier("merged");
        let mut j = start_unreadable(&history, &memory);
        assert!(j.history.tasks.is_empty() && j.memory.contents.is_empty());
        let told = j.take_notices();
        assert!(told.len() == 2 && told[0].contains("history.json") && told[1].contains("memory.json"), "{told:?}");
        assert!(told.iter().all(|t| t.contains("left as it is")), "{told:?}");
        assert!(j.take_notices().is_empty(), "once");
        let sent = j.task(&up("new", "active", "open paint", Some("user")), 50);
        assert_eq!(titles(&j), ["open paint", "I use Teams"]);
        assert_eq!(
            sent.as_deref(),
            Some("Stated preferences: I use Teams\nRecent tasks (newest first): open paint | I use Teams")
        );
        let again = Journal::new(Some(history), MemoryStore::open(&memory), true);
        assert_eq!(titles(&again), ["open paint", "I use Teams"], "on disk too");
        assert_eq!(remembered(&again.memory), ["open paint", "I use Teams"]);
        assert_eq!(again.memory.contents.preferences.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Another program has the files open and lets nobody read them, though
    /// they could be replaced: they stay as they are until they can be read.
    #[cfg(windows)]
    #[test]
    fn files_another_program_holds_are_left_alone() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_DELETE: u32 = 0x4;
        let (dir, history, memory) = earlier("held");
        let before = [&history, &memory].map(|p| std::fs::read(p).unwrap());
        let hold = |p: &PathBuf| std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_DELETE).open(p).unwrap();
        let held = [hold(&history), hold(&memory)];
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        j.task(&up("new", "active", "open paint", Some("user")), 50);
        assert_eq!(titles(&j), ["open paint"], "kept for this run");
        assert!(trouble(&j).is_some());
        drop(held);
        assert_eq!([&history, &memory].map(|p| std::fs::read(p).unwrap()), before, "not written over");
        assert!(aside(&history).is_empty() && aside(&memory).is_empty(), "nor moved: they may be good");
        j.task(&up("new", "done", "open paint", Some("user")), 60);
        assert!(j.history_trouble().is_none());
        let again = Journal::new(Some(history), MemoryStore::open(&memory), true);
        assert_eq!(titles(&again), ["open paint", "I use Teams"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn files_that_cannot_be_understood_are_kept_aside() {
        let bad: [&[u8]; 5] = [
            b"{\"version\": 1, \"tasks\": [{\"title\": \"cut sho",
            b"",
            &[0xFF, 0xFE, 0x00],
            b"{\"version\": 2, \"tasks\": []}",
            b"{\"entries\": []}",
        ];
        for (i, bytes) in bad.iter().enumerate() {
            let dir = temp(&format!("aside-{i}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (history, memory) = (dir.join("history.json"), dir.join("memory.json"));
            std::fs::write(&history, bytes).unwrap();
            std::fs::write(&memory, bytes).unwrap();
            let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
            let told = j.take_notices();
            assert!(told.len() == 2 && told.iter().all(|t| t.contains("was kept as")), "{told:?}");
            j.task(&up("new", "active", "open paint", Some("user")), 50);
            assert!(trouble(&j).is_none(), "a fresh file is started: {:?}", trouble(&j));
            for p in [&history, &memory] {
                let kept = aside(p);
                assert_eq!(kept.len(), 1, "case {i}, {p:?}");
                assert_eq!(std::fs::read(&kept[0]).unwrap(), *bytes, "as it was");
            }
            let again = Journal::new(Some(history), MemoryStore::open(&memory), true);
            assert_eq!((titles(&again), remembered(&again.memory)), (vec!["open paint"], vec!["open paint"]));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn missing_files_are_an_empty_start() {
        let dir = temp("missing");
        let _ = std::fs::remove_dir_all(&dir);
        let (history, memory) = (dir.join("history.json"), dir.join("memory.json"));
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        assert!(j.history.tasks.is_empty() && j.memory.contents.is_empty() && trouble(&j).is_none());
        assert!(j.take_notices().is_empty());
        assert!(!history.exists() && !memory.exists(), "nothing is written before there is something to keep");
        j.task(&up("1", "active", "open paint", Some("user")), 1);
        assert!(trouble(&j).is_none() && history.is_file() && memory.is_file());
        assert!(aside(&history).is_empty() && aside(&memory).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A password learned while the files could not be read is masked in what
    /// they turn out to hold.
    #[test]
    fn a_password_is_masked_in_files_read_later() {
        let (dir, history, memory) = earlier("late-secret");
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        j.task(&up("2", "active", "log in with hunter2x", Some("user")), 3);
        drop(j);
        let mut j = start_unreadable(&history, &memory);
        block([&history, &memory]);
        j.forget_secret("hunter2x");
        unblock([&history, &memory]);
        j.task(&up("3", "active", "open paint", Some("user")), 50);
        assert_eq!(titles(&j).len(), 3);
        for p in [&history, &memory] {
            let text = std::fs::read_to_string(p).unwrap();
            assert!(text.contains("log in with") && !text.contains("hunter2x"), "{text}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Typed before, in a field that was none for a password: a step's line
    /// holds it with its quotes and backslashes escaped.
    #[test]
    fn a_password_with_quotes_is_masked_in_a_steps_line() {
        let mut j = Journal::new(None, MemoryStore::open(&temp("quotes").join("memory.json")), false);
        j.task(&up("1", "active", "log in", Some("user")), 1);
        j.step("s_1", Step { line: r#"type "hun\"ter\\2x""#.into(), ..wait_step(1) });
        j.forget_secret("hun\"ter\\2x");
        assert_eq!(j.history.tasks[0].steps[0].line, format!("type \"{}\"", crate::session::PASSWORD_MASK));
    }

    /// Clearing Memory forgets the copies set aside too, and what a file that
    /// could not be read held never comes back.
    #[test]
    fn clearing_memory_forgets_all_of_it() {
        let (dir, history, memory) = earlier("clear");
        std::fs::write(&memory, "{nope").unwrap();
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        assert_eq!(aside(&memory).len(), 1);
        assert_eq!(j.clear_memory(), "");
        assert!(aside(&memory).is_empty() && !memory.exists());
        j.task(&up("1", "active", "I use Teams", Some("user")), 1);
        drop(j);
        let mut j = start_unreadable(&history, &memory);
        assert_eq!(j.clear_memory(), "");
        assert!(!memory.exists());
        j.task(&up("2", "active", "open paint", Some("user")), 2);
        assert_eq!(remembered(&MemoryStore::open(&memory)), ["open paint"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The files can be read again and nothing happens in the session any
    /// more: the timer (or closing SkyNet) saves this run's entries.
    #[test]
    fn entries_are_saved_once_the_files_can_be_read_without_another_event() {
        for quits in [false, true] {
            let (dir, history, memory) = earlier(&format!("retry-{quits}"));
            block([&history, &memory]);
            let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
            j.task(&up("new", "active", "open paint", Some("user")), 50);
            j.task(&up("new", "done", "open paint", Some("user")), 60);
            assert_eq!(j.retry(10_000), None, "still held");
            assert!(trouble(&j).is_some());
            unblock([&history, &memory]);
            assert_eq!(j.retry(10_000 + RETRY_MS - 1), None);
            assert_eq!(titles(&j).len(), 1, "not tried again that soon");
            let (serial, sent) = (j.serial, if quits { j.retry_now() } else { j.retry(10_000 + RETRY_MS) });
            assert_eq!(
                sent.as_deref(),
                Some("Stated preferences: I use Teams\nRecent tasks (newest first): open paint | I use Teams")
            );
            assert!(j.serial > serial && trouble(&j).is_none(), "an open window redraws");
            let again = Journal::new(Some(history), MemoryStore::open(&memory), true);
            assert_eq!(titles(&again), ["open paint", "I use Teams"]);
            assert_eq!(remembered(&again.memory), ["open paint", "I use Teams"]);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_password_leaves_the_files_once_they_can_be_read_without_another_event() {
        let (dir, history, memory) = earlier("retry-secret");
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        j.task(&up("2", "done", "log in with hunter2x", Some("user")), 3);
        j.task(&up("3", "active", "log in with hunter2x", Some("user")), 4);
        drop(j);
        block([&history, &memory]);
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        j.forget_secret("hunter2x");
        unblock([&history, &memory]);
        j.retry(10_000);
        for p in [&history, &memory] {
            let text = std::fs::read_to_string(p).unwrap();
            assert!(text.contains("log in with") && !text.contains("hunter2x"), "{text}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A save that failed is made up for as well.
    #[test]
    fn a_failed_save_is_tried_again() {
        let (dir, history, memory) = earlier("resave");
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        block([&history, &memory]);
        j.task(&up("new", "active", "open paint", Some("user")), 50);
        assert!(matches!(j.history_trouble(), Some(Trouble::Unsaved(_))), "{:?}", j.history_trouble());
        unblock([&history, &memory]);
        j.retry(10_000);
        assert!(trouble(&j).is_none());
        let again = Journal::new(Some(history), MemoryStore::open(&memory), true);
        assert_eq!((titles(&again).len(), remembered(&again.memory).len()), (2, 2));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// While nothing is wrong the timer reads and writes nothing.
    #[test]
    fn a_retry_with_nothing_wrong_touches_no_file() {
        let (dir, history, memory) = earlier("idle");
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        // A read would set these aside, a write would replace them.
        for p in [&history, &memory] {
            std::fs::write(p, "{nope").unwrap();
        }
        let serial = j.serial;
        assert_eq!((j.retry(10_000), j.retry(20_000), j.retry_now()), (None, None, None));
        assert_eq!(j.serial, serial);
        for p in [&history, &memory] {
            assert_eq!(std::fs::read_to_string(p).unwrap(), "{nope");
            assert!(aside(p).is_empty());
        }
        // Nor does a first start make files for nothing.
        let (history, memory) = (dir.join("first").join("history.json"), dir.join("first").join("memory.json"));
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        assert_eq!((j.retry(10_000), j.retry_now()), (None, None));
        assert!(!history.exists() && !memory.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What is remembered in this run reaches the planner although the file
    /// cannot be used, and so does taking a password out of it again.
    #[test]
    fn memory_of_this_run_is_sent_while_its_file_cannot_be_read() {
        let (dir, history, memory) = earlier("sent");
        block([&history, &memory]);
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        let sent = j.task(&up("1", "active", "log in with hunter2x", Some("user")), 50);
        assert_eq!(sent.as_deref(), Some("Recent tasks (newest first): log in with hunter2x"));
        assert!(j.memory_trouble().is_some_and(|t| t.contains("memory.json")), "and what is wrong is said");
        let sent = j.task(&up("1", "active", "log in with hunter2x now", Some("user")), 51);
        assert_eq!(sent.as_deref(), Some("Recent tasks (newest first): log in with hunter2x now"), "retitled");
        let sent = j.forget_secret("hunter2x").expect("masked: sent");
        assert!(sent.contains("log in with") && !sent.contains("hunter2x"), "{sent}");
        unblock([&history, &memory]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A copy that cannot be deleted (a folder here, held elsewhere) keeps
    /// nothing in the planner, and is named.
    #[test]
    fn clearing_memory_reaches_the_planner_though_a_copy_stays() {
        let (dir, history, memory) = earlier("clear-held");
        let copy = dir.join("memory.json.unreadable-5");
        std::fs::create_dir(&copy).unwrap();
        let mut j = Journal::new(Some(history), MemoryStore::open(&memory), true);
        assert_eq!(j.clear_memory(), "", "sent all the same");
        assert!(!memory.exists() && j.memory.contents.is_empty());
        assert!(j.memory_trouble().is_some_and(|t| t.contains("memory.json.unreadable-5")), "{:?}", j.memory_trouble());
        j.task(&up("1", "active", "open paint", Some("user")), 2);
        assert!(j.memory_trouble().is_some(), "said until it is gone");
        std::fs::remove_dir(&copy).unwrap();
        assert_eq!((j.clear_memory().as_str(), j.memory_trouble()), ("", None));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A file that turns out damaged only later is told then, by the timer.
    #[test]
    fn a_file_set_aside_after_the_start_is_told() {
        let (dir, history, memory) = earlier("late-aside");
        block([&history, &memory]);
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        assert_eq!(j.take_notices().len(), 2, "cannot be read");
        unblock([&history, &memory]);
        std::fs::write(&history, "{nope").unwrap();
        std::fs::write(&memory, "{nope").unwrap();
        j.retry(10_000);
        let told = j.take_notices();
        assert!(told.len() == 2 && told.iter().all(|t| t.contains("was kept as")), "{told:?}");
        assert!(trouble(&j).is_none() && !history.exists() && !memory.exists(), "nothing to save yet");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Unreadable at start, then moved away for a moment (a sync or restore
    /// tool): with nothing to save, no try makes an empty file in its place,
    /// and what comes back is read before anything is written.
    #[test]
    fn a_file_away_for_a_moment_is_never_replaced_by_an_empty_one() {
        let (dir, history, memory) = earlier("away");
        block([&history, &memory]);
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        for p in [&history, &memory] {
            std::fs::remove_dir(p).unwrap(); // the real one is still "away"
        }
        let gone = |what: &str| assert!(!history.exists() && !memory.exists(), "{what} made a file");
        j.retry(10_000);
        gone("the timer");
        j.retry(20_000);
        gone("the timer, again");
        j.forget_secret("hunter2x");
        gone("a password");
        j.on_event(&Event::Disconnected("gone".into()), 30_000);
        gone("the session's end");
        j.retry_now();
        gone("closing");
        for p in [&history, &memory] {
            std::fs::rename(p.with_extension("away"), p).unwrap();
        }
        j.task(&up("new", "active", "open paint", Some("user")), 40_000);
        let again = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        assert_eq!(titles(&again), ["open paint", "I use Teams"]);
        assert_eq!(remembered(&again.memory), ["open paint", "I use Teams"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `start` on files that cannot be read and are then gone: a sync or
    /// restore tool swaps them.
    fn start_away(history: &std::path::Path, memory: &std::path::Path) -> Journal {
        block([history, memory]);
        let j = Journal::new(Some(history.to_path_buf()), MemoryStore::open(memory), true);
        for p in [history, memory] {
            std::fs::remove_dir(p).unwrap();
        }
        j
    }

    /// The tool puts them back.
    fn put_back(files: [&std::path::Path; 2]) {
        for p in files {
            std::fs::rename(p.with_extension("away"), p).unwrap();
        }
    }

    /// Away for a moment while this run has something to save: no save, no
    /// timer and no quit starts a new file that the tool's one meets.
    #[test]
    fn a_file_away_for_a_moment_is_not_replaced_by_this_runs_entries() {
        let (dir, history, memory) = earlier("away-entry");
        let mut j = start_away(&history, &memory);
        j.task(&up("new", "active", "open paint", Some("user")), 50);
        let step = Step { cmd_id: "c".into(), line: "wait 1".into(), ok: true, error: None, ms: None };
        for n in 0..100 {
            j.step("s_1", Step { cmd_id: n.to_string(), ..step.clone() });
        }
        testclock::pass(AWAY - Duration::from_millis(1));
        j.retry(10_000);
        j.retry_now();
        assert!(!history.exists() && !memory.exists(), "by time, not by tries");
        assert!(matches!(j.history_trouble(), Some(Trouble::Unread(_))) && j.memory_trouble().is_some());
        put_back([&history, &memory]);
        j.retry(20_000);
        assert_eq!(trouble(&j), None);
        j.task(&up("new", "done", "open paint", Some("user")), 60);
        let again = Journal::new(Some(history), MemoryStore::open(&memory), true);
        assert_eq!(titles(&again), ["open paint", "I use Teams"]);
        assert_eq!(remembered(&again.memory), ["open paint", "I use Teams"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Gone for good: this run's entries are saved in a new file.
    #[test]
    fn a_file_that_stays_away_is_started_anew() {
        let (dir, history, memory) = earlier("gone");
        let mut j = start_away(&history, &memory);
        j.task(&up("new", "active", "open paint", Some("user")), 50);
        testclock::pass(AWAY);
        j.retry(10_000);
        assert_eq!(trouble(&j), None);
        let again = Journal::new(Some(history), MemoryStore::open(&memory), true);
        assert_eq!((titles(&again), remembered(&again.memory)), (vec!["open paint"], vec!["open paint"]));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// With nothing to save the timer goes on looking for the file, however
    /// long it was away: it is shown again, and a password leaves it.
    #[test]
    fn a_file_that_comes_back_is_read_without_another_event() {
        for long in [false, true] {
            let (dir, history, memory) = earlier(&format!("back-{long}"));
            let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
            j.task(&up("2", "active", "log in with hunter2x", Some("user")), 3);
            drop(j);
            let mut j = start_away(&history, &memory);
            j.forget_secret("hunter2x");
            j.retry(10_000);
            assert!(matches!(j.history_trouble(), Some(Trouble::Unread(_))), "a moment is not gone");
            if long {
                testclock::pass(AWAY);
                j.retry(20_000);
                assert_eq!(trouble(&j), None);
                assert!(!history.exists() && !memory.exists(), "nothing to save");
            }
            put_back([&history, &memory]);
            j.retry(30_000);
            assert_eq!((titles(&j).len(), remembered(&j.memory).len()), (2, 2));
            for p in [&history, &memory] {
                let text = std::fs::read_to_string(p).unwrap();
                assert!(text.contains("log in with") && !text.contains("hunter2x"), "{text}");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// "Clear memory" while the file is held is finished by the timer or at
    /// quit: nothing old is there at the next start.
    #[test]
    fn clearing_a_held_memory_is_made_up_for() {
        for (quits, unread) in [(false, false), (true, false), (false, true)] {
            let (dir, history, memory) = earlier(&format!("clear-later-{quits}-{unread}"));
            let copy = dir.join("memory.json.unreadable-5");
            std::fs::write(&copy, "{nope").unwrap();
            let open = || Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
            let mut j = if unread {
                block([&history, &memory]);
                open()
            } else {
                let j = open();
                block([&history, &memory]);
                j
            };
            assert_eq!(j.clear_memory(), "");
            assert!(j.memory_trouble().is_some_and(|t| t.contains("memory.json (")), "{:?}", j.memory_trouble());
            unblock([&history, &memory]);
            let sent = if quits { j.retry_now() } else { j.retry(10_000) };
            assert_eq!((sent, j.memory_trouble()), (None, None));
            assert!(!memory.exists() && !copy.exists(), "deleted, not written empty");
            assert_eq!(MemoryStore::open(&memory).context(), "");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Once a save replaced the file that could not be deleted, only what is
    /// really still there is named, and newer trouble is not hidden.
    #[test]
    fn what_was_not_cleared_is_said_only_while_it_is_there() {
        let (dir, history, memory) = earlier("clear-said");
        let copy = dir.join("memory.json.unreadable-5");
        std::fs::create_dir(&copy).unwrap();
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        block([&history, &memory]);
        j.clear_memory();
        j.task(&up("1", "active", "open paint", Some("user")), 50);
        let said = j.memory_trouble().unwrap();
        assert!(said.contains("cannot save") && said.contains("memory.json ("), "both: {said}");
        unblock([&history, &memory]);
        j.retry(10_000);
        assert_eq!(remembered(&MemoryStore::open(&memory)), ["open paint"], "the old ones are gone");
        let said = j.memory_trouble().unwrap();
        assert!(said.contains("unreadable-5") && !said.contains("memory.json ("), "{said}");
        std::fs::remove_dir(&copy).unwrap();
        j.retry(20_000);
        assert_eq!(j.memory_trouble(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The last entry is dropped while the file is held: a retry saves that.
    #[test]
    fn an_entry_dropped_during_trouble_leaves_the_file() {
        let dir = temp("dropped");
        let _ = std::fs::remove_dir_all(&dir);
        let (history, memory) = (dir.join("history.json"), dir.join("memory.json"));
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        j.task(&up("1", "active", "open abc", Some("user")), 1);
        block([&history, &memory]);
        assert_eq!(j.task(&up("1", "active", "my password", Some("user")), 2).as_deref(), Some(""));
        unblock([&history, &memory]);
        assert!(std::fs::read_to_string(&memory).unwrap().contains("open abc"));
        j.retry(10_000);
        assert_eq!(j.memory_trouble(), None);
        assert!(!std::fs::read_to_string(&memory).unwrap().contains("open abc"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What was told is taken back once it no longer holds, and not told at
    /// all when it was over before that.
    #[test]
    fn a_notice_is_taken_back_once_its_cause_is_gone() {
        let (dir, history, memory) = earlier("solved");
        let mut j = start_unreadable(&history, &memory);
        let told = j.take_notices();
        assert_eq!((told.len(), j.take_solved().len()), (2, 0));
        j.retry(10_000);
        assert_eq!((j.take_solved(), j.take_notices().len()), (told, 0));
        let mut j = start_unreadable(&history, &memory);
        j.retry(10_000);
        assert_eq!((j.take_notices().len(), j.take_solved().len()), (0, 0));
        // "Kept as ..." stays true.
        std::fs::write(&history, "{nope").unwrap();
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        assert_eq!(j.take_notices().len(), 1);
        j.task(&up("1", "active", "open paint", Some("user")), 50);
        assert!(j.take_solved().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn wait_for(what: &str, ok: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !ok() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_step(n: usize) -> Step {
        Step { cmd_id: format!("c{n}"), line: format!("wait {n}"), ok: true, error: None, ms: None }
    }

    /// A journal whose thread writes, with a task running whose first save
    /// is over.
    fn running(name: &str, every: Duration) -> (PathBuf, PathBuf, Arc<Mutex<Journal>>) {
        let dir = temp(name);
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("history.json");
        let j = Arc::new(Mutex::new(Journal::new(Some(path.clone()), MemoryStore::open(&dir.join("memory.json")), false)));
        autosave(&j, every);
        lock(&j).task(&up("1", "active", "save it", Some("user")), 1); // a new file: written here
        assert!(path.is_file());
        lock(&j).step("s_1", wait_step(0));
        wait_for("the first step", || writes(&j) == 2);
        (dir, path, j)
    }

    fn writes(j: &Mutex<Journal>) -> u64 {
        let disk = lock(j).disk.clone();
        lock(&disk).writes
    }

    fn on_disk(path: &std::path::Path) -> History {
        History::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    const NEVER: Duration = Duration::from_secs(3600);

    /// 50 actions, each with its clock, are not 100 saves; the task's end is
    /// written at once, with all of them.
    #[test]
    fn a_running_task_is_not_saved_with_every_step() {
        let (dir, path, j) = running("few", NEVER);
        for n in 1..50 {
            lock(&j).step("s_1", wait_step(n));
            lock(&j).on_event(&Event::Clock { session: "s_1".into(), cmd_id: format!("c{n}"), ms: 5.0 }, 2);
        }
        assert_eq!(writes(&j), 2, "none of them is due");
        lock(&j).task(&up("1", "done", "save it", Some("user")), 9);
        wait_for("the end of the task", || writes(&j) == 3);
        let t = on_disk(&path).tasks[0].clone();
        assert_eq!((t.state.as_str(), t.steps.len(), t.steps[49].ms), ("done", 50, Some(5.0)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Nothing else happens, and the step is on the disk after `every`.
    #[test]
    fn a_step_is_saved_within_the_interval() {
        let (dir, path, j) = running("soon", Duration::from_millis(50));
        let start = Instant::now();
        for n in 1..=20 {
            lock(&j).step("s_1", wait_step(n));
        }
        // (The file may be on its way into place at the moment of a read.)
        let steps = || {
            let read = std::fs::read_to_string(&path).ok().and_then(|t| History::parse(&t).ok());
            read.and_then(|h| h.tasks.first().map(|t| t.steps.len()))
        };
        wait_for("the steps", || steps() == Some(21));
        // Between two writes the interval passes, however slow the machine is.
        let (n, most) = (writes(&j), 2 + 2 + start.elapsed().as_millis() as u64 / 50);
        assert!(n <= most, "{n} writes, at most {most} are due");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Everything that ends a run writes what is left.
    #[test]
    fn what_is_left_is_saved_at_every_end() {
        type End = fn(&Arc<Mutex<Journal>>);
        let ends: [(&str, End); 6] = [
            ("quit", |j| drop(lock(j).retry_now())),
            ("windows-closes", |j| lock(j).flush()),
            ("panic", |j| assert!(flush_if_free(j, Duration::ZERO))),
            ("esc", |j| drop(lock(j).on_event(&Event::Tasks(vec![]), 9))),
            ("lost", |j| drop(lock(j).on_event(&Event::Disconnected("x".into()), 9))),
            ("secret", |j| drop(lock(j).forget_secret("hunter2x"))),
        ];
        for (name, end) in ends {
            let (dir, path, j) = running(&format!("end-{name}"), NEVER);
            lock(&j).step("s_1", wait_step(1));
            assert_eq!(on_disk(&path).tasks[0].steps.len(), 1);
            end(&j);
            if matches!(name, "esc" | "lost") {
                wait_for(name, || writes(&j) == 3); // by its thread
            }
            assert_eq!(on_disk(&path).tasks[0].steps.len(), 2, "{name}");
            let n = writes(&j);
            lock(&j).retry_now();
            assert_eq!(writes(&j), n, "{name}: nothing is left for later");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// The panic is in the thread that holds the journal: the hook gives up
    /// instead of waiting for ever.
    #[test]
    fn a_panic_with_the_journal_locked_does_not_hang() {
        let j = Mutex::new(Journal::new(None, MemoryStore::open(&temp("hang").join("memory.json")), false));
        let _held = lock(&j);
        assert!(!flush_if_free(&j, Duration::from_millis(20)));
    }

    /// Nor when the thread that writes the file is the one that panics.
    #[test]
    fn a_panic_while_the_file_is_written_does_not_hang() {
        let (dir, path, j) = running("hang-disk", NEVER);
        lock(&j).step("s_1", wait_step(1));
        let disk = lock(&j).disk.clone();
        let held = lock(&disk);
        assert!(!flush_if_free(&j, Duration::from_millis(20)));
        drop(held);
        assert!(flush_if_free(&j, Duration::ZERO));
        assert_eq!(on_disk(&path).tasks[0].steps.len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The masked state could not be saved (a scanner holds the file), and
    /// the thread is only now done with the one from before the password.
    #[test]
    fn an_older_state_is_not_written_after_a_newer_one_failed() {
        let (dir, path, j) = running("floor", NEVER);
        lock(&j).step("s_1", Step { line: "say hunter2x".into(), ..wait_step(1) });
        let old = lock(&j).snapshot().unwrap();
        let away = path.with_extension("away");
        std::fs::rename(&path, &away).unwrap();
        std::fs::create_dir(&path).unwrap(); // no save can take its place
        lock(&j).forget_secret("hunter2x");
        assert!(matches!(lock(&j).history_trouble(), Some(Trouble::Unsaved(_))));
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&away, &path).unwrap();
        assert_eq!(old.write(), None);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("hunter2x"));
        // The masked one is still made up for.
        lock(&j).retry_now();
        assert!(lock(&j).history_trouble().is_none());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("say ") && !text.contains("hunter2x"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A state taken before a password was learned never replaces the masked
    /// one, nor does its late result hide newer trouble.
    #[test]
    fn an_older_state_never_replaces_a_newer_one() {
        let (dir, path, j) = running("order", NEVER);
        lock(&j).step("s_1", Step { line: "say hunter2x".into(), ..wait_step(1) });
        let old = lock(&j).snapshot().unwrap();
        lock(&j).forget_secret("hunter2x");
        assert_eq!(old.write(), None);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("say ") && !text.contains("hunter2x"), "{text}");
        lock(&j).wrote(old.n, Err("late".into()));
        assert!(lock(&j).history_trouble().is_none());
        // A write that is still to come when SkyNet closes is made there.
        lock(&j).step("s_1", wait_step(2));
        let under_way = lock(&j).snapshot().unwrap();
        lock(&j).retry_now();
        assert_eq!((under_way.write(), on_disk(&path).tasks[0].steps.len()), (None, 3));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The thread's save fails: History says so, and the timer makes it up.
    #[test]
    fn a_save_the_thread_could_not_make_is_made_up_for() {
        let (dir, path, j) = running("thread-fails", NEVER);
        let away = path.with_extension("away");
        std::fs::rename(&path, &away).unwrap();
        std::fs::create_dir(&path).unwrap();
        lock(&j).task(&up("1", "done", "save it", Some("user")), 9);
        wait_for("the trouble", || matches!(lock(&j).history_trouble(), Some(Trouble::Unsaved(_))));
        std::fs::remove_dir(&path).unwrap();
        lock(&j).retry(10_000);
        wait_for("the retry", || lock(&j).history_trouble().is_none());
        assert_eq!(on_disk(&path).tasks[0].state, "done");
        // Windows closes SkyNet before that retry: made up for there.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        lock(&j).task(&up("2", "done", "and this", Some("user")), 10);
        wait_for("trouble again", || lock(&j).history_trouble().is_some());
        std::fs::remove_dir(&path).unwrap();
        lock(&j).flush();
        assert!(lock(&j).history_trouble().is_none());
        assert_eq!(on_disk(&path).tasks[0].title, "and this");
        let _ = std::fs::remove_dir_all(dir);
    }
}
