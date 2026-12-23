//! A file the app loads, changes and writes back whole (History, Memory).
//! Only a file that is not there counts as empty. One that is there and
//! cannot be read (another program holds it, no permission, a disk error)
//! may be a good one: it is never written over, and each save tries to read
//! it again first. One that reads but cannot be understood (cut short,
//! damaged, from a newer SkyNet) is set aside under another name, and only
//! then is a new one started.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::paths::write_atomic;

/// Copies set aside that are kept per file: the oldest, which may be the only
/// full one, and the newest others.
pub const KEEP_ASIDE: usize = 5;

/// A file held for a moment (a virus scanner at sign-in) is waited for the
/// first time it is read, up to this often.
const WAITS: u32 = 4;
const WAIT: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 200 });

/// What is wrong with the file right now.
#[derive(Debug, Clone, PartialEq)]
pub enum Trouble {
    /// It is there and what it holds is not known.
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
    /// Waits left for the first read; none after it.
    waits: u32,
    /// Password entries learned while it was not: masked in what it turns
    /// out to hold.
    secrets: Vec<String>,
    /// What the person should know about it, once.
    notice: Option<String>,
    /// The last trouble logged, so a run of saves logs it once.
    logged: String,
}

impl UserFile {
    pub fn new(path: &Path) -> UserFile {
        UserFile {
            path: path.to_path_buf(),
            known: false,
            trouble: None,
            waits: WAITS,
            secrets: vec![],
            notice: None,
            logged: String::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Until this is None again, reading and saving are worth another try.
    pub fn trouble(&self) -> Option<&Trouble> {
        self.trouble.as_ref()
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
        found
    }

    fn understand<T>(
        &mut self,
        read: std::io::Result<Vec<u8>>,
        parse: impl Fn(&str) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let bytes = match read {
            Ok(b) => b,
            // (A link to a file that is not there is there itself.)
            Err(e) if e.kind() == ErrorKind::NotFound && !self.exists() => return Ok(None),
            Err(e) => {
                let why = format!("cannot read {}: {e}", self.path.display());
                self.tell(
                    &why,
                    format!(
                        "SkyNet cannot read {} right now ({e}), so what it holds is not shown. The file is left as it \
                         is, and SkyNet keeps trying to read it.",
                        self.path.display()
                    ),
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
    /// was not read.
    pub fn write(&mut self, text: &str) -> Result<(), String> {
        if !self.known && self.exists() {
            let why = format!("{} was not read yet, so it is not written over", self.path.display());
            self.trouble = Some(Trouble::Unread(why.clone()));
            return Err(why);
        }
        let saved = write_atomic(&self.path, text);
        self.trouble = saved.as_ref().err().map(|why| Trouble::Unsaved(why.clone()));
        if saved.is_ok() {
            self.known = true;
            self.secrets.clear();
        }
        saved
    }

    /// Something is at the path, or may be.
    fn exists(&self) -> bool {
        !matches!(std::fs::symlink_metadata(&self.path), Err(e) if e.kind() == ErrorKind::NotFound)
    }

    /// The person asked to forget it: the file goes, and the copies set aside.
    /// The error names every one that is still there.
    pub fn remove(&mut self) -> Result<(), String> {
        // Whatever it held is not wanted back, even when it cannot be removed now.
        self.known = true;
        self.trouble = None;
        self.secrets.clear();
        let mut left = vec![];
        for p in std::iter::once(self.path.clone()).chain(self.aside().into_iter().map(|(_, p)| p)) {
            match std::fs::remove_file(&p) {
                Err(e) if e.kind() != ErrorKind::NotFound => left.push(format!("{} ({e})", p.display())),
                _ => {}
            }
        }
        if left.is_empty() { Ok(()) } else { Err(format!("Still on this PC, could not be deleted: {}", left.join(", "))) }
    }

    /// What the person should be told about the file, once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    fn tell(&mut self, why: &str, notice: String) {
        if self.logged != why {
            self.logged = why.to_string();
            self.notice = Some(notice);
            crate::applog::line(why);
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
        );
        let extra = (older.len() + 1).saturating_sub(KEEP_ASIDE);
        for (_, p) in older.drain(..).skip(1).take(extra) {
            let _ = std::fs::remove_file(p);
        }
        Ok(())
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
        assert_eq!(f.understand(not_found(), number), Ok(None), "nothing there: a first start");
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
