//! `skynet --remove-user-data`: what the uninstaller runs when "Remove my
//! data" is ticked in SkyNet-Setup.exe's uninstall page (and only then;
//! never on an upgrade). It removes what SkyNet keeps for this user:
//!
//! - settings and one-time choices (`%APPDATA%\SkyNet`),
//! - History, Memory, logs and update downloads (`%LOCALAPPDATA%\SkyNet`),
//! - the saved API keys (`SkyNet/*` in Windows Credential Manager),
//! - the brain's own files in `%USERPROFILE%\.skynet`, except `models`: a
//!   speech model the setup installed is its own package's to remove, and
//!   one downloaded in Settings is a download, not personal data.
//!
//! Everything it can remove goes; what it cannot (a file in use) is
//! reported and skipped, never a reason to stop the uninstall.

use std::path::Path;

pub const FLAG: &str = "--remove-user-data";

/// The folder under the brain's home that stays.
pub const KEEP_IN_BRAIN_HOME: &str = "models";

/// Remove `data` and `local` entirely and everything in `brain_home` but
/// `models` (and `brain_home` itself once empty). Returns what could not be
/// removed; a folder that is not there is fine.
pub fn remove_files(data: &Path, local: &Path, brain_home: &Path) -> Vec<String> {
    let mut failed = vec![];
    for dir in [data, local] {
        if dir.exists() {
            if let Err(e) = std::fs::remove_dir_all(dir) {
                failed.push(format!("{}: {e}", dir.display()));
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(brain_home) {
        for entry in entries.flatten() {
            if entry.file_name() == KEEP_IN_BRAIN_HOME {
                continue;
            }
            let p = entry.path();
            let r = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            if let Err(e) = r {
                failed.push(format!("{}: {e}", p.display()));
            }
        }
        // Only when nothing is left (no models either).
        let _ = std::fs::remove_dir(brain_home);
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_the_data_but_keeps_models() {
        let root = std::env::temp_dir().join(format!("skynet-forget-{}", std::process::id()));
        let data = root.join("Roaming").join("SkyNet");
        let local = root.join("Local").join("SkyNet");
        let home = root.join(".skynet");
        for d in [&data, &local.join("Logs"), &home.join("models").join("parakeet")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(data.join("settings.json"), "{}").unwrap();
        std::fs::write(local.join("history.json"), "[]").unwrap();
        std::fs::write(home.join("app-notes.json"), "{}").unwrap();
        std::fs::write(home.join("models").join("parakeet").join("vocab.txt"), "a").unwrap();
        let other = root.join("Roaming").join("Other");
        std::fs::create_dir_all(&other).unwrap();

        assert!(remove_files(&data, &local, &home).is_empty());
        assert!(!data.exists() && !local.exists());
        assert!(!home.join("app-notes.json").exists());
        assert!(home.join("models").join("parakeet").join("vocab.txt").exists(), "models stay");
        assert!(other.exists(), "only SkyNet's folders");
        // Again, with nothing left to remove: still fine.
        assert!(remove_files(&data, &local, &home).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_empty_brain_home_goes_too() {
        let root = std::env::temp_dir().join(format!("skynet-forget-empty-{}", std::process::id()));
        let home = root.join(".skynet");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("acting.lock"), "").unwrap();
        assert!(remove_files(&root.join("a"), &root.join("b"), &home).is_empty());
        assert!(!home.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
