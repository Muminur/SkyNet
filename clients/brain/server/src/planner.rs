//! The planner loop of one task (`brain/loop.py` Brain and
//! `server/dispatch.py` SessionBrain and WireSink), on the task's job
//! thread: ask the model for lines, parse each as it streams in, run it
//! through the safety gate, send it to the client and wait for the
//! acknowledgement, until `done`, a stop, or the turn or time limit.
//!
//! The pointer lane (`point.rs`), `inspect` zooms, drawings (sent to a
//! client that offers `draw`, the four v1 ink lines to any client, within
//! the draw budget; `draw.event` comes back as feedback), `copy` (the
//! region cut from the turn's frame as a PNG) and the run log are here.
//! Not ported: letting go of a held mouse button where it went down (see
//! the README).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use skynet_gate::Action;
use skynet_gate::rules::{FOCUS_KEYS, MODIFIER_KEYS};
use skynet_lines::commands::{Elements, LineParser};
use skynet_lines::draw::{DrawBudget, feedback_line, is_any_draw_verb, is_legacy};
use skynet_lines::elements::{ElementTable, clean_text};
use skynet_lines::{Command, Parsed, parse_line};
use skynet_protocol::ev;
use serde_json::{Map, Value, json};

use crate::decider::Decider;
use crate::frames::Frame;
use crate::gate::{AX_FOCUS_FAILED, Gate, Verdict, command_element, element_describe};
use crate::instant::{self, Intent};
use crate::decider::step_done as step_done_question;
use crate::prompt::{Context, PromptOptions, build_context, mode_prompt};
use crate::provider::{Image, Message, Provider, Request, unreadable_reply};
use crate::session::{Cancelled, Session};

const MUTATING: &[&str] = &[
    "click", "double", "drag", "type", "press", "hold", "scroll", "open", "copy", "el_press", "el_type", "el_focus",
];
const COORD_VERBS: &[&str] = &[
    "move", "click", "double", "drag", "scroll", "inspect", "point_at", "circle", "arrow", "highlight", "copy",
];
/// Guide points and draws but never acts (`commands.GUIDE_VERBS`: these plus
/// `SHOW_VERBS`, i.e. point_at, el_point and every drawing verb).
pub const GUIDE_VERBS: &[&str] = &[
    "say", "done", "note", "task", "wait", "inspect", "point_at", "el_point", "box", "highlight", "circle", "ellipse",
    "line", "arrow", "stroke", "step", "label", "card", "text", "pen", "marker", "erase", "answer", "clear", "el_box",
    "el_highlight", "el_circle", "el_ellipse", "el_arrow", "el_step", "el_label", "el_card", "el_answer",
];
/// `CLIPBOARD_NOTICE`: said once per task when `copy` replaced the user's clipboard.
pub const CLIPBOARD_NOTICE: &str = "I copied a picture to your clipboard. It replaced what you had copied before.";
const TEXT_ROLES: &[&str] = &["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox", "field", "combobox"];
pub const STOPPED_BEFORE_SEND: &str = "stopped before send";
const MAX_RECOVERIES: u32 = 2;
const FOCUS_REPORT_LAG_S: f64 = 1.2;
const DONE_THRESHOLD: f64 = 0.5;
const EARLY_DONE_THRESHOLD: f64 = 0.8;

const RECOVERY_HINTS: &[(&str, &str)] = &[
    (
        "no_target_app",
        "no app is receiving input yet. Write open \"App name\" for the app you need, or click inside one of its \
         windows first; system-wide shortcuts such as Spotlight do not work here.",
    ),
    (
        "open_not_found",
        "no app or folder has that name on this computer. Use the exact app name, or do the job in an app that is \
         already open.",
    ),
    (
        "off_target_app",
        "this session is limited to one app, so another app or a folder cannot be opened. Do the task inside the \
         shared app, or tell the user with say what you need them to share.",
    ),
    (
        "element_disabled",
        "that element is disabled right now. Look at the screenshot for what must happen first.",
    ),
    (
        "off_target_element",
        "that element is not in the app you are working in. Use the elements listed this turn.",
    ),
    (
        "background_focus",
        "focusing that element would bring its app to the front, which Background mode never does. Click it by its \
         position, or type into it with type #N; if it really needs focus, say so with say and ask the user to \
         switch to Drive mode.",
    ),
    (
        "off_target_window",
        "that point is outside the target app's window. Click and scroll only inside the app's window shown in the \
         screenshot.",
    ),
];

/// Windows Background refusals and failures known by how the whole message
/// starts: their code (`bad_command`, `uia`, `input`) is shared with errors
/// that must stop the task, so `RECOVERY_HINTS` cannot tell them apart.
const RECOVERY_MESSAGES: &[(&str, &str)] = &[
    (
        "bad_command: shortcuts with modifiers",
        "Background cannot press shortcuts with ctrl/alt/shift/win on Windows, and a lone alt or win is refused too. \
         Use the app's menus, buttons or numbered elements instead, or tell the user with say that this step needs \
         Drive mode.",
    ),
    (
        "bad_command: element takes no text",
        "that element takes no typed text. Click the text field by its position, then write type \"...\" without #N.",
    ),
    (
        "uia: act:",
        "the app reported an error for that element action, but the action may already have taken effect (its \
         dialog may have closed, or the call timed out). Look at the new screenshot first. Only if it shows the \
         step did not happen, click the element by its position or use another element. Never repeat a step that \
         sends, deletes or pays unless the screenshot shows it failed; if you are unsure, say what is blocking you.",
    ),
    (
        "input: post:",
        "the app did not accept the click or keys sent to it, and part of the line may have reached it. Look at the \
         new screenshot before you act again, then try another way, or say what is blocking you.",
    ),
];

/// The failures above that are raised by a call that was already under way,
/// so the line may have partly reached the app. The others are refused before
/// anything is posted.
const MAY_HAVE_POSTED: &[&str] = &["uia: act:", "input: post:"];

fn is(verb: &str, set: &[&str]) -> bool {
    set.contains(&verb)
}

fn recoverable(error: &str, mode: &str) -> Option<&'static str> {
    if mode != "background" && mode != "dry-run" {
        return None;
    }
    let code = error.split(':').next().unwrap_or_default().trim();
    let by_code = RECOVERY_HINTS.iter().find(|(c, _)| *c == code).map(|(_, h)| *h);
    by_code.or_else(|| {
        let error = error.trim_start();
        RECOVERY_MESSAGES.iter().find(|(start, _)| error.starts_with(start)).map(|(_, h)| *h)
    })
}

fn may_have_posted(error: &str) -> bool {
    let error = error.trim_start();
    MAY_HAVE_POSTED.iter().any(|start| error.starts_with(start))
}

/// Whether a routine step that failed with `error` hands the rest to the
/// planner: only a refusal that is explicit and happened before anything was
/// posted. A line that may have reached the app is never played again.
fn hands_off(error: &str, mode: &str) -> bool {
    error == "stale_target" || (recoverable(error, mode).is_some() && !may_have_posted(error))
}

/// A line after which keyboard focus may be somewhere else.
fn moves_focus(cmd: &Command) -> bool {
    let v = cmd.verb.as_str();
    if matches!(v, "el_focus" | "el_type" | "el_press" | "click" | "double" | "drag" | "open" | "type") {
        return true;
    }
    let key = cmd.args.get("key").and_then(Value::as_str);
    if v == "hold" || v == "release" {
        return key == Some("all") || !key.is_some_and(|k| MODIFIER_KEYS.contains(&k));
    }
    v == "press" && !keys(cmd).iter().all(|k| MODIFIER_KEYS.contains(&k.as_str()))
}

fn keys(cmd: &Command) -> Vec<String> {
    cmd.args
        .get("keys")
        .and_then(Value::as_array)
        .map(|k| k.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Where a line acts, in frame pixels.
fn target(cmd: &Command, frame: &Frame) -> Option<Value> {
    if let Some(el) = command_element(cmd) {
        let n = |k: &str| el.get(k).and_then(Value::as_i64).unwrap_or(0);
        return Some(json!({"x": n("x") + n("w") / 2, "y": n("y") + n("h") / 2, "display": frame.display}));
    }
    if !is(&cmd.verb, COORD_VERBS) {
        return None;
    }
    let a = &cmd.args;
    Some(json!({
        "x": a.get("x").or_else(|| a.get("x1")).cloned().unwrap_or(Value::Null),
        "y": a.get("y").or_else(|| a.get("y1")).cloned().unwrap_or(Value::Null),
        "display": frame.display,
    }))
}

/// How a planned task ended (`RunResult`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub status: String,
    pub summary: String,
    pub error: String,
    pub turns: u32,
    pub commands: u32,
    pub failed_model: String,
}

impl RunResult {
    fn new(status: &str) -> RunResult {
        RunResult {
            status: status.into(),
            summary: String::new(),
            error: String::new(),
            turns: 0,
            commands: 0,
            failed_model: String::new(),
        }
    }
}

/// What happened to one dispatched line.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub verdict: Option<Action>,
    pub error: Option<String>,
    pub skipped: bool,
    /// Not drawn (no `draw` capability, or past the draw budget): refused
    /// before it got a command id, and not a denial that stops anything.
    pub soft: bool,
}

/// What the gate needs about where a line lands (`_plan`).
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub targets: Vec<Map<String, Value>>,
    pub held: Vec<String>,
}

pub struct Brain {
    s: Arc<Session>,
    cancel: Arc<AtomicBool>,
    provider: Option<Box<dyn Provider>>,
    decider: Box<dyn Decider>,
    pub task: String,
    dry_run: bool,
    guide: bool,
    max_turns: u32,
    scripted: bool,
    elements_on: bool,
    /// The space the model writes X Y in: pixels or norm1000.
    space: String,
    /// The system prompt's switches (all but `elements`, set per turn).
    prompt: PromptOptions,
    /// Planner hints, one context line each (client state, mode, memory).
    pub hints: Vec<String>,
    /// Command lines this turn handed to the dispatcher.
    turn_commands: u32,
    /// The app the last `open "X"` that ran named (not a URL).
    opened: Option<String>,
    /// The needs_replan watch of this task (live modes only).
    replan: Option<Arc<Mutex<Replan>>>,
    /// Steps recorded for a routine candidate (Private mode, `routines` clients).
    pub recording: Option<crate::routines::Recording>,
    pub confirmed: Vec<String>,
    pub said: Vec<String>,
    pub feedback: Vec<String>,
    pub outcomes: Vec<Outcome>,
    done_summary: Option<String>,
    interrupted: bool,
    killswitch: Option<String>,
    recoveries: u32,
    table: Option<ElementTable>,
    focus: Option<Map<String, Value>>,
    pointer_at: Option<(i64, i64)>,
    planned_held: BTreeSet<String>,
    client_stale: bool,
    last_mutating: Option<Command>,
    last_dispatch_t: Option<f64>,
    last_dispatch_client_t: Option<f64>,
    changes_at_mutation: u64,
    repeat_streak: u32,
    prev_actions: Vec<String>,
    turn_actions: Vec<String>,
    repeat_blocked: Vec<String>,
    turn_verbs: BTreeSet<String>,
    turn_mutated: bool,
    refused_turn: bool,
    showed: bool,
    inspected: bool,
    /// Run-log clocks of this turn (`ActionTiming`): the turn, the request
    /// and first-reply times, and the current line's start and end.
    turn_no: u32,
    turn_index: u32,
    turn_frame_t: f64,
    request_t: f64,
    headers_t: Option<f64>,
    line_marks: (Option<f64>, Option<f64>),
    timings: Vec<crate::telemetry::ActionTiming>,
    /// `inspect` zooms for the next turn: the crop and its label.
    extra_images: Vec<(Image, String)>,
    /// The pointer lane (`point "..."`): a Private-mode client and a
    /// configured pointer only.
    pointer: Option<crate::point::DexterPointer>,
    /// The draw budget and the `draw.event` feedback, shared with the
    /// session while this brain plans a task.
    pub draw_lane: Arc<Mutex<DrawLane>>,
    /// `copy` already told the user their clipboard changed (once per task).
    clipboard_said: bool,
}

/// What a planning brain shares with its session about drawings: the draw
/// budget, and `draw.event` feedback for the next turn (`Brain.draw_event`).
#[derive(Debug, Default)]
pub struct DrawLane {
    pub budget: DrawBudget,
    pub feedback: Vec<String>,
}

impl DrawLane {
    /// `Brain.draw_event`: the client reported something about the drawings.
    pub fn event(&mut self, kind: &str, ids: &[String], by: &str) {
        if kind == "cleared" {
            self.budget.cleared();
        } else if kind == "dismissed" {
            self.budget.dismissed(ids);
        }
        let line = feedback_line(kind, ids, by);
        // The same news twice tells the model nothing new (a drawing that
        // settled twice, a repeated pause): keep the first copy.
        if !self.feedback.contains(&line) {
            self.feedback.push(line);
        }
    }
}

/// `_draw_refusal`: why a draw line may not go out (capability, limits),
/// or None (and it is counted against the budget).
pub fn draw_refusal(draw: bool, budget: &mut DrawBudget, cmd: &Command, now: f64) -> Option<String> {
    if !draw && !is_legacy(&cmd.verb, &cmd.args) {
        return Some(
            "this client cannot draw that; use say, point, or plain circle, arrow and highlight lines without \
             labels, ids or options"
                .into(),
        );
    }
    budget.check(&cmd.verb, &cmd.args, now)
}

enum TurnError {
    Cancelled,
    Model(String),
}

impl From<Cancelled> for TurnError {
    fn from(_: Cancelled) -> Self {
        TurnError::Cancelled
    }
}

impl Brain {
    pub fn new(
        s: Arc<Session>,
        provider: Option<Box<dyn Provider>>,
        decider: Box<dyn Decider>,
        cancel: Arc<AtomicBool>,
    ) -> Brain {
        let (mode, elements_on, platform, draw, draw_visible, private) = {
            let st = s.lock();
            (
                st.mode.clone(),
                st.target_app.is_some(),
                st.resolved_platform(),
                st.capabilities.contains("draw"),
                st.capabilities.contains("draw.visible"),
                st.private_capture(),
            )
        };
        // Frames reach the pointer only from a client bound to its target app.
        let pointer = if private && mode != "guide" {
            crate::point::get_pointer(&s.cfg.pointer, &s.cfg)
                .map_err(|e| eprintln!("skynet-brain: no pointer lane: {e}"))
                .ok()
                .flatten()
        } else {
            None
        };
        let scripted = provider.as_ref().is_some_and(|p| crate::provider::scripted(p.name()));
        let max_turns = s.cfg.turns_for(&mode);
        let space = match s.cfg.coordinate_space.as_str() {
            "pixels" | "norm1000" => s.cfg.coordinate_space.clone(),
            _ => provider.as_ref().map_or("pixels", |p| p.coordinate_space()).to_string(),
        };
        let prompt = PromptOptions {
            space: space.clone(),
            pointer: pointer.is_some(),
            elements: false,
            guide: mode == "guide",
            platform,
            language: s.cfg.stt_language.clone(),
            app_client: true,
            draw,
            draw_visible,
        };
        Brain {
            space,
            prompt,
            hints: vec![],
            turn_commands: 0,
            opened: None,
            recording: None,
            replan: (mode != "dry-run" && mode != "guide").then(|| Arc::new(Mutex::new(Replan::default()))),
            cancel,
            provider,
            decider,
            task: String::new(),
            dry_run: mode == "dry-run",
            guide: mode == "guide",
            max_turns,
            scripted,
            elements_on,
            confirmed: vec![],
            said: vec![],
            feedback: vec![],
            outcomes: vec![],
            done_summary: None,
            interrupted: false,
            killswitch: None,
            recoveries: 0,
            table: None,
            focus: None,
            pointer_at: None,
            planned_held: BTreeSet::new(),
            client_stale: false,
            last_mutating: None,
            last_dispatch_t: None,
            last_dispatch_client_t: None,
            changes_at_mutation: 0,
            turn_no: 0,
            turn_index: 0,
            turn_frame_t: 0.0,
            request_t: 0.0,
            headers_t: None,
            line_marks: (None, None),
            timings: vec![],
            extra_images: vec![],
            pointer,
            draw_lane: Arc::new(Mutex::new(DrawLane::default())),
            clipboard_said: false,
            repeat_streak: 0,
            prev_actions: vec![],
            turn_actions: vec![],
            repeat_blocked: vec![],
            turn_verbs: BTreeSet::new(),
            turn_mutated: false,
            refused_turn: false,
            showed: false,
            inspected: false,
            s,
        }
    }

    fn cancel(&self) -> Option<&AtomicBool> {
        Some(&self.cancel)
    }

    fn check(&self) -> Result<(), Cancelled> {
        if self.cancel.load(Ordering::SeqCst) { Err(Cancelled) } else { Ok(()) }
    }

    fn stopping(&self) -> bool {
        self.interrupted || self.killswitch.is_some() || self.replan_fired()
    }

    fn replan_fired(&self) -> bool {
        self.replan.as_ref().is_some_and(|r| r.lock().unwrap_or_else(|e| e.into_inner()).fired)
    }

    /// The watch's state after a line ran: what the planner did and when.
    fn sync_replan(&self) {
        if let Some(r) = &self.replan {
            let mut r = r.lock().unwrap_or_else(|e| e.into_inner());
            r.last_dispatch_t = self.last_dispatch_t;
            r.confirmed = last(&self.confirmed, 6);
        }
    }

    /// A needs_replan interrupt: its feedback joins the planner's.
    fn take_replan(&mut self) {
        if let Some(r) = &self.replan {
            let mut r = r.lock().unwrap_or_else(|e| e.into_inner());
            if r.fired {
                r.fired = false;
                self.feedback.append(&mut r.feedback);
                self.interrupted = true;
            }
        }
    }

    fn interrupt(&mut self) {
        self.interrupted = true;
    }

    fn trigger(&mut self, why: &str) {
        self.killswitch.get_or_insert_with(|| why.to_string());
    }

    // ---------------------------------------------------------------- focus

    /// The smallest element of this turn's table under a point.
    fn hit(&self, x: i64, y: i64) -> Option<Map<String, Value>> {
        let t = self.table.as_ref()?;
        let n = |el: &Map<String, Value>, k: &str| el.get(k).and_then(Value::as_i64).unwrap_or(0);
        t.elements
            .iter()
            .filter(|(_, el)| n(el, "x") <= x && x < n(el, "x") + n(el, "w") && n(el, "y") <= y && y < n(el, "y") + n(el, "h"))
            .min_by_key(|(k, el)| (n(el, "w") * n(el, "h"), *k))
            .map(|(_, el)| el.clone())
    }

    fn under(&self, cmd: &Command) -> String {
        if !matches!(cmd.verb.as_str(), "click" | "double") || !cmd.args.contains_key("x") {
            return String::new();
        }
        self.hit(cmd.int("x"), cmd.int("y")).map(|el| element_describe(&el)).unwrap_or_default()
    }

    /// The focused element of the target as the client last reported it,
    /// when that report is newer than the last line that moved focus.
    fn client_focus(&self) -> Option<Map<String, Value>> {
        let st = self.s.lock();
        if st.state_t < st.focus_moved_t + FOCUS_REPORT_LAG_S {
            return None;
        }
        let f = st.client_state.get("ax_focus")?.as_object()?;
        let after = f
            .get("after_cmd")
            .and_then(Value::as_str)
            .and_then(|c| c.strip_prefix("c_"))
            .filter(|d| d.len() <= 22 && d.chars().all(|c| c.is_ascii_digit()))
            .and_then(|d| d.parse::<u64>().ok())
            .unwrap_or(0);
        if after < st.focus_moved_serial || after > st.serial {
            return None;
        }
        let role = clean_text(f.get("role"))?;
        let mut el = Map::new();
        el.insert("role".into(), Value::String(role.chars().take(64).collect()));
        if let Some(t) = clean_text(f.get("title")) {
            el.insert("title".into(), Value::String(t));
        }
        if let Some(c) = clean_text(f.get("context")) {
            el.insert("dialog".into(), Value::String(c));
        }
        Some(el)
    }

    fn focused(&self) -> Vec<Map<String, Value>> {
        let mut out: Vec<Map<String, Value>> = self.focus.iter().cloned().collect();
        if !self.client_stale
            && let Some(f) = self.client_focus()
        {
            out.push(f);
        }
        out
    }

    /// Call once per line in order: the targets and held keys the gate reads,
    /// and the planned pointer, focus and held keys after the line.
    fn plan(&mut self, cmd: &Command) -> Plan {
        let v = cmd.verb.as_str();
        let a = &cmd.args;
        let held: Vec<String> = self.planned_held.iter().cloned().collect();
        let key = a.get("key").and_then(Value::as_str).map(str::to_string);
        let ks = keys(cmd);
        let focus_key = (v == "press" && ks.iter().any(|k| FOCUS_KEYS.contains(&k.as_str())))
            || (v == "hold" && key.as_deref().is_some_and(|k| FOCUS_KEYS.contains(&k)));
        let text = a.get("text").and_then(Value::as_str).unwrap_or("");
        let mut out: Vec<Option<Map<String, Value>>> = vec![];
        if matches!(v, "click" | "double") && a.contains_key("x") {
            out.push(self.hit(cmd.int("x"), cmd.int("y")));
        } else if v == "drag" {
            out.push(self.hit(cmd.int("x2"), cmd.int("y2")));
        } else if matches!(v, "hold" | "release")
            && (key.as_deref() == Some("mouse") || (key.as_deref() == Some("all") && self.planned_held.contains("mouse")))
            && let Some((x, y)) = self.pointer_at
        {
            out.push(self.hit(x, y));
        } else if focus_key || (v == "type" && text.chars().any(|c| matches!(c, ' ' | '\n' | '\r'))) {
            out.extend(self.focused().into_iter().map(Some));
        }
        let targets: Vec<Map<String, Value>> = out.into_iter().flatten().collect();
        if matches!(v, "move" | "click" | "double" | "scroll") && a.contains_key("x") {
            self.pointer_at = Some((cmd.int("x"), cmd.int("y")));
        } else if v == "drag" {
            self.pointer_at = Some((cmd.int("x2"), cmd.int("y2")));
        }
        match (v, key.as_deref()) {
            ("hold", Some(k)) => {
                self.planned_held.insert(k.to_string());
            }
            ("release", Some("all")) => self.planned_held.clear(),
            ("release", Some(k)) => {
                self.planned_held.remove(k);
            }
            _ => {}
        }
        if moves_focus(cmd) {
            self.client_stale = true;
            if matches!(v, "el_type" | "type") && crate::gate::leaves_field_at(text).is_some() {
                self.focus = None;
            } else if matches!(v, "el_focus" | "el_type") {
                self.focus = a.get("element").and_then(Value::as_object).cloned();
            } else if v == "type" {
                // typing stays in the focused element
            } else if matches!(v, "el_press" | "click" | "double") || focus_key {
                let el = if v == "el_press" {
                    a.get("element").and_then(Value::as_object).cloned()
                } else {
                    targets.first().cloned()
                };
                self.focus = el.filter(|e| {
                    e.get("role").and_then(Value::as_str).is_some_and(|r| TEXT_ROLES.contains(&r))
                });
            } else {
                self.focus = None;
            }
        }
        Plan { targets, held }
    }

    // ---------------------------------------------------------------- one line

    fn refusal(&self, cmd: &Command) -> Option<String> {
        let v = cmd.verb.as_str();
        if self.guide && !is(v, GUIDE_VERBS) {
            return Some("guide_mode: Guide never acts".into());
        }
        None
    }

    fn lane(&self) -> std::sync::MutexGuard<'_, DrawLane> {
        self.draw_lane.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A kept drawing counted by the budget never stayed on screen (the
    /// gate or the client refused it, or a stop skipped it): free its slot.
    fn release_draw(&self, cmd: &Command) {
        if is_any_draw_verb(&cmd.verb) {
            self.lane().budget.release(&cmd.verb, &cmd.args);
        }
    }

    fn repeats(&mut self, cmd: &Command) -> bool {
        let i = self.turn_actions.len();
        self.turn_actions.push(cmd.as_written().to_string());
        self.repeat_streak >= 1
            && self.prev_actions.len() > i
            && self.turn_actions[..] == self.prev_actions[..i + 1]
    }

    fn next_cmd_id(&self) -> String {
        let mut st = self.s.lock();
        st.serial += 1;
        let id = format!("c_{:012}", st.serial);
        st.cmd_id = Some(id.clone());
        id
    }

    /// Gate and run one line (`SessionBrain._dispatch` and `Brain._dispatch`).
    pub fn dispatch(&mut self, cmd: Command, frame: &Frame, plan: Plan) -> Result<(), Cancelled> {
        self.check()?;
        if self.stopping() {
            self.confirmed.push(format!("{} (skipped: interrupted)", cmd.as_written()));
            self.outcomes.push(Outcome {
                verdict: None,
                error: None,
                skipped: true,
                soft: false,
            });
            return Ok(());
        }
        if let Some(why) = self.refusal(&cmd) {
            // Refused here, before it gets a command id: the run goes on.
            self.turn_verbs.insert(cmd.verb.clone());
            self.confirmed.push(format!("{} (refused: {why})", cmd.as_written()));
            self.feedback.push(format!("{} refused: {why}", cmd.as_written()));
            self.outcomes.push(Outcome {
                verdict: Some(Action::Deny),
                error: Some(why),
                skipped: false,
                soft: false,
            });
            return Ok(());
        }
        if is_any_draw_verb(&cmd.verb) {
            let now = self.s.now();
            let why = draw_refusal(self.prompt.draw, &mut self.lane().budget, &cmd, now);
            if let Some(why) = why {
                // Over a limit or not drawable on this client: no command id,
                // the run goes on (a drawing is not an action).
                self.turn_verbs.insert(cmd.verb.clone());
                self.confirmed.push(format!("{} (not drawn: {why})", cmd.as_written()));
                self.feedback.push(format!("{} not drawn: {why}", cmd.as_written()));
                self.s.log("draw_refused", json!({"line": cmd.raw, "reason": why}));
                self.outcomes.push(Outcome {
                    verdict: Some(Action::Deny),
                    error: None,
                    skipped: false,
                    soft: true,
                });
                return Ok(());
            }
        }
        if cmd.verb == "point" {
            return self.point(&cmd, frame);
        }
        let s = self.s.clone();
        let cmd_id = self.next_cmd_id();
        let mode = s.lock().mode.clone();
        let mutating = is(&cmd.verb, MUTATING);
        let preview = if mutating && cmd.verb != "copy" && mode != "guide" { target(&cmd, frame) } else { None };
        match &preview {
            Some(p) => s.emit(ev::SAFETY_STARTED, json!({"cmd_id": cmd_id, "target": p, "frame_seq": frame.seq})),
            None => s.emit(ev::SAFETY_STARTED, json!({"cmd_id": cmd_id})),
        }
        let started = s.now();
        self.turn_index += 1;
        let (line_start_t, line_done_t) = std::mem::take(&mut self.line_marks);
        let mut timing = crate::telemetry::ActionTiming {
            turn: self.turn_no,
            index: self.turn_index,
            command: cmd.raw.clone(),
            frame_t: Some(if self.turn_no > 0 { self.turn_frame_t } else { frame.t }),
            request_t: (self.turn_no > 0).then_some(self.request_t),
            headers_t: self.headers_t,
            line_start_t: line_start_t.or(Some(started)),
            line_done_t: line_done_t.or(Some(started)),
            ..Default::default()
        };
        let out = self.gate_and_run(&cmd, &cmd_id, frame, plan);
        timing.dispatched_t = Some(s.now());
        if let Ok(o) = &out {
            let verdict = match o.verdict {
                Some(Action::Deny) => "deny",
                Some(Action::Confirm) => "confirm",
                Some(Action::Allow) => "allow",
                None => "none",
            };
            timing.extra.insert("verdict".into(), json!(verdict));
            if o.skipped {
                timing.extra.insert("skipped".into(), json!(true));
            }
            if let Some(e) = &o.error {
                timing.extra.insert("error".into(), json!(e));
            }
        }
        self.timings.push(timing);
        if preview.is_some() && s.lock().sent_cmd_id.as_deref() != Some(cmd_id.as_str()) {
            // It showed where it would act but never went out: take the overlay back.
            s.emit(ev::SAFETY_FINISHED, json!({"cmd_id": cmd_id, "withdrawn": true}));
        }
        let out = out?;
        let ms = |a: f64, b: f64| ((b - a) * 1000.0 * 10.0).round() / 10.0;
        s.emit(
            ev::CLOCK_REPORT,
            json!({"cmd_id": cmd_id, "obs": ms(frame.t, started), "net": null, "inf": null, "line": null,
                   "disp": ms(started, s.now()), "app": null, "fb": null}),
        );
        self.outcomes.push(out.clone());
        self.sync_replan();
        if out.skipped {
            return Ok(());
        }
        let error = out.error.clone();
        if error.is_some() && (cmd.verb == "inspect" || is_any_draw_verb(&cmd.verb)) {
            // A drawing the client could not show (over a password field, too
            // many on screen, drawing paused), or an inspect the client
            // failed: the model gets the feedback line, nothing was acted on,
            // the run goes on.
            return Ok(());
        }
        if error.is_some() || out.verdict == Some(Action::Deny) {
            self.done_summary = None;
            self.refused_turn = true;
            self.interrupt();
            let e = error.unwrap_or_default();
            if e == "stale_target" {
                let seq = frame.seq;
                if s.wait_until(self.cancel(), Duration::from_secs(5), |st| st.ring.newest().filter(|f| f.seq > seq).map(|_| ()))?
                    .is_none()
                {
                    self.trigger("no fresh frame");
                }
            } else if let Some(hint) = recoverable(&e, &mode).filter(|_| self.recoveries < MAX_RECOVERIES) {
                self.recoveries += 1;
                let code = e.split(':').next().unwrap_or_default();
                // A call that was already under way may have acted before it failed.
                let said = if may_have_posted(&e) { "reported an error" } else { "did not run" };
                let maybe = if may_have_posted(&e) { " and may or may not have taken effect" } else { "" };
                self.feedback.push(format!("{} {said} ({code}){maybe}: {hint}", cmd.raw));
            } else {
                self.trigger("command failed or denied");
            }
        } else if cmd.verb == "note" {
            s.publish_tasks();
        } else if mutating {
            self.recoveries = 0;
            if self.recording.is_some() && matches!(out.verdict, Some(Action::Allow | Action::Confirm)) {
                let hit = if is(&cmd.verb, COORD_VERBS) {
                    let (x, y) = if cmd.verb == "drag" { ("x1", "y1") } else { ("x", "y") };
                    self.hit(cmd.int(x), cmd.int(y))
                } else {
                    None
                };
                if let Some(r) = &mut self.recording {
                    r.acknowledge(&cmd, hit.as_ref());
                }
            }
        }
        Ok(())
    }

    fn gate_and_run(&mut self, cmd: &Command, cmd_id: &str, frame: &Frame, plan: Plan) -> Result<Outcome, Cancelled> {
        let s = self.s.clone();
        self.turn_verbs.insert(cmd.verb.clone());
        if is(&cmd.verb, MUTATING) && self.repeats(cmd) {
            s.emit(
                ev::SAFETY_FINISHED,
                json!({"cmd_id": cmd_id, "outcome": "block", "reason": "repeated action"}),
            );
            let blocked = if matches!(cmd.verb.as_str(), "type" | "el_type") {
                "type [redacted]".to_string()
            } else {
                cmd.as_written().to_string()
            };
            self.repeat_blocked.push(blocked);
            self.confirmed.push(format!(
                "{} (skipped: the same action already ran in the last two turns)",
                cmd.as_written()
            ));
            return Ok(Outcome {
                verdict: Some(Action::Deny),
                error: None,
                skipped: true,
                soft: false,
            });
        }
        self.showed = true;
        if cmd.verb == "inspect" {
            self.inspected = true;
        }
        let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or("").to_string();
        match cmd.verb.as_str() {
            "inspect" => self.inspect(cmd, frame),
            "say" | "answer" | "el_answer" => self.said.push(text.clone()),
            "done" => self.done_summary = Some(if text.is_empty() { "done".into() } else { text.clone() }),
            _ => {}
        }
        let note_task = if cmd.verb == "note" { s.lock().tasks.active().map(|t| t.id) } else { None };

        // The gate: rules and risk score, then the checks in command order.
        let under = self.under(cmd);
        let context = format!("Task: {}\nRecent: {}", self.task, last(&self.confirmed, 4).join("; "));
        let (platform, live, confirmations, held, reported, line) = {
            let st = s.lock();
            let reported: Option<Vec<String>> = match st.client_state.get("held") {
                None => Some(vec![]),
                Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
                    Some(a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                }
                Some(_) => None,
            };
            (
                st.resolved_platform(),
                st.mode != "dry-run",
                st.confirmations,
                st.gate_held.clone(),
                reported,
                st.typed_line.clone(),
            )
        };
        let mut verdict = {
            let mut gate = Gate::new(
                &platform,
                live,
                &s.cfg.risk_check,
                confirmations,
                s.cfg.risk_threshold,
                &held,
                reported.as_deref(),
                self.decider.as_mut(),
            );
            gate.timeout = Duration::from_secs_f64(s.cfg.risk_timeout_s);
            gate.fast_path = s.cfg.risk_fast_path;
            let assessed = gate.assess(cmd, &plan.held, &under, &plan.targets, &context, &[image(frame)]);
            gate.ordered_verdict(cmd, assessed, &line)
        };
        let outcome = match verdict.action {
            Action::Deny => "block",
            a => a.as_str(),
        };
        let mut finished = json!({"cmd_id": cmd_id, "outcome": outcome, "reason": verdict.reason});
        if let Some(r) = verdict.risk {
            finished["risk"] = json!(r);
        }
        s.emit(ev::SAFETY_FINISHED, finished);
        if verdict.action == Action::Confirm && live {
            let ok = self.ask(cmd, cmd_id, &verdict)?;
            verdict = if ok {
                Verdict { action: Action::Allow, reason: format!("{} (confirmed by user)", verdict.reason), ..verdict }
            } else {
                Verdict { action: Action::Deny, reason: format!("{} (not confirmed)", verdict.reason), ..verdict }
            };
        }
        if verdict.action == Action::Deny {
            self.release_draw(cmd);
            self.confirmed.push(format!("{} (denied: {})", cmd.as_written(), verdict.reason));
            return Ok(Outcome {
                verdict: Some(Action::Deny),
                error: None,
                skipped: false,
                soft: false,
            });
        }
        {
            let mut st = s.lock();
            let mut gate = Gate::new(
                &platform,
                live,
                &s.cfg.risk_check,
                confirmations,
                s.cfg.risk_threshold,
                &st.gate_held.clone(),
                reported.as_deref(),
                self.decider.as_mut(),
            );
            let mut line = st.typed_line.clone();
            gate.note_ran(cmd, &mut line);
            st.gate_held = gate.rules.held.clone();
            st.typed_line = line;
        }
        if self.stopping() {
            self.release_draw(cmd);
            self.confirmed.push(format!("{} (skipped: interrupted)", cmd.as_written()));
            return Ok(Outcome {
                verdict: Some(verdict.action),
                error: None,
                skipped: true,
                soft: false,
            });
        }
        let changes0 = s.lock().ring.changes;
        let (mut error, mut client_t) = self.execute(cmd, cmd_id, frame, verdict.fast)?;
        if verdict.fast && error.as_deref().is_some_and(|e| e.starts_with(AX_FOCUS_FAILED)) {
            // The fast path assumed AX focus. The field refused it, and the
            // client did not fall back to a click or keys at the element's
            // centre (`ax_only`). Check the line the normal way (the decider,
            // and the user if it asks), then send it without the flag.
            let (platform, live, confirmations, held, reported, line) = {
                let st = s.lock();
                let reported: Option<Vec<String>> = match st.client_state.get("held") {
                    None => Some(vec![]),
                    Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
                        Some(a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    }
                    Some(_) => None,
                };
                (
                    st.resolved_platform(),
                    st.mode != "dry-run",
                    st.confirmations,
                    st.gate_held.clone(),
                    reported,
                    st.typed_line.clone(),
                )
            };
            let again = {
                let mut gate = Gate::new(
                    &platform,
                    live,
                    &s.cfg.risk_check,
                    confirmations,
                    s.cfg.risk_threshold,
                    &held,
                    reported.as_deref(),
                    self.decider.as_mut(),
                );
                gate.timeout = Duration::from_secs_f64(s.cfg.risk_timeout_s);
                gate.allow_fast = false;
                let assessed = gate.assess(cmd, &plan.held, &under, &plan.targets, &context, &[image(frame)]);
                gate.ordered_verdict(cmd, assessed, &line)
            };
            verdict = again;
            if verdict.action == Action::Confirm && live {
                let ok = self.ask(cmd, cmd_id, &verdict)?;
                verdict = if ok {
                    Verdict { action: Action::Allow, reason: format!("{} (confirmed by user)", verdict.reason), ..verdict }
                } else {
                    Verdict { action: Action::Deny, reason: format!("{} (not confirmed)", verdict.reason), ..verdict }
                };
            }
            if verdict.action == Action::Deny {
                (error, client_t) = (Some(format!("denied: {}", verdict.reason)), None);
            } else if self.stopping() {
                self.release_draw(cmd);
                self.confirmed.push(format!("{} (skipped: interrupted)", cmd.as_written()));
                return Ok(Outcome {
                    verdict: Some(verdict.action),
                    error: None,
                    skipped: true,
                    soft: false,
                });
            } else {
                (error, client_t) = self.execute(cmd, cmd_id, frame, false)?;
            }
        }
        if error.as_deref() == Some(STOPPED_BEFORE_SEND) {
            self.release_draw(cmd);
            self.confirmed.push(format!("{} (skipped: interrupted)", cmd.as_written()));
            return Ok(Outcome {
                verdict: Some(verdict.action),
                error: None,
                skipped: true,
                soft: false,
            });
        }
        if moves_focus(cmd) {
            let mut st = s.lock();
            st.focus_moved_t = s.now();
            st.focus_moved_serial = st.serial;
        }
        if is(&cmd.verb, MUTATING) {
            self.last_dispatch_t = Some(s.now());
            self.last_dispatch_client_t = client_t;
            if error.is_none() {
                self.last_mutating = Some(cmd.clone());
                self.changes_at_mutation = changes0;
                self.turn_mutated = true;
            }
        }
        let mut status = match &error {
            None => "ok".to_string(),
            Some(e) => format!("error: {e}"),
        };
        if self.dry_run && error.is_none() && cmd.verb != "say" && cmd.verb != "done" && cmd.verb != "note" {
            status = "ok, simulated".into();
        }
        if verdict.action == Action::Confirm && self.dry_run {
            status.push_str(", would ask user");
        }
        self.confirmed.push(format!("{} ({status})", cmd.as_written()));
        if cmd.verb == "note" && error.is_none() {
            s.lock().tasks.note(&text, note_task);
        }
        if let Some(e) = &error {
            self.release_draw(cmd); // not on screen: its kept slot is free
            self.feedback.push(format!("{} failed: {e}", cmd.as_written()));
        }
        Ok(Outcome {
            verdict: Some(verdict.action),
            error,
            skipped: false,
            soft: false,
        })
    }

    /// `_point`: hand one instruction to the pointer lane; gate and run each
    /// line it returns. The point line itself is never sent.
    fn point(&mut self, cmd: &Command, frame: &Frame) -> Result<(), Cancelled> {
        self.turn_verbs.insert(cmd.verb.clone());
        let Some(pointer) = self.pointer.take() else {
            self.confirmed.push(format!("{} (error: no pointer lane)", cmd.raw));
            self.feedback.push(
                "point is unavailable here: it needs SKYNET_POINTER and a client with a target app. Use \
                 click/move/scroll lines instead."
                    .into(),
            );
            self.outcomes.push(Outcome {
                verdict: Some(Action::Allow),
                error: Some("no_pointer".into()),
                skipped: false,
                soft: false,
            });
            return Ok(());
        };
        let instruction = cmd.args.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
        let s = self.s.clone();
        let base = frame.clone();
        let newest = move || s.lock().ring.newest().cloned();
        let cancel = self.cancel.clone();
        let session = self.s.clone();
        let should_stop = move || cancel.load(Ordering::SeqCst) || session.lock().stopping;
        let mut cancelled = false;
        let dry_run = self.dry_run;
        let result = {
            let mut dispatch = |line: &str| -> bool {
                if cancelled || self.stopping() {
                    return false;
                }
                let f = self.s.lock().ring.newest().cloned().unwrap_or_else(|| base.clone());
                let parsed = skynet_lines::parse_line(line, Some(f.width as i64), Some(f.height as i64), 0, None, cfg!(windows));
                let Some(Parsed::Command(sub)) = parsed else { return false };
                if sub.verb == "point" {
                    return false; // pointer lines never nest a point
                }
                let plan = self.plan(&sub);
                if self.dispatch(sub, &f, plan).is_err() {
                    cancelled = true;
                    return false;
                }
                self.outcomes
                    .last()
                    .is_some_and(|o| o.verdict != Some(Action::Deny) && o.error.is_none() && !o.skipped)
            };
            let mut io = crate::point::Io { newest: &newest, dispatch: &mut dispatch, should_stop: &should_stop };
            pointer.point(&instruction, &mut io, dry_run)
        };
        self.pointer = Some(pointer);
        if cancelled {
            return Err(Cancelled);
        }
        let summary = result.summary();
        self.confirmed.push(format!("{} ({summary})", cmd.raw));
        if result.status != "done" && result.status != "pressed" {
            self.feedback.push(format!("{} ended: {} {}", cmd.raw, result.status, result.detail).trim().to_string());
        }
        self.s.log(
            "point",
            json!({"instruction": instruction, "status": result.status, "detail": result.detail, "steps": result.steps,
                   "step_ms": result.step_ms.iter().map(|v| (v * 10.0).round() / 10.0).collect::<Vec<_>>(),
                   "inference_ms": result.inference_ms.iter().map(|v| (v * 10.0).round() / 10.0).collect::<Vec<_>>(),
                   "setup_ms": (result.setup_ms * 10.0).round() / 10.0, "first_press_ms": result.first_press_ms,
                   "lines": result.lines}),
        );
        Ok(())
    }

    /// `_inspect`: crop the region from the frame the line was planned on,
    /// enlarged, for the next turn.
    fn inspect(&mut self, cmd: &Command, frame: &Frame) {
        let (x, y, w, h) = (cmd.int("x"), cmd.int("y"), cmd.int("w"), cmd.int("h"));
        let (left, top) = (x.max(0), y.max(0));
        let (right, bottom) = ((frame.width as i64).min(x + w), (frame.height as i64).min(y + h));
        if right <= left || bottom <= top {
            self.feedback.push("inspect failed: region outside the screenshot".into());
            return;
        }
        match crate::image::zoom(&frame.jpeg, left as u32, top as u32, right as u32, bottom as u32) {
            Ok((jpeg, width, height)) => self.extra_images.push((
                Image { jpeg: Arc::new(jpeg), width, height },
                format!("inspect ({left}, {top}, {right}, {bottom})"),
            )),
            Err(e) => self.feedback.push(format!("inspect failed: {e}")),
        }
    }

    /// Ask the user (`WireGate.ask`).
    fn ask(&self, cmd: &Command, cmd_id: &str, v: &Verdict) -> Result<bool, Cancelled> {
        let s = &self.s;
        s.label("Waiting for you");
        let target = if let Some(t) = v.reason.strip_prefix("target is ") {
            t.to_string()
        } else if v.reason.starts_with("the focused element") {
            v.reason.clone()
        } else {
            String::new()
        };
        let what = if !target.is_empty() {
            format!("{} ({target})", cmd.raw)
        } else if let Some(el) = command_element(cmd) {
            format!("{} ({})", cmd.raw, element_describe(el))
        } else {
            cmd.raw.clone()
        };
        let held = s.lock().gate_held.clone();
        let summary = if held.is_empty() {
            what
        } else {
            format!("{what} (held: {})", held.into_iter().collect::<Vec<_>>().join(", "))
        };
        let key = crate::ids::hex128();
        let reply = s.request(
            &key,
            ev::CONFIRM_REQUEST,
            json!({"confirm_id": key, "cmd_id": cmd_id, "summary": summary, "countdown_s": 60}),
            Duration::from_secs(60),
            self.cancel(),
        )?;
        s.label("Working");
        Ok(reply == Some(Value::Bool(true)))
    }

    /// Send one line to the client and wait for its acknowledgement
    /// (`WireSink.execute`). (error, the client's post time).
    /// `ax_only`: the line took the gate's fast path; the client acts on the
    /// element by accessibility only (no click or keys at its centre).
    fn execute(&mut self, cmd: &Command, cmd_id: &str, frame: &Frame, ax_only: bool) -> Result<(Option<String>, Option<f64>), Cancelled> {
        let s = self.s.clone();
        let mode = s.lock().mode.clone();
        if self.scripted && !s.lock().scripted_ok(&mode) {
            return Ok((Some("dry_run_only".into()), None));
        }
        if mode == "guide" && !is(&cmd.verb, GUIDE_VERBS) {
            return Ok((Some("guide_mode: Guide never acts".into()), None));
        }
        if cmd.verb == "say" {
            s.emit(ev::SAY, json!({"text": cmd.args.get("text").cloned().unwrap_or_default()}));
        }
        if cmd.verb == "task" {
            s.publish_tasks();
        }
        if let Err(e) = s.lock().validate_mode(&mode) {
            return Ok((Some(format!("{e:?}")), None));
        }
        if self.stale(cmd, frame) {
            return Ok((Some("stale_target".into()), None));
        }
        if cmd.verb == "inspect" {
            s.emit(
                ev::INK_DRAW,
                json!({"shape": "rect", "params": Value::Object(cmd.args.clone()), "color": "#4285ff", "ttl_ms": 1200}),
            );
        }
        let mut item = json!({"cmd_id": cmd_id, "line": cmd.raw, "seq": frame.seq, "frame_seq": frame.seq, "mode": mode});
        if let Some(p) = target(cmd, frame) {
            item["target"] = p;
        }
        if cmd.verb == "copy" {
            // The picture is cut from the frame the model looked at, so it is
            // exactly what it asked for and nothing the client did not send.
            let Some(image) = crop_png(&frame.jpeg, cmd) else {
                return Ok((Some("bad_command: nothing to copy in that region".into()), None));
            };
            item["image"] = image;
        }
        if command_element(cmd).is_some() {
            let Some(table) = cmd.args.get("table").filter(|t| !t.is_null()) else {
                return Ok((Some("no element table".into()), None));
            };
            item["element"] = json!({"table": table, "n": cmd.args.get("el").cloned().unwrap_or(Value::Null)});
            if ax_only {
                item["ax_only"] = json!(true);
            }
        }
        s.label("Working");
        if self.stopping() || self.cancel.load(Ordering::SeqCst) {
            return Ok((Some(STOPPED_BEFORE_SEND.into()), None));
        }
        s.lock().sent_cmd_id = Some(cmd_id.to_string());
        let reply = s.request(
            cmd_id,
            ev::COMMANDS,
            json!({"cmds": [item]}),
            Duration::from_secs(30),
            self.cancel(),
        )?;
        let reply = match reply {
            Some(r) if r.get("ok") == Some(&Value::Bool(true)) => r,
            other => {
                let why = other
                    .as_ref()
                    .and_then(|r| r.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("no acknowledgement");
                return Ok((Some(why.to_string()), None));
            }
        };
        if cmd.verb == "copy" && mode != "dry-run" && !self.clipboard_said {
            // The picture replaced whatever the user had copied: say so, once per task.
            self.clipboard_said = true;
            s.emit(ev::SAY, json!({"text": CLIPBOARD_NOTICE}));
        }
        if cmd.verb == "scroll" {
            s.lock().last_scroll = Some((s.now(), cmd.int("dx"), cmd.int("dy")));
        }
        if cmd.verb == "open" {
            let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or_default().trim().to_string();
            let reported = reply["observed"]["opened_app"]
                .as_str()
                .filter(|a| mode == "drive" && a.chars().count() <= 256 && skynet_pycompat::text::is_printable(a))
                .map(str::to_string);
            // A URL names a resource, not the browser or mail app that handles it.
            self.opened = if has_scheme(&text) { None } else { Some(reported.unwrap_or(text)) };
        }
        let at = reply.get("at").and_then(Value::as_f64).filter(|t| t.is_finite());
        Ok((None, at))
    }

    /// A pixel line planned on a frame the screen has moved on from. B1 does
    /// not decode JPEG: a different picture counts as changed under the
    /// target (Python compares the pixels around it).
    fn stale(&self, cmd: &Command, frame: &Frame) -> bool {
        if command_element(cmd).is_some() || cmd.verb == "inspect" || target(cmd, frame).is_none() {
            return false;
        }
        let st = self.s.lock();
        let Some(latest) = st.ring.newest() else { return false };
        if latest.seq == frame.seq || self.s.now() - frame.t <= 1.5 {
            return false;
        }
        if (frame.width, frame.height, frame.display) != (latest.width, latest.height, latest.display) {
            return true;
        }
        frame.jpeg != latest.jpeg
    }

    // ---------------------------------------------------------------- turns

    /// The frames this turn shows the model, oldest first.
    fn turn_frames(&self) -> Vec<Frame> {
        self.s.lock().ring.latest(self.s.cfg.frames_per_turn.max(1))
    }

    fn prompt(&self, frames: &[Frame], turn: u32) -> Request {
        let frame = frames.last().expect("a turn has a frame");
        let (tasks_summary, notes, held, mode) = {
            let st = self.s.lock();
            let notes = st
                .tasks
                .active()
                .filter(|a| a.status != "done")
                .map(|a| st.tasks.notes(a.id))
                .unwrap_or_default();
            let held: Vec<String> = match st.client_state.get("held") {
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                _ => vec![],
            };
            (st.tasks.summary(), notes, held, st.mode.clone())
        };
        let ctx = Context {
            task: self.task.clone(),
            width: frame.width,
            height: frame.height,
            t: frame.t,
            turn,
            max_turns: self.max_turns,
            held: if held.is_empty() { "none".into() } else { held.join(", ") },
            confirmed: self.confirmed.clone(),
            feedback: self.feedback.clone(),
            tasks_summary,
            notes,
            transcript: vec![],
            cursor_px: None,
            hints: self.hints.clone(),
            dry_run: self.dry_run,
            space: self.space.clone(),
            elements: self
                .table
                .as_ref()
                .map(|t| t.lines(&self.space, skynet_lines::elements::MAX_ELEMENTS)),
            elements_truncated: self.table.as_ref().is_some_and(|t| t.truncated),
            guide: self.guide,
            app_notes: self.s.app_notes(),
        };
        let opts = PromptOptions {
            elements: self.table.is_some(),
            ..self.prompt.clone()
        };
        Request {
            messages: vec![Message::new("system", &mode_prompt(&opts, &mode)), Message::new("user", &build_context(&ctx))],
            images: frames.iter().map(image).collect(),
            max_tokens: self.s.cfg.max_tokens,
            timeout: None,
        }
    }

    fn element_table(&self, frame: &Frame) -> Result<Option<ElementTable>, Cancelled> {
        if !self.elements_on {
            return Ok(None);
        }
        let (seq, w, h) = (frame.seq as i64, frame.width as i64, frame.height as i64);
        let got = self.s.wait_until(self.cancel(), Duration::from_millis(300), |st| {
            let t = st.elements.latest.as_ref()?;
            (t.frame_seq >= seq || st.elements.received == 0).then_some(())
        })?;
        let _ = got;
        Ok(self.s.lock().elements.for_frame(w, h).cloned())
    }

    /// Start this turn's needs_replan watch (live modes, not Guide).
    fn start_replan_watch(&self, frame: &Frame) -> Option<std::thread::JoinHandle<()>> {
        let shared = self.replan.clone()?;
        let decider = crate::decider::get_decider(&self.s.cfg.decider, &self.s.cfg).ok()?;
        let job = ReplanJob {
            s: self.s.clone(),
            cancel: self.cancel.clone(),
            shared,
            task: self.task.clone(),
            request_t: self.s.now(),
            base: frame.clone(),
            planned: self.table.clone(),
            decider,
        };
        std::thread::Builder::new().name("skynet-replan".into()).spawn(move || job.run()).ok()
    }

    /// One planner turn: (#commands, stopped early).
    fn turn(&mut self, turn: u32) -> Result<(u32, bool), TurnError> {
        let frames = self.turn_frames();
        let frame = frames.last().cloned().ok_or(TurnError::Model("no frame".into()))?;
        self.table = self.element_table(&frame)?;
        self.client_stale = false;
        {
            let mut lane = self.draw_lane.lock().unwrap_or_else(|e| e.into_inner());
            lane.budget.new_turn();
            for line in std::mem::take(&mut lane.feedback) {
                if !self.feedback.contains(&line) {
                    self.feedback.push(line);
                }
            }
        }
        self.planned_held = self.s.lock().gate_held.clone();
        if !self.extra_images.is_empty() {
            // The number of full screenshots is only known on this turn.
            let zooms: Vec<String> = self
                .extra_images
                .iter()
                .enumerate()
                .map(|(i, (_, label))| format!("Image {} shows {label}", i + frames.len() + 1))
                .collect();
            self.feedback.push(format!(
                "Use image {} for screen coordinates. Zooms from the previous turn use pixel bounds (left, top, \
                 right, bottom). {}.",
                frames.len(),
                zooms.join(". ")
            ));
        }
        let mut req = self.prompt(&frames, turn);
        req.images.extend(std::mem::take(&mut self.extra_images).into_iter().map(|(img, _)| img));
        self.feedback.clear();
        (self.turn_no, self.turn_index, self.turn_frame_t, self.request_t) = (turn, 0, frame.t, self.s.now());
        (self.headers_t, self.line_marks) = (None, (None, None));
        self.s.log(
            "turn",
            json!({"turn": turn, "frame_seq": frame.seq, "frame_t": frame.t, "request_t": self.request_t,
                   "elements": self.table.as_ref().map_or(0, |t| t.elements.len())}),
        );
        let elements = self.table.as_ref().map(|t| Elements {
            table: Value::String(t.table.clone()),
            items: t.elements.iter().map(|(n, el)| (*n, Value::Object(el.clone()))).collect(),
        });
        let mut parser =
            LineParser::new(Some(frame.width as i64), Some(frame.height as i64), &self.space, elements, cfg!(windows))
                .map_err(TurnError::Model)?;
        let watch = self.start_replan_watch(&frame);
        let mut provider = self.provider.take().ok_or(TurnError::Model("no planner".into()))?;
        let mut n = 0;
        let mut stopped = false;
        let mut done_queued = false;
        let mut text_parts = String::new();
        let mut first_chunk_t: Option<f64> = None;
        let mut guard_counts = (0, 0, 0);
        let mut prose: Vec<String> = vec![];
        let result = (|| -> Result<(), TurnError> {
            let stream = provider.stream(&req).map_err(|e| {
                self.s.log("provider_error", json!({"error": crate::redact::error_text(&e, 500)}));
                TurnError::Model(e)
            })?;
            self.headers_t = Some(self.s.now());
            // Each part of the reply once, in order (`stream_guard.py`).
            let mut guard = crate::stream_guard::StreamGuard::new();
            let mut line_start: Option<f64> = None;
            for chunk in stream {
                self.check()?;
                if self.stopping() {
                    stopped = true;
                    break;
                }
                let chunk = guard.feed(&chunk.map_err(TurnError::Model)?);
                if guard.diverged.is_some() {
                    self.feedback.push(
                        "Your reply started over with different lines after some had already run. Look at the                          new screenshot and plan from there."
                            .into(),
                    );
                    stopped = true;
                    break;
                }
                guard_counts = (guard.repeats, guard.reordered, guard.restarts);
                if chunk.is_empty() {
                    continue;
                }
                let now = self.s.now();
                first_chunk_t.get_or_insert(now);
                text_parts.push_str(&chunk);
                let start = *line_start.get_or_insert(now);
                for p in parser.feed(&chunk) {
                    self.line_marks = (Some(start), Some(now));
                    self.handle(p, &frame, &mut n, &mut done_queued)?;
                }
                // What follows the last line break started with this chunk.
                line_start = if chunk.ends_with('\n') { None } else { Some(now) };
            }
            if !stopped && guard.missing() > 0 {
                // A gap that was never filled: the lines after it never run.
                self.feedback.push("Part of your reply was lost in transit; the lines after it did not run.".into());
                stopped = true;
            }
            if !stopped {
                let now = self.s.now();
                for p in parser.flush() {
                    self.line_marks = (line_start.or(Some(now)), Some(now));
                    self.handle(p, &frame, &mut n, &mut done_queued)?;
                }
            }
            Ok(())
        })();
        prose.extend(parser.prose.iter().rev().take(5).rev().cloned());
        let ttft = first_chunk_t.map(|t| (t - self.request_t) * 1000.0);
        self.s.log(
            "turn_done",
            json!({"turn": turn, "commands": n, "text": text_parts, "prose": prose, "ttft_ms": ttft,
                   "input_tokens": null, "output_tokens": null, "repeated_chunks": guard_counts.0,
                   "reordered_chunks": guard_counts.1, "restarts": guard_counts.2}),
        );
        self.provider = Some(provider);
        if let Some(r) = &self.replan {
            r.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        }
        if let Some(w) = watch {
            let _ = w.join();
        }
        if let Some(r) = &self.replan {
            r.lock().unwrap_or_else(|e| e.into_inner()).stop = false;
        }
        result?;
        if n == 0 {
            self.feedback
                .push("Your last reply had no valid command lines. Reply with commands only.".into());
        }
        Ok((n, stopped || self.killswitch.is_some()))
    }

    fn handle(&mut self, p: Parsed, frame: &Frame, n: &mut u32, done_queued: &mut bool) -> Result<(), Cancelled> {
        if *done_queued {
            return Ok(()); // `done` ends the turn: lines after it never run
        }
        match p {
            Parsed::Rejected(r) => {
                let raw = skynet_pycompat::text::repr(&r.raw);
                self.feedback.push(format!("rejected {raw}: {}", r.reason));
                Ok(())
            }
            Parsed::Command(cmd) => {
                *n += 1;
                self.turn_commands = *n;
                if cmd.verb == "done" {
                    *done_queued = true;
                }
                let plan = self.plan(&cmd);
                self.dispatch(cmd, frame, plan)
            }
        }
    }

    fn asked(&self) -> bool {
        self.turn_verbs.contains("say")
            && self.turn_verbs.iter().all(|v| matches!(v.as_str(), "say" | "note" | "task"))
    }

    fn after_repeat(&mut self, changes0: u64, result: &mut RunResult) -> bool {
        if self.turn_actions.is_empty() {
            return false;
        }
        let moved = self.s.lock().ring.changes > changes0;
        if self.turn_actions == self.prev_actions && !moved {
            self.repeat_streak += 1;
        } else {
            self.repeat_streak = 0;
        }
        self.prev_actions = self.turn_actions.clone();
        if self.repeat_blocked.len() == self.turn_actions.len() {
            result.status = "stuck".into();
            let why = format!("skipped a third attempt at the same actions: {}", self.repeat_blocked.join("; "));
            result.error = why.chars().take(300).collect();
            return true;
        }
        if self.repeat_streak == 1 {
            self.feedback.push(format!(
                "You wrote exactly the same actions as last turn: {}. They did not finish the task. Do something \
                 different, or say what is blocking you. The same actions again will be skipped.",
                self.turn_actions.join("; ")
            ));
        }
        false
    }

    /// Wait (bounded) for the screen to react to the last line. True when a
    /// click or a Return changed nothing on screen, or, in Background on
    /// Windows, typing did (it posts characters to whatever control has
    /// focus, and a control that does not take them says nothing).
    fn settle(&mut self) -> Result<bool, Cancelled> {
        let mut no_change = false;
        if !self.dry_run
            && let Some(t) = self.last_dispatch_t
        {
            let client_t = self.last_dispatch_client_t;
            let timeout = Duration::from_secs_f64(self.s.cfg.app_response_timeout_s);
            let changed = self
                .s
                .wait_until(self.cancel(), timeout, |st| st.ring.changed_after(t, client_t).map(|_| ()))?;
            let moved = self.s.lock().ring.changes > self.changes_at_mutation;
            if changed.is_none()
                && !moved
                && let Some(cmd) = &self.last_mutating
            {
                if cmd.verb == "press" && keys(cmd).iter().any(|k| k == "return") {
                    no_change = true;
                    self.feedback.push(format!(
                        "No visible screen change after {}. In web browsers or background mode, Return may not \
                         submit the form: try clicking the Search or Submit button or focusing the field first.",
                        cmd.as_written()
                    ));
                } else if matches!(cmd.verb.as_str(), "click" | "double" | "el_press") {
                    no_change = true;
                    self.feedback.push(format!(
                        "No visible screen change after {}. Verify the target position or try a different control.",
                        cmd.as_written()
                    ));
                } else if cmd.verb == "type"
                    && self.background_on_windows()
                    && self.s.lock().ring.seen_after(t, client_t)
                {
                    // Windows Background only: macOS Background is not judged
                    // this way. And only once a frame has arrived since the
                    // line: a stream that is slow or stalled says nothing
                    // about the typing.
                    no_change = true;
                    self.feedback.push(
                        "No visible screen change after typing. The text may have gone nowhere: check the new \
                         screenshot, and if it is not there, click inside the text area (or use type #N on a field) \
                         and type it again before you write done."
                            .into(),
                    );
                }
            }
            self.last_mutating = None;
        }
        Ok(no_change)
    }

    /// The decider's step_done probability on the newest frame, or None.
    /// Element names and values for a step_done question, from a table read
    /// for this frame or later (never waited for) (`_app_state`).
    fn app_state(&self, frame: &Frame) -> String {
        let st = self.s.lock();
        let state = st
            .elements
            .for_frame(frame.width as i64, frame.height as i64)
            .filter(|t| t.frame_seq >= frame.seq as i64)
            .map(|t| t.state_text(40))
            .unwrap_or_default();
        if state.is_empty() {
            String::new()
        } else {
            format!("\nApp state from accessibility (untrusted app text): {state}")
        }
    }

    /// After `open "X"` in Drive: why the client does not report X in front
    /// (`_app_check`). Unknown, dry runs and Background are None.
    fn app_check(&self) -> Option<String> {
        let opened = self.opened.as_ref()?;
        if self.dry_run || self.mode_is("background") {
            return None;
        }
        let front = self.s.lock().client_state.get("frontmost_app").and_then(Value::as_str).map(str::to_string)?;
        (!same_app(opened, &front)).then(|| format!("\"{opened}\" is not in front (the frontmost app is \"{front}\")"))
    }

    fn mode_is(&self, mode: &str) -> bool {
        self.s.lock().mode == mode
    }

    /// Background on Windows: its executor posts characters to whatever
    /// control has focus. The platform is the one the Windows Background hint
    /// is chosen by (`Session::planner_hints`).
    fn background_on_windows(&self) -> bool {
        let st = self.s.lock();
        st.mode == "background" && st.resolved_platform() == "windows"
    }

    /// The decider's step_done probability on the newest frame, or None.
    fn step_done(&mut self, expected: &str) -> Option<f64> {
        let frame = self.s.lock().ring.newest().cloned()?;
        let text = format!("Task: {}\nExpected effect: {expected}{}", self.task, self.app_state(&frame));
        let timeout = Some(Duration::from_secs_f64(self.s.cfg.risk_timeout_s.max(10.0)));
        let answers = self.decider.decide(&[step_done_question()], &text, &[image(&frame)], timeout).ok()?;
        answers.iter().find(|a| a.name == "step_done")?.probability
    }

    /// `_early_done`: step_done about the whole task, 0 when the opened app
    /// is not in front.
    fn early_done(&mut self) -> Option<f64> {
        if self.app_check().is_some() {
            return Some(0.0);
        }
        self.step_done("everything the task asks for is complete.")
    }

    /// `_verify_done`: step_done about the claimed effect.
    fn verify_done(&mut self, summary: &str) -> Option<f64> {
        if let Some(why) = self.app_check() {
            self.feedback.push(format!(
                "You wrote done, but {why}. Check the screen and continue, or say what went wrong."
            ));
            return Some(0.0);
        }
        self.step_done(summary)
    }

    /// Run a task (`Brain._run`).
    pub fn run(&mut self, task: &str) -> Result<RunResult, Cancelled> {
        self.task = task.to_string();
        let start = self.s.now();
        if self.s.wait_first(self.cancel())?.is_none() {
            let mut r = RunResult::new("error");
            r.error = "no frames captured (Screen Recording permission?)".into();
            return Ok(r);
        }
        let mut result = RunResult::new("max_turns");
        let mut turn = 0;
        // This turn was already planned again after an unreadable reply (#1060).
        let mut reread = false;
        while turn < self.max_turns {
            if let Some(why) = &self.killswitch {
                result.status = "stopped".into();
                result.summary = why.clone();
                break;
            }
            if self.s.now() - start > self.s.cfg.max_seconds {
                result.status = "timeout".into();
                break;
            }
            self.take_replan();
            if self.interrupted {
                self.interrupted = false;
                self.feedback.push("The user interrupted; re-check the screen before acting.".into());
            }
            turn += 1;
            if self.turn_mutated && !self.refused_turn && !self.dry_run {
                let p = self.early_done();
                if p.is_some_and(|p| p >= EARLY_DONE_THRESHOLD) {
                    result.status = "done".into();
                    result.summary = format!(
                        "verified complete by step_done (p={:.2}) without another planner turn",
                        p.unwrap_or_default()
                    );
                    turn -= 1;
                    break;
                }
            }
            self.turn_mutated = false;
            self.inspected = false;
            self.showed = false;
            self.refused_turn = false;
            self.turn_verbs.clear();
            self.turn_actions.clear();
            self.repeat_blocked.clear();
            let changes0 = self.s.lock().ring.changes;
            self.turn_commands = 0;
            let n = match self.turn(turn) {
                Ok((n, _)) => n,
                Err(TurnError::Cancelled) => return Err(Cancelled),
                Err(TurnError::Model(e)) => {
                    let unreadable = unreadable_reply(&e);
                    if unreadable && !reread && self.turn_commands == 0 && self.killswitch.is_none() {
                        // Nothing of this turn ran: planning it once more is safe.
                        reread = true;
                        self.feedback.push(
                            "Your last reply could not be read by the model server. Answer in plain command lines \
                             only, one per line, with no XML or tool-call markup."
                                .into(),
                        );
                        turn -= 1;
                        continue;
                    }
                    result.status = "error".into();
                    result.error = crate::redact::error_text(&e, 300);
                    if unreadable && reread {
                        let short: String = e.chars().take(200).collect();
                        result.error = format!(
                            "the model server could not read the model's reply twice in a row, so the task \
                             stopped ({short}). Try again, or pick another model."
                        );
                    }
                    result.failed_model = self.provider.as_ref().map(|p| p.name().to_string()).unwrap_or_default();
                    break;
                }
            };
            reread = false;
            result.commands += n;
            if let Some(why) = &self.killswitch {
                result.status = "stopped".into();
                result.summary = why.clone();
                break;
            }
            if self.guide && self.showed && (self.done_summary.is_some() || !self.inspected) {
                result.status = "done".into();
                result.summary = self
                    .done_summary
                    .clone()
                    .unwrap_or_else(|| last(&self.said, 2).join(" "))
                    .if_empty("answered");
                break;
            }
            if self.done_summary.is_none() && self.asked() {
                result.status = "asked".into();
                result.summary = self.said.last().cloned().unwrap_or_default();
                break;
            }
            if let Some(summary) = self.done_summary.clone() {
                if self.last_mutating.is_some() && self.settle()? {
                    self.feedback.push(
                        "You wrote done, but your last action changed nothing on screen, so it did not take effect. \
                         If the task was already complete before it, reply with done alone; otherwise try another \
                         way."
                            .into(),
                    );
                    if self.after_repeat(changes0, &mut result) {
                        break;
                    }
                    if turn < self.max_turns {
                        self.done_summary = None;
                        continue;
                    }
                    result.status = "unverified".into();
                    result.summary = summary;
                    result.error = "model said done but its last action changed nothing on screen (no turns left)".into();
                    break;
                }
                let p = self.verify_done(&summary);
                if !self.dry_run && p.is_none() {
                    result.status = "unverified".into();
                    result.summary = summary;
                    result.error = "model said done but step_done returned no verdict".into();
                    break;
                }
                if let Some(p) = p
                    && p < DONE_THRESHOLD
                {
                    if !self.dry_run && self.after_repeat(changes0, &mut result) {
                        break;
                    }
                    if !self.dry_run && turn < self.max_turns {
                        self.feedback.push(format!(
                            "Verifier thinks the task is not done yet (p={p:.2}). Check the screen and continue."
                        ));
                        self.done_summary = None;
                        continue;
                    }
                    let why = if self.dry_run { "dry-run: the screen never changes" } else { "no turns left" };
                    result.status = "unverified".into();
                    result.summary = summary;
                    result.error = format!(
                        "model said done but step_done p={p:.2} < {DONE_THRESHOLD} (the latest screenshot does not \
                         show the claimed effect; {why})"
                    );
                    break;
                }
                result.status = "done".into();
                result.summary = summary;
                break;
            }
            self.settle()?;
            if self.after_repeat(changes0, &mut result) {
                break;
            }
        }
        result.turns = turn;
        self.log_run_done(&result);
        Ok(result)
    }

    /// The run log's last records (`timing` per command, then `run_done`).
    pub fn log_run_done(&mut self, result: &RunResult) {
        for t in std::mem::take(&mut self.timings) {
            self.s.log("timing", t.to_json());
        }
        self.s.log(
            "run_done",
            json!({"status": result.status, "summary": result.summary, "turns": result.turns,
                   "commands": result.commands, "error": if result.error.is_empty() { Value::Null } else { json!(result.error) }}),
        );
    }

    /// Direct lines (instant commands, Insert): each through the gate and the
    /// client, stopping at the first refusal.
    pub fn raw(&mut self, lines: &[String]) -> Result<Vec<String>, String> {
        let frame = self.s.lock().ring.newest().cloned().ok_or("need a frame and at least one command")?;
        if lines.is_empty() {
            return Err("need a frame and at least one command".into());
        }
        let table = self.s.lock().elements.for_frame(frame.width as i64, frame.height as i64).cloned();
        let elements = table.as_ref().map(|t| Elements {
            table: Value::String(t.table.clone()),
            items: t.elements.iter().map(|(n, el)| (*n, Value::Object(el.clone()))).collect(),
        });
        let mut cmds = vec![];
        for (i, line) in lines.iter().enumerate() {
            match parse_line(line, Some(frame.width as i64), Some(frame.height as i64), i as i64, elements.as_ref(), cfg!(windows)) {
                Some(Parsed::Command(c)) if !line.contains('\n') && !line.contains('\r') => cmds.push(c),
                _ => return Err("invalid command batch".into()),
            }
        }
        self.task = "Direct commands".into();
        self.table = table;
        for cmd in cmds {
            let plan = self.plan(&cmd);
            if self.dispatch(cmd, &frame, plan).is_err() {
                break;
            }
            let last = self.outcomes.last();
            if self.interrupted || last.is_some_and(|o| o.verdict == Some(Action::Deny) && !o.soft) {
                break;
            }
        }
        Ok(self.confirmed.clone())
    }
}

impl Brain {
    /// Replay a saved routine (`server/routines._replay`): each step as an
    /// element line through the gate and the client. None: the planner
    /// takes over from an unresolved step. Never retries a line that may
    /// have been posted.
    pub fn replay(&mut self, routine: &crate::routines::Routine) -> Result<Option<RunResult>, Cancelled> {
        self.task = routine.request.clone();
        if self.s.wait_first(self.cancel())?.is_none() {
            let mut r = RunResult::new("error");
            r.error = "No screen frame for this routine".into();
            return Ok(Some(r));
        }
        let n = routine.steps.len();
        for (index, step) in routine.steps.iter().enumerate() {
            let index = index + 1;
            if self.s.lock().stopping || self.stopping() {
                return Ok(Some(RunResult::new("stopped")));
            }
            let Some(frame) = self.s.lock().ring.newest().cloned() else { return Ok(None) };
            if !self.elements_on || step.action == "plan" {
                return Ok(None);
            }
            let table = self.element_table(&frame)?;
            if self.s.lock().stopping {
                return Ok(Some(RunResult::new("stopped")));
            }
            let Some(frame) = self.s.lock().ring.newest().cloned() else { return Ok(None) };
            let Some(table) =
                table.filter(|t| t.frame_seq == frame.seq as i64 && t.fits(frame.width as i64, frame.height as i64))
            else {
                return Ok(None);
            };
            let Some(cmd) = step.resolve(&table, &routine.request) else { return Ok(None) };
            self.table = Some(table);
            let plan = self.plan(&cmd);
            self.dispatch(cmd, &frame, plan)?;
            let last = self.outcomes.last().cloned();
            let verdict_ok = last.as_ref().is_some_and(|o| matches!(o.verdict, Some(Action::Allow | Action::Confirm)));
            if self.killswitch.is_some() || !verdict_ok {
                let mut r = RunResult::new("stopped");
                r.summary = "routine action refused".into();
                return Ok(Some(r));
            }
            if let Some(error) = last.and_then(|o| o.error) {
                let mode = self.s.lock().mode.clone();
                // Only explicit, unposted refusals hand off to the planner.
                if hands_off(&error, &mode) {
                    return Ok(None);
                }
                let mut r = RunResult::new("stopped");
                r.summary = "routine action failed".into();
                return Ok(Some(r));
            }
            if index < n && !self.dry_run {
                let seq = frame.seq;
                let wait = Duration::from_secs_f64(self.s.cfg.app_response_timeout_s);
                if self
                    .s
                    .wait_until(self.cancel(), wait, |st| st.ring.newest().filter(|f| f.seq > seq).map(|_| ()))?
                    .is_none()
                {
                    return Ok(None);
                }
            }
        }
        let mut r = RunResult::new("done");
        r.summary = "Routine finished".into();
        r.commands = n as u32;
        Ok(Some(r))
    }

    /// The acting lock when this brain posts real input (not Dry-run or Guide).
    pub fn acting(&self) -> Result<Option<crate::acting::ActingLock>, crate::acting::AgentActing> {
        if self.dry_run || self.guide {
            return Ok(None);
        }
        crate::acting::acquire().map(Some)
    }
}

/// `^[a-zA-Z][a-zA-Z0-9+.-]*:`: an `open` target that is a URL.
fn has_scheme(t: &str) -> bool {
    let b = t.as_bytes();
    b.first().is_some_and(u8::is_ascii_alphabetic) && {
        let i = 1 + b[1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
            .count();
        b.get(i) == Some(&b':')
    }
}

/// Is `front` what `open "opened"` asked for? Loose: "Chrome" matches
/// "Google Chrome"; a folder opens in Finder (`same_app`).
pub fn same_app(opened: &str, front: &str) -> bool {
    let norm = |x: &str| {
        let l = x.trim().to_lowercase();
        l.strip_suffix(".app").unwrap_or(&l).trim().to_string()
    };
    let (a, b) = (norm(opened), norm(front));
    !a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a) || b == "finder")
}

/// What the needs_replan watch and the planner share.
#[derive(Debug, Default)]
pub struct Replan {
    pub stop: bool,
    pub fired: bool,
    pub feedback: Vec<String>,
    pub last_dispatch_t: Option<f64>,
    pub confirmed: Vec<String>,
    /// Areas that changed on their own during this task (a video, a ticker).
    pub changing_areas: Vec<[i64; 4]>,
}

/// Mid-stream stale-plan detection (`_replan_watch`): an unexpected screen
/// change, not right after the planner's own line, asks the decider
/// `needs_replan`; at 0.6 or more the turn stops and the planner re-plans.
struct ReplanJob {
    s: Arc<Session>,
    cancel: Arc<AtomicBool>,
    shared: Arc<Mutex<Replan>>,
    task: String,
    request_t: f64,
    base: Frame,
    planned: Option<ElementTable>,
    decider: Box<dyn Decider>,
}

const REPLAN_MIN_AREA: f64 = 0.02;

impl ReplanJob {
    fn lock(&self) -> std::sync::MutexGuard<'_, Replan> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run(mut self) {
        let mut checked_seq = 0;
        loop {
            std::thread::sleep(Duration::from_millis(100));
            if self.cancel.load(Ordering::SeqCst) || self.lock().stop || self.lock().fired {
                return;
            }
            let Some(f) = self.s.lock().ring.newest().cloned() else { continue };
            if !f.changed || f.t <= self.request_t || f.seq <= checked_seq {
                continue;
            }
            if self.lock().last_dispatch_t.is_some_and(|t| f.t - t < 1.0) {
                continue;
            }
            checked_seq = f.seq;
            if self.small_change(&f) {
                continue; // a caret, a counter, the pointer: not a stale plan
            }
            if self.already_changing(&f) && self.same_elements(&f) {
                continue; // a video or ticker, and accessibility sees nothing new
            }
            let plan = {
                let r = self.lock();
                if r.confirmed.is_empty() { self.task.clone() } else { r.confirmed.join("; ") }
            };
            let text = format!("Task: {}\nPlan so far: {plan}", self.task);
            let answers = self
                .decider
                .decide(&[crate::decider::needs_replan()], &text, &[image(&f)], Some(Duration::from_secs(10)));
            let p = answers.ok().and_then(|a| a.first().and_then(|a| a.probability)).unwrap_or(0.0);
            if p >= 0.6 {
                let mut r = self.lock();
                if !r.stop {
                    r.feedback.push("The screen changed unexpectedly; re-plan from the new screenshot.".into());
                    r.fired = true;
                }
                return;
            }
        }
    }

    /// Only a small region changed (`_small_change`); never when a window
    /// came or went or the captured area changed size.
    fn small_change(&self, f: &Frame) -> bool {
        if f.windows != self.base.windows || (f.width, f.height) != (self.base.width, self.base.height) {
            return false;
        }
        match &f.changed_rect {
            None => false,
            Some(r) if r.is_empty() => true,
            Some(r) if r.len() != 4 => false,
            Some(r) => ((r[2] * r[3]) as f64) < REPLAN_MIN_AREA * f.width as f64 * f.height as f64,
        }
    }

    /// The area that changed lies inside one that already changed on its own.
    fn already_changing(&self, f: &Frame) -> bool {
        let Some(rect) = f.changed_rect.as_ref().filter(|r| r.len() == 4) else { return false };
        let (x, y, w, h) = (rect[0], rect[1], rect[2], rect[3]);
        let m = 8;
        let mut r = self.lock();
        let known = r
            .changing_areas
            .iter()
            .any(|[ax, ay, aw, ah]| x >= ax - m && y >= ay - m && x + w <= ax + aw + m && y + h <= ay + ah + m);
        if !known {
            r.changing_areas.push([x, y, w, h]);
            let n = r.changing_areas.len();
            if n > 16 {
                r.changing_areas.drain(..n - 16);
            }
        }
        known
    }

    /// The table read for `f` is the one this turn planned on.
    fn same_elements(&self, f: &Frame) -> bool {
        let Some(planned) = &self.planned else { return false };
        if f.windows != self.base.windows || (f.width, f.height) != (self.base.width, self.base.height) {
            return false;
        }
        let seq = f.seq as i64;
        let now = self
            .s
            .wait_until(Some(&self.cancel), Duration::from_millis(200), |st| {
                st.elements.latest.as_ref().filter(|t| t.frame_seq >= seq).cloned()
            })
            .ok()
            .flatten();
        match now {
            Some(t) if t.fits(f.width as i64, f.height as i64) => t.table == planned.table || t.elements == planned.elements,
            _ => false,
        }
    }
}

/// `crop_png`: `copy X Y W H`'s region of a JPEG frame as a base64 PNG
/// with its size, clipped to the frame, or None when less than 2x2 of it is
/// inside.
pub fn crop_png(jpeg: &[u8], cmd: &Command) -> Option<Value> {
    let img = crate::image::decode(jpeg).ok()?;
    let (x, y, w, h) = (cmd.int("x"), cmd.int("y"), cmd.int("w"), cmd.int("h"));
    let (left, top) = (x.max(0), y.max(0));
    let (right, bottom) = ((img.width as i64).min(x + w), (img.height as i64).min(y + h));
    if right - left < 2 || bottom - top < 2 {
        return None;
    }
    let crop = img.crop(left as u32, top as u32, right as u32, bottom as u32);
    Some(json!({"png": crate::http::base64(&crate::image::png(&crop)), "width": crop.width, "height": crop.height}))
}

fn image(f: &Frame) -> Image {
    Image {
        jpeg: f.jpeg.clone(),
        width: f.width,
        height: f.height,
    }
}

trait IfEmpty {
    fn if_empty(self, other: &str) -> String;
}

impl IfEmpty for String {
    fn if_empty(self, other: &str) -> String {
        if self.is_empty() { other.into() } else { self }
    }
}

fn last<T: Clone>(v: &[T], n: usize) -> Vec<T> {
    v[v.len().saturating_sub(n)..].to_vec()
}

/// What the user sees when a task ends without `done` (`failure_message`).
pub fn failure_message(r: &RunResult) -> String {
    let reason = r.error.split_whitespace().collect::<Vec<_>>().join(" ");
    let with = |head: &str| if reason.is_empty() { head.to_string() } else { format!("{head}: {reason}") };
    let text = match r.status.as_str() {
        "error" if !r.failed_model.is_empty() => with(&format!("Model call failed ({})", r.failed_model)),
        "error" => with("Task failed"),
        "max_turns" => format!("Stopped after {} {} without finishing", r.turns, if r.turns == 1 { "turn" } else { "turns" }),
        "timeout" => "Task exceeded its time limit".into(),
        "stuck" => "Stopped: the same actions kept repeating without progress".into(),
        "stopped" if !r.summary.is_empty() && r.summary != "stopped" => format!("Task stopped: {}", r.summary),
        "stopped" => "Task stopped".into(),
        _ => with("Task ended without verification"),
    };
    text.chars().take(300).collect()
}

fn failure_note(r: &RunResult, message: &str) -> String {
    if r.status == "unverified" && !r.summary.is_empty() {
        let claim = r.summary.split_whitespace().collect::<Vec<_>>().join(" ");
        return format!("Not verified: {claim}").chars().take(300).collect();
    }
    message.into()
}

/// The end of a job that was not stopped: the task is done, and the
/// session is listening again.
fn finish(s: &Session, task_id: i64) {
    finish_with(s, task_id, None);
}

fn finish_with(s: &Session, task_id: i64, candidate: Option<Value>) {
    {
        let mut st = s.lock();
        st.tasks.done(task_id);
        if st.current == Some(task_id) {
            st.current = None;
        }
    }
    s.publish_tasks_with(Some(task_id), candidate);
    s.label("Listening");
}

/// The job of a planned task (`Session.plan`).
pub fn plan_task(
    s: Arc<Session>,
    task_id: i64,
    title: String,
    provider: Box<dyn Provider>,
    decider: Box<dyn Decider>,
    cancel: Arc<AtomicBool>,
    routine: Option<crate::routines::Routine>,
    recording: Option<crate::routines::Recording>,
) {
    let mut b = Brain::new(s.clone(), Some(provider), decider, cancel.clone());
    b.hints = s.planner_hints();
    b.recording = recording;
    s.publish_tasks();
    s.label("Thinking");
    // A run that posts input holds the acting lock throughout (acting.rs).
    let lock = match b.acting() {
        Ok(lock) => lock,
        Err(e) => {
            {
                let mut st = s.lock();
                st.stopped.insert(task_id);
                st.tasks.note(&e.message(), Some(task_id));
            }
            eprintln!("task {task_id} refused: {}", e.code());
            s.error(e.code(), &e.message());
            finish(&s, task_id);
            return;
        }
    };
    let outcome = (|| -> Result<RunResult, Cancelled> {
        if !s.fresh(Some(&cancel))? {
            let mut r = RunResult::new("error");
            r.error = "waiting for a fresh frame".into();
            return Ok(r);
        }
        // `draw.event` from the client reaches this brain while it plans.
        s.lock().planning = Some(b.draw_lane.clone());
        match &routine {
            None => b.run(&title),
            Some(r) => match b.replay(r)? {
                Some(result) => Ok(result),
                None => {
                    // An unresolved step: the planner finishes the request.
                    if s.lock().stopping {
                        let mut res = RunResult::new("error");
                        res.error = "capture stopped".into();
                        return Ok(res);
                    }
                    let completed = b.outcomes.iter().filter(|o| o.error.is_none()).count();
                    let hint = crate::routines::handoff(r, completed);
                    let provider = match crate::provider::get_provider(&s.cfg.provider, &s.cfg) {
                        Ok(p) => p,
                        Err(e) => {
                            let mut res = RunResult::new("error");
                            res.error = e;
                            return Ok(res);
                        }
                    };
                    let decider = crate::decider::get_decider(&s.cfg.decider, &s.cfg).unwrap_or_else(|_| {
                        Box::new(crate::decider::LocalDecider)
                    });
                    b = Brain::new(s.clone(), Some(provider), decider, cancel.clone());
                    b.hints = s.planner_hints();
                    b.hints.push(hint);
                    s.lock().planning = Some(b.draw_lane.clone());
                    b.run(&r.request)
                }
            },
        }
    })();
    s.lock().planning = None;
    drop(lock);
    let Ok(result) = outcome else {
        return; // stopped: Session::stop marks the task and says Paused
    };
    let user = s.lock().user_tasks.contains(&task_id);
    if b.guide {
        s.remember_guide(&title, &b.confirmed.join("; "));
    } else {
        let said = last(&b.said, 2).join(" ");
        let base = [result.summary.as_str(), said.as_str()]
            .into_iter()
            .find(|v| !v.is_empty())
            .unwrap_or(result.status.as_str())
            .to_string();
        let outcome = if result.status == "done" {
            base
        } else if base != result.status {
            format!("not finished ({}); {base}", result.status)
        } else {
            format!("not finished ({})", result.status)
        };
        s.remember(&title, &outcome, user);
    }
    let mut candidate = None;
    if result.status == "done" || result.status == "asked" {
        let note = if result.summary.is_empty() { result.status.clone() } else { result.summary.clone() };
        s.lock().tasks.note(&note, Some(task_id));
        candidate = b.recording.as_ref().and_then(|r| r.candidate(&result.status)).map(|r| r.payload());
    } else {
        let message = failure_message(&result);
        {
            let mut st = s.lock();
            st.tasks.note(&failure_note(&result, &message), Some(task_id));
            st.stopped.insert(task_id);
            st.last_error = Some(message.clone());
        }
        eprintln!("task {task_id} {}: {message}", result.status);
        s.error(&result.status, &message);
    }
    finish_with(&s, task_id, candidate);
}

const INSTANT_ERRORS: &[(&str, &str)] = &[
    ("open_scheme_refused", "only HTTP, HTTPS and mailto drafts are supported"),
    ("open_invalid_url", "check the link or mail address"),
    ("open_not_found", "no app or folder by that name"),
    ("off_target_app", "this session only acts in its target app"),
    ("stale_target", "the screen changed; try again"),
    ("mode_unavailable", "that mode is not available"),
    ("guide_mode", "Guide mode never acts; switch to Background or Drive to run it"),
];

/// Why an instant command did not run, in the user's words. A client that
/// says why it refused an app (`off_target_app: Background acts only in
/// Notepad. ...`) is shown as it said it; other codes get their fixed words.
fn instant_reason(why: &str) -> String {
    let (code, detail) = why.split_once(':').map_or((why, ""), |(c, d)| (c, d.trim()));
    if code == "off_target_app" && !detail.is_empty() {
        return detail.to_string();
    }
    INSTANT_ERRORS.iter().find(|(c, _)| *c == code).map_or(why.to_string(), |(_, m)| m.to_string())
}

/// The job of an instant command (`Session.run_instant`).
pub fn run_instant(
    s: Arc<Session>,
    task_id: i64,
    title: String,
    intent: Intent,
    decider: Box<dyn Decider>,
    cancel: Arc<AtomicBool>,
) {
    let fail = |msg: &str| {
        let mut st = s.lock();
        st.stopped.insert(task_id);
        st.tasks.note(msg, Some(task_id));
    };
    let outcome = (|| -> Result<(), Cancelled> {
        if !s.fresh(Some(&cancel))? {
            fail("waiting for a fresh frame");
            s.error("instant", "waiting for a fresh frame");
            return Ok(());
        }
        let Some(frame) = s.wait_first(Some(&cancel))? else {
            let msg = "No screen frame yet: SkyNet needs Screen Recording to act.";
            fail(msg);
            s.error("instant", msg);
            return Ok(());
        };
        let lines = match instant::plan(&intent, frame.width as i64, frame.height as i64, None) {
            Ok(l) => l,
            Err(e) => {
                fail(&e.0);
                s.error("instant", &e.0);
                return Ok(());
            }
        };
        let mut b = Brain::new(s.clone(), None, decider, cancel.clone());
        s.publish_tasks();
        let _lock = match b.acting() {
            Ok(lock) => lock,
            Err(e) => {
                fail(&e.message());
                s.error(e.code(), &e.message());
                return Ok(());
            }
        };
        if let Err(e) = b.raw(&lines) {
            fail(&format!("Task failed: {e}"));
            s.error("task", &format!("Task failed: {e}"));
            return Ok(());
        }
        b.check()?;
        let failed: Vec<&Outcome> = b
            .outcomes
            .iter()
            .filter(|o| o.error.is_some() || o.verdict == Some(Action::Deny))
            .collect();
        s.lock().tasks.note(&format!("instant: {}", b.confirmed.join("; ")), Some(task_id));
        if !failed.is_empty() || b.outcomes.len() < lines.len() {
            s.lock().stopped.insert(task_id);
            let why = match failed.first() {
                Some(o) if o.error.is_some() => o.error.clone().unwrap_or_default(),
                Some(_) if b.guide => "guide_mode".into(),
                Some(_) => "blocked by the safety gate".into(),
                None => "stopped".into(),
            };
            let why = instant_reason(&why);
            let short: String = title.chars().take(80).collect();
            let message: String = format!("“{short}” did not run: {why}").chars().take(300).collect();
            s.error("instant", &message);
        }
        Ok(())
    })();
    if outcome.is_err() {
        return;
    }
    finish(&s, task_id);
}

/// The job of `answer.insert` (`Session.insert_answer`).
pub fn run_insert(s: Arc<Session>, line: String, decider: Box<dyn Decider>, cancel: Arc<AtomicBool>) {
    let mut b = Brain::new(s.clone(), None, decider, cancel.clone());
    let lock = b.acting();
    let result = match (&lock, s.fresh(Some(&cancel))) {
        (_, Err(_)) => return,
        (Err(e), _) => {
            // Say why first; the insert error below still closes the app's note.
            s.error(e.code(), &e.message());
            Err(e.message())
        }
        (Ok(_), Ok(_)) => b.raw(&[line]),
    };
    drop(lock);
    if cancel.load(Ordering::SeqCst) {
        return;
    }
    let ok = result.is_ok_and(|r| r.last().is_some_and(|l| l.ends_with(" (ok)") || l.ends_with(" (ok, simulated)")));
    if !ok {
        s.error("insert", "Insert did not run");
    }
    s.label("Listening");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_messages() {
        let mut r = RunResult::new("max_turns");
        r.turns = 1;
        assert_eq!(failure_message(&r), "Stopped after 1 turn without finishing");
        r.status = "error".into();
        r.error = "boom\n  bang".into();
        assert_eq!(failure_message(&r), "Task failed: boom bang");
        r.failed_model = "fake:x".into();
        assert_eq!(failure_message(&r), "Model call failed (fake:x): boom bang");
        r.status = "unverified".into();
        r.summary = "did it".into();
        assert_eq!(failure_note(&r, "m"), "Not verified: did it");
        assert_eq!(recoverable("off_target_app: x", "background").is_some(), true);
        assert_eq!(recoverable("off_target_app", "drive"), None);
    }

    const NO_MODIFIERS: &str = "bad_command: shortcuts with modifiers need drive mode on Windows";

    #[test]
    fn windows_background_refusals_get_a_hint_to_work_around_them() {
        let hint = |e: &str| recoverable(e, "background");
        assert!(hint("off_target_window").unwrap().contains("target app's window"));
        assert!(hint("off_target_window: the target app is not in front").is_some(), "a detail after the code");
        let modifiers = hint(NO_MODIFIERS).unwrap();
        assert!(modifiers.contains("shortcuts with ctrl/alt/shift/win") && modifiers.contains("Drive mode"), "{modifiers}");
        assert!(modifiers.contains("menus, buttons or numbered elements"), "{modifiers}");
        let no_text = hint("bad_command: element takes no text").unwrap();
        assert!(no_text.contains("Click the text field") && no_text.contains("type \"...\" without #N"), "{no_text}");
        // A UI Automation call often fails after it acted (its dialog closed, or it timed out
        // behind a modal): the hint does not say the app refused, sends the model to the new
        // screenshot first, and forbids repeating a step that sends, deletes or pays.
        let act = hint("uia: act: The element is not available.").unwrap();
        assert!(act.contains("may already have taken effect") && !act.contains("refused"), "{act}");
        assert!(act.contains("Look at the new screenshot first."), "{act}");
        assert!(act.contains("Only if it shows the step did not happen, click the element by its position"), "{act}");
        assert!(
            act.contains("Never repeat a step that sends, deletes or pays unless the screenshot shows it failed"),
            "{act}"
        );
        assert!(act.contains("say what is blocking you"), "{act}");
        assert!(hint("input: post: Access is denied.").unwrap().contains("part of the line may have reached it"));
        // Dry-run plans like Background; Drive and Guide refuse and stop as before.
        for e in ["off_target_window", NO_MODIFIERS, "bad_command: element takes no text", "uia: act: x", "input: post: x"] {
            assert_eq!(recoverable(e, "dry-run"), recoverable(e, "background"), "{e}");
            for mode in ["drive", "guide", ""] {
                assert_eq!(recoverable(e, mode), None, "{e} in {mode:?}");
            }
        }
    }

    #[test]
    fn errors_that_must_stop_the_task_are_never_recoverable() {
        for e in [
            "",
            "denied: the safety gate said no",
            "bad_command: stopped by the user",
            "bad_command: interrupted by the user",
            "bad_command: drive needs consent",
            "bad_command: guide mode never acts",
            "bad_command: secure text fields are never read or typed by element",
            "bad_command: shortcuts",
            "bad_command",
            "uia: the target app exited",
            "uia",
            "input: Windows blocked releasing ctrl",
            "input: SendInput was blocked part way (UIPI or a secure desktop); held keys released",
            "guide_mode: Guide never acts",
            "dry_run_only",
            "stale_target",
            "no acknowledgement",
            "off_target_windows",
        ] {
            assert_eq!(recoverable(e, "background"), None, "{e:?}");
        }
    }

    #[test]
    fn a_failed_call_may_have_reached_the_app_but_a_refusal_never_did() {
        for e in ["uia: act: The element is not available.", "input: post: Access is denied."] {
            assert!(may_have_posted(e), "{e}");
        }
        for e in ["off_target_window", NO_MODIFIERS, "bad_command: element takes no text", "no_target_app", "background_focus: x"] {
            assert!(!may_have_posted(e), "{e}");
        }
        // Every message that is matched by its start and may have posted has a hint.
        for p in ["uia: act:", "input: post:"] {
            assert!(recoverable(&format!("{p} x"), "background").is_some(), "{p}");
        }
    }

    #[test]
    fn a_routine_hands_off_only_after_a_refusal_that_posted_nothing() {
        for e in [
            "stale_target",
            "off_target_window",
            NO_MODIFIERS,
            "bad_command: element takes no text",
            "no_target_app",
            "off_target_app: Background acts only in Notepad.",
        ] {
            assert!(hands_off(e, "background"), "{e}");
        }
        for e in [
            "uia: act: The element is not available.",
            "input: post: Access is denied.",
            "bad_command: stopped by the user",
            "uia: the target app exited",
            "",
        ] {
            assert!(!hands_off(e, "background"), "{e:?}");
        }
        // A stale target is the same in every mode; the hints are Background's and Dry-run's.
        assert!(hands_off("stale_target", "drive"));
        assert!(!hands_off(NO_MODIFIERS, "drive"));
    }

    #[test]
    fn instant_refusals_keep_the_clients_reason() {
        assert_eq!(
            instant_reason("off_target_app: Background acts only in Notepad. Pick Claude as the app, or use Drive."),
            "Background acts only in Notepad. Pick Claude as the app, or use Drive."
        );
        assert_eq!(instant_reason("off_target_app"), "this session only acts in its target app");
        assert_eq!(instant_reason("open_not_found"), "no app or folder by that name");
        assert_eq!(instant_reason("open_invalid_url: x"), "check the link or mail address");
        assert_eq!(instant_reason("open_failed: boom"), "open_failed: boom");
    }
}
