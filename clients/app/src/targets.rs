//! The Background picker: the running apps by the names people know them by
//! ("Task Manager"), each with the executable's stem it is stored and bound
//! under ("Taskmgr": `Settings::app`, what `find_target` is given). The
//! friendly name is only ever shown, never stored or matched.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::notes::{RunningApp, app_key};

/// The picker's first row: no app chosen.
pub const CHOOSE: &str = "Choose an open app…";

/// The rows of the picker, side by side.
#[derive(Debug, Clone, PartialEq)]
pub struct Picker {
    /// What each row says: [`CHOOSE`], then one app each.
    pub names: Vec<String>,
    /// What each row stands for ("" for [`CHOOSE`]): the executable stem the
    /// app is stored and bound by.
    pub keys: Vec<String>,
    /// The chosen app's row (0: none).
    pub index: usize,
}

/// The picker for the `running` apps, `own` (SkyNet itself) left out, with
/// the app stored as `selected` chosen. A chosen app that does not run (it
/// closed, or was never opened since) stays chosen as a row of its own, named
/// `closed` (what it was called while it ran) when that is known. An app is
/// named by what it calls itself; two apps that call themselves the same are
/// told apart by their executables: "Windows Terminal (wt)".
pub fn picker(running: &[RunningApp], own: &[&str], selected: &str, closed: Option<&str>) -> Picker {
    let mut rows: Vec<(String, String)> = running
        .iter()
        .filter(|a| !app_key(&a.exe).is_empty() && !own.iter().any(|o| app_key(o) == app_key(&a.exe)))
        .map(|a| (a.exe.clone(), own_name(a)))
        .collect();
    let want = app_key(selected);
    let mut index = rows.iter().position(|(stem, _)| app_key(stem) == want).filter(|_| !want.is_empty()).map_or(0, |i| i + 1);
    if index == 0 && !selected.trim().is_empty() {
        let name = closed.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(selected.trim());
        rows.push((selected.to_string(), name.to_string()));
        index = rows.len();
    }
    tell_apart(&mut rows);
    let mut p = Picker { names: vec![CHOOSE.into()], keys: vec![String::new()], index };
    for (stem, name) in rows {
        p.names.push(name);
        p.keys.push(stem);
    }
    p
}

/// What the app calls itself (its file description), else its executable.
fn own_name(app: &RunningApp) -> String {
    let stem = app.exe.trim().trim_end_matches(".exe");
    app.description.as_deref().map(str::trim).filter(|d| !d.is_empty()).unwrap_or(stem).to_string()
}

/// Apps with one name get their executables beside it.
fn tell_apart(rows: &mut [(String, String)]) {
    let names: Vec<String> = rows.iter().map(|(_, n)| n.to_lowercase()).collect();
    for (i, (stem, name)) in rows.iter_mut().enumerate() {
        if names.iter().filter(|n| **n == names[i]).count() > 1 {
            *name = format!("{name} ({})", stem.trim().trim_end_matches(".exe"));
        }
    }
}

fn seen() -> &'static Mutex<HashMap<String, String>> {
    static SEEN: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    SEEN.get_or_init(Mutex::default)
}

/// Remember what `p` called each app, so one that closes later is still
/// named as it was (`label`). A row that only repeats its executable (a
/// chosen app that is not running, never seen) does not replace a name.
pub fn remember(p: &Picker) {
    let mut seen = seen().lock().unwrap_or_else(|e| e.into_inner());
    for (name, key) in p.names.iter().zip(&p.keys).skip(1) {
        let k = app_key(key);
        if app_key(name) != k || !seen.contains_key(&k) {
            seen.insert(k, name.clone());
        }
    }
}

/// How the person knows the app stored as `stem`: the name the picker last
/// gave it, else the stem as it is stored.
pub fn label(stem: &str) -> String {
    let seen = seen().lock().unwrap_or_else(|e| e.into_inner());
    seen.get(&app_key(stem)).cloned().unwrap_or_else(|| stem.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(exe: &str, description: Option<&str>) -> RunningApp {
        RunningApp { exe: exe.into(), description: description.map(String::from) }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_picker_shows_friendly_names_and_binds_by_the_executable() {
        let running = [
            app("WindowsTerminal", Some("Windows Terminal")),
            app("skynet", Some("SkyNet")),
            app("Taskmgr", Some("Task Manager")),
            app("notepad", Some("Notepad")),
            app("mystery", None),
        ];
        let p = picker(&running, &["skynet"], "", None);
        assert_eq!(p.names, strs(&[CHOOSE, "Windows Terminal", "Task Manager", "Notepad", "mystery"]));
        assert_eq!(p.keys, strs(&["", "WindowsTerminal", "Taskmgr", "notepad", "mystery"]), "stored and bound by the stem");
        assert_eq!(p.index, 0, "nothing chosen");
        // The chosen app (any case, with or without .exe) is its row.
        for stored in ["Taskmgr", "taskmgr", "TASKMGR.exe"] {
            let p = picker(&running, &["skynet"], stored, None);
            assert_eq!((p.index, p.names[p.index].as_str(), p.keys[p.index].as_str()), (2, "Task Manager", "Taskmgr"), "{stored}");
        }
    }

    #[test]
    fn two_apps_with_one_name_are_told_apart_by_their_executables() {
        let running = [
            app("msedge", Some("Microsoft Edge")),
            app("msedge_beta", Some("microsoft edge")),
            app("notepad", Some("Notepad")),
        ];
        let p = picker(&running, &[], "msedge_beta", None);
        assert_eq!(p.names, strs(&[CHOOSE, "Microsoft Edge (msedge)", "microsoft edge (msedge_beta)", "Notepad"]));
        assert_eq!(p.keys, strs(&["", "msedge", "msedge_beta", "notepad"]));
        assert_eq!(p.index, 2);
        // An app with no description is named by its executable, so it
        // meets another app's description under one name too.
        let p = picker(&[app("notepad", None), app("np", Some("Notepad"))], &[], "", None);
        assert_eq!(p.names, strs(&[CHOOSE, "notepad (notepad)", "Notepad (np)"]));
    }

    #[test]
    fn a_chosen_app_that_is_not_running_stays_chosen() {
        let running = [app("notepad", Some("Notepad"))];
        let p = picker(&running, &[], "Taskmgr", Some("Task Manager"));
        assert_eq!(p.names, strs(&[CHOOSE, "Notepad", "Task Manager"]));
        assert_eq!(p.keys, strs(&["", "notepad", "Taskmgr"]), "what is saved is untouched");
        assert_eq!(p.index, 2);
        // Never seen: its stem.
        let p = picker(&running, &[], " Taskmgr ", None);
        assert_eq!((p.names[2].as_str(), p.keys[2].as_str()), ("Taskmgr", " Taskmgr "));
        let p = picker(&[], &[], "", None);
        assert_eq!((p.names, p.keys, p.index), (strs(&[CHOOSE]), strs(&[""]), 0));
    }

    #[test]
    fn an_app_is_named_as_the_picker_last_called_it_even_after_it_closes() {
        // Stems of their own: the names are remembered for the whole process.
        let p = picker(&[app("zz-targets-test", Some("Zed Zed"))], &[], "", None);
        assert_eq!(label("zz-targets-test"), "zz-targets-test", "not seen yet: as stored");
        remember(&p);
        assert_eq!(label("zz-targets-test"), "Zed Zed");
        assert_eq!(label("ZZ-Targets-Test.exe"), "Zed Zed", "found like the brain finds apps");
        // It closed: the picker no longer lists it, the name stays.
        remember(&picker(&[], &[], "zz-targets-test", None));
        assert_eq!(label("zz-targets-test"), "Zed Zed");
        assert_eq!(label(" never seen "), "never seen");
    }
}
