//! Where the app keeps its files: settings in `%APPDATA%\SkyNet`, logs in
//! `%LOCALAPPDATA%\SkyNet\Logs`, History, Memory and update downloads in
//! `%LOCALAPPDATA%\SkyNet` (the home folder's `.skynet` off Windows).

use std::path::{Path, PathBuf};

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
pub fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    write_through(path, text, |tmp, path| std::fs::rename(tmp, path)).map(|_| ())
}

/// `write_atomic` for a file that must not be there yet. False, and nothing
/// is changed, when something is: that is found out by the very step that
/// puts the new file in place, so one put there a moment before is safe.
pub fn write_new(path: &Path, text: &str) -> Result<bool, String> {
    write_through(path, text, move_new)
}

/// Rename, unless something has the new name.
#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::HSTRING;
    // SAFETY: two strings that live through the call. Without
    // MOVEFILE_REPLACE_EXISTING it fails when `to` exists.
    unsafe { MoveFileExW(&HSTRING::from(from), &HSTRING::from(to), MOVE_FILE_FLAGS(0)) }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF)) // the Win32 code
}

#[cfg(not(windows))]
fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::hard_link(from, to)?; // fails when `to` exists
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// False when `place` found something at `path` already.
fn write_through(
    path: &Path,
    text: &str,
    place: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<bool, String> {
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    let saved = std::fs::write(&tmp, text)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))
        .and_then(|()| match place(&tmp, path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(format!("cannot save {}: {e}", path.display())),
        });
    if saved != Ok(true) {
        let _ = std::fs::remove_file(&tmp);
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool puts the real file back just before the new one is placed.
    #[test]
    fn a_new_file_never_replaces_one_that_is_there() {
        let dir = std::env::temp_dir().join(format!("skynet-app-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("n.json");
        assert_eq!(write_new(&path, "1"), Ok(true));
        assert_eq!(write_new(&path, "2"), Ok(false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1");
        assert_eq!(write_atomic(&path, "3"), Ok(()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "3");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file stays");
        let _ = std::fs::remove_dir_all(dir);
    }
}
