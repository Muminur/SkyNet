//! A file the app loads, changes and writes back whole (History, Memory).
//! Only a file that is not there counts as empty. One that is there and
//! cannot be read (another program holds it, no permission, a disk error)
//! may be a good one: it is never written over, and each save tries to read
//! it again first. One that reads but cannot be understood (cut short,
//! damaged, from a newer SkyNet) is set aside under another name, and only
//! then is a new one started. One that could not be read and is then gone
//! may be back in a moment (a sync or restore tool swaps it): it counts as
//! unread until it has been away for `AWAY`.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::paths::{write_atomic, write_new};

/// Copies set aside that are kept per file: the oldest, which may be the only
/// full one, and the newest others.
pub const KEEP_ASIDE: usize = 5;

/// A file held for a moment (a virus scanner at sign-in) is waited for the
/// first time it is read, up to this often.
const WAITS: u32 = 4;
const WAIT: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 200 });

/// How long a file that could not be read must be gone before a new one may
/// take its place.
pub const AWAY: Duration = Duration::from_millis(crate::journal::RETRY_MS);

/// What is wrong with the file right now.
#[derive(Debug, Clone, PartialEq)]
pub enum Trouble {
    /// It is there, or was a moment ago, and what it holds is not known.
    Unread(String),
    /// What this run has is not in it yet.
    Unsaved(String),
}

impl Trouble {
    pub fn why(&self) -> &str {
        match self {
            Trouble::Unread(why) | Trouble::Unsaved(why) => why,
        }
    }
}

pub struct UserFile {
    path: PathBuf,
    /// What the file holds is known: it was read, or written by this run.
    /// Until then nothing is written over it.
    known: bool,
    trouble: Option<Trouble>,
    /// When a file that could not be read was first seen gone.
    gone_since: Option<Instant>,
    /// It stayed gone: a new one may be started, but it is still looked for.
    away: bool,
    /// What `remove` could not delete, until it is.
    uncleared: Option<String>,
    /// Waits left for the first read; none after it.
    waits: u32,
    /// Password entries learned while it was not: masked in what it turns
    /// out to hold.
    secrets: Vec<String>,
    /// What the person should know about it, once.
    notice: Option<String>,
    /// The notice that holds only until the file can be used, and those that
    /// no longer do.
    open: Option<String>,
    solved: Vec<String>,
    /// The last trouble logged, so a run of saves logs it once.
    logged: String,
}

impl UserFile {
    pub fn new(path: &Path) -> UserFile {
        UserFile {
            path: path.to_path_buf(),
            known: false,
            trouble: None,
            gone_since: None,
            away: false,
            uncleared: None,
            waits: WAITS,
            secrets: vec![],
            notice: None,
            open: None,
            solved: vec![],
            logged: String::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn trouble(&self) -> Option<&Trouble> {
        self.trouble.as_ref()
    }

    /// The files the person asked to forget that are still there.
    pub fn uncleared(&self) -> Option<&str> {
        self.uncleared.as_deref()
    }

    /// What it holds was read, written by this run, or is not wanted.
    pub fn known(&self) -> bool {
        self.known
    }

    /// Reading, saving or deleting is worth another try.
    pub fn pending(&self) -> bool {
        self.trouble.is_some() || self.away || self.uncleared.is_some()
    }

    /// Before a save, and at start: what the file holds, the first time it
    /// can be read. None when that is known already or there is no file (any
    /// more: one that cannot be understood is set aside here). An error means
    /// the file is there and must not be written over.
    pub fn read<T>(&mut self, parse: impl Fn(&str) -> Result<T, String>) -> Result<Option<T>, String> {
        self.read_waiting(parse, &mut || std::thread::sleep(WAIT))
    }

    fn read_waiting<T>(
        &mut self,
        parse: impl Fn(&str) -> Result<T, String>,
        wait: &mut dyn FnMut(),
    ) -> Result<Option<T>, String> {
        if self.known {
            return Ok(None);
        }
        let mut waits = std::mem::take(&mut self.waits);
        let read = loop {
            match std::fs::read(&self.path) {
                Err(e) if waits > 0 && held(&e) => {
                    waits -= 1;
                    wait();
                }
                r => break r,
            }
        };
        let found = self.understand(read, parse);
        self.trouble = found.as_ref().err().map(|why| Trouble::Unread(why.clone()));
        if found.is_ok() {
            self.solve();
        }
        found
    }

    fn understand<T>(
        &mut self,
        read: std::io::Result<Vec<u8>>,
        parse: impl Fn(&str) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        // (A link to a file that is not there is there itself.)
        if matches!(&read, Err(e) if e.kind() == ErrorKind::NotFound) && !self.exists() {
            if matches!(self.trouble, Some(Trouble::Unread(_))) {
                let since = *self.gone_since.get_or_insert_with(clock);
                if clock().duration_since(since) < AWAY {
                    return Err(format!("{} could not be read and is gone right now", self.path.display()));
                }
                self.away = true;
            }
            return Ok(None);
        }
        (self.gone_since, self.away) = (None, false);
        let bytes = match read {
            Ok(b) => b,
            Err(e) => {
                let why = format!("cannot read {}: {e}", self.path.display());
                self.tell(
                    &why,
                    format!(
                        "SkyNet cannot read {} right now ({e}), so what it holds is not shown. The file is left as it \
                         is, and SkyNet keeps trying to read it.",
                        self.path.display()
                    ),
                    true,
                );
                return Err(why);
            }
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| "it is not text".to_string());
        match text.and_then(|t| parse(t.trim_start_matches('\u{feff}'))) {
            Ok(t) => {
                self.known = true;
                if !self.logged.is_empty() {
                    crate::applog::line(&format!("{} can be read again", self.path.display()));
                }
                Ok(Some(t))
            }
            Err(why) => self.set_aside(&why).map(|()| None),
        }
    }

    /// The passwords to mask in what `read` just returned.
    pub fn take_secrets(&mut self) -> Vec<String> {
        std::mem::take(&mut self.secrets)
    }

    /// A password entry became known.
    pub fn secret(&mut self, secret: &str) {
        if !self.known {
            self.secrets.push(secret.to_string());
        }
    }

    /// Replace the file, after `read`: refused while it holds something that
    /// was not read, even when it came back only now.
    pub fn write(&mut self, text: &str) -> Result<(), String> {
        let saved = if self.known { write_atomic(&self.path, text).map(|()| true) } else { write_new(&self.path, text) };
        let failed = match saved {
            Ok(true) => {
                self.known = true;
                (self.trouble, self.gone_since, self.away) = (None, None, false);
                self.secrets.clear();
                self.solve();
                if self.uncleared.is_some() {
                    self.remove_copies(); // the file itself is replaced
                }
                return Ok(());
            }
            Ok(false) => Trouble::Unread(format!("{} was not read yet, so it is not written over", self.path.display())),
            Err(why) => Trouble::Unsaved(why),
        };
        let why = failed.why().to_string();
        self.trouble = Some(failed);
        Err(why)
    }

    /// Something is at the path, or may be.
    fn exists(&self) -> bool {
        !matches!(std::fs::symlink_metadata(&self.path), Err(e) if e.kind() == ErrorKind::NotFound)
    }

    /// The person asked to forget it: the file goes, and the copies set aside.
    /// `uncleared` names every one that is still there, to be tried again.
    pub fn remove(&mut self) {
        // Whatever it held is not wanted back, even when it cannot be removed now.
        self.known = true;
        (self.trouble, self.gone_since, self.away) = (None, None, false);
        self.secrets.clear();
        self.solve();
        self.delete(std::iter::once(self.path.clone()).chain(self.copies()).collect());
    }

    /// `remove` for the copies only: the file holds what is wanted again.
    pub fn remove_copies(&mut self) {
        self.delete(self.copies());
    }

    fn copies(&self) -> Vec<PathBuf> {
        self.aside().into_iter().map(|(_, p)| p).collect()
    }

    fn delete(&mut self, files: Vec<PathBuf>) {
        let left: Vec<String> = files
            .iter()
            .filter_map(|p| match std::fs::remove_file(p) {
                Err(e) if e.kind() != ErrorKind::NotFound => Some(format!("{} ({e})", p.display())),
                _ => None,
            })
            .collect();
        self.uncleared =
            (!left.is_empty()).then(|| format!("Still on this PC, could not be deleted yet: {}", left.join(", ")));
    }

    /// What the person should be told about the file, once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// Notices taken before that no longer hold.
    pub fn take_solved(&mut self) -> Vec<String> {
        std::mem::take(&mut self.solved)
    }

    /// `for_now`: it holds only until the file can be used.
    fn tell(&mut self, why: &str, notice: String, for_now: bool) {
        if self.logged != why {
            self.solve();
            self.logged = why.to_string();
            self.open = for_now.then(|| notice.clone());
            self.notice = Some(notice);
            crate::applog::line(why);
        }
    }

    /// The trouble told is over: not told any more, or taken back.
    fn solve(&mut self) {
        let Some(open) = self.open.take() else { return };
        if self.notice.as_ref() == Some(&open) {
            self.notice = None;
        } else {
            self.solved.push(open);
        }
    }

    fn aside_prefix(&self) -> String {
        format!("{}.unreadable-", self.path.file_name().and_then(|n| n.to_str()).unwrap_or("file"))
    }

    /// The copies set aside, oldest first.
    fn aside(&self) -> Vec<(u64, PathBuf)> {
        let prefix = self.aside_prefix();
        let entries = self.path.parent().and_then(|d| std::fs::read_dir(d).ok());
        let mut found: Vec<(u64, PathBuf)> = entries
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some((e.file_name().to_str()?.strip_prefix(&prefix)?.parse().ok()?, e.path())))
            .collect();
        found.sort();
        found
    }

    /// `history.json` becomes `history.json.unreadable-<ms since 1970>`.
    fn set_aside(&mut self, why: &str) -> Result<(), String> {
        let mut older = self.aside();
        // After every copy there is, so none is replaced and the order holds.
        let at = crate::history::now_ms().max(older.last().map_or(0, |(n, _)| n.saturating_add(1)));
        let to = self.path.with_file_name(format!("{}{at}", self.aside_prefix()));
        if let Err(e) = std::fs::rename(&self.path, &to) {
            let why = format!("cannot understand {} ({why}), nor set it aside: {e}", self.path.display());
            self.tell(
                &why,
                format!(
                    "SkyNet cannot understand {} and could not set it aside ({e}). The file is left as it is, and \
                     nothing new is saved in it until that works. SkyNet keeps trying.",
                    self.path.display()
                ),
                true,
            );
            return Err(why);
        }
        self.tell(
            &format!("{} set aside as {}: {why}", self.path.display(), to.display()),
            format!(
                "SkyNet could not understand {}, so it starts a new one. The old file was kept as {}.",
                self.path.display(),
                to.display()
            ),
            false,
        );
        let extra = (older.len() + 1).saturating_sub(KEEP_ASIDE);
        for (_, p) in older.drain(..).skip(1).take(extra) {
            let _ = std::fs::remove_file(p);
        }
        Ok(())
    }
}

#[cfg(not(test))]
fn clock() -> Instant {
    Instant::now()
}

#[cfg(test)]
use testclock::now as clock;

/// Time as the tests want it: it stands still until they let it pass.
#[cfg(test)]
pub mod testclock {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    thread_local!(static NOW: Cell<Option<Instant>> = const { Cell::new(None) });

    pub fn now() -> Instant {
        let now = NOW.get().unwrap_or_else(Instant::now);
        NOW.set(Some(now));
        now
    }

    pub fn pass(time: Duration) {
        NOW.set(Some(now() + time));
    }
}

/// Another program has it open, which may pass in a moment. No permission may
/// not, and is not waited for.
fn held(e: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))
        || matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

/// Reads what the app wrote: JSON of at most `version` that has `field`. The
/// reason it is not goes to the log, so it never quotes the file.
pub fn parse_json<T: serde::de::DeserializeOwned>(text: &str, version: u64, field: &str) -> Result<T, String> {
    let bad = |e: serde_json::Error| format!("not what SkyNet writes ({:?} error, line {})", e.classify(), e.line());
    let v: serde_json::Value = serde_json::from_str(text).map_err(bad)?;
    if v.get("version").and_then(|n| n.as_u64()).is_some_and(|n| n > version) {
        return Err("a newer SkyNet wrote it".into());
    }
    if v.get(field).is_none() {
        return Err(format!("it has no {field}"));
    }
    serde_json::from_value(v).map_err(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skynet-app-userfile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn number(text: &str) -> Result<u32, String> {
        text.parse().map_err(|_| "not a number".to_string())
    }

    #[test]
    fn the_oldest_copy_set_aside_and_the_newest_others_are_kept() {
        let dir = temp("bounded");
        let path = dir.join("n.json");
        // Not copies of this file: never touched.
        for other in ["n.json.unreadable-note", "m.json.unreadable-1"] {
            std::fs::write(dir.join(other), "mine").unwrap();
        }
        for i in 0..KEEP_ASIDE + 3 {
            std::fs::write(&path, format!("bad {i}")).unwrap();
            let mut f = UserFile::new(&path);
            assert_eq!(f.read(number), Ok(None));
            assert!(f.take_notice().unwrap().contains("was kept as"));
            assert!(!path.exists());
            let kept: Vec<String> = f.aside().iter().map(|(_, p)| std::fs::read_to_string(p).unwrap()).collect();
            let newest = (i + 2).saturating_sub(KEEP_ASIDE).max(1);
            let expected: Vec<String> =
                std::iter::once(0).chain(newest..=i).map(|n| format!("bad {n}")).collect();
            assert_eq!(kept, expected);
        }
        assert!(dir.join("n.json.unreadable-note").exists() && dir.join("m.json.unreadable-1").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_unread_is_written_over_and_it_is_said_once() {
        let dir = temp("unread");
        let path = dir.join("n.json");
        let mut f = UserFile::new(&path);
        assert_eq!((f.read(number), f.take_notice()), (Ok(None), None), "missing: nothing to say");
        // It appears after all (a sync tool puts it back) and cannot be read.
        std::fs::create_dir(&path).unwrap();
        assert!(f.write("1").is_err());
        assert!(f.read(number).is_err());
        assert!(f.take_notice().unwrap().contains("left as it is"));
        assert!(f.read(number).is_err());
        assert_eq!(f.take_notice(), None, "once");
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "\u{feff}7").unwrap();
        assert!(f.write("1").is_err(), "not read yet");
        assert_eq!(f.read(number), Ok(Some(7)));
        assert_eq!(f.read(number), Ok(None), "known from now on");
        f.write("8").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "8");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A scanner that holds the file for a moment at the start is waited for;
    /// afterwards, and for any other error, nothing waits.
    #[cfg(windows)]
    #[test]
    fn a_file_held_for_a_moment_is_waited_for_once() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("moment");
        let path = dir.join("n.json");
        std::fs::write(&path, "7").unwrap();
        let hold = || Some(std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap());
        let (mut held, mut waits) = (hold(), 0);
        let mut f = UserFile::new(&path);
        let read = f.read_waiting(number, &mut || {
            waits += 1;
            if waits == 2 {
                held = None;
            }
        });
        assert_eq!((read, waits, f.take_notice()), (Ok(Some(7)), 2, None), "read, and nothing to tell");
        // Held on: given up after a few waits, and later reads never wait.
        let _held = hold();
        let (mut f, mut waits) = (UserFile::new(&path), 0);
        assert!(f.read_waiting(number, &mut || waits += 1).is_err());
        assert_eq!(waits, WAITS);
        assert!(f.read_waiting(number, &mut || panic!("a save never waits")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_or_forbidden_file_is_not_waited_for() {
        let dir = temp("no-wait");
        let mut none = || panic!("waited");
        assert_eq!(UserFile::new(&dir.join("n.json")).read_waiting(number, &mut none), Ok(None));
        assert!(UserFile::new(&dir).read_waiting(number, &mut none).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A link whose target is gone (a folder kept elsewhere) is no first
    /// start: said, and never replaced. Reading it says "not found" while the
    /// link is there (Windows: links need rights, so a folder stands in).
    #[test]
    fn a_link_to_a_missing_file_is_unreadable() {
        let dir = temp("link");
        let path = dir.join("n.json");
        std::fs::create_dir(&path).unwrap();
        let not_found = || Err(ErrorKind::NotFound.into());
        let mut f = UserFile::new(&path);
        assert!(f.understand(not_found(), number).is_err());
        assert!(f.take_notice().is_some() && f.write("1").is_err());
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(UserFile::new(&path).understand(not_found(), number), Ok(None), "nothing there: a first start");
        #[cfg(unix)]
        {
            let target = dir.join("elsewhere.json");
            std::os::unix::fs::symlink(&target, &path).unwrap();
            let mut f = UserFile::new(&path);
            assert!(f.read(number).is_err() && f.write("1").is_err());
            std::fs::write(&target, "7").unwrap();
            assert_eq!((f.read(number), f.trouble()), (Ok(Some(7)), None));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_reason_never_quotes_the_file() {
        let v = |text: &str| parse_json::<std::collections::BTreeMap<String, u32>>(text, 1, "tasks").unwrap_err();
        for text in ["{\"tasks\": \"hunter2\"}", "{\"tasks\": hunter2}", "hunter2"] {
            assert!(!v(text).contains("hunter2"), "{}", v(text));
        }
        assert_eq!(v("{\"version\": 2, \"tasks\": 1}"), "a newer SkyNet wrote it");
        assert_eq!(v("{\"version\": 1}"), "it has no tasks");
    }
}
