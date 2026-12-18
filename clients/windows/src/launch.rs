//! Finding what `open "name"` can start, pure or plain std: Start menu
//! shortcuts, executables on PATH, and the executable in a browser's
//! registered command. The real launcher (`win::launch`) reads the folders,
//! PATH and registry and starts things with ShellExecuteExW; which name
//! means what is decided in `skynet_client_core::open`.

use std::path::{Path, PathBuf};

use skynet_client_core::open::Shortcut;

/// Folders below a Start menu root that are looked into, at most.
const MAX_DEPTH: usize = 8;
/// Shortcuts listed, at most (a Start menu has a few hundred).
const MAX_SHORTCUTS: usize = 5000;

/// The Start menu roots, in search order: the user's own
/// (%APPDATA%\Microsoft\Windows\Start Menu\Programs), then everyone's
/// (%PROGRAMDATA%\...). `env` answers an environment variable.
pub fn start_menu_roots(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    ["APPDATA", "PROGRAMDATA"]
        .iter()
        .filter_map(|v| env(v).filter(|p| !p.trim().is_empty()))
        .map(|base| Path::new(&base).join(r"Microsoft\Windows\Start Menu\Programs"))
        .collect()
}

/// Every .lnk under `roots` (recursively, any case), root by root in order;
/// within a root, a folder's own shortcuts before its subfolders', each by
/// name. Links and junctions are not followed.
pub fn shortcuts(roots: &[PathBuf]) -> Vec<Shortcut> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<Shortcut>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            let path = e.path();
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                files.push(Shortcut {
                    name: stem.to_string(),
                    path: path.to_string_lossy().into_owned(),
                });
            }
        }
        files.sort_by_key(|s| s.name.to_lowercase());
        dirs.sort();
        out.extend(files);
        if depth < MAX_DEPTH {
            for d in dirs {
                if out.len() >= MAX_SHORTCUTS {
                    return;
                }
                walk(&d, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    for r in roots {
        walk(r, 0, &mut out);
    }
    out.truncate(MAX_SHORTCUTS);
    out
}

/// `name.exe` in the first PATH folder that has it. Only an .exe: never a
/// .bat or .cmd, which would run through cmd.exe; never a relative folder.
pub fn on_path(name: &str, path_var: &str, is_file: &dyn Fn(&Path) -> bool) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.starts_with('.') {
        return None;
    }
    let file = if name.to_ascii_lowercase().ends_with(".exe") {
        name.to_string()
    } else {
        format!("{name}.exe")
    };
    path_var
        .split(';')
        .map(|d| d.trim().trim_matches('"'))
        .filter(|d| Path::new(d).is_absolute())
        .map(|d| Path::new(d).join(&file))
        .find(|p| is_file(p))
        .map(|p| p.to_string_lossy().into_owned())
}

/// The executable of a registered command line
/// (`"C:\Program Files\Google\Chrome\Application\chrome.exe" --flag`).
pub fn command_exe(command: &str) -> Option<String> {
    let c = command.trim();
    let exe = if let Some(rest) = c.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        let low = c.to_ascii_lowercase();
        let end = low.find(".exe").map(|i| i + 4)?;
        &c[..end]
    };
    let exe = exe.trim();
    (!exe.is_empty()).then(|| exe.to_string())
}

/// Same file, any case and either slash.
pub fn same_path(a: &str, b: &str) -> bool {
    let n = |s: &str| s.trim().replace('/', "\\").to_lowercase();
    !a.trim().is_empty() && n(a) == n(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_menu_roots_are_the_users_then_everyones() {
        let env = |v: &str| match v {
            "APPDATA" => Some(r"C:\Users\a\AppData\Roaming".to_string()),
            "PROGRAMDATA" => Some(r"C:\ProgramData".to_string()),
            _ => None,
        };
        let roots = start_menu_roots(&env);
        assert_eq!(roots.len(), 2);
        assert!(roots[0].starts_with(r"C:\Users\a\AppData\Roaming"));
        assert!(roots[0].ends_with(r"Microsoft\Windows\Start Menu\Programs"));
        assert!(roots[1].starts_with(r"C:\ProgramData"));
        assert_eq!(start_menu_roots(&|_| None), Vec::<PathBuf>::new());
    }

    #[test]
    fn shortcuts_are_found_recursively_user_root_first() {
        let base = std::env::temp_dir().join(format!("skynet-lnk-{}", std::process::id()));
        let user = base.join("user");
        let common = base.join("common");
        std::fs::create_dir_all(user.join("Anthropic")).unwrap();
        std::fs::create_dir_all(common.join("Tools").join("Deep")).unwrap();
        std::fs::write(user.join("Anthropic").join("Claude.lnk"), b"").unwrap();
        std::fs::write(user.join("Notes.LNK"), b"").unwrap();
        std::fs::write(user.join("readme.txt"), b"").unwrap();
        std::fs::write(common.join("Claude.lnk"), b"").unwrap();
        std::fs::write(common.join("Tools").join("Deep").join("Paint.lnk"), b"").unwrap();
        let found = shortcuts(&[user.clone(), common.clone(), base.join("missing")]);
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Notes", "Claude", "Claude", "Paint"]);
        assert!(found[1].path.starts_with(&*user.to_string_lossy()), "the user's own Claude first");
        assert!(found[2].path.starts_with(&*common.to_string_lossy()));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn only_an_exe_in_an_absolute_path_folder() {
        let have = |p: &Path| {
            let s = p.to_string_lossy().to_lowercase();
            s == r"c:\windows\system32\notepad.exe" || s == r"c:\tools\notepad.exe" || s == r"rel\calc.exe"
        };
        let path = r"rel;C:\Windows\System32;C:\Tools";
        assert_eq!(on_path("notepad", path, &have).as_deref(), Some(r"C:\Windows\System32\notepad.exe"));
        assert_eq!(on_path("Notepad.exe", path, &have).map(|p| p.to_lowercase()).as_deref(), Some(r"c:\windows\system32\notepad.exe"));
        assert_eq!(on_path("calc", path, &have), None, "a relative PATH entry is skipped");
        assert_eq!(on_path(r"..\notepad", path, &have), None);
        assert_eq!(on_path("", path, &have), None);
        let bat = |p: &Path| p.to_string_lossy().to_lowercase().ends_with(".bat");
        assert_eq!(on_path("setup", r"C:\x", &bat), None, "never a script");
    }

    #[test]
    fn reads_the_executable_of_a_command() {
        assert_eq!(
            command_exe(r#""C:\Program Files\Google\Chrome\Application\chrome.exe" -- "%1""#).as_deref(),
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe")
        );
        assert_eq!(command_exe(r"C:\x\firefox.EXE -url %1").as_deref(), Some(r"C:\x\firefox.EXE"));
        assert_eq!(command_exe("nothing here"), None);
        assert!(same_path(r"C:\X\Chrome.exe", "c:/x/chrome.EXE"));
        assert!(!same_path("", ""));
    }
}
