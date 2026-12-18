//! `%LOCALAPPDATA%\SkyNet\Logs\app.log`: one line per event worth seeing
//! after the fact (the popover's shows and hides, what the session did with
//! a request). Kept under 256 KiB: a full file starts over.

use std::io::Write;

/// Append one line, with the time in milliseconds first.
pub fn line(what: &str) {
    let dir = crate::paths::logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("app.log");
    let full = std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(!full).write(true).truncate(full).open(&path) {
        let _ = writeln!(f, "{} {what}", crate::history::now_ms());
    }
}
