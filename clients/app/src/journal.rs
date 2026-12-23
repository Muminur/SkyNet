//! What the app keeps from a session: History (every task and the lines it
//! ran) and Memory (the user's own tasks, when Memory is on). The session's
//! events come in; the `memory.set` text to send goes out whenever memory
//! changes. Plain data, shared between the session thread and the windows.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::history::{History, Step, TaskUpdate};
use crate::memory::{self, MemoryStore};
use crate::session::Event;
use crate::userfile::UserFile;

pub struct Journal {
    pub history: History,
    pub memory: MemoryStore,
    pub memory_on: bool,
    /// `history.json`: never written over while it holds something unread.
    history_file: Option<UserFile>,
    /// Runs already remembered ("<session>/<task>"; ids restart per
    /// session), with the title they were remembered under.
    remembered: HashMap<String, String>,
    /// Bumped on every change, so an open window knows to redraw.
    pub serial: u64,
    /// The last save that failed, for the window to show.
    pub problem: Option<String>,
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
            remembered: HashMap::new(),
            serial: 0,
            problem: None,
            busy: false,
        };
        j.problem = j.read_history().err();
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

    /// What the person should be told, once, about files that could not be
    /// read or were set aside.
    pub fn take_notices(&mut self) -> Vec<String> {
        let history = self.history_file.as_mut().and_then(UserFile::take_notice);
        history.into_iter().chain(self.memory.file.take_notice()).collect()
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
        self.save_history();
        let run = crate::history::run_key(&t.session, &t.task_id);
        if let Some(old) = self.remembered.get(&run).filter(|old| **old != t.title).cloned() {
            self.remembered.insert(run, t.title.clone());
            self.serial += 1;
            match self.memory.retitle(&old, &t.title) {
                Ok(true) => return Some(self.context()),
                Ok(false) => {}
                Err(e) => self.problem = Some(e),
            }
            return None;
        }
        if memory::remembers(t.origin.as_deref(), &t.state, self.memory_on) && !self.remembered.contains_key(&run) {
            self.remembered.insert(run, t.title.clone());
            match self.memory.record(&t.title, now_ms) {
                Ok(true) => return Some(self.context()),
                Ok(false) => {}
                Err(e) => self.problem = Some(e),
            }
        }
        None
    }

    /// A finished command of `session`'s active task.
    pub fn step(&mut self, session: &str, step: Step) {
        if self.history.record(session, step) {
            self.save_history();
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

    /// Forget everything remembered; the `memory.set` text that clears it.
    pub fn clear_memory(&mut self) -> Result<String, String> {
        self.serial += 1;
        self.memory.clear()?;
        Ok(self.context())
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
                    self.save_history();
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
    /// (earlier sessions' too) and in Memory, both saved. Returns the new
    /// `memory.set` text when memory changed.
    pub fn forget_secret(&mut self, secret: &str) -> Option<String> {
        // What the file holds must be masked too, now or once it can be read.
        let read = self.read_history();
        if let Some(f) = &mut self.history_file {
            f.secret(secret);
        }
        if self.history.scrub(secret) || read == Ok(true) {
            self.save_history();
        }
        let secrets = [secret.to_string()];
        for title in self.remembered.values_mut() {
            *title = crate::session::scrubbed(title, &secrets);
        }
        match self.memory.scrub(secret) {
            Ok(true) => {
                self.serial += 1;
                return Some(self.context());
            }
            Ok(false) => {}
            Err(e) => self.problem = Some(e),
        }
        None
    }

    /// The session is gone, and what it was running with it.
    fn session_over(&mut self, now_ms: u64) {
        self.set_busy(false);
        if self.history.stop_unfinished(now_ms) {
            self.save_history();
        }
    }

    fn set_busy(&mut self, busy: bool) {
        if self.busy != busy {
            self.busy = busy;
            self.serial += 1;
        }
    }

    fn save_history(&mut self) {
        self.serial += 1;
        let read = self.read_history();
        if let Some(f) = &mut self.history_file {
            self.problem = read.and_then(|_| self.history.text()).and_then(|text| f.write(&text)).err();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(j.problem.is_none());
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
        assert_eq!(j.clear_memory().unwrap(), "");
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
        assert!(j.problem.is_none() && history.is_file() && memory.is_file());
        (dir, history, memory)
    }

    /// Starts on files that are there and cannot be read (a folder in their
    /// place gives a read error on every OS), which then can be read again.
    fn start_unreadable(history: &std::path::Path, memory: &std::path::Path) -> Journal {
        let away = |p: &std::path::Path| p.with_extension("away");
        for p in [history, memory] {
            std::fs::rename(p, away(p)).unwrap();
            std::fs::create_dir(p).unwrap();
        }
        let j = Journal::new(Some(history.to_path_buf()), MemoryStore::open(memory), true);
        for p in [history, memory] {
            std::fs::remove_dir(p).unwrap();
            std::fs::rename(away(p), p).unwrap();
        }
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
        assert!(j.problem.is_some());
        drop(held);
        assert_eq!([&history, &memory].map(|p| std::fs::read(p).unwrap()), before, "not written over");
        assert!(aside(&history).is_empty() && aside(&memory).is_empty(), "nor moved: they may be good");
        j.task(&up("new", "done", "open paint", Some("user")), 60);
        assert!(j.problem.is_none());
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
            assert!(j.problem.is_none(), "a fresh file is started: {:?}", j.problem);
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
        assert!(j.history.tasks.is_empty() && j.memory.contents.is_empty() && j.problem.is_none());
        assert!(j.take_notices().is_empty());
        assert!(!history.exists() && !memory.exists(), "nothing is written before there is something to keep");
        j.task(&up("1", "active", "open paint", Some("user")), 1);
        assert!(j.problem.is_none() && history.is_file() && memory.is_file());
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
        let away = [&history, &memory].map(|p| (p.clone(), p.with_extension("away")));
        for (p, a) in &away {
            std::fs::rename(p, a).unwrap();
            std::fs::create_dir(p).unwrap();
        }
        j.forget_secret("hunter2x");
        for (p, a) in &away {
            std::fs::remove_dir(p).unwrap();
            std::fs::rename(a, p).unwrap();
        }
        j.task(&up("3", "active", "open paint", Some("user")), 50);
        assert_eq!(titles(&j).len(), 3);
        for p in [&history, &memory] {
            let text = std::fs::read_to_string(p).unwrap();
            assert!(text.contains("log in with") && !text.contains("hunter2x"), "{text}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Clearing Memory forgets the copies set aside too, and what a file that
    /// could not be read held never comes back.
    #[test]
    fn clearing_memory_forgets_all_of_it() {
        let (dir, history, memory) = earlier("clear");
        std::fs::write(&memory, "{nope").unwrap();
        let mut j = Journal::new(Some(history.clone()), MemoryStore::open(&memory), true);
        assert_eq!(aside(&memory).len(), 1);
        j.clear_memory().unwrap();
        assert!(aside(&memory).is_empty() && !memory.exists());
        j.task(&up("1", "active", "I use Teams", Some("user")), 1);
        drop(j);
        let mut j = start_unreadable(&history, &memory);
        assert_eq!(j.clear_memory().unwrap(), "");
        assert!(!memory.exists());
        j.task(&up("2", "active", "open paint", Some("user")), 2);
        assert_eq!(remembered(&MemoryStore::open(&memory)), ["open paint"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
