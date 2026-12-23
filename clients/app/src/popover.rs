//! What the popover says, decided apart from the window (so it is tested on
//! any OS): the header's status for each session event, and the task list,
//! which keeps what finished when a new session starts and words each task by
//! the mode it ran in.

use std::collections::BTreeMap;

use crate::history::{TaskUpdate, state_word_for, words_for};
use crate::session::{Event, TaskRow};

/// The most tasks the popover lists (the session reports as many).
pub const MAX_TASKS: usize = 20;

/// The most planned actions the popover lists under a Dry-run task; History
/// has all of them.
pub const PLAN_LINES: usize = 12;

/// The longest second line a task row shows (the row elides what does not fit).
pub const DETAIL_CHARS: usize = 120;

/// The header's word for the brain's status `label`. The brain calls "nothing
/// to do" Listening; with the microphone closed that reads as if SkyNet were
/// recording, so it is Ready here. (The header itself says Listening while
/// the microphone is open: push to talk held, or Live on and idle.)
pub fn status_for(label: &str) -> &str {
    match label {
        "Listening" => "Ready",
        other => other,
    }
}

/// A button (or two) under the popover's message, for what the message asks:
/// open the Settings section that fixes it, or use the other Live company.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    Settings(crate::live::Fix),
    /// "Use OpenAI Realtime for Live?" (`live::Start::Ask`): Use or Cancel.
    UseLive(crate::live::Company),
}

impl Offer {
    /// The buttons' words: the main one, and the other ("" for none).
    pub fn buttons(self) -> (&'static str, &'static str) {
        match self {
            Offer::Settings(crate::live::Fix::Voice) => ("Open Settings > Voice", ""),
            Offer::Settings(crate::live::Fix::Models) => ("Open Settings > Models", ""),
            Offer::UseLive(_) => ("Use", "Cancel"),
        }
    }

    /// The Settings section it opens (`SettingsWindow.pane`), if any.
    pub fn pane(self) -> Option<i32> {
        match self {
            Offer::Settings(crate::live::Fix::Models) => Some(1),
            Offer::Settings(crate::live::Fix::Voice) => Some(2),
            Offer::UseLive(_) => None,
        }
    }
}

/// What a new session must not wipe from the popover before the person could
/// read it (what went wrong at start, why a task was stopped): said again
/// with the next connection, then gone.
#[derive(Debug, Default)]
pub struct Kept(Vec<String>);

impl Kept {
    /// Keep `note` too. Returns all that is kept, for the popover now.
    pub fn add(&mut self, note: impl Into<String>) -> String {
        let note = note.into();
        if !note.is_empty() && !self.0.contains(&note) {
            self.0.push(note);
        }
        self.0.join("\n")
    }

    /// `note` no longer holds: the next connection does not say it again.
    pub fn forget(&mut self, note: &str) {
        self.0.retain(|n| n != note);
    }

    /// The new session is there: what the popover says now ("" for nothing).
    pub fn connected(&mut self) -> String {
        std::mem::take(&mut self.0).join("\n")
    }
}

/// The popover's message without `note`, which no longer holds.
pub fn without(said: &str, note: &str) -> String {
    said.lines().filter(|l| *l != note).collect::<Vec<_>>().join("\n")
}

/// A choice that applies now but could not be saved.
pub fn not_saved(e: &str) -> String {
    format!("Your choice is not saved and is lost when SkyNet closes: {e}")
}

/// What the header says once `e` is told, when the event sets it.
pub fn status_after(e: &Event) -> Option<String> {
    match e {
        Event::Connected { .. } => Some("Ready".into()),
        Event::Disconnected(_) => Some("Offline".into()),
        // Background's app closed (under a task, or a request found it
        // closed): said at once, the person need not click Refresh.
        Event::TargetMissing { app, .. } => Some(crate::explain::target_status(app)),
        Event::Label(l) => Some(status_for(l).into()),
        _ => None,
    }
}

/// A task as the popover lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub id: String,
    pub title: String,
    pub state: String,
    /// The state chip's word (a Dry-run task that finished is "Planned").
    pub word: String,
    /// What the brain says this running task is doing right now, as it said
    /// it (`LabelUpdated.detail`); empty for any other task.
    pub detail: String,
    /// What a Dry-run task would do, in plain words: the newest one's only.
    pub plan: Vec<String>,
}

/// A plan as the popover keeps it: its first actions, and how many more.
#[derive(Debug, Clone, Default)]
struct Plan {
    lines: Vec<String>,
    more: usize,
}

impl Plan {
    /// Command lines of the brain, masked by the session as they need.
    fn add(&mut self, lines: &[String]) {
        for l in lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
            if self.lines.len() < PLAN_LINES {
                self.lines.push(one_line(&words_for(l, "dry-run"), DETAIL_CHARS));
            } else {
                self.more += 1;
            }
        }
    }

    fn shown(&self) -> Vec<String> {
        let mut out = self.lines.clone();
        if self.more > 0 {
            out.push(format!("and {} more, in History", self.more));
        }
        out
    }
}

/// A listed task and the mode it ran in ("" when the session did not say).
#[derive(Debug, Clone)]
struct Entry {
    row: TaskRow,
    mode: String,
    plan: Plan,
}

/// The popover's tasks: this session's, newest first, then the finished ones
/// of the sessions before it. A new session (another mode, new settings, a
/// reconnect, Background's app closed) starts with an empty list from the
/// session thread: what was running is gone with it, what finished stays
/// (History has all of it).
#[derive(Debug, Default)]
pub struct TaskList {
    now: Vec<Entry>,
    earlier: Vec<Entry>,
    /// The mode each of this session's tasks ran in, by task id (the brain
    /// numbers tasks from 1 in each session).
    modes: BTreeMap<String, String>,
    /// What the brain says it is doing now, for the running task.
    detail: String,
    /// Lines that came before the list named the task they are for.
    early: Vec<String>,
}

impl TaskList {
    /// The session's tasks (an empty list: a new session starts). Returns
    /// what the popover lists now.
    pub fn update(&mut self, rows: Vec<TaskRow>) -> Vec<Shown> {
        if rows.is_empty() {
            let mut kept: Vec<Entry> = std::mem::take(&mut self.now).into_iter().filter(|e| e.row.finished()).collect();
            kept.append(&mut self.earlier);
            kept.truncate(MAX_TASKS);
            self.earlier = kept;
            // The tasks of the session that ended, and what it was doing, go with it.
            self.modes.clear();
            self.detail.clear();
            self.early.clear();
        } else {
            let mut before = std::mem::take(&mut self.now);
            self.now = rows
                .into_iter()
                .map(|row| {
                    let plan = before.iter_mut().find(|e| e.row.id == row.id).map(|e| std::mem::take(&mut e.plan));
                    let mode = self.modes.get(&row.id).cloned().unwrap_or_default();
                    Entry { mode, row, plan: plan.unwrap_or_default() }
                })
                .collect();
            if self.running() {
                let early = std::mem::take(&mut self.early);
                self.plan(&early);
            }
            if !self.running() {
                self.detail.clear(); // the task it was said about is over
            }
        }
        self.shown()
    }

    fn running(&self) -> bool {
        self.now.iter().any(|e| e.row.state == "active")
    }

    /// The brain's next lines: the running task's.
    fn plan(&mut self, lines: &[String]) {
        match self.now.iter_mut().find(|e| e.row.state == "active") {
            Some(e) => e.plan.add(lines),
            None => self.early.extend(lines.iter().take(PLAN_LINES).cloned()),
        }
    }

    /// The rows as listed: this session's, then the earlier ones.
    fn shown(&self) -> Vec<Shown> {
        let (mut said, mut planned) = (false, false);
        self.now
            .iter()
            .chain(self.earlier.iter())
            .take(MAX_TASKS)
            .map(|e| {
                // What the brain says it is doing belongs to the task that runs.
                let running = e.row.state == "active" && !std::mem::replace(&mut said, true);
                // One plan: more would push every other task out of view.
                let plan = e.mode == "dry-run" && !e.plan.lines.is_empty() && !std::mem::replace(&mut planned, true);
                Shown {
                    id: e.row.id.clone(),
                    title: e.row.title.clone(),
                    state: e.row.state.clone(),
                    word: state_word_for(&e.row.state, &e.mode).to_string(),
                    detail: if running { self.detail.clone() } else { String::new() },
                    plan: if plan { e.plan.shown() } else { vec![] },
                }
            })
            .collect()
    }

    /// The mode a task runs in, from its `task.updated` (told before the list
    /// that holds it): the first one wins, as in History.
    fn note(&mut self, t: &TaskUpdate) {
        let mode = self.modes.entry(t.task_id.clone()).or_default();
        if mode.is_empty() {
            *mode = t.mode.clone();
        }
    }

    /// The brain's second line for the running task ("" takes it away).
    /// Some when what the list shows changed.
    fn say(&mut self, detail: &str) -> Option<Vec<Shown>> {
        let before = self.shown();
        self.detail = if self.running() { one_line(detail, DETAIL_CHARS) } else { String::new() };
        let after = self.shown();
        (after != before).then_some(after)
    }

    /// What the list shows once `e` is told: Some when it changed.
    pub fn on_event(&mut self, e: &Event) -> Option<Vec<Shown>> {
        match e {
            Event::Tasks(rows) => Some(self.update(rows.clone())),
            Event::Task(t) => {
                self.note(t);
                None
            }
            // The brain's next label: what it said about the last one is over.
            Event::Label(_) => self.say(""),
            Event::Detail(d) => self.say(d),
            Event::Planned(lines) => {
                self.plan(lines);
                Some(self.shown())
            }
            // A text that turned out to be a password is masked here too.
            Event::Secret(s) => {
                let secrets = [s.text().to_string()];
                for l in self.now.iter_mut().chain(&mut self.earlier).flat_map(|e| &mut e.plan.lines) {
                    *l = crate::session::scrubbed(l, &secrets);
                }
                Some(self.shown())
            }
            _ => None,
        }
    }
}

/// `text` on one line (its whitespace runs are single spaces), cut to `max`
/// characters with an ellipsis. Nothing else is done to it: what the brain
/// masked (`type "•••••••"`) stays as it sent it.
fn one_line(text: &str, max: usize) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > max { format!("{}…", one.chars().take(max - 1).collect::<String>()) } else { one }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, state: &str) -> TaskRow {
        TaskRow { id: id.into(), title: format!("task {id}"), state: state.into() }
    }

    fn titles(rows: &[Shown]) -> Vec<String> {
        rows.iter().map(|r| format!("{} {}", r.title, r.state)).collect()
    }

    /// "task 2 Planned": each row as the popover words it.
    fn words(rows: &[Shown]) -> Vec<String> {
        rows.iter().map(|r| format!("{} {}", r.title, r.word)).collect()
    }

    /// The session's `task.updated` for task `id` in `mode`.
    fn ran(id: &str, state: &str, mode: &str) -> Event {
        Event::Task(TaskUpdate {
            session: "s_1".into(),
            task_id: id.into(),
            title: format!("task {id}"),
            state: state.into(),
            origin: Some("user".into()),
            notes: None,
            mode: mode.into(),
        })
    }

    /// What the session sends for one `task.updated`: the update, then the list.
    fn told(list: &mut TaskList, id: &str, state: &str, mode: &str, all: &[(&str, &str)]) -> Vec<Shown> {
        list.on_event(&ran(id, state, mode));
        list.on_event(&Event::Tasks(all.iter().map(|(i, s)| row(i, s)).collect())).unwrap()
    }

    #[test]
    fn the_brains_idle_word_is_ready_while_the_microphone_is_closed() {
        assert_eq!(status_for("Listening"), "Ready");
        for other in ["Thinking", "Working", "Waiting for you", "Paused", "Stopped", "Choose app"] {
            assert_eq!(status_for(other), other);
        }
        // What the session reports on its own: connected is Ready, the idle
        // label after a task too; nothing says Listening.
        let said: Vec<String> = [
            Event::Connected { brain: "skynet/0.2".into() },
            Event::Label("Thinking".into()),
            Event::Label("Listening".into()),
        ]
        .iter()
        .filter_map(status_after)
        .collect();
        assert_eq!(said, ["Ready", "Thinking", "Ready"]);
    }

    #[test]
    fn a_closed_background_app_is_in_the_status_without_refresh() {
        let closed = Event::TargetMissing { app: "Notepad".into(), why: "it was closed".into() };
        assert_eq!(status_after(&closed).as_deref(), Some("Open Notepad"));
        // ... and it stays the status until something else sets one.
        let events = [
            Event::Connected { brain: "skynet/0.2".into() },
            Event::Label("Working".into()),
            Event::Tasks(vec![row("1", "stopped")]),
            Event::Said("Looking".into()),
            closed,
            Event::Tasks(vec![]),
        ];
        assert_eq!(events.iter().filter_map(status_after).next_back().as_deref(), Some("Open Notepad"));
        assert_eq!(status_after(&Event::Disconnected("no brain".into())).as_deref(), Some("Offline"));
        assert_eq!(status_after(&Event::Said("hi".into())), None, "most events leave the status alone");
    }

    #[test]
    fn finished_tasks_stay_when_a_new_session_starts() {
        let mut list = TaskList::default();
        assert!(list.update(vec![]).is_empty());
        assert_eq!(titles(&list.update(vec![row("2", "active"), row("1", "done")])), ["task 2 active", "task 1 done"]);
        // The mode switch: the session thread starts over with nothing.
        assert_eq!(titles(&list.update(vec![])), ["task 1 done"], "what was running is gone, what finished stays");
        // The new session numbers its tasks from 1 again; its tasks come first.
        let shown = list.update(vec![row("1", "active")]);
        assert_eq!(titles(&shown), ["task 1 active", "task 1 done"]);
        let shown = list.update(vec![row("2", "done"), row("1", "stopped")]);
        assert_eq!(titles(&shown), ["task 2 done", "task 1 stopped", "task 1 done"]);
        // Another switch: everything that finished stays, queued work does not.
        let shown = list.update(vec![row("3", "queued"), row("2", "done"), row("1", "stopped")]);
        assert_eq!(shown.len(), 4);
        assert_eq!(titles(&list.update(vec![])), ["task 2 done", "task 1 stopped", "task 1 done"]);
        assert_eq!(titles(&list.update(vec![])), ["task 2 done", "task 1 stopped", "task 1 done"], "an empty report twice changes nothing");
    }

    /// A Dry-run task clicks nothing, so when it finishes the chip says it
    /// planned; any task that acted is Done. Stopped and running read the same.
    #[test]
    fn a_finished_dry_run_task_says_planned_and_an_acting_one_says_done() {
        let mut list = TaskList::default();
        let shown = told(&mut list, "1", "active", "dry-run", &[("1", "active")]);
        assert_eq!(words(&shown), ["task 1 Working"], "running is running in every mode");
        let shown = told(&mut list, "1", "done", "dry-run", &[("1", "done")]);
        assert_eq!(words(&shown), ["task 1 Planned"]);
        assert_eq!(shown[0].state, "done", "the state itself (its colour, Stop) is unchanged");
        let shown = told(&mut list, "2", "done", "background", &[("2", "done"), ("1", "done")]);
        assert_eq!(words(&shown), ["task 2 Done", "task 1 Planned"]);
        let shown = told(&mut list, "3", "stopped", "dry-run", &[("3", "stopped"), ("2", "done"), ("1", "done")]);
        assert_eq!(words(&shown), ["task 3 Stopped", "task 2 Done", "task 1 Planned"]);
        let shown = told(&mut list, "4", "queued", "dry-run", &[("4", "queued"), ("3", "stopped"), ("2", "done"), ("1", "done")]);
        assert_eq!(shown[0].word, "Queued");
    }

    /// The word is the mode the task ran in, not the one picked since: a
    /// Dry-run task stays Planned after the person switches to Background, and
    /// a Background task stays Done after they switch to Dry-run.
    #[test]
    fn a_task_keeps_the_word_of_the_mode_it_ran_in() {
        let mut list = TaskList::default();
        // Dry-run first, then the switch to Background (a new session: nothing listed yet).
        told(&mut list, "1", "done", "dry-run", &[("1", "done")]);
        assert_eq!(words(&list.on_event(&Event::Tasks(vec![])).unwrap()), ["task 1 Planned"]);
        // Background's tasks are numbered from 1 again; each row has its own mode.
        let shown = told(&mut list, "1", "done", "background", &[("1", "done")]);
        assert_eq!(words(&shown), ["task 1 Done", "task 1 Planned"]);
        // Back to Dry-run: the Background task is Done still, the Dry-run one Planned still.
        assert_eq!(words(&list.on_event(&Event::Tasks(vec![])).unwrap()), ["task 1 Done", "task 1 Planned"]);
        let shown = told(&mut list, "1", "active", "dry-run", &[("1", "active")]);
        assert_eq!(words(&shown), ["task 1 Working", "task 1 Done", "task 1 Planned"]);
        let shown = told(&mut list, "1", "done", "dry-run", &[("1", "done")]);
        assert_eq!(words(&shown), ["task 1 Planned", "task 1 Done", "task 1 Planned"]);
        // The oldest rows fall off the list, whatever they say.
        assert!(shown.len() <= MAX_TASKS);
    }

    /// History's "Replay in Dry-run" runs the request in a Dry-run session
    /// between two Background ones: the replay is Planned, what ran before it
    /// stays Done.
    #[test]
    fn a_replay_in_dry_run_is_planned_and_the_tasks_around_it_are_not() {
        let mut list = TaskList::default();
        told(&mut list, "1", "done", "background", &[("1", "done")]);
        list.on_event(&Event::Tasks(vec![])); // the replay's session
        told(&mut list, "1", "active", "dry-run", &[("1", "active")]);
        let shown = told(&mut list, "1", "done", "dry-run", &[("1", "done")]);
        assert_eq!(words(&shown), ["task 1 Planned", "task 1 Done"]);
        list.on_event(&Event::Tasks(vec![])); // back to the person's own mode
        let shown = told(&mut list, "1", "done", "background", &[("1", "done")]);
        assert_eq!(words(&shown), ["task 1 Done", "task 1 Planned", "task 1 Done"]);
    }

    /// A session that did not say its mode (or an update that never came) did
    /// not plan: its finished tasks are Done, as they always were.
    #[test]
    fn a_task_of_an_unknown_mode_is_done() {
        let mut list = TaskList::default();
        assert_eq!(words(&list.update(vec![row("1", "done")])), ["task 1 Done"]);
        let shown = told(&mut list, "2", "done", "", &[("2", "done"), ("1", "done")]);
        assert_eq!(words(&shown), ["task 2 Done", "task 1 Done"]);
    }

    /// `LabelUpdated.detail` ("Typing in Search"): the running task's second
    /// line, until the brain's next label.
    #[test]
    fn the_brains_detail_is_the_running_tasks_second_line_until_its_next_label() {
        let mut list = TaskList::default();
        let rows = [("2", "active"), ("1", "done")];
        let shown = told(&mut list, "2", "active", "background", &rows);
        assert!(shown.iter().all(|r| r.detail.is_empty()), "nothing said, nothing shown");
        let shown = list.on_event(&Event::Detail("Typing in Search".into())).unwrap();
        assert_eq!(shown[0].detail, "Typing in Search");
        assert_eq!(shown[1].detail, "", "only the running task has it");
        assert_eq!(words(&shown), ["task 2 Working", "task 1 Done"], "the chips are as they were");
        // The same detail again changes nothing; the next label takes it away.
        assert_eq!(list.on_event(&Event::Detail("Typing in Search".into())), None);
        let shown = list.on_event(&Event::Label("Thinking".into())).unwrap();
        assert!(shown.iter().all(|r| r.detail.is_empty()));
        assert_eq!(list.on_event(&Event::Label("Working".into())), None, "no detail, no change");
        // Said again, it stays through list updates (a task's note or title changing) ...
        list.on_event(&Event::Detail("Pressing Search".into()));
        let shown = list.on_event(&Event::Tasks(vec![row("2", "active"), row("1", "done")])).unwrap();
        assert_eq!(shown[0].detail, "Pressing Search");
        // ... but never on a task that finished, and not into the next session.
        let shown = list.on_event(&Event::Tasks(vec![row("2", "done"), row("1", "done")])).unwrap();
        assert!(shown.iter().all(|r| r.detail.is_empty()));
        list.on_event(&Event::Tasks(vec![row("3", "active")]));
        assert_eq!(list.on_event(&Event::Detail("Opening Notepad".into())).unwrap()[0].detail, "Opening Notepad");
        let shown = list.on_event(&Event::Tasks(vec![])).unwrap();
        assert!(shown.iter().all(|r| r.detail.is_empty()), "what was running is gone with its session");
        assert_eq!(list.on_event(&Event::Detail("Nothing runs".into())), None, "no running task to say it under");
    }

    /// The brain masks text typed into a password field (`type "•••••••"`):
    /// the popover shows what it was told, on one line, and never looks the
    /// text up anywhere else.
    #[test]
    fn a_masked_password_entry_is_shown_as_the_brain_sent_it() {
        let mut list = TaskList::default();
        told(&mut list, "1", "active", "drive", &[("1", "active")]);
        let masked = "Typing  type \"\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\"\n in Sign in";
        let shown = list.on_event(&Event::Detail(masked.into())).unwrap();
        assert_eq!(shown[0].detail, "Typing type \"\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\" in Sign in");
        assert!(shown[0].detail.contains("\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}"));
        // A long one is cut for the row, not kept whole.
        let long = list.on_event(&Event::Detail("word ".repeat(100))).unwrap();
        assert!(long[0].detail.chars().count() <= DETAIL_CHARS && long[0].detail.ends_with('…'), "{}", long[0].detail);
    }

    fn planned(lines: &[&str]) -> Event {
        Event::Planned(lines.iter().map(|l| l.to_string()).collect())
    }

    /// Dry-run is there to show its plan: under the task, in plain words.
    #[test]
    fn a_dry_run_task_lists_what_it_would_do() {
        let mut list = TaskList::default();
        told(&mut list, "1", "active", "dry-run", &[("1", "active")]);
        list.on_event(&planned(&["press win", "type \"\u{2022}\u{2022}\u{2022}\"", ""]));
        let plan = ["Would press win", "Would type \"\u{2022}\u{2022}\u{2022}\""];
        let shown = told(&mut list, "1", "done", "dry-run", &[("1", "done")]);
        assert_eq!((shown[0].word.as_str(), &shown[0].plan[..]), ("Planned", &plan.map(String::from)[..]));
        // The mode changes: the finished task keeps its plan ...
        assert_eq!(list.on_event(&Event::Tasks(vec![])).unwrap()[0].plan, plan);
        // ... until a newer Dry-run task has one.
        told(&mut list, "1", "active", "dry-run", &[("1", "active")]);
        let shown = list.on_event(&planned(&["click 1 2"])).unwrap();
        assert_eq!(shown[0].plan, ["Would click"]);
        assert!(shown[1].plan.is_empty());
    }

    #[test]
    fn a_long_plan_is_cut_and_points_to_history() {
        let mut list = TaskList::default();
        list.on_event(&planned(&["wait 5"])); // before the list names the task
        told(&mut list, "1", "active", "dry-run", &[("1", "active")]);
        let shown = list.on_event(&planned(&["click 1 2"; PLAN_LINES + 2])).unwrap();
        assert_eq!(shown[0].plan.len(), PLAN_LINES + 1);
        assert_eq!((shown[0].plan[0].as_str(), shown[0].plan[PLAN_LINES].as_str()), ("Would wait 5 ms", "and 3 more, in History"));
    }

    /// A task that acts has done its steps, not planned them.
    #[test]
    fn a_task_that_acts_lists_no_plan() {
        let mut list = TaskList::default();
        told(&mut list, "1", "active", "background", &[("1", "active")]);
        list.on_event(&planned(&["click 1 2"]));
        let shown = told(&mut list, "1", "done", "background", &[("1", "done")]);
        assert!(shown[0].plan.is_empty());
    }

    #[test]
    fn what_must_be_read_survives_the_first_connection_only() {
        let mut k = Kept::default();
        assert_eq!(k.add("The talk shortcut is unavailable."), "The talk shortcut is unavailable.");
        let both = "The talk shortcut is unavailable.\nThe show/hide shortcut is not valid.";
        assert_eq!(k.add("The show/hide shortcut is not valid."), both, "the second does not hide the first");
        k.add("The talk shortcut is unavailable.");
        assert_eq!(k.connected(), both);
        assert_eq!(k.connected(), "", "a later connection clears the message as before");
    }

    #[test]
    fn a_note_that_no_longer_holds_is_not_said_again() {
        let mut k = Kept::default();
        k.add("Cannot read it right now.");
        let said = k.add("The show/hide shortcut is not valid.");
        k.forget("Cannot read it right now.");
        assert_eq!(without(&said, "Cannot read it right now."), "The show/hide shortcut is not valid.");
        assert_eq!(k.connected(), "The show/hide shortcut is not valid.");
    }

    #[test]
    fn a_new_session_with_nothing_finished_starts_empty() {
        let mut list = TaskList::default();
        list.update(vec![row("1", "active")]);
        assert!(list.update(vec![]).is_empty());
    }

    #[test]
    fn the_list_is_no_longer_than_the_session_reports() {
        let mut list = TaskList::default();
        let many: Vec<TaskRow> = (0..MAX_TASKS).map(|i| row(&i.to_string(), "done")).collect();
        assert_eq!(list.update(many).len(), MAX_TASKS);
        list.update(vec![]);
        let shown = list.update(vec![row("a", "active")]);
        assert_eq!(shown.len(), MAX_TASKS);
        assert_eq!(shown[0].id, "a", "the newest first");
        assert_eq!(shown[1].id, "0");
        assert_eq!(shown[MAX_TASKS - 1].id, (MAX_TASKS - 2).to_string(), "the oldest earlier one falls off");
        let after = list.update(vec![]);
        assert_eq!(after.len(), MAX_TASKS);
        assert!(after.iter().all(|r| r.id != "a"), "the running one was not kept");
    }
}
