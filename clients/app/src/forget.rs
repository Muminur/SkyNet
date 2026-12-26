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
//! It goes entry by entry, so one file another program holds costs only that
//! file. What stays is named with the reason in a list (`LIST_NAME`) that the
//! setup's last page points to: the setup itself cannot learn how this went.
//! The folders come from Windows (`known_folder`), never from environment
//! variables, which can say anything, and nothing is removed when they do not
//! look like a user's (`misplaced`). Data in a folder that only a variable
//! leads to is named in the list and stays. Nothing outside the three folders
//! is touched: a link in them is removed, never followed, and a folder that
//! is itself a link is left alone.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const FLAG: &str = "--remove-user-data";

/// The folder under the brain's home that stays.
pub const KEEP_IN_BRAIN_HOME: &str = "models";

/// In `%LOCALAPPDATA%\Temp`: what was removed and what was not. The setup's
/// last page names it (`packaging/windows/theme.wxl`).
pub const LIST_NAME: &str = "SkyNet-data-removal.txt";

/// Waits for one entry another program holds (half a second), and in all (ten).
const ENTRY_WAITS: u32 = 5;
const WAITS: u32 = 100;
const WAIT: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 100 });

/// What was removed, and what is still there and why.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Report {
    pub removed: Vec<String>,
    pub kept: Vec<String>,
    pub failed: Vec<String>,
}

impl Report {
    /// The list as the person reads it. `when`: the date and time.
    pub fn text(&self, when: &str) -> String {
        let mut out = format!("{when}: SkyNet was asked to remove your data from this PC.\r\n");
        for (title, lines) in [
            ("STILL ON THIS PC, could not be removed:", &self.failed),
            ("Removed:", &self.removed),
            ("Kept, not personal data:", &self.kept),
        ] {
            if !lines.is_empty() {
                out += &format!("\r\n{title}\r\n");
                lines.iter().for_each(|l| out += &format!("  {l}\r\n"));
            }
        }
        if self.removed.is_empty() && self.failed.is_empty() {
            out += "\r\nThere was nothing to remove.\r\n";
        }
        out
    }
}

/// The folders of this user that SkyNet's are in, and two that none of them is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// `%APPDATA%`
    Roaming,
    /// `%LOCALAPPDATA%`
    Local,
    /// `%USERPROFILE%`
    Profile,
    /// `C:\Windows`
    Windows,
    /// `C:\Users`
    Users,
}

/// Where Windows says `which` is.
#[cfg(windows)]
pub fn known_folder(which: Known) -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_RoamingAppData, FOLDERID_UserProfiles, FOLDERID_Windows,
        KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };
    let id = match which {
        Known::Roaming => &FOLDERID_RoamingAppData,
        Known::Local => &FOLDERID_LocalAppData,
        Known::Profile => &FOLDERID_Profile,
        Known::Windows => &FOLDERID_Windows,
        Known::Users => &FOLDERID_UserProfiles,
    };
    // SAFETY: `id` is a constant; the string is Windows' own, ends with a
    // zero, and is freed once, after its copy was made.
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)
            .map_err(|e| format!("Windows does not say where the {which:?} folder is: {e}"))?;
        let path = std::ffi::OsString::from_wide(text.as_wide());
        CoTaskMemFree(Some(text.0 as *const _));
        Ok(path.into())
    }
}

/// `path` as it can be compared: links and short names resolved when it is
/// there, in lower case.
fn real(path: &Path) -> PathBuf {
    let found = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = found.to_string_lossy().to_lowercase();
    match (text.strip_prefix(r"\\?\unc\"), text.strip_prefix(r"\\?\")) {
        (Some(share), _) => format!(r"\\{share}").into(),
        (_, Some(plain)) => plain.into(),
        _ => text.into(),
    }
}

/// Why the folder `which` of `all` is not one of a user's own: a wrong
/// setting in Windows, one level off, could name a folder in which "SkyNet"
/// is the installed program or somebody's source code.
fn misplaced(which: Known, all: &[(Known, PathBuf)]) -> Option<String> {
    let dir = &all.iter().find(|(k, _)| *k == which)?.1;
    let (at, data) = (real(dir), |k: Known| matches!(k, Known::Roaming | Known::Local));
    let programs = |p: &Path| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Programs"));
    let clash = all.iter().filter(|(k, _)| *k != which).find(|(k, other)| {
        let other = real(other);
        // Itself, or a folder around it; and neither of the two data folders
        // is in the other. (They are in the profile.)
        (data(which) || !data(*k)) && other.starts_with(&at) || data(which) && data(*k) && at.starts_with(&other)
    });
    match clash {
        Some((k, other)) => {
            Some(format!("{} cannot be the {which:?} folder while {} is the {k:?} folder", dir.display(), other.display()))
        }
        None if data(which) && (programs(dir) || programs(&at)) => {
            Some(format!("{} is for programs, it cannot be the {which:?} folder", dir.display()))
        }
        None => None,
    }
}

/// Remove it all from the folders `known` names (`known_folder`). Nothing at
/// all is removed when one of them is not known or cannot be right. `used`:
/// SkyNet's folders as the app finds them, through the environment. One that
/// is another folder is only named.
pub fn run(
    known: impl Fn(Known) -> Result<PathBuf, String>,
    used: &[PathBuf],
    keys: impl FnOnce() -> Result<usize, String>,
    when: &str,
) -> Result<(), String> {
    let folder = |which| {
        let dir = known(which)?;
        // (A drive's root is nobody's profile.)
        if dir.is_absolute() && dir.parent().is_some() {
            Ok(dir)
        } else {
            Err(format!("{} is not a {which:?} folder", dir.display()))
        }
    };
    let nothing = |e: String| format!("All of it (nothing was removed): {e}");
    let (mut all, mut wrong) = (vec![], vec![]);
    for which in [Known::Local, Known::Roaming, Known::Profile, Known::Windows, Known::Users] {
        match folder(which) {
            Ok(dir) => all.push((which, dir)),
            // Without the local folder there is no place for the list either.
            Err(e) if which == Known::Local => return Err(nothing(e)),
            Err(e) => wrong.push(e),
        }
    }
    if let Some(e) = misplaced(Known::Local, &all) {
        return Err(nothing(e));
    }
    wrong.extend([Known::Roaming, Known::Profile].into_iter().filter_map(|w| misplaced(w, &all)));
    let at = |which| all.iter().find(|(k, _)| *k == which).map(|(_, dir)| dir.clone()).unwrap_or_default();
    let list = at(Known::Local).join("Temp").join(LIST_NAME);
    if !wrong.is_empty() {
        let report = Report { failed: vec![nothing(wrong.join("; "))], ..Report::default() };
        return tell(report, &list, when);
    }
    let own = [at(Known::Roaming).join("SkyNet"), at(Known::Local).join("SkyNet"), at(Known::Profile).join(".skynet")];
    let elsewhere = elsewhere(used, &own);
    run_in(&own[0], &own[1], &own[2], elsewhere, keys, &list, when)
}

/// The folders of `used` that are there and are not in one of `own`.
fn elsewhere(used: &[PathBuf], own: &[PathBuf]) -> Vec<String> {
    let own: Vec<PathBuf> = own.iter().map(|p| real(p)).collect();
    let mut found: Vec<&PathBuf> = vec![];
    for dir in used {
        let gone = matches!(std::fs::symlink_metadata(dir), Err(e) if e.kind() == ErrorKind::NotFound);
        if !gone && !own.iter().any(|o| real(dir).starts_with(o)) && !found.contains(&dir) {
            found.push(dir);
        }
    }
    let why = "an environment variable (APPDATA, LOCALAPPDATA or USERPROFILE) leads SkyNet here, Windows does not: not touched";
    found.into_iter().map(|d| format!("{}: {why}", d.display())).collect()
}

/// `report` in `list`, in place of any older one. An error names what stays.
fn tell(report: Report, list: &Path, when: &str) -> Result<(), String> {
    let written = crate::paths::write_atomic(list, report.text(when));
    let mut left = report.failed;
    left.extend(written.err());
    if left.is_empty() { Ok(()) } else { Err(left.join("; ")) }
}

/// Remove it all: `data` and `local` (each called "SkyNet"), `brain_home`
/// (".skynet") but its `models`, and the saved keys (`keys` says how many
/// there were). Written down in `list`, with what stays `elsewhere`. An error
/// names what stays.
fn run_in(
    data: &Path,
    local: &Path,
    brain_home: &Path,
    elsewhere: Vec<String>,
    keys: impl FnOnce() -> Result<usize, String>,
    list: &Path,
    when: &str,
) -> Result<(), String> {
    // First: should this one not get to its end, the setup's last page points
    // to no list rather than to an older one.
    let _ = std::fs::remove_file(list);
    let mut report = remove_files(data, local, brain_home);
    report.failed.extend(elsewhere);
    match keys() {
        Ok(0) => {}
        Ok(1) => report.removed.push("1 saved key in Windows Credential Manager".into()),
        Ok(n) => report.removed.push(format!("{n} saved keys in Windows Credential Manager")),
        Err(e) => report.failed.push(e),
    }
    tell(report, list, when)
}

/// The files of [`run`]. A folder that is not there is fine.
fn remove_files(data: &Path, local: &Path, brain_home: &Path) -> Report {
    let mut r = Remover { waits: WAITS, deleted: 0, report: Report::default() };
    r.folder(data, "SkyNet", None);
    r.folder(local, "SkyNet", None);
    r.folder(brain_home, ".skynet", Some(KEEP_IN_BRAIN_HOME));
    r.report
}

struct Remover {
    /// Waits left, for all entries together.
    waits: u32,
    /// Files, folders and links deleted so far.
    deleted: u64,
    report: Report,
}

impl Remover {
    fn fail(&mut self, path: &Path, why: impl std::fmt::Display) -> bool {
        self.report.failed.push(format!("{}: {why}", path.display()));
        false
    }

    /// One of SkyNet's own folders, called `name`: everything in it but
    /// `keep`, and the folder itself when nothing is left in it.
    fn folder(&mut self, dir: &Path, name: &str, keep: Option<&str>) {
        let found = std::fs::symlink_metadata(dir);
        if matches!(&found, Err(e) if e.kind() == ErrorKind::NotFound) {
            return;
        }
        let link = found.is_ok_and(|m| m.file_type().is_symlink());
        if link || !dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name)) {
            self.fail(dir, "a link to another place, or not SkyNet's own folder: not touched");
            return;
        }
        let (real, entries) = match std::fs::canonicalize(dir).and_then(|real| Ok((real, list(dir)?))) {
            Ok(found) => found,
            Err(e) => {
                self.fail(dir, e);
                return;
            }
        };
        let (mut gone, mut stays) = (vec![], false);
        for path in entries {
            let before = self.deleted;
            if keep.is_some_and(|k| path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(k))) {
                self.report.kept.push(path.display().to_string());
                stays = true;
            } else if self.entry(&real, &path) {
                gone.push(path.display().to_string());
            } else {
                stays = true;
                // A folder that stays may have lost most of what it held
                // (what stays in it is named).
                match self.deleted - before {
                    0 => {}
                    1 => gone.push(format!("1 item in {}", path.display())),
                    n => gone.push(format!("{n} items in {}", path.display())),
                }
            }
        }
        if !stays && self.delete(dir, |p| std::fs::remove_dir(p)) {
            self.report.removed.push(format!("{} (the whole folder)", dir.display()));
        } else {
            self.report.removed.append(&mut gone);
        }
    }

    /// True once `path`, inside the folder `root` (its real path), is gone.
    fn entry(&mut self, root: &Path, path: &Path) -> bool {
        let meta = match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return true,
            Err(e) => return self.fail(path, e),
            Ok(m) => m,
        };
        // Where it really is, whatever became of the folders above it.
        match path.parent().map(std::fs::canonicalize) {
            Some(Ok(real)) if real.starts_with(root) => {}
            _ => return self.fail(path, "it is not inside SkyNet's folder"),
        }
        if meta.file_type().is_symlink() {
            // The link itself (to a file, or to a folder), never its target.
            return self.delete(path, |p| std::fs::remove_file(p).or_else(|_| std::fs::remove_dir(p)));
        }
        if !meta.is_dir() {
            return self.delete(path, |p| std::fs::remove_file(p));
        }
        let entries = match list(path) {
            Ok(e) => e,
            Err(e) => return self.fail(path, e),
        };
        // (Every one of them, also after one that stays.)
        let stays = entries.iter().filter(|p| !self.entry(root, p)).count();
        stays == 0 && self.delete(path, |p| std::fs::remove_dir(p))
    }

    /// Tried again for a moment while another program has it open: each entry
    /// has its own, so one that stays held does not use up the next one's.
    fn delete(&mut self, path: &Path, remove: impl Fn(&Path) -> std::io::Result<()>) -> bool {
        let mut waits = ENTRY_WAITS;
        loop {
            match remove(path) {
                Ok(()) => {
                    self.deleted += 1;
                    return true;
                }
                Err(e) if e.kind() == ErrorKind::NotFound => return true,
                Err(e) if waits == 0 || self.waits == 0 || !may_pass(&e) => return self.fail(path, e),
                Err(_) => {
                    waits -= 1;
                    self.waits -= 1;
                    std::thread::sleep(WAIT);
                }
            }
        }
    }
}

/// ERROR_ACCESS_DENIED (a file being deleted), ERROR_SHARING_VIOLATION,
/// ERROR_LOCK_VIOLATION; or a file came into the folder meanwhile.
fn may_pass(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) || e.kind() == ErrorKind::DirectoryNotEmpty
}

fn list(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    std::fs::read_dir(dir)?.map(|e| e.map(|e| e.path())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHEN: &str = "2026-07-30 14:05";

    struct Folders {
        root: PathBuf,
        data: PathBuf,
        local: PathBuf,
        home: PathBuf,
    }

    /// Fresh folders in the temporary one, shaped like a profile's.
    fn folders(name: &str) -> Folders {
        let root = std::env::temp_dir().join(format!("skynet-forget-{name}-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let (data, local) = (root.join("Roaming").join("SkyNet"), root.join("Local").join("SkyNet"));
        let home = root.join(".skynet");
        for d in [&data, &local.join("Logs"), &home.join("models").join("parakeet")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(data.join("settings.json"), "{}").unwrap();
        std::fs::write(local.join("history.json"), "[]").unwrap();
        std::fs::write(local.join("Logs").join("app.log"), "x").unwrap();
        std::fs::write(home.join("app-notes.json"), "{}").unwrap();
        std::fs::write(home.join("models").join("parakeet").join("vocab.txt"), "a").unwrap();
        Folders { root, data, local, home }
    }

    #[test]
    fn removes_the_data_but_keeps_models() {
        let f = folders("all");
        let other = f.root.join("Roaming").join("Other");
        std::fs::create_dir_all(&other).unwrap();
        let r = remove_files(&f.data, &f.local, &f.home);
        assert!(r.failed.is_empty() && r.removed.len() == 3 && r.kept.len() == 1, "{r:?}");
        assert!(!f.data.exists() && !f.local.exists());
        assert!(!f.home.join("app-notes.json").exists());
        assert!(f.home.join("models").join("parakeet").join("vocab.txt").exists(), "models stay");
        assert!(other.exists(), "only SkyNet's folders");
        // Again, with nothing left to remove: still fine.
        let r = remove_files(&f.data, &f.local, &f.home);
        assert!(r.failed.is_empty() && r.removed.is_empty() && r.text(WHEN).contains("nothing to remove"));
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn an_empty_brain_home_goes_too() {
        let f = folders("empty");
        std::fs::remove_dir_all(f.home.join("models")).unwrap();
        assert!(remove_files(&f.data, &f.local, &f.home).failed.is_empty());
        assert!(!f.home.exists());
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    /// One file another program holds: it is named, and everything else goes.
    #[cfg(windows)]
    #[test]
    fn a_held_file_costs_only_itself() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = folders("held");
        let log = f.local.join("Logs").join("app.log");
        for name in ["brain.log", "brain.1.log"] {
            std::fs::write(f.local.join("Logs").join(name), "x").unwrap();
        }
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&log).unwrap();
        let out = f.root.join("list.txt");
        let e = run_in(&f.data, &f.local, &f.home, vec![], || Ok(2), &out, WHEN).unwrap_err();
        assert!(e.contains("app.log"), "{e}");
        assert!(!f.data.exists() && !f.local.join("history.json").exists() && log.exists());
        let said = std::fs::read_to_string(&out).unwrap();
        let (left, removed) = said.split_once("Removed:").unwrap();
        assert!(left.contains("STILL ON THIS PC") && left.contains("app.log"), "{said}");
        assert!(removed.contains("2 saved keys") && removed.contains("history.json"), "{said}");
        // The folder stays with that file: what went from it is counted.
        let logs = format!("  2 items in {}\r\n", f.local.join("Logs").display());
        assert!(removed.contains(&logs) && !removed.contains("app.log"), "{said}");
        assert!(said.starts_with(WHEN), "{said}");
        drop(held);
        run_in(&f.data, &f.local, &f.home, vec![], || Ok(0), &out, WHEN).unwrap();
        assert!(!f.local.exists());
        assert!(!std::fs::read_to_string(&out).unwrap().contains("STILL"));
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    /// Files that stay held do not use up the time of those after them.
    #[cfg(windows)]
    #[test]
    fn every_entry_has_its_own_wait() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = folders("budget");
        let hold = |name: &str| {
            let path = f.data.join(name);
            std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(path).unwrap()
        };
        let held = [hold("a"), hold("b"), hold("c")];
        let mut r = Remover { waits: WAITS, deleted: 0, report: Report::default() };
        r.folder(&f.data, "SkyNet", None);
        assert_eq!((r.report.failed.len(), WAITS - r.waits), (3, 3 * ENTRY_WAITS));
        // And there is an end to it, however many there are.
        r.waits = ENTRY_WAITS + 1;
        r.folder(&f.data, "SkyNet", None);
        assert_eq!((r.report.failed.len(), r.waits), (6, 0));
        drop(held);
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    /// The folders `known` names, with a fresh profile's layout under `f`.
    fn profile(f: &Folders, which: Known) -> PathBuf {
        match which {
            Known::Roaming => f.root.join("Roaming"),
            Known::Local => f.root.join("Local"),
            Known::Profile => f.root.clone(),
            Known::Windows => f.root.with_file_name("skynet-forget-windows"),
            Known::Users => f.root.with_file_name("skynet-forget-users"),
        }
    }

    #[test]
    fn nothing_is_removed_unless_every_folder_is_known() {
        let f = folders("known");
        let list = f.root.join("Local").join("Temp").join(LIST_NAME);
        std::fs::create_dir_all(list.parent().unwrap()).unwrap();
        let all_there = || f.data.join("settings.json").exists() && f.local.exists() && f.home.join("app-notes.json").exists();
        for lost in [Known::Roaming, Known::Local, Known::Profile, Known::Windows, Known::Users] {
            for wrong in [Err("no answer".to_string()), Ok(PathBuf::new()), Ok("SkyNet".into()), Ok(root_of(&f.root))] {
                std::fs::write(&list, "older").unwrap();
                let known = |w| if w == lost { wrong.clone() } else { Ok(profile(&f, w)) };
                let e = run(known, &[], || unreachable!("no key goes either"), WHEN).unwrap_err();
                assert!(e.contains("nothing was removed") && all_there(), "{lost:?}: {e}");
                // (Without the local folder nobody knows where the list goes.)
                let said = std::fs::read_to_string(&list).unwrap();
                assert!(lost == Known::Local || said.starts_with(WHEN) && said.contains("STILL ON THIS PC"), "{said}");
            }
        }
        run(|w| Ok(profile(&f, w)), &[], || Ok(1), WHEN).unwrap();
        assert!(!f.data.exists() && !f.local.exists() && f.home.join("models").exists());
        let said = std::fs::read_to_string(&list).unwrap();
        assert!(said.contains("1 saved key") && !said.contains("STILL"), "{said}");
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    /// A whole small disk: Windows, Users and a user's folders, with what is
    /// called like SkyNet's in every one of them.
    fn disk(name: &str) -> (PathBuf, impl Fn(Known) -> PathBuf) {
        let root = std::env::temp_dir().join(format!("skynet-forget-{name}-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let at = {
            let root = root.clone();
            move |which| match which {
                Known::Windows => root.join("Windows"),
                Known::Users => root.join("Users"),
                Known::Profile => root.join("Users").join("me"),
                Known::Roaming => root.join("Users").join("me").join("AppData").join("Roaming"),
                Known::Local => root.join("Users").join("me").join("AppData").join("Local"),
            }
        };
        let (local, roaming) = (at(Known::Local), at(Known::Roaming));
        let mut dirs = vec![root.clone(), local.join("Programs"), roaming.join("Programs"), roaming.join("deep"), local.join("deep")];
        dirs.extend([Known::Windows, Known::Users, Known::Profile, Known::Roaming, Known::Local].map(&at));
        dirs.push(root.join("Users").join("me").join("AppData"));
        for dir in dirs {
            for own in ["SkyNet", ".skynet"] {
                std::fs::create_dir_all(dir.join(own)).unwrap();
                std::fs::write(dir.join(own).join("x"), "x").unwrap();
            }
        }
        (root, at)
    }

    /// Every file under `dir`.
    fn files(dir: &Path) -> Vec<PathBuf> {
        let mut found = vec![];
        for path in list(dir).unwrap() {
            if path.is_dir() { found.extend(files(&path)) } else { found.push(path) }
        }
        found.sort();
        found
    }

    #[test]
    fn folders_that_cannot_be_a_users_own_are_refused() {
        let (root, at) = disk("shapes");
        let list = at(Known::Local).join("Temp").join(LIST_NAME);
        let before = files(&root);
        let app_data = at(Known::Profile).join("AppData");
        let mut shapes = vec![(Known::Profile, at(Known::Users)), (Known::Profile, at(Known::Windows)), (Known::Profile, root.clone())];
        for (which, other) in [(Known::Local, Known::Roaming), (Known::Roaming, Known::Local)] {
            shapes.extend([Known::Profile, Known::Users, Known::Windows, other].map(|w| (which, at(w))));
            shapes.extend([root.clone(), app_data.clone(), at(other).join("deep")].map(|p| (which, p)));
            shapes.extend([at(which).join("Programs"), at(which).join("deep").join("..").join("Programs")].map(|p| (which, p)));
            if cfg!(windows) {
                shapes.push((which, at(Known::Profile).to_string_lossy().to_uppercase().into()));
            }
        }
        for (which, wrong) in shapes {
            let known = |w| Ok(if w == which { wrong.clone() } else { at(w) });
            let e = run(known, &[], || unreachable!("no key goes either"), WHEN).unwrap_err();
            assert!(e.contains("nothing was removed"), "{which:?} at {wrong:?}: {e}");
            // Said in the list, unless the local folder, where that goes, is in doubt.
            assert!(which == Known::Roaming || list.exists() == (which == Known::Profile), "{which:?} at {wrong:?}");
            let _ = std::fs::remove_file(&list);
            assert_eq!(files(&root), before, "{which:?} at {wrong:?}");
        }
        // As they should be: only SkyNet's three go.
        run(|w| Ok(at(w)), &[], || Ok(0), WHEN).unwrap();
        std::fs::remove_file(&list).unwrap();
        assert_eq!(files(&root).len(), before.len() - 3);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// SkyNet was started with other variables: its data there is not
    /// touched, and the list does not say that there was nothing.
    #[test]
    fn data_that_only_the_environment_leads_to_is_named() {
        let f = folders("elsewhere");
        let list = f.root.join("Local").join("Temp").join(LIST_NAME);
        let other = f.root.join("Portable").join("SkyNet");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("settings.json"), "{}").unwrap();
        // Known to Windows too (also inside one, the app's fallback), or not there.
        let same = [f.data.clone(), f.local.clone(), f.home.join("app"), f.root.join("none").join("SkyNet")];
        let used: Vec<PathBuf> = same.iter().chain([&other, &other]).cloned().collect();
        for _ in 0..2 {
            // (The second time nothing is left but that.)
            let e = run(|w| Ok(profile(&f, w)), &used, || Ok(0), WHEN).unwrap_err();
            assert!(e.starts_with(&format!("{}: ", other.display())) && !e.contains("; "), "{e}");
            let said = std::fs::read_to_string(&list).unwrap();
            assert!(said.contains(&format!("STILL ON THIS PC, could not be removed:\r\n  {}", other.display())), "{said}");
            assert!(!said.contains("nothing to remove") && other.join("settings.json").exists() && !f.data.exists());
        }
        run(|w| Ok(profile(&f, w)), &same, || Ok(0), WHEN).unwrap();
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    /// `C:\` or `/`: what a wrong answer may be.
    fn root_of(path: &Path) -> PathBuf {
        path.ancestors().last().unwrap().to_path_buf()
    }

    /// The list of an earlier removal is gone before anything else happens.
    #[test]
    fn an_older_list_is_not_left() {
        let f = folders("older");
        let out = f.root.join("list.txt");
        std::fs::write(&out, "older").unwrap();
        let keys = || {
            assert!(!out.exists());
            Ok(0)
        };
        run_in(&f.data, &f.local, &f.home, vec![], keys, &out, WHEN).unwrap();
        assert!(std::fs::read_to_string(&out).unwrap().starts_with(WHEN));
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    /// (Only asks where they are.)
    #[cfg(windows)]
    #[test]
    fn windows_names_the_folders() {
        let which = [Known::Roaming, Known::Local, Known::Profile, Known::Windows, Known::Users];
        let all = which.map(|w| (w, known_folder(w).unwrap()));
        assert!(all.iter().all(|(_, dir)| dir.is_absolute()));
        // And a usual user's are not refused.
        for which in [Known::Roaming, Known::Local, Known::Profile] {
            assert_eq!(misplaced(which, &all), None);
        }
    }

    #[test]
    fn keys_that_stay_are_told() {
        let f = folders("keys");
        let out = f.root.join("list.txt");
        let e = run_in(&f.data, &f.local, &f.home, vec![], || Err("SkyNet/X stays".into()), &out, WHEN).unwrap_err();
        assert_eq!(e, "SkyNet/X stays");
        let said = std::fs::read_to_string(&out).unwrap();
        assert!(said.contains("STILL ON THIS PC, could not be removed:\r\n  SkyNet/X stays"), "{said}");
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    #[cfg(windows)]
    fn link(at: &Path, to: &Path) {
        // A junction: no right is needed for one.
        let done = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    #[cfg(unix)]
    fn link(at: &Path, to: &Path) {
        std::os::unix::fs::symlink(to, at).unwrap();
    }

    /// Links are never followed: what they lead to is not SkyNet's.
    #[test]
    fn nothing_behind_a_link_is_removed() {
        let f = folders("links");
        let mine = f.root.join("mine");
        let thesis = mine.join("deep").join("thesis.txt");
        std::fs::create_dir_all(mine.join("deep")).unwrap();
        std::fs::write(&thesis, "years").unwrap();
        link(&f.local.join("Logs").join("elsewhere"), &mine);
        link(&f.home.join("also"), &mine);
        let r = remove_files(&f.data, &f.local, &f.home);
        assert!(r.failed.is_empty() && !f.local.exists() && !f.home.join("also").exists(), "{r:?}");
        assert_eq!(std::fs::read_to_string(&thesis).unwrap(), "years");
        // The folder itself is a link: left alone, and said.
        link(&f.local, &mine);
        let r = remove_files(&f.data, &f.local, &f.home);
        assert!(r.failed.len() == 1 && r.failed[0].contains("link"), "{r:?}");
        assert!(thesis.exists());
        std::fs::remove_file(&f.local).or_else(|_| std::fs::remove_dir(&f.local)).unwrap();
        // Nor is any other folder touched, should it ever be asked for.
        let r = remove_files(&mine, &f.local, &f.root);
        assert!(r.failed.len() == 2 && r.removed.is_empty() && thesis.exists(), "{r:?}");
        std::fs::remove_dir_all(&f.root).unwrap();
    }

    #[test]
    fn a_path_outside_the_folder_is_refused() {
        let f = folders("outside");
        let mut r = Remover { waits: 0, deleted: 0, report: Report::default() };
        let real = std::fs::canonicalize(&f.data).unwrap();
        let history = f.local.join("history.json");
        let around = f.data.join("..").join("..").join("Local").join("SkyNet").join("history.json");
        assert!(!r.entry(&real, &history) && !r.entry(&real, &around));
        assert!(history.exists() && r.report.failed.len() == 2);
        std::fs::remove_dir_all(&f.root).unwrap();
    }
}
