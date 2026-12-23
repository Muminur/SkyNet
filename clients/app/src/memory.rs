//! Memory: a small local memory of the user's recent tasks and stated
//! preferences ("remember that I use Teams"), as on the Mac. It lives only in
//! `%LOCALAPPDATA%\SkyNet\memory.json` and leaves this PC only inside the
//! planner prompt for the model the user chose (`memory.set`). Settings
//! turns it on or off; the Memory window shows it and clears it.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::userfile::UserFile;

/// The format `memory.json` has.
const VERSION: u32 = 1;
pub const MAX_TASKS: usize = 12;
pub const MAX_PREFERENCES: usize = 12;
pub const MAX_ENTRY_CHARS: usize = 200;
/// Well under the protocol's 2000 characters.
pub const MAX_CONTEXT_CHARS: usize = 1_500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub text: String,
    /// Milliseconds since 1970 (UTC).
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Contents {
    pub version: u32,
    /// Newest first.
    pub tasks: Vec<Entry>,
    pub preferences: Vec<Entry>,
}

impl Default for Contents {
    fn default() -> Self {
        Contents { version: VERSION, tasks: vec![], preferences: vec![] }
    }
}

impl Contents {
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.preferences.is_empty()
    }
}

pub struct MemoryStore {
    /// `memory.json`: never written over while it holds something unread.
    pub file: UserFile,
    pub contents: Contents,
}

impl MemoryStore {
    /// The store at `path`, read now (empty when there is no file, and until
    /// one that cannot be read now can be: `file` has the notice).
    pub fn open(path: &Path) -> MemoryStore {
        let mut m = MemoryStore { file: UserFile::new(path), contents: Contents::default() };
        let _ = m.read();
        m
    }

    /// Unless it is known: what the file holds goes below what this run
    /// remembered. True when it was read now.
    fn read(&mut self) -> Result<bool, String> {
        let parse = |t: &str| crate::userfile::parse_json::<Contents>(t, VERSION.into(), "tasks");
        let Some(mut older) = self.file.read(parse)? else { return Ok(false) };
        mask(&mut older, &self.file.take_secrets());
        merge(&mut self.contents.tasks, older.tasks, MAX_TASKS);
        merge(&mut self.contents.preferences, older.preferences, MAX_PREFERENCES);
        Ok(true)
    }

    /// Record a task the user asked for, and the preference it states, if any.
    /// False when nothing was kept (it looked like a secret, or was empty).
    pub fn record(&mut self, task: &str, now_ms: u64) -> Result<bool, String> {
        let Some(t) = clean(task) else { return Ok(false) };
        remember(&mut self.contents.tasks, t, now_ms, MAX_TASKS);
        if let Some(p) = stated_preference(task).and_then(|p| clean(&p)) {
            remember(&mut self.contents.preferences, p, now_ms, MAX_PREFERENCES);
        }
        self.save()?;
        Ok(true)
    }

    /// A task recorded as `old` is known as `new` now (its words held a
    /// password entry): the task and the preference it stated are kept under
    /// the new words, or dropped when nothing is left to keep. True when
    /// anything changed (and was saved).
    pub fn retitle(&mut self, old: &str, new: &str) -> Result<bool, String> {
        let mut changed = false;
        let pairs = [
            (&mut self.contents.tasks, clean(old), clean(new)),
            (
                &mut self.contents.preferences,
                stated_preference(old).and_then(|p| clean(&p)),
                stated_preference(new).and_then(|p| clean(&p)),
            ),
        ];
        for (list, old, new) in pairs {
            let Some(old) = old else { continue };
            for e in list.iter_mut().filter(|e| e.text == old) {
                e.text = new.clone().unwrap_or_default();
                changed = true;
            }
            list.retain(|e| !e.text.is_empty());
        }
        if changed {
            self.save()?;
        }
        Ok(changed)
    }

    /// `secret` (a password entry's text) masked in every task and
    /// preference kept; saved when anything changed. True then.
    pub fn scrub(&mut self, secret: &str) -> Result<bool, String> {
        let read = self.read();
        self.file.secret(secret);
        let changed = mask(&mut self.contents, &[secret.to_string()]);
        // What was read now had the passwords from before masked: saved too.
        if changed || read == Ok(true) {
            self.save()?;
            return Ok(true);
        }
        read
    }

    /// Reads, saves and clears again after trouble. True when it was saved.
    pub fn retry(&mut self) -> Result<bool, String> {
        if self.file.uncleared().is_some() {
            if self.contents.is_empty() {
                self.clear();
                return Ok(false);
            }
            // What is remembered since goes over the file by the save below.
            if self.file.trouble().is_none() {
                self.file.remove_copies();
            }
        }
        // An empty memory is saved too when the file is known: what was
        // dropped from it is still in there.
        let unsaved = self.file.known() && self.file.trouble().is_some();
        let read = self.read()?;
        // Nothing to save over a file that was not read: none is made.
        if read || unsaved || (!self.file.known() && !self.contents.is_empty()) {
            self.save()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.read()?;
        let text = serde_json::to_string_pretty(&self.contents).map_err(|e| e.to_string())?;
        self.file.write(&text)
    }

    /// Forget everything: the file goes too, and any copy of it set aside.
    /// What cannot be deleted now (`UserFile::uncleared`) `retry` deletes.
    pub fn clear(&mut self) {
        self.contents = Contents::default();
        self.file.remove();
    }

    /// The short context the planner gets ("" when empty).
    pub fn context(&self) -> String {
        context(&self.contents)
    }
}

fn remember(list: &mut Vec<Entry>, text: String, at_ms: u64, max: usize) {
    list.retain(|e| e.text.to_lowercase() != text.to_lowercase());
    list.insert(0, Entry { text, at_ms });
    list.truncate(max);
}

/// `older` entries below the ones in `list`, without repeats.
fn merge(list: &mut Vec<Entry>, older: Vec<Entry>, max: usize) {
    for e in older {
        if !list.iter().any(|n| n.text.to_lowercase() == e.text.to_lowercase()) {
            list.push(e);
        }
    }
    list.truncate(max);
}

/// `secrets` masked in every entry. True when anything changed.
fn mask(c: &mut Contents, secrets: &[String]) -> bool {
    let mut changed = false;
    for e in c.tasks.iter_mut().chain(c.preferences.iter_mut()) {
        let new = crate::session::scrubbed(&e.text, secrets);
        if new != e.text {
            e.text = new;
            changed = true;
        }
    }
    changed
}

pub fn context(c: &Contents) -> String {
    if c.is_empty() {
        return String::new();
    }
    let mut lines = vec![];
    if !c.preferences.is_empty() {
        let p: Vec<&str> = c.preferences.iter().map(|e| e.text.as_str()).collect();
        lines.push(format!("Stated preferences: {}", p.join(" | ")));
    }
    if !c.tasks.is_empty() {
        let t: Vec<&str> = c.tasks.iter().map(|e| e.text.as_str()).collect();
        lines.push(format!("Recent tasks (newest first): {}", t.join(" | ")));
    }
    lines.join("\n").chars().take(MAX_CONTEXT_CHARS).collect()
}

/// "Remember that I use Teams", "I prefer dark mode", "always reply in French".
pub fn stated_preference(text: &str) -> Option<String> {
    let t = text.trim();
    let lower = t.to_lowercase();
    for p in ["remember that ", "remember: ", "remember "] {
        if lower.starts_with(p) && t.is_char_boundary(p.len()) {
            return Some(t[p.len()..].to_string());
        }
    }
    let stated =
        ["i prefer ", "i always ", "i never ", "i like ", "i use ", "call me ", "always ", "never ", "my name is "];
    stated.iter().any(|p| lower.starts_with(p)).then(|| t.to_string())
}

/// One line, capped, with anything that looks like a key or password dropped.
pub fn clean(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    if ["password", "passcode", "api key", "secret", "token"].iter().any(|w| lower.contains(w)) {
        return None;
    }
    let words: Vec<&str> = text.split_whitespace().filter(|w| !looks_secret(w)).collect();
    let t = words.join(" ");
    (!t.is_empty()).then(|| t.chars().take(MAX_ENTRY_CHARS).collect())
}

/// A long run of letters and digits (with - _ . / + =): a key, not a word.
pub fn looks_secret(word: &str) -> bool {
    let core = word.trim_matches(|c: char| c.is_ascii_punctuation());
    core.chars().count() >= 20
        && core.chars().all(|c| c.is_alphanumeric() || "-_./+=".contains(c))
        && core.chars().any(|c| c.is_numeric())
        && core.chars().any(|c| c.is_alphabetic())
}

/// Which task updates go into memory: only tasks the user started (typed or
/// re-activated, origin "user"), when they become active, with memory on. A
/// task the model added never becomes a stored task or preference.
pub fn remembers(origin: Option<&str>, state: &str, memory_on: bool) -> bool {
    memory_on && origin == Some("user") && state == "active"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("skynet-app-memory-{name}-{}", std::process::id())).join("memory.json")
    }

    #[test]
    fn records_tasks_and_preferences_newest_first_without_repeats() {
        let path = temp("record");
        let mut m = MemoryStore::open(&path);
        assert!(m.contents.is_empty());
        assert_eq!(m.context(), "");
        m.record("open the report", 1).unwrap();
        m.record("Remember that I use Teams", 2).unwrap();
        m.record("OPEN THE REPORT", 3).unwrap();
        let tasks: Vec<&str> = m.contents.tasks.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(tasks, ["OPEN THE REPORT", "Remember that I use Teams"]);
        assert_eq!(m.contents.preferences[0].text, "I use Teams");
        assert_eq!(
            m.context(),
            "Stated preferences: I use Teams\nRecent tasks (newest first): OPEN THE REPORT | Remember that I use Teams"
        );
        // It is on disk, and reads back.
        assert_eq!(MemoryStore::open(&path).contents, m.contents);
        for i in 0..20 {
            m.record(&format!("task {i}"), 10 + i).unwrap();
        }
        assert_eq!(m.contents.tasks.len(), MAX_TASKS);
        assert_eq!(m.contents.tasks[0].text, "task 19");
        m.clear();
        assert!(m.contents.is_empty() && !path.exists());
        assert!(MemoryStore::open(&path).contents.is_empty());
        m.clear(); // twice is fine
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn secrets_are_never_kept() {
        assert_eq!(clean("my password is hunter2"), None);
        assert_eq!(clean("use the API key now"), None);
        assert_eq!(clean("log in with sk-abc123def456ghi789jkl please").as_deref(), Some("log in with please"));
        assert_eq!(clean("   "), None);
        assert_eq!(clean(&"x".repeat(300)).unwrap().chars().count(), MAX_ENTRY_CHARS);
        assert!(!looks_secret("internationalization"), "a long word without digits");
        let path = temp("secret");
        let mut m = MemoryStore::open(&path);
        assert!(!m.record("type my passcode 1234", 1).unwrap());
        assert!(m.contents.is_empty() && !path.exists());
    }

    #[test]
    fn preferences_and_policy() {
        assert_eq!(stated_preference("remember: dark mode").as_deref(), Some("dark mode"));
        assert_eq!(stated_preference("Always reply in French").as_deref(), Some("Always reply in French"));
        assert_eq!(stated_preference("open notepad"), None);
        assert!(remembers(Some("user"), "active", true));
        assert!(!remembers(Some("model"), "active", true), "the model's tasks are never remembered");
        assert!(!remembers(None, "active", true), "unknown origin: not remembered");
        assert!(!remembers(Some("user"), "done", true));
        assert!(!remembers(Some("user"), "active", false), "memory off");
    }

    #[test]
    fn context_is_capped() {
        let mut c = Contents::default();
        for i in 0..MAX_TASKS {
            c.tasks.push(Entry { text: format!("{i}{}", "y".repeat(190)), at_ms: 0 });
        }
        assert_eq!(context(&c).chars().count(), MAX_CONTEXT_CHARS);
    }
}
