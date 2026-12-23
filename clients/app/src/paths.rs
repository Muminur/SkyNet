//! Where the app keeps its files: settings in `%APPDATA%\SkyNet`, logs in
//! `%LOCALAPPDATA%\SkyNet\Logs`, History, Memory and update downloads in
//! `%LOCALAPPDATA%\SkyNet` (the home folder's `.skynet` off Windows).

use std::path::PathBuf;

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| ".".into())
}

/// `%APPDATA%\SkyNet`: settings and the one-time choices.
pub fn data_dir() -> PathBuf {
    match std::env::var_os("APPDATA") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("SkyNet"),
        _ => home().join(".skynet").join("app"),
    }
}

/// `%LOCALAPPDATA%\SkyNet\Logs`: the brain's log.
pub fn logs_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("SkyNet").join("Logs"),
        _ => home().join(".skynet").join("logs"),
    }
}

/// `%LOCALAPPDATA%\SkyNet\Updates`: a downloaded, verified MSI.
pub fn updates_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("SkyNet").join("Updates"),
        _ => home().join(".skynet").join("updates"),
    }
}

pub fn settings_file() -> PathBuf {
    data_dir().join("settings.json")
}

/// `%LOCALAPPDATA%\SkyNet`: what stays on this PC (History, Memory).
pub fn local_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("SkyNet"),
        _ => home().join(".skynet"),
    }
}

pub fn history_file() -> PathBuf {
    local_dir().join("history.json")
}

pub fn memory_file() -> PathBuf {
    local_dir().join("memory.json")
}

/// Write `text` through a temporary file in the same folder, so a crash
/// never leaves half a file. A write that fails (a full disk) leaves none.
pub fn write_atomic(path: &std::path::Path, text: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    let saved = std::fs::write(&tmp, text)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))
        .and_then(|()| std::fs::rename(&tmp, path).map_err(|e| format!("cannot save {}: {e}", path.display())));
    if saved.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    saved
}
