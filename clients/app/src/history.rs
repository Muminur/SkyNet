//! History: the tasks SkyNet ran, newest first, each with the lines it
//! executed, kept on this PC only (`%LOCALAPPDATA%\SkyNet\history.json`),
//! as the Mac keeps `history.json`. The newest 200 finished tasks stay,
//! plus this session's unfinished ones; the window shows them a page at a
//! time. Everything here is plain data and text, tested on any OS.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// The format `history.json` has.
const VERSION: u32 = 1;
/// Finished tasks kept (as on the Mac).
pub const KEEP: usize = 200;
/// Steps kept per task: a runaway task never grows the file without end.
pub const MAX_STEPS: usize = 300;
/// How many of them are the task's first ones. The others are its newest:
/// how it ended is never what is left out.
pub const FIRST_STEPS: usize = 100;
/// Tasks per page in the History window.
pub const PAGE: usize = 25;

/// One executed line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub cmd_id: String,
    pub line: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The command's six clocks added up (`clock.report`), in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskRecord {
    /// Unique across sessions (the brain numbers tasks from 1 in each).
    pub id: String,
    /// "<brain session>/<task id>": where this session's updates land.
    pub run: String,
    pub title: String,
    /// active | queued | done | stopped
    pub state: String,
    /// Milliseconds since 1970 (UTC).
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub mode: String,
    pub notes: Vec<String>,
    /// The first `FIRST_STEPS` and the newest others.
    pub steps: Vec<Step>,
    /// Steps that ran between those two and are not kept.
    #[serde(skip_serializing_if = "none_omitted")]
    pub omitted: usize,
}

fn none_omitted(n: &usize) -> bool {
    *n == 0
}

impl TaskRecord {
    /// Every step it ran, kept or not.
    pub fn ran(&self) -> usize {
        self.steps.len() + self.omitted
    }

    /// Where in `steps` the omitted ones are missing, and what to say there.
    pub fn gap(&self) -> Option<(usize, String)> {
        let n = self.omitted;
        let (s, were) = if n == 1 { ("", "is") } else { ("s", "are") };
        (n > 0).then(|| (FIRST_STEPS.min(self.steps.len()), format!("{n} action{s} here {were} not kept in History")))
    }

    pub fn finished(&self) -> bool {
        matches!(self.state.as_str(), "done" | "stopped")
    }

    /// Seconds it ran (until `now_ms` while unfinished).
    pub fn duration_ms(&self, now_ms: u64) -> u64 {
        self.ended_ms.unwrap_or(now_ms).saturating_sub(self.started_ms)
    }
}

/// One `task.updated`, as the session reports it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskUpdate {
    pub session: String,
    pub task_id: String,
    pub title: String,
    pub state: String,
    /// "user" or "model"; None from older brains.
    pub origin: Option<String>,
    /// Some when the update carries the task's notes.
    pub notes: Option<Vec<String>>,
    /// The session's mode ("dry-run", "background", "guide").
    pub mode: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    version: u32,
    tasks: Vec<TaskRecord>,
}

/// `File` as it is written, without a copy of the tasks.
#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    tasks: Vec<&'a TaskRecord>,
}

/// A page of the (filtered) history.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<'a> {
    pub tasks: Vec<&'a TaskRecord>,
    /// Zero-based, clamped to the pages there are.
    pub page: usize,
    /// At least 1.
    pub pages: usize,
    /// Matching tasks on all pages.
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct History {
    /// Newest first. Shared, so that a copy to save is cheap: a task is
    /// copied only when it changes while such a copy is being written.
    pub tasks: Vec<Arc<TaskRecord>>,
}

pub fn run_key(session: &str, task: &str) -> String {
    format!("{session}/{task}")
}

impl History {
    /// Applies a task update. A task first seen gets a new record (its own
    /// id, start time and mode) even when an older session used the same id.
    pub fn update(&mut self, t: &TaskUpdate, now_ms: u64) {
        let key = run_key(&t.session, &t.task_id);
        let done = matches!(t.state.as_str(), "done" | "stopped");
        if let Some(r) = self.tasks.iter_mut().find(|r| r.run == key).map(Arc::make_mut) {
            r.state = t.state.clone();
            r.title = t.title.clone();
            if let Some(n) = &t.notes {
                r.notes = n.clone();
            }
            if done {
                r.ended_ms = r.ended_ms.or(Some(now_ms));
            } else {
                r.ended_ms = None; // re-activated
            }
        } else {
            self.tasks.insert(
                0,
                Arc::new(TaskRecord {
                    id: format!("{now_ms}-{key}"),
                    run: key,
                    title: t.title.clone(),
                    state: t.state.clone(),
                    started_ms: now_ms,
                    ended_ms: done.then_some(now_ms),
                    mode: t.mode.clone(),
                    notes: t.notes.clone().unwrap_or_default(),
                    steps: vec![],
                    omitted: 0,
                }),
            );
        }
        self.retain(&t.session);
    }

    /// Keep this session's unfinished tasks and the newest `KEEP` others. An
    /// unfinished task of an earlier session (the app or the brain quit
    /// mid-task) never finishes, so it counts like a finished one.
    pub fn retain(&mut self, session: &str) {
        let prefix = run_key(session, "");
        let mut kept = 0;
        self.tasks.retain(|t| {
            if !t.finished() && t.run.starts_with(&prefix) {
                return true;
            }
            kept += 1;
            kept <= KEEP
        });
    }

    /// No session runs these any more (the app or the brain quit mid-task, or
    /// a new session took over): every unfinished task is stopped. It ended
    /// before the task after it started, and by `now_ms`. True when any was.
    pub fn stop_unfinished(&mut self, now_ms: u64) -> bool {
        let (mut by, mut changed) = (now_ms, false);
        for t in &mut self.tasks {
            if !t.finished() {
                let t = Arc::make_mut(t);
                t.state = "stopped".into();
                t.ended_ms = Some(by.max(t.started_ms));
                changed = true;
            }
            by = by.min(t.started_ms); // newest first
        }
        changed
    }

    /// The active task of this session (never a stale one from history).
    fn active(&mut self, session: &str) -> Option<&mut TaskRecord> {
        let prefix = run_key(session, "");
        self.tasks.iter_mut().find(|t| t.state == "active" && t.run.starts_with(&prefix)).map(Arc::make_mut)
    }

    /// A finished command, as a step of this session's active task; the same
    /// command id again replaces its step. A task that has `MAX_STEPS` gives
    /// up the oldest one after its first `FIRST_STEPS` for it. False when no
    /// task is active.
    pub fn record(&mut self, session: &str, step: Step) -> bool {
        let Some(t) = self.active(session) else { return false };
        match t.steps.iter().position(|s| s.cmd_id == step.cmd_id) {
            Some(i) => t.steps[i] = step,
            None => {
                if t.steps.len() >= MAX_STEPS {
                    t.steps.remove(FIRST_STEPS);
                    t.omitted += 1;
                }
                t.steps.push(step);
            }
        }
        true
    }

    /// A command's clocks, on its step in this session's tasks (finished
    /// ones too: the report comes after the result). False when no step has
    /// that command id.
    pub fn clock(&mut self, session: &str, cmd_id: &str, ms: f64) -> bool {
        let prefix = run_key(session, "");
        for t in self.tasks.iter_mut().filter(|t| t.run.starts_with(&prefix)) {
            // (Newest first: the report is about a step that just ran.)
            if let Some(i) = t.steps.iter().rposition(|s| s.cmd_id == cmd_id) {
                Arc::make_mut(t).steps[i].ms = Some(ms);
                return true;
            }
        }
        false
    }

    pub fn get(&self, id: &str) -> Option<&TaskRecord> {
        self.tasks.iter().find(|t| t.id == id).map(Arc::as_ref)
    }

    /// Tasks whose title contains `query` (any case); all for a blank query.
    pub fn filter(&self, query: &str) -> Vec<&TaskRecord> {
        let q = query.trim().to_lowercase();
        self.tasks.iter().filter(|t| q.is_empty() || t.title.to_lowercase().contains(&q)).map(Arc::as_ref).collect()
    }

    /// Page `page` (zero-based, clamped) of the matching tasks.
    pub fn page(&self, query: &str, page: usize) -> Page<'_> {
        let all = self.filter(query);
        let total = all.len();
        let pages = total.div_ceil(PAGE).max(1);
        let page = page.min(pages - 1);
        let tasks = all.into_iter().skip(page * PAGE).take(PAGE).collect();
        Page { tasks, page, pages, total }
    }

    pub fn clear(&mut self) {
        self.tasks.clear();
    }

    /// `secret` (a password entry's text, `session::Event::Secret`) masked
    /// wherever a record holds it: titles, notes, step lines and errors, in
    /// every session's records. True when anything changed.
    pub fn scrub(&mut self, secret: &str) -> bool {
        // (A step's line holds it with quotes and backslashes escaped.)
        let secrets = [secret.to_string(), crate::userfile::in_line(secret)];
        let mut changed = false;
        let mut fix = |s: &mut String| {
            let new = crate::session::scrubbed(s, &secrets);
            if new != *s {
                *s = new;
                changed = true;
            }
        };
        for t in &mut self.tasks {
            let t = Arc::make_mut(t);
            fix(&mut t.title);
            t.notes.iter_mut().for_each(&mut fix);
            for s in &mut t.steps {
                fix(&mut s.line);
                if let Some(e) = s.error.as_mut() {
                    fix(e);
                }
            }
        }
        changed
    }

    /// `older`, what the file held, goes below what this run already has (the
    /// file could not be read until now).
    pub fn merge(&mut self, older: History) {
        let finished = self.tasks.iter().filter(|t| t.finished()).count();
        let new: Vec<Arc<TaskRecord>> = older.tasks.into_iter().filter(|o| self.get(&o.id).is_none()).collect();
        self.tasks.extend(new.into_iter().take(KEEP.saturating_sub(finished)));
    }

    /// The text of `history.json` (`userfile.rs` reads and writes the file).
    pub fn parse(text: &str) -> Result<History, String> {
        crate::userfile::parse_json::<File>(text, VERSION.into(), "tasks")
            .map(|f| History { tasks: f.tasks.into_iter().map(Arc::new).collect() })
    }

    pub fn text(&self) -> Result<String, String> {
        let tasks = self.tasks.iter().map(Arc::as_ref).collect();
        serde_json::to_string(&FileOut { version: VERSION, tasks }).map_err(|e| e.to_string())
    }
}

// ------------------------------------------------------------------ words

/// Plain words for a command line ("click 712 116" -> "Clicked"), as the Mac
/// History shows them. Lines it cannot read stay as they are.
pub fn words(line: &str) -> String {
    describe(line, false)
}

/// `words` for an action of a task that ran in `mode`. A Dry-run clicks and
/// types nothing, so its actions read as plans ("Would click"), not as things
/// done. Any other mode (and a task saved before modes were kept) did them.
pub fn words_for(line: &str, mode: &str) -> String {
    describe(line, mode == "dry-run")
}

/// `planned`: the line was only planned, nothing was done. What SkyNet said,
/// noted or looked at did happen either way.
fn describe(line: &str, planned: bool) -> String {
    use skynet_client_core::lines::{Line, parse};
    let verb = line.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    let quoted = || {
        let rest = line.trim().split_once(char::is_whitespace).map(|(_, r)| r.trim()).unwrap_or("");
        rest.trim_start_matches(':').trim().trim_matches('"').to_string()
    };
    // (what was done, what would be done)
    let act = |did: &'static str, would: &'static str| if planned { would } else { did };
    match parse(line) {
        Ok(Line::Type { text }) | Ok(Line::TypeElement { text, .. }) => {
            format!("{} \"{text}\"", act("Typed", "Would type"))
        }
        Ok(Line::Click { button, count, .. }) => match (button, count) {
            (skynet_client_core::lines::Button::Right, _) => act("Right-clicked", "Would right-click").into(),
            (_, 2) => act("Double-clicked", "Would double-click").into(),
            _ => act("Clicked", "Would click").into(),
        },
        Ok(Line::Double { .. }) => act("Double-clicked", "Would double-click").into(),
        Ok(Line::Press { keys }) => format!("{} {}", act("Pressed", "Would press"), keys.join("+")),
        Ok(Line::PressElement { .. }) => act("Pressed", "Would press").into(),
        Ok(Line::FocusElement { .. }) => act("Focused", "Would focus").into(),
        Ok(Line::Scroll { .. }) => act("Scrolled", "Would scroll").into(),
        Ok(Line::Drag { .. }) => act("Dragged", "Would drag").into(),
        Ok(Line::Move { .. }) => act("Moved", "Would move").into(),
        Ok(Line::Hold { key }) => format!("{} {key}", act("Held", "Would hold")),
        Ok(Line::Release { key }) => format!("{} {key}", act("Released", "Would release")),
        Ok(Line::Wait { ms }) => format!("{} {ms} ms", act("Waited", "Would wait")),
        Ok(Line::Open { target }) => format!("{} {target}", act("Opened", "Would open")),
        _ => match verb.as_str() {
            "say" => format!("Said \"{}\"", quoted()),
            // The end of a plan: its summary says what the plan achieves, and nothing was.
            "done" if planned && quoted().is_empty() => "Planned".into(),
            "done" if planned => format!("Planned: {}", quoted()),
            "done" if quoted().is_empty() => "Done".into(),
            "done" => quoted(),
            "inspect" => "Looked closer".into(),
            "note" => format!("Noted \"{}\"", quoted()),
            "point" => "Pointed".into(),
            "clear_ink" | "clear" => "Cleared the drawings".into(),
            _ => line.trim().to_string(),
        },
    }
}

/// The state as the window says it.
pub fn state_word(state: &str) -> &str {
    match state {
        "active" => "Working",
        "done" => "Done",
        "stopped" => "Stopped",
        "queued" => "Queued",
        other => other,
    }
}

/// `state_word` for a task that ran in `mode` (the mode it ran in, not the
/// one the person has picked since). A Dry-run task that ran to its end
/// planned its steps and did none of them: it is "Planned", not "Done".
pub fn state_word_for<'a>(state: &'a str, mode: &str) -> &'a str {
    match (state, mode) {
        ("done", "dry-run") => "Planned",
        _ => state_word(state),
    }
}

/// "dry-run" -> "Dry-run".
pub fn mode_word(mode: &str) -> String {
    let mut c = mode.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

// ------------------------------------------------------------------- time

/// "2026-07-30 14:05", for a file.
pub fn date_time(ms: u64, offset_s: i64) -> String {
    let (y, mo, d, h, mi) = civil(ms, offset_s);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// (year, month 1-12, day, hour, minute) of a UTC time in ms, shifted by
/// `offset_s` (local time = UTC + offset).
pub fn civil(ms: u64, offset_s: i64) -> (i64, u32, u32, u32, u32) {
    let secs = (ms / 1000) as i64 + offset_s;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32)
}

fn local_day(ms: u64, offset_s: i64) -> i64 {
    ((ms / 1000) as i64 + offset_s).div_euclid(86_400)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// "Today", "Yesterday", "12 Dec", or "12 Dec 2025" in another year.
pub fn day_label(ms: u64, now_ms: u64, offset_s: i64) -> String {
    let (day, today) = (local_day(ms, offset_s), local_day(now_ms, offset_s));
    if day == today {
        return "Today".into();
    }
    if day == today - 1 {
        return "Yesterday".into();
    }
    let (y, m, d, _, _) = civil(ms, offset_s);
    let (ny, ..) = civil(now_ms, offset_s);
    let month = MONTHS[(m as usize).saturating_sub(1).min(11)];
    if y == ny { format!("{d} {month}") } else { format!("{d} {month} {y}") }
}

/// "14:05", local.
pub fn clock(ms: u64, offset_s: i64) -> String {
    let (_, _, _, h, m) = civil(ms, offset_s);
    format!("{h:02}:{m:02}")
}

/// "Today 14:05".
pub fn when(ms: u64, now_ms: u64, offset_s: i64) -> String {
    format!("{} {}", day_label(ms, now_ms, offset_s), clock(ms, offset_s))
}

/// "0.4 s", "12.0 s", "2 min 5 s", "1 h 3 min".
pub fn duration(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, s % 3600 / 60)
    }
}

/// The detail's summary line, how it ended (or stands) last: "Today 14:05 ·
/// Dry-run · 3 actions · 12.0 s · Planned".
pub fn meta(t: &TaskRecord, now_ms: u64, offset_s: i64) -> String {
    let n = t.ran();
    format!(
        "{} · {} · {n} action{} · {} · {}",
        when(t.started_ms, now_ms, offset_s),
        mode_word(&t.mode),
        if n == 1 { "" } else { "s" },
        duration(t.duration_ms(now_ms)),
        state_word_for(&t.state, &t.mode),
    )
}

/// "Copy log": one line per action, the line and its time, as the Mac copies
/// it ("click 712 116\t0.42 s"; an action without clocks shows 0.00 s). A
/// line in brackets says where actions are missing.
pub fn log(t: &TaskRecord) -> String {
    let mut lines: Vec<String> =
        t.steps.iter().map(|s| format!("{}\t{:.2} s", s.line, s.ms.unwrap_or(0.0) / 1000.0)).collect();
    if let Some((at, words)) = t.gap() {
        lines.insert(at, format!("[{words}]"));
    }
    lines.join("\n")
}

/// Now, in ms since 1970.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(session: &str, id: &str, state: &str, title: &str) -> TaskUpdate {
        TaskUpdate {
            session: session.into(),
            task_id: id.into(),
            title: title.into(),
            state: state.into(),
            origin: Some("user".into()),
            notes: None,
            mode: "dry-run".into(),
        }
    }

    fn step(id: &str, line: &str) -> Step {
        Step { cmd_id: id.into(), line: line.into(), ok: true, error: None, ms: None }
    }

    #[test]
    fn clocks_land_on_their_step_and_the_log_reads_like_the_macs() {
        let mut h = History::default();
        h.update(&up("s1", "1", "active", "save it"), 0);
        h.record("s1", step("c1", "press ctrl+s"));
        h.record("s1", step("c2", "click 712 116"));
        h.record("s1", step("c3", "type \"Q4\""));
        h.update(&up("s1", "1", "done", "save it"), 9);
        assert!(h.clock("s1", "c1", 421.5), "after the task finished too");
        assert!(h.clock("s1", "c2", 1_234.0));
        assert!(!h.clock("s2", "c1", 1.0), "another session's command");
        assert!(!h.clock("s1", "c9", 1.0));
        assert_eq!(h.tasks[0].steps[0].ms, Some(421.5));
        assert_eq!(log(&h.tasks[0]), "press ctrl+s\t0.42 s\nclick 712 116\t1.23 s\ntype \"Q4\"\t0.00 s");
        assert_eq!(log(&TaskRecord::default()), "", "no actions, nothing to copy");
    }

    #[test]
    fn updates_land_on_their_own_run_newest_first() {
        let mut h = History::default();
        h.update(&up("s1", "1", "active", "open notepad"), 1_000);
        assert!(h.record("s1", step("c1", "click 10 20")));
        assert!(h.record("s1", step("c2", "type \"hi\"")));
        assert!(h.record("s1", Step { ok: false, ..step("c2", "type \"hi\"") }), "same id replaces");
        h.update(&TaskUpdate { notes: Some(vec!["saw it".into()]), ..up("s1", "1", "done", "open notepad") }, 4_000);
        // A new brain session numbers its tasks from 1 again: a new record.
        h.update(&up("s2", "1", "active", "rename the file"), 9_000);
        assert_eq!(h.tasks.len(), 2);
        assert_eq!(h.tasks[0].title, "rename the file", "newest first");
        let old = &h.tasks[1];
        assert_eq!((old.state.as_str(), old.ended_ms, old.steps.len()), ("done", Some(4_000), 2));
        assert!(!old.steps[1].ok);
        assert_eq!(old.notes, vec!["saw it"]);
        assert_eq!(old.duration_ms(99_999), 3_000);
        assert_ne!(h.tasks[0].id, old.id);
        // Steps go only to this session's active task.
        assert!(!h.record("s1", step("c3", "click 1 1")), "s1 has no active task");
        assert!(h.record("s2", step("c1", "click 1 1")));
        assert_eq!(h.tasks[1].steps.len(), 2);
    }

    #[test]
    fn keeps_two_hundred_and_this_sessions_unfinished_tasks() {
        let mut h = History::default();
        h.update(&up("old", "1", "active", "quit mid-task"), 0);
        for i in 0..KEEP + 30 {
            h.update(&up("s", &i.to_string(), "done", &format!("t{i}")), i as u64 + 1);
        }
        h.update(&up("s", "live", "active", "running"), 10_000);
        assert_eq!(h.tasks.len(), KEEP + 1);
        assert_eq!(h.tasks[0].title, "running");
        assert!(h.tasks.iter().all(|t| t.title != "quit mid-task"), "an earlier session's unfinished task ages out");
        assert_eq!(h.tasks.last().unwrap().title, format!("t{}", 30));
    }

    #[test]
    fn a_task_nobody_runs_any_more_is_stopped_with_an_end() {
        let mut h = History::default();
        h.update(&up("s1", "1", "active", "cut off"), 1_000);
        h.update(&up("s1", "2", "queued", "never ran"), 2_000);
        h.update(&up("s2", "1", "done", "finished"), 5_000);
        h.update(&up("s2", "2", "active", "the last one"), 6_000);
        assert!(h.stop_unfinished(9_000));
        let seen: Vec<_> = h.tasks.iter().map(|t| (t.title.as_str(), t.state.as_str(), t.ended_ms)).collect();
        assert_eq!(
            seen,
            [
                ("the last one", "stopped", Some(9_000)),
                ("finished", "done", Some(5_000)),
                ("never ran", "stopped", Some(5_000)),
                ("cut off", "stopped", Some(2_000)),
            ]
        );
        assert!(!h.stop_unfinished(10_000), "once");
        // A clock set back never ends a task before it started.
        h.update(&up("s3", "1", "active", "later"), 20_000);
        h.stop_unfinished(1);
        assert_eq!(h.tasks[0].ended_ms, Some(20_000));
    }

    #[test]
    fn steps_are_capped() {
        let mut h = History::default();
        h.update(&up("s", "1", "active", "loop"), 0);
        for i in 0..MAX_STEPS + 5 {
            h.record("s", step(&format!("c{i}"), "wait 10"));
        }
        assert_eq!(h.tasks[0].steps.len(), MAX_STEPS);
    }

    /// A long task keeps how it began and how it ended, and says how many
    /// actions are missing in between.
    #[test]
    fn a_long_task_keeps_its_last_steps_and_says_what_is_missing() {
        let mut h = History::default();
        h.update(&up("s", "1", "active", "loop"), 0);
        for i in 0..MAX_STEPS {
            h.record("s", step(&format!("c{i}"), &format!("wait {i}")));
        }
        let full = h.clone();
        assert_eq!((h.tasks[0].gap(), h.tasks[0].ran()), (None, MAX_STEPS));
        assert!(!h.text().unwrap().contains("omitted"), "nothing new in the file of an ordinary task");
        for i in MAX_STEPS..340 {
            assert!(h.record("s", Step { ok: i != 339, ..step(&format!("c{i}"), &format!("wait {i}")) }));
        }
        let t = &h.tasks[0];
        assert_eq!((t.steps.len(), t.omitted, t.ran()), (MAX_STEPS, 40, 340));
        assert_eq!((t.steps[FIRST_STEPS - 1].line.as_str(), t.steps[FIRST_STEPS].line.as_str()), ("wait 99", "wait 140"));
        assert!(!t.steps.last().unwrap().ok, "the failure that ended it");
        assert!(meta(t, 0, 0).contains("340 actions"), "{}", meta(t, 0, 0));
        let log = log(t);
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines[FIRST_STEPS], "[40 actions here are not kept in History]");
        assert!(lines.last().unwrap().starts_with("wait 339\t") && lines.len() == MAX_STEPS + 1);
        // The clocks of a step that is not kept find nothing.
        assert!(h.clock("s", "c339", 5.0) && !h.clock("s", "c120", 5.0));
        assert_eq!(History::parse(&h.text().unwrap()).as_ref(), Ok(&h));
        // A copy taken before is not changed by what came after it.
        assert_eq!(full.tasks[0].steps.last().unwrap().line, "wait 299");
    }

    #[test]
    fn pages_and_search() {
        let mut h = History::default();
        for i in 0..60 {
            let title = if i % 2 == 0 { format!("Open report {i}") } else { format!("rename {i}") };
            h.update(&up("s", &i.to_string(), "done", &title), i);
        }
        let p = h.page("", 0);
        assert_eq!((p.page, p.pages, p.total, p.tasks.len()), (0, 3, 60, PAGE));
        assert_eq!(p.tasks[0].title, "rename 59", "newest first");
        let last = h.page("", 99);
        assert_eq!((last.page, last.tasks.len()), (2, 10), "clamped to the last page");
        let found = h.page("  REPORT ", 0);
        assert_eq!((found.total, found.pages), (30, 2));
        let none = h.page("nothing like this", 0);
        assert_eq!((none.total, none.pages, none.page, none.tasks.len()), (0, 1, 0, 0));
        assert!(h.get(&p.tasks[0].id).is_some());
    }

    #[test]
    fn text_round_trip_and_broken_text() {
        let mut h = History::default();
        h.update(&up("s", "1", "active", "Typé"), 5);
        h.record("s", step("c1", "press ctrl+s"));
        h.clock("s", "c1", 12.5);
        assert_eq!(History::parse(&h.text().unwrap()), Ok(h));
        for bad in ["{nope", "", "[]", "{}", "{\"version\": 2, \"tasks\": []}"] {
            assert!(History::parse(bad).is_err(), "{bad:?} is an error, never an empty history");
        }
        let h = History::parse("{\"version\": 1, \"tasks\": [{\"title\": \"older\", \"future\": 1}]}").unwrap();
        assert_eq!(h.tasks[0].title, "older", "fields missing or not known still load");
    }

    #[test]
    fn a_file_read_late_goes_below_this_runs_tasks() {
        let mut old = History::default();
        for i in 0..KEEP {
            old.update(&up("s1", &i.to_string(), "done", &format!("old {i}")), i as u64);
        }
        let mut h = History::default();
        h.update(&up("s2", "1", "done", "new"), 900);
        h.update(&up("s2", "2", "active", "running"), 901);
        h.merge(old.clone());
        assert_eq!(h.tasks.len(), KEEP + 1, "the newest {KEEP} and the running one");
        let first: Vec<&str> = h.tasks.iter().take(3).map(|t| t.title.as_str()).collect();
        assert_eq!(first, ["running", "new", "old 199"]);
        assert_eq!(h.tasks.last().unwrap().title, "old 1", "the oldest aged out");
        let before = h.clone();
        h.merge(History { tasks: before.tasks[..5].to_vec() });
        assert_eq!(h, before, "no task twice");
    }

    #[test]
    fn plain_words_for_lines() {
        assert_eq!(words("click 712 116"), "Clicked");
        assert_eq!(words("type \"Jev\""), "Typed \"Jev\"");
        assert_eq!(words("press ctrl+s"), "Pressed ctrl+s");
        assert_eq!(words("wait 500"), "Waited 500 ms");
        assert_eq!(words("say \"Found it\""), "Said \"Found it\"");
        assert_eq!(words("done \"Saved the file\""), "Saved the file");
        assert_eq!(words("done"), "Done");
        assert_eq!(words("frobnicate 1 2"), "frobnicate 1 2");
    }

    /// A dry run clicks and types nothing: what it did is only planned, and
    /// the window must not say "Clicked".
    #[test]
    fn dry_run_actions_read_as_plans() {
        let plan = |line: &str| words_for(line, "dry-run");
        assert_eq!(plan("click 712 116"), "Would click");
        assert_eq!(plan("click 712 116 right"), "Would right-click");
        assert_eq!(plan("right_click 712 116"), "Would right-click");
        assert_eq!(plan("double 3 4"), "Would double-click");
        assert_eq!(plan("click 3 4 x2"), "Would double-click");
        assert_eq!(plan("type \"Jev\""), "Would type \"Jev\"");
        assert_eq!(plan("type #3 \"Jev\""), "Would type \"Jev\"");
        assert_eq!(plan("press ctrl+s"), "Would press ctrl+s");
        assert_eq!(plan("click #3"), "Would press");
        assert_eq!(plan("focus #3"), "Would focus");
        assert_eq!(plan("scroll 1 2 0 -3"), "Would scroll");
        assert_eq!(plan("drag 1 2 3 4"), "Would drag");
        assert_eq!(plan("move 5 6"), "Would move");
        assert_eq!(plan("hold shift"), "Would hold shift");
        assert_eq!(plan("release shift"), "Would release shift");
        assert_eq!(plan("wait 500"), "Would wait 500 ms");
        assert_eq!(plan("open \"Notepad\""), "Would open Notepad");
        // What SkyNet said or noted did happen, and a line it cannot read stays as it is.
        assert_eq!(plan("say \"Found it\""), "Said \"Found it\"");
        assert_eq!(plan("frobnicate 1 2"), "frobnicate 1 2");
        // The end of the plan is not "Done": nothing was, whatever the summary says.
        assert_eq!(plan("done \"Saved the file\""), "Planned: Saved the file");
        assert_eq!(plan("done"), "Planned");
        assert_eq!(plan("done \"\""), "Planned");
        // Every other mode really did it (and so do tasks saved before modes were kept).
        for mode in ["background", "drive", "guide", ""] {
            assert_eq!(words_for("click 712 116", mode), "Clicked", "{mode:?}");
            assert_eq!(words_for("type \"Jev\"", mode), "Typed \"Jev\"", "{mode:?}");
            assert_eq!(words_for("wait 500", mode), "Waited 500 ms", "{mode:?}");
            assert_eq!(words_for("done \"Saved the file\"", mode), "Saved the file", "{mode:?}");
            assert_eq!(words_for("done", mode), "Done", "{mode:?}");
        }
    }

    /// A Dry-run task that ran to its end planned its steps; only a task that
    /// acted is "Done". Keyed on the mode the task ran in, so the person
    /// switching modes later changes nothing about it.
    #[test]
    fn a_finished_dry_run_task_is_planned_not_done() {
        assert_eq!(state_word_for("done", "dry-run"), "Planned");
        for mode in ["background", "drive", "guide", ""] {
            assert_eq!(state_word_for("done", mode), "Done", "{mode:?}");
        }
        // Stopped, queued and running read the same in every mode.
        for mode in ["dry-run", "background", ""] {
            assert_eq!(state_word_for("stopped", mode), "Stopped", "{mode:?}");
            assert_eq!(state_word_for("queued", mode), "Queued", "{mode:?}");
            assert_eq!(state_word_for("active", mode), "Working", "{mode:?}");
            assert_eq!(state_word_for("failed", mode), "failed", "{mode:?}: a state it does not know stays as it is");
        }
        // A task whose mode is not known (saved before modes were kept) acted.
        assert_eq!(state_word("done"), "Done");
    }

    #[test]
    fn dates_and_durations() {
        // 2026-12-17 14:05:00 UTC.
        let t = 1_797_516_300_000;
        assert_eq!(civil(t, 0), (2026, 12, 17, 14, 5));
        assert_eq!(civil(t, 3600 * 6), (2026, 12, 17, 20, 5));
        assert_eq!(civil(t, -15 * 3600), (2026, 12, 16, 23, 5));
        assert_eq!(civil(0, 0), (1970, 1, 1, 0, 0));
        assert_eq!(civil(951_782_400_000, 0), (2000, 2, 29, 0, 0), "leap day");
        assert_eq!(day_label(t, t + 60_000, 0), "Today");
        assert_eq!(day_label(t, t + 86_400_000, 0), "Yesterday");
        assert_eq!(day_label(t, t + 3 * 86_400_000, 0), "17 Dec");
        assert_eq!(day_label(t, t + 30 * 86_400_000, 0), "17 Dec 2026");
        // Late evening UTC is already tomorrow east of it.
        assert_eq!(day_label(t, t + 9 * 3_600_000, 0), "Today");
        assert_eq!(day_label(t, t + 9 * 3_600_000, 3 * 3600), "Yesterday");
        assert_eq!(clock(t, 5 * 3600 + 1800), "19:35");
        assert_eq!(duration(400), "0.4 s");
        assert_eq!(duration(125_000), "2 min 5 s");
        assert_eq!(duration(3_780_000), "1 h 3 min");
        let r = TaskRecord {
            started_ms: t,
            ended_ms: Some(t + 12_000),
            mode: "dry-run".into(),
            state: "done".into(),
            steps: vec![step("c", "click 1 1")],
            ..TaskRecord::default()
        };
        assert_eq!(meta(&r, t + 60_000, 0), "Today 14:05 · Dry-run · 1 action · 12.0 s · Planned");
        let acted = TaskRecord { mode: "background".into(), ..r.clone() };
        assert_eq!(meta(&acted, t + 60_000, 0), "Today 14:05 · Background · 1 action · 12.0 s · Done");
        let stopped = TaskRecord { state: "stopped".into(), ..r.clone() };
        assert!(meta(&stopped, t + 60_000, 0).ends_with(" · Stopped"));
        let running = TaskRecord { ended_ms: None, state: "active".into(), ..r };
        assert_eq!(meta(&running, t + 2_000, 0), "Today 14:05 · Dry-run · 1 action · 2.0 s · Working");
    }
}
