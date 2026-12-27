//! Per-app notes: instructions the model follows in one app only ("in
//! Outlook, sign emails with 'Best, Sam'"). The brain keeps them
//! (`app-notes.json` in its data folder) and sends an app's notes only while
//! that app is the session's target; this module only lists, adds, edits
//! and removes them through the brain's own command, as the Mac does:
//! `skynet-brain notes --json list | add APP TEXT | replace APP OLD [NEW] |
//! remove APP`. Each is one change to the brain's file, whole or not at all.
//!
//! Apps are named by their executable ("notepad", "olk") because that is the
//! name the Windows client reports for its target; the window shows each
//! running app's friendly name beside it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

/// The brain's limits (`app_notes.rs`), checked here first for a clear message.
pub const MAX_APPS: usize = 10;
pub const MAX_LINES: usize = 5;
pub const MAX_CHARS: usize = 200;

/// What `notes --json` prints: the outcome, the app the notes are stored
/// under, every app's notes, and whether notes are sent at all.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Answer {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub apps: BTreeMap<String, Vec<String>>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

impl Default for Answer {
    fn default() -> Self {
        Answer { ok: true, error: None, app: None, apps: BTreeMap::new(), enabled: true }
    }
}

impl Answer {
    /// App names in the order the window shows them (any case).
    pub fn app_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.apps.keys().cloned().collect();
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    pub fn lines(&self, app: &str) -> &[String] {
        self.apps.get(app).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// The last JSON line of the command's output (a warning printed before it
/// is skipped), or None.
pub fn parse(output: &str) -> Option<Answer> {
    let last = output.lines().map(str::trim).rfind(|l| l.starts_with('{'))?;
    serde_json::from_str(last).ok()
}

pub fn list_args() -> Vec<String> {
    ["notes", "--json", "list"].map(String::from).to_vec()
}

pub fn add_args(app: &str, note: &str) -> Vec<String> {
    vec!["notes".into(), "--json".into(), "add".into(), app.trim().into(), note.trim().into()]
}

pub fn remove_args(app: &str) -> Vec<String> {
    vec!["notes".into(), "--json".into(), "remove".into(), app.trim().into()]
}

/// One note changed to `new`, or taken out, in one step.
pub fn replace_args(app: &str, old: &str, new: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = ["notes", "--json", "replace", app.trim(), old].map(String::from).to_vec();
    args.extend(new.map(|n| n.trim().to_string()));
    args
}

/// How app names compare, as the brain compares them: case, spaces and a
/// trailing .exe do not matter.
pub fn app_key(name: &str) -> String {
    let k = name.trim().to_lowercase();
    k.strip_suffix(".exe").unwrap_or(&k).trim().to_string()
}

/// The brain reads its options anywhere on the command line (`--json`,
/// `--config`), so an argument that starts with "--" never goes to it.
fn safe_arg(s: &str) -> bool {
    !s.trim().starts_with("--")
}

/// Why `app` cannot be a notes app, if it cannot.
pub fn check_app(app: &str) -> Result<(), String> {
    let app = app.trim();
    if app_key(app).is_empty() {
        return Err("Pick an app first.".into());
    }
    if !safe_arg(app) || app.chars().any(char::is_control) || app.chars().count() > 256 {
        return Err("That app name cannot be used.".into());
    }
    Ok(())
}

/// Why `note` cannot be added to `existing`, if it cannot (the brain checks
/// again; this answers before it runs).
pub fn check_note(note: &str, existing: &[String], apps_with_notes: usize, app_is_new: bool) -> Result<(), String> {
    let note = note.trim();
    if note.is_empty() {
        return Err("Write the note first.".into());
    }
    if note.chars().any(char::is_control) {
        return Err("A note is one line of plain text.".into());
    }
    if !safe_arg(note) {
        return Err("A note cannot start with \"--\".".into());
    }
    if note.chars().count() > MAX_CHARS {
        return Err(format!("A note is at most {MAX_CHARS} characters."));
    }
    if existing.iter().any(|l| l == note) {
        return Err("That app already has this note.".into());
    }
    if existing.len() >= MAX_LINES {
        return Err(format!("An app has at most {MAX_LINES} notes; remove some first."));
    }
    if app_is_new && apps_with_notes >= MAX_APPS {
        return Err(format!("Notes are kept for at most {MAX_APPS} apps; remove one first."));
    }
    Ok(())
}

/// The command that changes line `index` of `app`'s notes to `text`; none when
/// it says that already. Checked first, for a clear message.
pub fn edit_plan(app: &str, lines: &[String], index: usize, text: &str) -> Result<Vec<Vec<String>>, String> {
    let old = note_at(app, lines, index)?;
    let text = text.trim();
    if old == text {
        return Ok(vec![]);
    }
    let others: Vec<String> = lines.iter().enumerate().filter(|(i, _)| *i != index).map(|(_, l)| l.clone()).collect();
    check_note(text, &others, 0, false)?;
    Ok(vec![replace_args(app, old, Some(text))])
}

/// The command that takes line `index` out of `app`'s notes.
pub fn drop_plan(app: &str, lines: &[String], index: usize) -> Result<Vec<Vec<String>>, String> {
    Ok(vec![replace_args(app, note_at(app, lines, index)?, None)])
}

fn note_at<'a>(app: &str, lines: &'a [String], index: usize) -> Result<&'a str, String> {
    check_app(app)?;
    let old = lines.get(index).ok_or("That note is gone; refresh and try again.")?;
    if !safe_arg(old) {
        // (Added in a terminal: the brain would read it as an option.)
        return Err("A note that starts with \"--\" cannot be changed here; remove the app's notes instead.".into());
    }
    Ok(old)
}

/// One running app: its executable's name without .exe, and the name the
/// app gives itself (its file description), when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    pub exe: String,
    pub description: Option<String>,
}

/// An app the window offers: `key` is what the note is stored under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub key: String,
    pub label: String,
}

/// The apps the window offers: the running apps with a visible window, each
/// once, SkyNet itself left out, sorted by the name shown. The shown name is
/// the app's own ("Notepad"), with the executable beside it when that differs
/// ("Outlook (olk)") so two apps with one description stay apart.
pub fn choices(running: &[RunningApp], own: &[&str]) -> Vec<Choice> {
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    for app in running {
        let exe = app.exe.trim();
        let key = app_key(exe);
        if key.is_empty() || own.iter().any(|o| app_key(o) == key) || !seen.insert(key) {
            continue;
        }
        out.push(Choice { key: exe.to_string(), label: label(exe, app.description.as_deref()) });
    }
    out.sort_by_key(|c| c.label.to_lowercase());
    out
}

fn label(exe: &str, description: Option<&str>) -> String {
    match description.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) if app_key(d) == app_key(exe) => d.to_string(),
        Some(d) => format!("{d} ({exe})"),
        None => exe.to_string(),
    }
}

/// How the window names a stored app: its running app's label when it runs.
pub fn display_name(stored: &str, choices: &[Choice]) -> String {
    choices
        .iter()
        .find(|c| app_key(&c.key) == app_key(stored))
        .map(|c| c.label.clone())
        .unwrap_or_else(|| stored.into())
}

/// Runs one brain command and returns its standard output.
pub trait Runner: Send + Sync {
    fn run(&self, args: &[String]) -> Result<String, String>;
}

/// Run each command in turn; the last answer, or the first that failed.
pub fn run_all(runner: &dyn Runner, plan: &[Vec<String>]) -> Answer {
    let mut last = None;
    for args in plan {
        let mut a = ask(runner, args);
        if a.ok && !replaced(args, &a) {
            // A brain from before `replace` lists the notes and says ok.
            (a.ok, a.error) = (false, Some("The brain did not change the note. Restart SkyNet and try again.".into()));
        }
        if !a.ok {
            return a;
        }
        last = Some(a);
    }
    last.unwrap_or_else(|| ask(runner, &list_args()))
}

/// The notes there are after a change that ended with `a`; after a refused
/// one the brain is asked again, for they may have changed outside the
/// window. None: not known.
pub fn stored_after(runner: &dyn Runner, a: &Answer) -> Option<Answer> {
    if a.ok { Some(a.clone()) } else { Some(ask(runner, &list_args())).filter(|now| now.ok) }
}

/// Whether the notes in `a` are as `args`, a `replace`, wanted them (true for
/// any other command).
fn replaced(args: &[String], a: &Answer) -> bool {
    let [_, _, cmd, app, old, new @ ..] = args else { return true };
    if cmd != "replace" {
        return true;
    }
    let stored = a.app_names().into_iter().find(|n| app_key(n) == app_key(app));
    let lines = stored.as_deref().map(|n| a.lines(n)).unwrap_or(&[]);
    !lines.contains(old) && new.iter().all(|n| lines.contains(n))
}

/// One command's answer; a brain that did not answer is an error answer.
pub fn ask(runner: &dyn Runner, args: &[String]) -> Answer {
    match runner.run(args) {
        Ok(out) => parse(&out).unwrap_or_else(|| failed("The brain did not answer. Try again in a moment.")),
        Err(e) => failed(&e),
    }
}

fn failed(why: &str) -> Answer {
    Answer { ok: false, error: Some(why.into()), ..Answer::default() }
}

/// The real brain (`skynet-brain.exe` next to the app) with the settings'
/// environment (never the keys: notes need none), no console window, and a
/// time limit.
pub struct BrainRunner {
    pub exe: PathBuf,
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
}

impl Runner for BrainRunner {
    fn run(&self, args: &[String]) -> Result<String, String> {
        use std::io::Read;
        use std::process::{Command, Stdio};
        let mut cmd = Command::new(&self.exe);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        crate::providers::forget_inherited(&mut cmd);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().map_err(|e| format!("cannot start {}: {e}", self.exe.display()))?;
        let mut stdout = child.stdout.take().ok_or("no brain output")?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = String::new();
            let _ = stdout.read_to_string(&mut out);
            let _ = tx.send(out);
        });
        match rx.recv_timeout(self.timeout) {
            Ok(out) => {
                let _ = child.wait();
                Ok(out)
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                Err("The brain did not answer in time.".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A brain that keeps notes in memory and answers like `notes --json`.
    #[derive(Default)]
    struct FakeBrain {
        apps: Mutex<Vec<(String, Vec<String>)>>,
        calls: Mutex<Vec<Vec<String>>>,
        fail_on: Option<&'static str>,
        /// From before `replace`: an unknown command only lists.
        old: bool,
    }

    impl Runner for FakeBrain {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            assert_eq!(&args[..2], ["notes", "--json"]);
            let mut apps = self.apps.lock().unwrap();
            let mut o = serde_json::json!({"ok": true, "error": null, "app": null, "apps": {}, "enabled": true});
            match args[2].as_str() {
                "add" if Some(args[4].as_str()) == self.fail_on => {
                    o["ok"] = false.into();
                    o["error"] = "refused".into();
                }
                "add" => {
                    let (app, line) = (args[3].clone(), args[4].clone());
                    match apps.iter_mut().find(|(a, _)| app_key(a) == app_key(&app)) {
                        Some((_, l)) => l.push(line),
                        None => apps.push((app.clone(), vec![line])),
                    }
                    o["app"] = app.into();
                }
                "replace" if !self.old => {
                    let (_, l) = apps.iter_mut().find(|(a, _)| app_key(a) == app_key(&args[3])).unwrap();
                    let i = l.iter().position(|x| *x == args[4]).unwrap();
                    match args.get(5) {
                        Some(new) => l[i] = new.clone(),
                        None => drop(l.remove(i)),
                    }
                    apps.retain(|(_, l)| !l.is_empty());
                }
                "remove" => apps.retain(|(a, _)| app_key(a) != app_key(&args[3])),
                _ => {}
            }
            for (a, l) in apps.iter() {
                o["apps"][a] = serde_json::json!(l);
            }
            Ok(format!("warning: something first\n{o}\n"))
        }
    }

    #[test]
    fn parses_the_last_json_line() {
        let out = "note: x\n{\"ok\": true, \"error\": null, \"app\": \"notepad\", \"apps\": {\"notepad\": [\"a\"]}, \
                   \"enabled\": false}\n";
        let a = parse(out).unwrap();
        assert_eq!((a.ok, a.app.as_deref(), a.enabled), (true, Some("notepad"), false));
        assert_eq!(a.lines("notepad"), ["a"]);
        assert_eq!(a.lines("other"), [] as [String; 0]);
        assert_eq!(parse("no json here"), None);
        assert_eq!(parse("{broken"), None);
        let mut b = Answer::default();
        b.apps.insert("olk".into(), vec![]);
        b.apps.insert("Code".into(), vec![]);
        b.apps.insert("notepad".into(), vec![]);
        assert_eq!(b.app_names(), ["Code", "notepad", "olk"]);
    }

    #[test]
    fn arguments_and_checks() {
        assert_eq!(add_args(" notepad ", " Use tabs "), ["notes", "--json", "add", "notepad", "Use tabs"]);
        assert_eq!(remove_args("olk"), ["notes", "--json", "remove", "olk"]);
        assert_eq!(app_key(" Notepad.EXE "), "notepad");
        assert!(check_app("").is_err() && check_app(".exe").is_err());
        assert!(check_app("--config").is_err(), "never read as an option");
        assert!(check_app("notepad").is_ok());
        let two = vec!["a".to_string(), "b".to_string()];
        assert!(check_note("c", &two, 1, false).is_ok());
        assert!(check_note("  ", &two, 1, false).is_err());
        assert!(check_note("a", &two, 1, false).is_err(), "already there");
        assert!(check_note("--json", &two, 1, false).is_err());
        assert!(check_note("two\nlines", &two, 1, false).is_err());
        assert!(check_note(&"x".repeat(MAX_CHARS + 1), &two, 1, false).is_err());
        let five: Vec<String> = (0..MAX_LINES).map(|i| i.to_string()).collect();
        assert!(check_note("new", &five, 1, false).is_err());
        assert!(check_note("new", &[], MAX_APPS, true).is_err());
        assert!(check_note("new", &[], MAX_APPS, false).is_ok());
    }

    #[test]
    fn add_edit_and_remove_through_the_brain() {
        let brain = FakeBrain::default();
        let a = run_all(&brain, &[add_args("notepad", "Use tabs"), add_args("notepad", "Save as UTF-8")]);
        assert!(a.ok);
        assert_eq!(a.lines("notepad"), ["Use tabs", "Save as UTF-8"]);
        let plan = edit_plan("notepad", a.lines("notepad"), 0, " Use spaces ").unwrap();
        let a = run_all(&brain, &plan);
        assert_eq!(a.lines("notepad"), ["Use spaces", "Save as UTF-8"], "order kept");
        assert_eq!(edit_plan("notepad", a.lines("notepad"), 1, "Save as UTF-8").unwrap(), Vec::<Vec<String>>::new());
        assert!(edit_plan("notepad", a.lines("notepad"), 1, "Use spaces").is_err(), "a duplicate removes nothing");
        assert!(edit_plan("notepad", a.lines("notepad"), 7, "x").is_err());
        let before = brain.calls.lock().unwrap().len();
        let a = run_all(&brain, &[remove_args("NOTEPAD.exe")]);
        assert!(a.apps.is_empty());
        assert_eq!(brain.calls.lock().unwrap().len(), before + 1);
        // An empty plan just lists.
        assert!(run_all(&brain, &[]).ok);
        assert_eq!(brain.calls.lock().unwrap().last().unwrap(), &list_args());
    }

    #[test]
    fn a_failed_step_stops_the_plan_and_says_why() {
        let brain = FakeBrain { fail_on: Some("bad"), ..FakeBrain::default() };
        let a = run_all(&brain, &[add_args("x", "bad"), add_args("x", "good")]);
        assert_eq!((a.ok, a.error.as_deref()), (false, Some("refused")));
        assert_eq!(brain.calls.lock().unwrap().len(), 1);
        struct Silent;
        impl Runner for Silent {
            fn run(&self, _: &[String]) -> Result<String, String> {
                Ok(String::new())
            }
        }
        assert!(!ask(&Silent, &list_args()).ok);
        struct Gone;
        impl Runner for Gone {
            fn run(&self, _: &[String]) -> Result<String, String> {
                Err("cannot start skynet-brain.exe".into())
            }
        }
        assert_eq!(ask(&Gone, &list_args()).error.as_deref(), Some("cannot start skynet-brain.exe"));
    }

    fn brain_with(lines: &[&str]) -> FakeBrain {
        let kept = lines.iter().map(|l| l.to_string()).collect();
        FakeBrain { apps: Mutex::new(vec![("olk".into(), kept)]), ..FakeBrain::default() }
    }

    fn kept(b: &FakeBrain) -> Vec<String> {
        b.apps.lock().unwrap().first().map(|(_, l)| l.clone()).unwrap_or_default()
    }

    #[test]
    fn one_note_is_removed_and_the_others_stay() {
        let brain = brain_with(&["a", "b", "c"]);
        let before = kept(&brain);
        let a = run_all(&brain, &drop_plan("olk", &before, 1).unwrap());
        assert!(a.ok);
        assert_eq!(a.lines("olk"), ["a", "c"]);
        let one = brain_with(&["a"]);
        let a = run_all(&one, &drop_plan("olk", &kept(&one), 0).unwrap());
        assert!(a.ok && a.apps.is_empty(), "the last note takes its app with it");
        assert!(drop_plan("olk", &before, 3).is_err());
    }

    /// One command changes a note, so there is no half-way to lose one at.
    #[test]
    fn an_edit_is_one_command() {
        let brain = brain_with(&["a", "b", "c"]);
        let plan = edit_plan("olk", &kept(&brain), 1, " B ").unwrap();
        assert_eq!(plan, [["notes", "--json", "replace", "olk", "b", "B"]]);
        assert!(run_all(&brain, &plan).ok);
        assert_eq!(kept(&brain), ["a", "B", "c"]);
        assert_eq!(drop_plan("olk", &kept(&brain), 0).unwrap(), [["notes", "--json", "replace", "olk", "a"]]);
        let odd = ["--json".to_string()];
        assert!(edit_plan("olk", &odd, 0, "x").is_err() && drop_plan("olk", &odd, 0).is_err(), "never an option");
    }

    /// A brain that does not know the command says ok and changes nothing.
    #[test]
    fn an_older_brain_is_not_taken_at_its_word() {
        let brain = FakeBrain { old: true, ..brain_with(&["a", "b"]) };
        for plan in [edit_plan("olk", &kept(&brain), 1, "B"), drop_plan("olk", &kept(&brain), 1)] {
            let a = run_all(&brain, &plan.unwrap());
            assert!(!a.ok && a.error.is_some());
            assert_eq!(a.lines("olk"), ["a", "b"], "what is stored is shown");
            assert_eq!(stored_after(&brain, &a).unwrap().lines("olk"), ["a", "b"]);
        }
    }

    #[test]
    fn choices_name_running_apps_once_without_skynet() {
        let r = |exe: &str, d: Option<&str>| RunningApp { exe: exe.into(), description: d.map(String::from) };
        let running = [
            r("notepad", Some("Notepad")),
            r("olk", Some("Microsoft Outlook")),
            r("Notepad", Some("Notepad")),
            r("skynet", Some("SkyNet")),
            r("explorer", Some("Windows Explorer")),
            r("Code", Some("Visual Studio Code")),
            r("helper", None),
            r("blank", Some("  ")),
        ];
        let c = choices(&running, &["skynet", "skynet-brain.exe"]);
        let labels: Vec<&str> = c.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "blank",
                "helper",
                "Microsoft Outlook (olk)",
                "Notepad",
                "Visual Studio Code (Code)",
                "Windows Explorer (explorer)"
            ]
        );
        assert_eq!(c[3].key, "notepad", "stored under the executable the client reports");
        assert_eq!(display_name("OLK.exe", &c), "Microsoft Outlook (olk)");
        assert_eq!(display_name("winword", &c), "winword", "not running: the stored name");
    }

    #[test]
    #[cfg(windows)]
    fn a_missing_brain_is_an_error_not_a_hang() {
        let r = BrainRunner {
            exe: PathBuf::from(r"C:\nowhere\skynet-brain.exe"),
            env: vec![],
            timeout: Duration::from_secs(5),
        };
        assert!(r.run(&list_args()).is_err());
    }
}
