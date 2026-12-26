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

/// `%USERPROFILE%\.skynet`: the brain's own files.
pub fn brain_home() -> PathBuf {
    home().join(".skynet")
}

pub fn history_file() -> PathBuf {
    local_dir().join("history.json")
}

pub fn memory_file() -> PathBuf {
    local_dir().join("memory.json")
}

/// Write `text` through a temporary file in the same folder, on the disk
/// before it takes the old file's place: a crash or a power loss at any point
/// leaves the old file or the new one, whole. A write that fails (a full
/// disk) leaves the old one.
pub fn write_atomic(path: &Path, text: impl AsRef<[u8]>) -> Result<(), String> {
    // `rename` replaces in one step and keeps the old file when it cannot
    // (Windows' ReplaceFile can fail with neither file at the path).
    write_through(path, text.as_ref(), &|_| Ok(()), |tmp, path| std::fs::rename(tmp, path)).map(|_| ())
}

/// `write_atomic` without the wait for a program that holds the file, for a
/// save that is tried again anyway.
pub fn write_atomic_once(path: &Path, text: impl AsRef<[u8]>) -> Result<(), String> {
    // (An error of no number is not one to wait for.)
    let place = |tmp: &Path, path: &Path| std::fs::rename(tmp, path).map_err(std::io::Error::other);
    write_through(path, text.as_ref(), &|_| Ok(()), place).map(|_| ())
}

/// `write_atomic` for a file that must not be there yet. False, and nothing
/// is changed, when something is: that is found out by the very step that
/// puts the new file in place, so one put there a moment before is safe.
pub fn write_new(path: &Path, text: &str) -> Result<bool, String> {
    write_through(path, text.as_bytes(), &|_| Ok(()), move_new)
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

/// The steps of a save, in their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Create,
    Write,
    Sync,
    Place,
}

/// Waits between the tries to put the new file in place: another program (a
/// virus scan, a backup) may have the old one open for a moment. A quarter of
/// a second in all.
const PLACE_WAITS_MS: [u64; 8] = [1, 4, 16, 32, 48, 48, 48, 48];

/// Windows says another program has the file open: ERROR_SHARING_VIOLATION,
/// ERROR_LOCK_VIOLATION, and ERROR_ACCESS_DENIED for one that is replaced.
fn held(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// A new name for a temporary file of this process, beside `path`.
fn temporary(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    // (Its own number: two threads that save one file never share one.)
    path.with_file_name(format!(".{name}.{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// Whether `name` is a temporary file that another run left for the file
/// called `of` (this one's may be in use): `.<of>.<process>-<number>.tmp`, or
/// `.<of>.<process>.tmp` from the versions up to 0.3.1. `of` may also be a
/// copy of it set aside (`<of>.unreadable-<time>`), which was being masked.
fn is_left_over(name: &str, of: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let id = name.strip_prefix('.').and_then(|r| r.strip_prefix(of)).and_then(|r| r.strip_prefix('.'));
    let Some(mut id) = id.and_then(|r| r.strip_suffix(".tmp")) else { return false };
    if let Some((time, rest)) = id.strip_prefix("unreadable-").and_then(|r| r.split_once('.')) {
        if !digits(time) {
            return false;
        }
        id = rest;
    }
    let (process, number) = id.split_once('-').unwrap_or((id, "0"));
    digits(process) && digits(number) && process != std::process::id().to_string()
}

/// Remove the temporary files a crash left beside `path`: they hold what the
/// file did. Only one SkyNet runs at a time, so none of them is in use.
pub fn remove_left_over(path: &Path) {
    let Some(of) = path.file_name().and_then(|n| n.to_str()) else { return };
    let entries = path.parent().and_then(|d| std::fs::read_dir(d).ok());
    for e in entries.into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_file()) && e.file_name().to_str().is_some_and(|n| is_left_over(n, of)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// False when `place` found something at `path` already. `before` runs ahead
/// of each step (the tests make it fail there).
fn write_through(
    path: &Path,
    text: &[u8],
    before: &dyn Fn(Step) -> std::io::Result<()>,
    place: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<bool, String> {
    use std::io::Write;
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let tmp = temporary(path);
    let written = (|| {
        before(Step::Create)?;
        let mut file = std::fs::File::create(&tmp)?;
        before(Step::Write)?;
        file.write_all(text)?;
        // On the disk before it has the name: without this a power loss after
        // the rename can leave an empty file.
        before(Step::Sync)?;
        file.sync_all()
    })();
    let saved = written.map_err(|e| format!("cannot write {}: {e}", tmp.display())).and_then(|()| {
        let mut waits = PLACE_WAITS_MS.iter();
        loop {
            match before(Step::Place).and_then(|()| place(&tmp, path)) {
                Ok(()) => return Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
                Err(e) => match waits.next().filter(|_| held(&e) && !path.is_dir()) {
                    Some(ms) => std::thread::sleep(std::time::Duration::from_millis(*ms)),
                    None => return Err(format!("cannot save {}: {e}", path.display())),
                },
            }
        }
    });
    if saved != Ok(true) {
        let _ = std::fs::remove_file(&tmp);
    }
    // The new name too (Windows keeps names in its journal).
    #[cfg(unix)]
    if saved == Ok(true) {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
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

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skynet-app-paths-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rename(a: &Path, b: &Path) -> std::io::Result<()> {
        std::fs::rename(a, b)
    }

    const STEPS: [Step; 4] = [Step::Create, Step::Write, Step::Sync, Step::Place];

    /// The new file is on the disk before it takes the old one's place.
    #[test]
    fn a_save_syncs_before_it_replaces() {
        let dir = scratch("order");
        let path = dir.join("n.json");
        let steps = std::cell::RefCell::new(vec![]);
        let note = |s: Step| {
            steps.borrow_mut().push(s);
            Ok(())
        };
        assert_eq!(write_through(&path, b"1", &note, rename), Ok(true));
        assert_eq!(*steps.borrow(), STEPS);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An error at any step leaves the old file whole and nothing beside it.
    #[test]
    fn a_step_that_fails_keeps_the_old_file() {
        let dir = scratch("fails");
        let path = dir.join("n.json");
        write_atomic(&path, "old").unwrap();
        for at in STEPS {
            let fail = |s: Step| if s == at { Err(std::io::Error::other("full")) } else { Ok(()) };
            assert!(write_through(&path, b"new", &fail, rename).unwrap_err().contains("full"), "{at:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "old", "{at:?}");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{at:?}: no temporary file stays");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The process ends at a step (here it unwinds, so nothing is cleaned
    /// up): the old file is whole, and the next save works.
    #[test]
    fn a_crash_at_any_step_keeps_the_old_file() {
        struct Crash;
        for at in STEPS {
            let dir = scratch(&format!("crash-{at:?}"));
            let path = dir.join("n.json");
            write_atomic(&path, "old").unwrap();
            let crash = |s: Step| if s == at { std::panic::resume_unwind(Box::new(Crash)) } else { Ok(()) };
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                write_through(&path, b"new", &crash, rename)
            }));
            assert!(ended.is_err(), "{at:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "old", "{at:?}");
            write_atomic(&path, "newer").unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "newer", "{at:?}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Another program has the file open for a moment: the save waits for it.
    #[cfg(windows)]
    #[test]
    fn a_file_held_for_a_moment_is_replaced_once_it_is_let_go() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("held");
        let path = dir.join("n.json");
        write_atomic(&path, "old").unwrap();
        let hold = || std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        let (held, tries) = (std::cell::RefCell::new(Some(hold())), std::cell::Cell::new(0));
        let let_go = |s: Step| {
            if s == Step::Place {
                tries.set(tries.get() + 1);
                if tries.get() == 3 {
                    held.borrow_mut().take();
                }
            }
            Ok(())
        };
        assert_eq!(write_through(&path, b"new", &let_go, rename), Ok(true));
        assert_eq!((tries.get(), std::fs::read_to_string(&path).unwrap().as_str()), (3, "new"));
        // Held on: an error, and the old file stays.
        let held = hold();
        assert!(write_atomic(&path, "newer").unwrap_err().contains("cannot save"));
        drop(held);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_what_another_run_left_for_this_file_is_removed() {
        let dir = scratch("left-over");
        let path = dir.join("n.json");
        let own = temporary(&path).file_name().unwrap().to_str().unwrap().to_string();
        let copy = dir.join("n.json.unreadable-5");
        let own_copy = temporary(&copy).file_name().unwrap().to_str().unwrap().to_string();
        let kept = [
            "n.json",
            ".n.json.tmp",
            ".n.json.x-1.tmp",
            ".n.json.1-.tmp",
            ".m.json.1-2.tmp",
            "n.json.1.tmp",
            &own,
            // A copy set aside stays, and so does what is not SkyNet's.
            "n.json.unreadable-5",
            &own_copy,
            ".n.json.unreadable-5.tmp",
            ".n.json.unreadable-x.1-2.tmp",
            ".n.json.unreadable-5.x.1-2.tmp",
            ".m.json.unreadable-5.1-2.tmp",
            "report.tmp",
            "~report.1-2.tmp",
        ];
        for name in kept.into_iter().chain([".n.json.1.tmp", ".n.json.1-2.tmp", ".n.json.unreadable-5.1-2.tmp"]) {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        std::fs::create_dir(dir.join(".n.json.3-4.tmp")).unwrap();
        remove_left_over(&path);
        let mut left: Vec<String> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        let mut want: Vec<String> = kept.into_iter().chain([".n.json.3-4.tmp"]).map(String::from).collect();
        left.sort();
        want.sort();
        assert_eq!(left, want);
        let _ = std::fs::remove_dir_all(dir);
    }
}
