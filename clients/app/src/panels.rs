//! The History and Memory windows, wired to the journal and to the brain's
//! notes command. What they show is decided by the pure `history_model` and
//! `notes_model` below (tested on any OS); the rest only fills the Slint
//! windows and runs notes commands off the UI thread. The outside world
//! (the brain, the running apps, the time zone, the session) comes in as
//! `Hooks`, so `main.rs` stays a few lines.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::history::{self, History};
use crate::journal::Journal;
use crate::notes::{self, Answer, Choice, Runner, RunningApp};
use crate::userfile::Trouble;
use crate::ui::{HistoryRow, HistoryWindow, MemoryWindow, NoteApp, StepRow, Theme};

pub const HISTORY_TITLE: &str = "SkyNet History";
pub const MEMORY_TITLE: &str = "SkyNet Memory and Notes";

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------ the models

/// One History list row, as text.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub when: String,
    pub state: String,
    /// The state in words ("Done", "Planned", "Stopped"): the row's dot
    /// alone does not say it.
    pub word: String,
    pub took: String,
}

/// The task the right side shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    pub id: String,
    pub title: String,
    pub meta: String,
    pub notes: String,
    /// (number, plain words, the line, ok)
    pub steps: Vec<(String, String, String, bool)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryModel {
    pub rows: Vec<Row>,
    pub page: usize,
    pub page_label: String,
    pub has_newer: bool,
    pub has_older: bool,
    pub detail: Option<Detail>,
    pub empty_text: String,
}

const NO_TASKS: &str = "No tasks yet";

/// What the History window shows for `query`, `page` and the selected task:
/// that task when it is on the page, else the newest finished one there,
/// else the newest (as on the Mac).
pub fn history_model(
    h: &History,
    query: &str,
    page: usize,
    selected: Option<&str>,
    now_ms: u64,
    offset_s: i64,
) -> HistoryModel {
    let p = h.page(query, page);
    let rows = p
        .tasks
        .iter()
        .map(|t| Row {
            id: t.id.clone(),
            title: t.title.clone(),
            when: history::when(t.started_ms, now_ms, offset_s),
            state: t.state.clone(),
            word: history::state_word_for(&t.state, &t.mode).into(),
            took: history::duration(t.duration_ms(now_ms)),
        })
        .collect();
    let shown = p
        .tasks
        .iter()
        .find(|t| Some(t.id.as_str()) == selected)
        .or_else(|| p.tasks.iter().find(|t| t.finished()))
        .or_else(|| p.tasks.first());
    let detail = shown.map(|t| {
        let gap = t.gap();
        let first = gap.as_ref().map_or(usize::MAX, |(at, _)| *at);
        let mut steps: Vec<_> = t
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let words =
                    if s.line.trim().is_empty() { "Action".to_string() } else { history::words_for(&s.line, &t.mode) };
                let line = match &s.error {
                    Some(e) if !s.ok => format!("{} · {e}", s.line),
                    _ => s.line.clone(),
                };
                let n = if i < first { i + 1 } else { i + 1 + t.omitted };
                (n.to_string(), words, line, s.ok)
            })
            .collect();
        if let Some((at, words)) = gap {
            steps.insert(at, ("…".into(), words, String::new(), true));
        }
        Detail {
            id: t.id.clone(),
            title: t.title.clone(),
            meta: history::meta(t, now_ms, offset_s),
            notes: t.notes.join(" "),
            steps,
        }
    });
    let count = |n: usize| if n == 1 { "1 task".to_string() } else { format!("{n} tasks") };
    let page_label =
        if p.pages > 1 { format!("Page {} of {} · {}", p.page + 1, p.pages, count(p.total)) } else { count(p.total) };
    let empty_text = if !query.trim().is_empty() { "No tasks match your search" } else { NO_TASKS };
    HistoryModel {
        rows,
        page: p.page,
        page_label,
        has_newer: p.page > 0,
        has_older: p.page + 1 < p.pages,
        detail,
        empty_text: empty_text.into(),
    }
}

impl HistoryModel {
    /// Says what is wrong with `history.json`: earlier tasks that cannot be
    /// read are no "No tasks yet".
    pub fn with_trouble(mut self, trouble: Option<&Trouble>) -> HistoryModel {
        let Some(trouble) = trouble else { return self };
        let (none, some) = match trouble {
            Trouble::Unread(_) => ("Earlier tasks cannot be read right now", "earlier ones cannot be read now"),
            Trouble::Unsaved(_) => ("History cannot be saved right now", "not saved yet"),
        };
        if self.empty_text == NO_TASKS {
            self.empty_text = none.into();
        }
        self.page_label = format!("{} · {some}", self.page_label);
        self
    }
}

/// What History's "Replay in Dry-run" sends for task `id`: its request (the
/// title, as on the Mac), refused while a task runs.
pub fn replay_plan(h: &History, id: &str, busy: bool) -> Result<String, String> {
    if busy {
        return Err("SkyNet is working on a task. Wait for it or press Stop, then replay.".into());
    }
    let t = h.get(id).ok_or("That task is no longer in History.")?;
    let text = t.title.trim();
    if text.is_empty() {
        return Err("This task has no request to replay.".into());
    }
    Ok(text.to_string())
}

/// What History's "Copy log" puts on the clipboard for task `id`.
pub fn copy_plan(h: &History, id: &str) -> Result<String, String> {
    h.get(id).map(history::log).ok_or_else(|| "That task is no longer in History.".into())
}

pub const REPLAY_SENT: &str = "Replaying in Dry-run: SkyNet shows what it would do and clicks nothing.";
pub const LOG_COPIED: &str = "Copied the log.";

/// One stored app as the Notes list shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteRow {
    /// The name the notes are stored under (what commands use).
    pub app: String,
    pub label: String,
    pub lines: Vec<String>,
}

/// The stored apps in the order the window lists them (the indexes its
/// buttons send back).
pub fn notes_model(answer: &Answer, choices: &[Choice]) -> Vec<NoteRow> {
    answer
        .app_names()
        .into_iter()
        .map(|app| NoteRow { label: notes::display_name(&app, choices), lines: answer.lines(&app).to_vec(), app })
        .collect()
}

/// The commands for "Add note" with choice `choice` and `text`, checked first.
pub fn add_plan(answer: &Answer, choices: &[Choice], choice: i32, text: &str) -> Result<Vec<Vec<String>>, String> {
    let c = usize::try_from(choice).ok().and_then(|i| choices.get(i)).ok_or("Pick an app first.")?;
    notes::check_app(&c.key)?;
    let stored = answer.app_names().into_iter().find(|a| notes::app_key(a) == notes::app_key(&c.key));
    let existing = stored.as_deref().map(|a| answer.lines(a)).unwrap_or(&[]);
    notes::check_note(text, existing, answer.apps.len(), stored.is_none())?;
    // An app already stored keeps the name it was first stored under.
    Ok(vec![notes::add_args(stored.as_deref().unwrap_or(&c.key), text)])
}

// ------------------------------------------------------------ the windows

/// What the windows need from outside.
pub struct Hooks {
    /// The brain for one notes command (the settings' environment, no keys).
    pub runner: Box<dyn Fn() -> Box<dyn Runner>>,
    /// The running apps; called on a worker thread.
    pub apps: Arc<dyn Fn() -> Vec<RunningApp> + Send + Sync>,
    /// Local time minus UTC, in seconds.
    pub utc_offset_s: Box<dyn Fn() -> i64>,
    /// Hands `memory.set` text to the session.
    pub send_memory: Box<dyn Fn(String)>,
    /// Tells the person something about their files (`Journal::take_notices`).
    pub tell: Box<dyn Fn(String)>,
    /// Takes that back: it no longer holds.
    pub untell: Box<dyn Fn(String)>,
    /// Hands a History replay's request to the session.
    pub replay: Box<dyn Fn(String)>,
    /// Puts text on the clipboard.
    #[allow(clippy::type_complexity)]
    pub copy: Box<dyn Fn(&str) -> Result<(), String>>,
    /// Brings this app's window with that title to the front.
    pub to_front: Box<dyn Fn(&str)>,
    /// Dark windows now (Settings > Appearance, or Windows with System).
    pub dark: Box<dyn Fn() -> bool>,
    /// Sizes a window just shown to the screen (logical width and height
    /// wanted) and gives its title bar the theme.
    #[allow(clippy::type_complexity)]
    pub place: Box<dyn Fn(&slint::Window, &str, f32, f32, bool)>,
    /// SkyNet's own executables, never offered for notes.
    pub own: Vec<String>,
}

#[derive(Default)]
struct View {
    query: String,
    page: usize,
    selected: Option<String>,
    /// The journal serial last drawn (History, Memory).
    drawn: (u64, u64),
}

#[derive(Default)]
struct NotesState {
    answer: Answer,
    choices: Vec<Choice>,
}

pub struct Panels {
    journal: Arc<Mutex<Journal>>,
    history: HistoryWindow,
    memory: MemoryWindow,
    view: Rc<RefCell<View>>,
    notes: Arc<Mutex<NotesState>>,
    hooks: Rc<Hooks>,
    _timer: slint::Timer,
}

impl Panels {
    /// Both windows, hidden, wired; and the session gets the memory now.
    pub fn new(journal: Arc<Mutex<Journal>>, hooks: Hooks) -> Result<Rc<Panels>, String> {
        let history = HistoryWindow::new().map_err(|e| e.to_string())?;
        let memory = MemoryWindow::new().map_err(|e| e.to_string())?;
        let hooks = Rc::new(hooks);
        (hooks.send_memory)(lock(&journal).context());
        let panels = Rc::new(Panels {
            journal,
            history,
            memory,
            view: Rc::default(),
            notes: Arc::default(),
            hooks,
            _timer: slint::Timer::default(),
        });
        panels.wire();
        Ok(panels)
    }

    pub fn journal(&self) -> Arc<Mutex<Journal>> {
        self.journal.clone()
    }

    /// Settings saved: Memory on or off (the session hears of a change).
    pub fn memory_setting(&self, on: bool) {
        let changed = lock(&self.journal).set_memory_on(on);
        if let Some(text) = changed {
            (self.hooks.send_memory)(text);
        }
        self.fill_memory();
    }

    pub fn show_history(&self) {
        self.view.borrow_mut().drawn.0 = u64::MAX;
        self.fill_history();
        let dark = (self.hooks.dark)();
        self.history.global::<Theme>().set_dark(dark);
        let shown = self.history.window().is_visible();
        let _ = self.history.show();
        if !shown {
            (self.hooks.place)(self.history.window(), HISTORY_TITLE, 780.0, 520.0, dark);
        }
        (self.hooks.to_front)(HISTORY_TITLE);
    }

    pub fn show_memory(&self) {
        self.fill_memory();
        fill_notes(&self.memory, &lock(&self.notes));
        let dark = (self.hooks.dark)();
        self.memory.global::<Theme>().set_dark(dark);
        let shown = self.memory.window().is_visible();
        let _ = self.memory.show();
        if !shown {
            (self.hooks.place)(self.memory.window(), MEMORY_TITLE, 560.0, 640.0, dark);
        }
        (self.hooks.to_front)(MEMORY_TITLE);
        self.run_notes(vec![], true);
    }

    /// The show/hide shortcut hid SkyNet: these go too.
    pub fn hide(&self) {
        let _ = self.history.hide();
        let _ = self.memory.hide();
    }

    /// Settings > Appearance changed (or Windows did, with System).
    pub fn set_dark(&self, dark: bool) {
        self.history.global::<Theme>().set_dark(dark);
        self.memory.global::<Theme>().set_dark(dark);
    }

    fn fill_history(&self) {
        let serial = lock(&self.journal).serial;
        let model = {
            let j = lock(&self.journal);
            let v = self.view.borrow();
            let (now, offset) = (history::now_ms(), (self.hooks.utc_offset_s)());
            history_model(&j.history, &v.query, v.page, v.selected.as_deref(), now, offset).with_trouble(j.history_trouble())
        };
        {
            let mut v = self.view.borrow_mut();
            v.page = model.page;
            v.drawn.0 = serial;
        }
        let w = &self.history;
        let rows: Vec<HistoryRow> = model
            .rows
            .into_iter()
            .map(|r| HistoryRow {
                id: r.id.into(),
                title: r.title.into(),
                when: r.when.into(),
                state: r.state.into(),
                word: r.word.into(),
                took: r.took.into(),
            })
            .collect();
        w.set_rows(ModelRc::new(VecModel::from(rows)));
        w.set_page_label(model.page_label.into());
        w.set_has_newer(model.has_newer);
        w.set_has_older(model.has_older);
        w.set_empty_text(model.empty_text.into());
        w.set_busy(lock(&self.journal).busy);
        let d = model.detail;
        // "Copied the log." was said of the task shown until now.
        if d.as_ref().map_or("", |d| d.id.as_str()) != w.get_selected().as_str() {
            w.set_action_status("".into());
        }
        w.set_selected(d.as_ref().map(|d| d.id.clone()).unwrap_or_default().into());
        w.set_detail_title(d.as_ref().map(|d| d.title.clone()).unwrap_or_default().into());
        w.set_detail_meta(d.as_ref().map(|d| d.meta.clone()).unwrap_or_default().into());
        w.set_detail_notes(d.as_ref().map(|d| d.notes.clone()).unwrap_or_default().into());
        let steps: Vec<StepRow> = d
            .map(|d| d.steps)
            .unwrap_or_default()
            .into_iter()
            .map(|(n, words, line, ok)| StepRow { n: n.into(), words: words.into(), line: line.into(), ok })
            .collect();
        w.set_steps(ModelRc::new(VecModel::from(steps)));
    }

    fn fill_memory(&self) {
        let j = lock(&self.journal);
        self.view.borrow_mut().drawn.1 = j.serial;
        let w = &self.memory;
        let texts = |l: &[crate::memory::Entry]| -> ModelRc<SharedString> {
            ModelRc::new(VecModel::from(l.iter().map(|e| SharedString::from(e.text.as_str())).collect::<Vec<_>>()))
        };
        w.set_memory_on(j.memory_on);
        w.set_preferences(texts(&j.memory.contents.preferences));
        w.set_remembered(texts(&j.memory.contents.tasks));
        w.set_memory_status(j.memory_trouble().unwrap_or_default().into());
    }

    /// Runs `plan` (then lists) off the UI thread; with `apps`, also reads
    /// the running apps. The window updates when the brain answers.
    fn run_notes(&self, plan: Vec<Vec<String>>, apps: bool) {
        if self.memory.get_working() {
            return;
        }
        self.memory.set_working(true);
        self.memory.set_notes_status("".into());
        let runner = (self.hooks.runner)();
        let read_apps = apps.then(|| self.hooks.apps.clone());
        let own = self.hooks.own.clone();
        let (weak, state) = (self.memory.as_weak(), self.notes.clone());
        let changes = !plan.is_empty();
        std::thread::spawn(move || {
            let answer = notes::run_all(runner.as_ref(), &plan);
            let stored = notes::stored_after(runner.as_ref(), &answer);
            let choices = read_apps.map(|f| {
                let own: Vec<&str> = own.iter().map(String::as_str).collect();
                notes::choices(&f(), &own)
            });
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = weak.upgrade() else { return };
                let mut st = lock(&state);
                if let Some(c) = choices {
                    // Keep the picked app picked when the list changes.
                    let picked =
                        usize::try_from(w.get_choice()).ok().and_then(|i| st.choices.get(i)).map(|c| c.key.clone());
                    w.set_choice(picked.and_then(|k| c.iter().position(|x| x.key == k)).map_or(-1, |i| i as i32));
                    st.choices = c;
                }
                if let Some(stored) = stored {
                    // An edit is of a line by its place: over when the notes
                    // are others now. What was typed stays in the field.
                    if changes && (answer.ok || stored.apps != st.answer.apps) {
                        w.set_edit_app(-1);
                        w.set_edit_line(-1);
                    }
                    st.answer = stored;
                }
                if answer.ok && changes {
                    w.set_note_text("".into());
                }
                w.set_notes_status(answer.error.clone().unwrap_or_default().into());
                fill_notes(&w, &st);
                w.set_working(false);
            });
        });
    }

    /// The app in row `app` of the notes list, with its notes.
    fn note_row(&self, app: i32) -> Result<NoteRow, String> {
        let st = lock(&self.notes);
        let rows = notes_model(&st.answer, &st.choices);
        usize::try_from(app)
            .ok()
            .and_then(|i| rows.into_iter().nth(i))
            .ok_or_else(|| "That app's notes are gone; refresh and try again.".into())
    }

    fn wire(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let me = move || weak.upgrade();
        {
            let me = me.clone();
            self.history.on_search(move |q| {
                if let Some(p) = me() {
                    {
                        let mut v = p.view.borrow_mut();
                        v.query = q.to_string();
                        v.page = 0;
                    }
                    p.fill_history();
                }
            });
        }
        {
            let me = me.clone();
            self.history.on_page(move |d| {
                if let Some(p) = me() {
                    {
                        let mut v = p.view.borrow_mut();
                        v.page = v.page.saturating_add_signed(d as isize);
                        v.selected = None;
                    }
                    p.fill_history();
                }
            });
        }
        {
            let me = me.clone();
            self.history.on_select(move |id| {
                if let Some(p) = me() {
                    p.view.borrow_mut().selected = Some(id.to_string());
                    p.history.set_action_status("".into());
                    p.fill_history();
                }
            });
        }
        {
            let me = me.clone();
            self.history.on_replay(move |id| {
                let Some(p) = me() else { return };
                let plan = {
                    let j = lock(&p.journal);
                    replay_plan(&j.history, &id, j.busy)
                };
                let status = match plan {
                    Ok(text) => {
                        (p.hooks.replay)(text);
                        REPLAY_SENT.to_string()
                    }
                    Err(e) => e,
                };
                p.history.set_action_status(status.into());
            });
        }
        {
            let me = me.clone();
            self.history.on_copy_log(move |id| {
                let Some(p) = me() else { return };
                let log = copy_plan(&lock(&p.journal).history, &id);
                let status = match log.and_then(|text| (p.hooks.copy)(&text)) {
                    Ok(()) => LOG_COPIED.to_string(),
                    Err(e) => format!("Could not copy the log: {e}"),
                };
                p.history.set_action_status(status.into());
            });
        }
        {
            let me = me.clone();
            self.memory.on_clear_memory(move || {
                let Some(p) = me() else { return };
                let cleared = lock(&p.journal).clear_memory();
                (p.hooks.send_memory)(cleared);
                p.fill_memory();
            });
        }
        {
            let me = me.clone();
            self.memory.on_add_note(move |choice, text| {
                let Some(p) = me() else { return };
                let plan = {
                    let st = lock(&p.notes);
                    add_plan(&st.answer, &st.choices, choice, &text)
                };
                match plan {
                    Ok(plan) => p.run_notes(plan, false),
                    Err(e) => p.memory.set_notes_status(e.into()),
                }
            });
        }
        {
            let me = me.clone();
            self.memory.on_save_edit(move |app, line, text| {
                let Some(p) = me() else { return };
                let plan = p.note_row(app).and_then(|r| {
                    let line = usize::try_from(line).unwrap_or(usize::MAX);
                    notes::edit_plan(&r.app, &r.lines, line, &text)
                });
                match plan {
                    Ok(plan) if plan.is_empty() => {
                        p.memory.set_edit_app(-1);
                        p.memory.set_edit_line(-1);
                        p.memory.set_note_text("".into());
                    }
                    Ok(plan) => p.run_notes(plan, false),
                    Err(e) => p.memory.set_notes_status(e.into()),
                }
            });
        }
        {
            let me = me.clone();
            self.memory.on_remove_note(move |app, line| {
                let Some(p) = me() else { return };
                let plan = p.note_row(app).and_then(|r| {
                    let line = usize::try_from(line).unwrap_or(usize::MAX);
                    notes::drop_plan(&r.app, &r.lines, line)
                });
                match plan {
                    Ok(plan) => p.run_notes(plan, false),
                    Err(e) => p.memory.set_notes_status(e.into()),
                }
            });
        }
        {
            let me = me.clone();
            self.memory.on_remove_app(move |app| {
                let Some(p) = me() else { return };
                match p.note_row(app) {
                    Ok(r) => p.run_notes(vec![notes::remove_args(&r.app)], false),
                    Err(e) => p.memory.set_notes_status(e.into()),
                }
            });
        }
        // Esc closes either window.
        {
            let me = me.clone();
            self.history.on_close(move || {
                if let Some(p) = me() {
                    let _ = p.history.hide();
                }
            });
        }
        {
            let me = me.clone();
            self.memory.on_close(move || {
                if let Some(p) = me() {
                    let _ = p.memory.hide();
                }
            });
        }
        {
            let me = me.clone();
            self.memory.on_refresh(move || {
                if let Some(p) = me() {
                    p.run_notes(vec![], true);
                }
            });
        }
        // Files that could not be read or saved are tried again here (nothing
        // is read or written while there are none), what became of them is
        // told, and open windows follow the journal (new tasks, steps, memory).
        self._timer.start(slint::TimerMode::Repeated, Duration::from_millis(700), move || {
            let Some(p) = me() else { return };
            let (serial, memory, solved, notices) = {
                let mut j = lock(&p.journal);
                let memory = j.retry(history::now_ms());
                (j.serial, memory, j.take_solved(), j.take_notices())
            };
            if let Some(text) = memory {
                (p.hooks.send_memory)(text);
            }
            solved.into_iter().for_each(|n| (p.hooks.untell)(n));
            notices.into_iter().for_each(|n| (p.hooks.tell)(n));
            let drawn = p.view.borrow().drawn;
            if p.history.window().is_visible() && drawn.0 != serial {
                p.fill_history();
            }
            if p.memory.window().is_visible() && drawn.1 != serial {
                p.fill_memory();
            }
        });
    }
}

fn fill_notes(w: &MemoryWindow, st: &NotesState) {
    let rows: Vec<NoteApp> = notes_model(&st.answer, &st.choices)
        .into_iter()
        .map(|r| NoteApp {
            label: r.label.into(),
            lines: ModelRc::new(VecModel::from(r.lines.into_iter().map(SharedString::from).collect::<Vec<_>>())),
        })
        .collect();
    w.set_note_apps(ModelRc::new(VecModel::from(rows)));
    let labels: Vec<SharedString> = st.choices.iter().map(|c| c.label.as_str().into()).collect();
    w.set_choices(ModelRc::new(VecModel::from(labels)));
    w.set_notes_enabled(st.answer.enabled);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{Step, TaskUpdate};

    fn up(id: &str, state: &str, title: &str) -> TaskUpdate {
        TaskUpdate {
            session: "s".into(),
            task_id: id.into(),
            title: title.into(),
            state: state.into(),
            origin: Some("user".into()),
            notes: None,
            mode: "background".into(),
        }
    }

    const T: u64 = 1_797_516_300_000; // 2026-12-17 14:05 UTC

    #[test]
    fn history_shows_the_selected_or_the_newest_finished_task() {
        let mut h = History::default();
        assert_eq!(history_model(&h, "", 0, None, T, 0).detail, None);
        assert_eq!(history_model(&h, "", 0, None, T, 0).empty_text, "No tasks yet");
        h.update(&TaskUpdate { notes: Some(vec!["Saved".into(), "twice".into()]), ..up("1", "done", "save it") }, T);
        h.update(&up("2", "active", "rename it"), T + 1_000);
        h.record("s", Step { cmd_id: "c1".into(), line: "press ctrl+s".into(), ok: true, error: None, ms: None });
        let failed =
            Step { cmd_id: "c2".into(), line: "click 3 4".into(), ok: false, error: Some("gone".into()), ms: None };
        h.record("s", failed);
        let m = history_model(&h, "", 0, None, T + 5_000, 0);
        assert_eq!(m.rows.len(), 2);
        assert_eq!(m.rows[0].title, "rename it");
        assert_eq!((m.rows[0].when.as_str(), m.rows[0].took.as_str()), ("Today 14:05", "4.0 s"));
        assert_eq!((m.rows[0].word.as_str(), m.rows[1].word.as_str()), ("Working", "Done"));
        let d = m.detail.unwrap();
        assert_eq!(d.title, "save it", "the newest finished task first");
        assert_eq!(d.notes, "Saved twice");
        assert_eq!(m.page_label, "2 tasks");
        assert!(!m.has_newer && !m.has_older);
        let running = h.tasks[0].id.clone();
        let d = history_model(&h, "", 0, Some(&running), T + 5_000, 0).detail.unwrap();
        assert_eq!(d.meta, "Today 14:05 · Background · 2 actions · 4.0 s · Working");
        assert_eq!(
            d.steps,
            vec![
                ("1".into(), "Pressed ctrl+s".into(), "press ctrl+s".into(), true),
                ("2".into(), "Clicked".into(), "click 3 4 · gone".into(), false),
            ]
        );
        let none = history_model(&h, "zzz", 0, Some(&running), T, 0);
        assert_eq!((none.rows.len(), none.detail, none.empty_text.as_str()), (0, None, "No tasks match your search"));
        assert_eq!(none.page_label, "0 tasks");
    }

    #[test]
    fn a_long_task_shows_where_actions_are_missing() {
        let mut h = History::default();
        h.update(&up("1", "active", "loop"), T);
        for i in 1..=history::MAX_STEPS + 40 {
            h.record("s", Step { cmd_id: i.to_string(), line: format!("wait {i}"), ok: true, error: None, ms: None });
        }
        let steps = history_model(&h, "", 0, None, T, 0).detail.unwrap().steps;
        let first = history::FIRST_STEPS;
        assert_eq!(steps[first - 1].0, "100");
        assert_eq!((steps[first].0.as_str(), steps[first].1.as_str()), ("…", "40 actions here are not kept in History"));
        assert_eq!((steps[first + 1].0.as_str(), steps[first + 1].2.as_str()), ("141", "wait 141"));
        assert_eq!(steps.last().unwrap().0, "340");
    }

    #[test]
    fn history_says_that_its_file_cannot_be_read() {
        let unread = Trouble::Unread("held".into());
        let mut h = History::default();
        let empty = history_model(&h, "", 0, None, T, 0);
        assert_eq!(empty.clone().with_trouble(None), empty);
        assert_eq!(empty.with_trouble(Some(&unread)).empty_text, "Earlier tasks cannot be read right now");
        h.update(&up("1", "done", "save it"), T);
        let shown = |t: &Trouble| history_model(&h, "", 0, None, T, 0).with_trouble(Some(t)).page_label;
        assert_eq!(shown(&unread), "1 task · earlier ones cannot be read now");
        assert_eq!(shown(&Trouble::Unsaved("full".into())), "1 task · not saved yet");
        let none = history_model(&h, "zzz", 0, None, T, 0).with_trouble(Some(&unread));
        assert_eq!(none.empty_text, "No tasks match your search");
    }

    #[test]
    fn a_dry_run_tasks_actions_are_plans_in_history() {
        let mut h = History::default();
        let line = |id: &str, line: &str| Step { cmd_id: id.into(), line: line.into(), ok: true, error: None, ms: None };
        let dry = |state: &str| TaskUpdate { mode: "dry-run".into(), ..up("1", state, "save it") };
        h.update(&dry("active"), T);
        h.record("s", line("c1", "click 3 4"));
        h.record("s", line("c2", "type \"Q4\""));
        h.record("s", line("c5", "done \"Saved the file\""));
        h.update(&dry("done"), T + 1_000);
        h.update(&up("2", "active", "save it"), T + 2_000); // Background
        h.record("s", line("c3", "click 3 4"));
        h.record("s", line("c4", "done \"Saved the file\""));
        h.update(&up("2", "done", "save it"), T + 3_000);
        let words = |id: &str| -> Vec<String> {
            history_model(&h, "", 0, Some(id), T + 9_000, 0).detail.unwrap().steps.into_iter().map(|s| s.1).collect()
        };
        // The end of a plan is planned too: nothing was saved.
        assert_eq!(words(&h.tasks[1].id), ["Would click", "Would type \"Q4\"", "Planned: Saved the file"]);
        assert_eq!(words(&h.tasks[0].id), ["Clicked", "Saved the file"], "a Background task really clicked");
    }

    #[test]
    fn history_pages() {
        let mut h = History::default();
        for i in 0..(history::PAGE * 2 + 1) {
            h.update(&up(&i.to_string(), "done", &format!("t{i}")), T + i as u64);
        }
        let m = history_model(&h, "", 1, None, T, 0);
        assert_eq!(m.page_label, format!("Page 2 of 3 · {} tasks", history::PAGE * 2 + 1));
        assert!(m.has_newer && m.has_older);
        let last = history_model(&h, "", 9, None, T, 0);
        assert_eq!((last.page, last.rows.len(), last.has_older), (2, 1, false));
    }

    #[test]
    fn replay_sends_the_request_unless_a_task_runs() {
        let mut h = History::default();
        h.update(&up("1", "done", "  open the report  "), T);
        h.update(&up("2", "stopped", "   "), T + 1);
        let id = h.tasks[1].id.clone();
        assert_eq!(replay_plan(&h, &id, false).as_deref(), Ok("open the report"));
        assert!(replay_plan(&h, &id, true).unwrap_err().contains("working on a task"), "refused while a task runs");
        assert!(replay_plan(&h, "gone", false).is_err());
        assert!(replay_plan(&h, &h.tasks[0].id, false).is_err(), "nothing to replay");
    }

    #[test]
    fn copy_log_is_the_tasks_lines_and_times() {
        let mut h = History::default();
        h.update(&up("1", "active", "save it"), T);
        h.record("s", Step { cmd_id: "c1".into(), line: "press ctrl+s".into(), ok: true, error: None, ms: None });
        h.clock("s", "c1", 1_500.0);
        h.record("s", Step { cmd_id: "c2".into(), line: "wait 500".into(), ok: false, error: None, ms: None });
        let id = h.tasks[0].id.clone();
        assert_eq!(copy_plan(&h, &id).as_deref(), Ok("press ctrl+s\t1.50 s\nwait 500\t0.00 s"));
        assert!(copy_plan(&h, "gone").is_err());
    }

    #[test]
    fn notes_rows_and_adding() {
        let mut a = Answer::default();
        a.apps.insert("olk".into(), vec!["Sign as Sam".into()]);
        a.apps.insert("Code".into(), vec!["Use tabs".into()]);
        let choices = vec![
            Choice { key: "notepad".into(), label: "Notepad".into() },
            Choice { key: "OLK".into(), label: "Microsoft Outlook (OLK)".into() },
        ];
        let rows = notes_model(&a, &choices);
        assert_eq!(rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["Code", "Microsoft Outlook (OLK)"]);
        assert_eq!(rows[1].app, "olk");
        assert_eq!(add_plan(&a, &choices, 0, " Use spaces ").unwrap(), vec![notes::add_args("notepad", "Use spaces")]);
        assert_eq!(
            add_plan(&a, &choices, 1, "Be brief").unwrap(),
            vec![notes::add_args("olk", "Be brief")],
            "an app keeps the name it was stored under"
        );
        assert!(add_plan(&a, &choices, -1, "x").is_err(), "nothing picked");
        assert!(add_plan(&a, &choices, 5, "x").is_err());
        assert!(add_plan(&a, &choices, 1, "Sign as Sam").is_err(), "already there");
        assert!(add_plan(&a, &choices, 0, "").is_err());
    }
}
