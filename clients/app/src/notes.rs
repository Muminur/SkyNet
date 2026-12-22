//! Per-app notes: instructions the model follows in one app only ("in
//! Outlook, sign emails with 'Best, Sam'"). The brain keeps them
//! (`app-notes.json` in its data folder) and sends an app's notes only while
//! that app is the session's target; this module only lists, adds, edits
//! and removes them through the brain's own command, as the Mac does:
//! `skynet-brain notes --json list | add APP TEXT | remove APP`.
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

/// The commands that change line `index` of `app`'s notes to `text`: the
/// brain only adds and removes, so the app's notes are removed and added
/// back in order with the one line changed. Checked first: an edit the brain
/// would refuse never removes anything.
pub fn edit_plan(app: &str, lines: &[String], index: usize, text: &str) -> Result<Vec<Vec<String>>, String> {
    check_app(app)?;
    if index >= lines.len() {
        return Err("That note is gone; refresh and try again.".into());
    }
    let text = text.trim();
    if lines[index] == text {
        return Ok(vec![]);
    }
    let others: Vec<String> = lines.iter().enumerate().filter(|(i, _)| *i != index).map(|(_, l)| l.clone()).collect();
    check_note(text, &others, 0, false)?;
    let mut plan = vec![remove_args(app)];
    for (i, l) in lines.iter().enumerate() {
        plan.push(add_args(app, if i == index { text } else { l }));
    }
    Ok(plan)
}

/// The commands that take line `index` out of `app`'s notes, the others kept
/// in order (removed and added back, as in [`edit_plan`]).
pub fn drop_plan(app: &str, lines: &[String], index: usize) -> Result<Vec<Vec<String>>, String> {
    check_app(app)?;
    if index >= lines.len() {
        return Err("That note is gone; refresh and try again.".into());
    }
    let others = lines.iter().enumerate().filter(|(i, _)| *i != index).map(|(_, l)| add_args(app, l));
    Ok(std::iter::once(remove_args(app)).chain(others).collect())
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
        let a = ask(runner, args);
        if !a.ok {
            return a;
        }
        last = Some(a);
    }
    last.unwrap_or_else(|| ask(runner, &list_args()))
}

/// Run a plan that removes `app`'s notes and adds them back ([`edit_plan`],
/// [`drop_plan`]). If a step fails, the notes go back to `before`: a brain
/// that stops answering halfway never costs the person a note. When even that
/// fails, the error holds the notes, so they can be typed again.
pub fn run_or_restore(runner: &dyn Runner, plan: &[Vec<String>], app: &str, before: &[String]) -> Answer {
    let mut a = run_all(runner, plan);
    if a.ok {
        return a;
    }
    let why = a.error.take().unwrap_or_else(|| "The brain refused the change.".into());
    // Twice: what failed may have been one busy moment (the notes file locked).
    let back = restore(runner, app, before) || restore(runner, app, before);
    a.error = Some(if back {
        format!("{why} The notes are as they were.")
    } else {
        format!("{why} The notes for {app} could not all be put back. They were: {}", before.join(" · "))
    });
    a
}

/// Bring `app`'s notes back to `before`, if they are not. True once they are.
fn restore(runner: &dyn Runner, app: &str, before: &[String]) -> bool {
    let now = ask(runner, &list_args());
    if !now.ok {
        return false;
    }
    let stored = now.app_names().into_iter().find(|a| app_key(a) == app_key(app));
    let lines = stored.as_deref().map(|a| now.lines(a)).unwrap_or(&[]);
    if lines == before {
        return true;
    }
    let mut plan: Vec<Vec<String>> = before.iter().map(|l| add_args(app, l)).collect();
    if !lines.is_empty() {
        plan.insert(0, remove_args(app));
    }
    run_all(runner, &plan).ok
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
        /// The brain stops answering at this call and after it, or only at it.
        gone_from: Option<usize>,
        gone_at: Option<usize>,
    }

    impl Runner for FakeBrain {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            let n = self.calls.lock().unwrap().len();
            if self.gone_from.is_some_and(|g| n >= g) || self.gone_at == Some(n) {
                return Err("The brain did not answer in time.".into());
            }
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
        let a = run_or_restore(&brain, &drop_plan("olk", &before, 1).unwrap(), "olk", &before);
        assert!(a.ok);
        assert_eq!(a.lines("olk"), ["a", "c"]);
        let one = brain_with(&["a"]);
        let a = run_or_restore(&one, &drop_plan("olk", &kept(&one), 0).unwrap(), "olk", &kept(&one));
        assert!(a.ok && a.apps.is_empty(), "the last note takes its app with it");
        assert!(drop_plan("olk", &before, 3).is_err());
    }

    /// An edit removes the app's notes and adds them back: whichever step
    /// fails, no note is lost.
    #[test]
    fn a_failed_edit_puts_the_notes_back() {
        let lines = ["a", "b", "c"];
        for step in 1..=4 {
            let brain = FakeBrain { gone_at: Some(step), ..brain_with(&lines) };
            let before = kept(&brain);
            let a = run_or_restore(&brain, &edit_plan("olk", &before, 1, "B").unwrap(), "olk", &before);
            assert!(!a.ok, "step {step}");
            assert_eq!(kept(&brain), lines, "step {step}");
            assert!(a.error.unwrap().ends_with("The notes are as they were."));
        }
        // One note refused: the same.
        let brain = FakeBrain { fail_on: Some("B"), ..brain_with(&lines) };
        let before = kept(&brain);
        let a = run_or_restore(&brain, &edit_plan("olk", &before, 1, "B").unwrap(), "olk", &before);
        assert_eq!(a.error.as_deref(), Some("refused The notes are as they were."));
        assert_eq!(kept(&brain), lines);
        // The brain gone for good after the removal: the message holds them.
        let brain = FakeBrain { gone_from: Some(2), ..brain_with(&lines) };
        let a = run_or_restore(&brain, &edit_plan("olk", &before, 1, "B").unwrap(), "olk", &before);
        assert!(a.error.unwrap().ends_with("They were: a · b · c"));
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
