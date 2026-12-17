//! Per-app notes (`app_notes.py`): short instructions the user wants
//! followed in one app only ("In Mail, sign emails with 'Best, Sam'"). They
//! reach the model only while that app is the session's target app or the
//! frontmost app the client reports, never in another app. One JSON file in
//! the data folder (`app-notes.json`, the same format as Python's), capped
//! so notes cannot crowd the prompt; the gate never reads them.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::pyjson::{PyValue, loads};
use skynet_pycompat::text::{is_printable, strip};

pub const FILE_NAME: &str = "app-notes.json";
pub const MAX_APPS: usize = 10;
pub const MAX_LINES: usize = 5;
pub const MAX_CHARS: usize = 200;
pub const MAX_APP_NAME: usize = 256;
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// How app names compare: case, spaces and a trailing .app or .exe do not
/// matter; otherwise exact, so "Mail" never matches "Mailspring".
pub fn app_key(name: &str) -> String {
    let mut key = strip(name).to_lowercase();
    for suffix in [".app", ".exe"] {
        if let Some(k) = key.strip_suffix(suffix) {
            key = k.to_string();
        }
    }
    strip(&key).to_string()
}

fn check_app(name: &str) -> Result<String, String> {
    if app_key(name).is_empty() {
        return Err("app name is empty".into());
    }
    let name = strip(name);
    if name.chars().count() > MAX_APP_NAME || !is_printable(name) {
        return Err(format!("app name must be printable and at most {MAX_APP_NAME} characters"));
    }
    Ok(name.into())
}

fn check_line(line: &str) -> Result<String, String> {
    let line = strip(line);
    if line.is_empty() {
        return Err("note is empty".into());
    }
    if !is_printable(line) {
        return Err("a note is one line of plain text".into());
    }
    if line.chars().count() > MAX_CHARS {
        return Err(format!("a note is at most {MAX_CHARS} characters"));
    }
    Ok(line.into())
}

pub type Notes = Vec<(String, Vec<String>)>;

pub struct AppNotes {
    pub path: PathBuf,
}

impl AppNotes {
    pub fn in_data_dir(dir: &Path) -> AppNotes {
        AppNotes { path: dir.join(FILE_NAME) }
    }

    /// The stored notes, in file order, capped; an error when unreadable.
    pub fn all(&self) -> Result<Notes, String> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(format!("cannot read {}: {e}", self.path.display())),
        };
        let raw = loads(&text).map_err(|e| format!("cannot read {}: {e}", self.path.display()))?;
        let Some(PyValue::Dict(apps)) = raw.get("apps") else {
            return Err(format!("cannot read {}: no apps table", self.path.display()));
        };
        match raw.get("version") {
            None => {}
            Some(PyValue::Int(v)) if v == "1" => {}
            _ => return Err(format!("cannot read {}: unsupported app-notes version", self.path.display())),
        }
        let mut out: Notes = vec![];
        for (name, lines) in apps {
            let PyValue::List(lines) = lines else { continue };
            if out.len() >= MAX_APPS {
                continue;
            }
            let Ok(name) = check_app(name) else { continue };
            let kept: Vec<String> = lines
                .iter()
                .filter_map(|l| match l {
                    PyValue::Str(s) => check_line(s).ok(),
                    _ => None,
                })
                .take(MAX_LINES)
                .collect();
            if !kept.is_empty() {
                // A repeated name keeps its first place and its last notes, as a dict does.
                match out.iter_mut().find(|(n, _)| *n == name) {
                    Some(slot) => slot.1 = kept,
                    None => out.push((name, kept)),
                }
            }
        }
        Ok(out)
    }

    /// (stored app name, its notes) for `name`, or None; a broken file is no notes.
    pub fn for_app(&self, name: Option<&str>) -> Option<(String, Vec<String>)> {
        let key = app_key(name?);
        if key.is_empty() {
            return None;
        }
        self.all().ok()?.into_iter().find(|(app, _)| app_key(app) == key)
    }

    /// One writer at a time: a lock file next to the notes, held for the
    /// whole read-modify-write (waits up to ten seconds).
    fn locked<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.with_file_name(format!("{FILE_NAME}.lock")))
            .map_err(|e| e.to_string())?;
        let end = Instant::now() + LOCK_WAIT;
        while lock.try_lock().is_err() {
            if Instant::now() >= end {
                return Err("another program kept the per-app notes locked; try again".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        f()
    }

    /// Replace the file atomically (version first, as Python writes it).
    fn write(&self, notes: &Notes) -> Result<(), String> {
        if notes.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
        let mut text = String::from("{\n  \"version\": 1,\n  \"apps\": {\n");
        for (i, (app, lines)) in notes.iter().enumerate() {
            text.push_str(&format!("    {}: [\n", q(app)));
            for (j, l) in lines.iter().enumerate() {
                text.push_str(&format!("      {}{}\n", q(l), if j + 1 < lines.len() { "," } else { "" }));
            }
            text.push_str(&format!("    ]{}\n", if i + 1 < notes.len() { "," } else { "" }));
        }
        text.push_str("  }\n}");
        let tmp = self.path.with_file_name(format!("{FILE_NAME}.{}.tmp", crate::ids::hex128()));
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        let mut last = Ok(());
        for delay in [1u64, 4, 16, 32, 64, 0] {
            last = std::fs::rename(&tmp, &self.path);
            if last.is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(delay));
        }
        let _ = std::fs::remove_file(&tmp);
        last.map_err(|e| e.to_string())
    }

    /// Append one note; the app's stored name (as first added) and its notes.
    pub fn add(&self, app: &str, line: &str) -> Result<(String, Vec<String>), String> {
        let (app, line) = (check_app(app)?, check_line(line)?);
        self.locked(|| {
            let mut notes = self.all()?;
            let i = match notes.iter().position(|(a, _)| app_key(a) == app_key(&app)) {
                Some(i) => i,
                None => {
                    if notes.len() >= MAX_APPS {
                        return Err(format!("notes are kept for at most {MAX_APPS} apps; remove one first"));
                    }
                    notes.push((app.clone(), vec![]));
                    notes.len() - 1
                }
            };
            let stored = notes[i].0.clone();
            if notes[i].1.contains(&line) {
                return Err(format!("{stored} already has that note"));
            }
            if notes[i].1.len() >= MAX_LINES {
                return Err(format!("{stored} already has {MAX_LINES} notes; remove some first"));
            }
            notes[i].1.push(line.clone());
            self.write(&notes)?;
            Ok(notes[i].clone())
        })
    }

    /// Forget every note for `app`; its stored name, or None.
    pub fn remove(&self, app: &str) -> Result<Option<String>, String> {
        if app_key(app).is_empty() {
            return Ok(None);
        }
        self.locked(|| {
            let mut notes = self.all()?;
            let Some(i) = notes.iter().position(|(a, _)| app_key(a) == app_key(app)) else { return Ok(None) };
            let (stored, _) = notes.remove(i);
            self.write(&notes)?;
            Ok(Some(stored))
        })
    }

    pub fn clear(&self) -> Result<(), String> {
        self.locked(|| self.write(&vec![]))
    }
}
