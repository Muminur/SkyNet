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

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use skynet_gate::Action;
use skynet_gate::rules::{FOCUS_KEYS, MODIFIER_KEYS};
use skynet_lines::commands::{Elements, LineParser, quote};
use skynet_lines::draw::{DrawBudget, feedback_line, is_any_draw_verb, is_legacy};
use skynet_lines::elements::{ElementTable, clean_text};
use skynet_lines::{Command, Parsed, parse_line};
use skynet_protocol::ev;
use serde_json::{Map, Value, json};

use crate::decider::Decider;
use crate::frames::Frame;
use crate::gate::{AX_FOCUS_FAILED, Gate, SECURE_ENTRY, UNKNOWN_FOCUS, Verdict, command_element, element_describe, secure_reason};
use skynet_protocol::{
    CAP_FOCUS_ID, CONFIRM_SECURE_UNCHECKED, FOCUS_CHANGED, FocusKind, NOT_SECURE_FIELD, SECURE_FIELD_ELEMENT, SECURE_FIELD_UNCHECKED, password_refusal,
    safe_key_error, secure_refusal,
};
use crate::instant::{self, Intent};
use crate::decider::step_done as step_done_question;
use crate::prompt::{Context, PromptOptions, build_context, mode_prompt};
use crate::http::CallError;
use crate::live_resolve::{Aim, LiveAct};
use crate::provider::{Cut, Image, Message, Provider, Request, unreadable_reply};
use crate::session::{Cancelled, Session, State};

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
/// How a task stopped by a failed or denied command begins its message: the
/// words the app looks for to put its own explanation in its place, then the
/// brain's own (`stop_why`).
pub const GENERIC_STOP: &str = "command failed or denied";
/// How much of the line and of the reason a stop message tells.
const STOP_LINE_CHARS: usize = 60;
const STOP_WHY_CHARS: usize = 160;
/// Text typed into a password field is scrubbed from what the model said in
/// the logs when it is at least this long (a shorter run would hit ordinary words).
const MIN_SCRUBBED_SECRET: usize = 3;
const MAX_RECOVERIES: u32 = 2;
/// This many lines in a row refused as `stale_target` end the task: what is
/// drawn at the target never holds still (a video).
const MAX_STALE: u32 = 5;
/// After a `stale_target` the next turn waits this long for a newer picture.
/// A client whose capture is starting has its first one within about 5 s.
const FRESH_FRAME: Duration = Duration::from_secs(10);
/// `dispatch.STALE_HINT`.
const STALE_HINT: &str = "The screen changed at the target of that line, so it did not run. Re-check the screen before acting.";
/// `loop.REST_NOT_RUN`.
const REST_NOT_RUN: &str = "The lines after the rejected line did not run. Look at the new screenshot and write again the ones still needed.";
/// The waits before a failed model call is made again (`loop.RETRY_WAITS_S`):
/// so many retries at most.
const RETRY_WAITS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
/// The longest `Retry-After` that is waited for (`loop.RETRY_AFTER_MAX_S`): a
/// server that asks for more ends the task, and the user is told how long.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(10);
const FOCUS_REPORT_LAG_S: f64 = 1.2;
/// The most a line waits for the client (`focus.id`) to say what has the focus
/// after the line before: its last look comes 1.35 s after that one.
const FOCUS_REPORT_WAIT: Duration = Duration::from_millis(2200);
const DONE_THRESHOLD: f64 = 0.5;
const EARLY_DONE_THRESHOLD: f64 = 0.8;
/// What the model is told about a `done` written in the same reply as an
/// action, when the decider cannot judge the screen (`loop.UNSEEN_DONE`).
const UNSEEN_DONE: &str = "You wrote done in the same reply as an action, so you have not seen its result. Look at the \
                           new screenshot: if the task is complete, reply with done alone; otherwise continue.";
/// The same, for the user, when no turn follows (`loop.NOT_RUN_TWICE`; without
/// the lines, which may hold typed text).
const NOT_RUN_TWICE: &str = "the actions it wrote a second time were not run again";
/// What it is told when it wrote the same action lines and `done` once more:
/// they are not run a second time (`loop.not_run_again`).
fn not_run_again(lines: &[String]) -> String {
    format!(
        "{} already ran and was not run again. Look at the new screenshot: if the task is complete, reply with done \
         alone. If you want it once more, write it without done.",
        lines.join("; ")
    )
}
/// After an action the next turn is planned from a picture at rest, whatever
/// the decider (`loop.QUIET_LEAST_S`): no new pixels for `QUIET_LEAST`. While
/// the early step_done question is out there is time for more: no change for
/// `QUIET`. `QUIET_MOST` at most (a page that never rests). `QUIET_LEAST` is
/// longer than the 250 ms between two pictures of a client that sends four a second.
/// A client that looks more often says itself when the screen is at rest
/// (`FrameRing::rest_after`), and what keeps moving by itself is not waited for
/// (`FrameRing::moving`).
const QUIET_LEAST: Duration = Duration::from_millis(300);
const QUIET: Duration = Duration::from_millis(400);
const QUIET_MOST: Duration = Duration::from_millis(1000);
/// After a line that may open something (`may_open`), a smaller change than
/// this share of the picture is no rest: a button lights up at once, the page
/// it opens comes later. A bar of controls across the whole window, 60 pixels
/// high, has 7.5 % of 1280 x 800, and so has a button together with the field
/// that lost the focus to it in the same form; a dialog of 480 x 220 has 10 %.
const CONTROL_SHARE: f64 = 0.1;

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
        "no_shortcut_key",
        "a key is held down, and a character of that text has no key of its own, so nothing was typed. Release the \
         held key first, then type the text.",
    ),
    (
        "selection_unverified",
        "Cmd+A could not be confirmed there (the app may be busy), so its text may not be selected: anything typed \
         now could be added to the text instead of replacing it. Look at the new screenshot, then select again before \
         you type, or say what is blocking you.",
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
        "bad_command: the field takes digits only",
        "that field takes digits only, so nothing was typed. Write type #N again with digits and nothing else, or ask \
         the user for the number if you do not have it.",
    ),
    (
        "bad_command: the field is not on the screen",
        "that field cannot be seen in the app's window, so nothing was typed. Use the field the screenshot shows, or \
         scroll to it first.",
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
const MAY_HAVE_POSTED: &[&str] = &["uia: act:", "input: post:", "focus_moved:"];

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

/// `off_target_window` with nothing after it comes from an older Windows
/// client, which says it also when the window went away part way through a
/// line. Today's says `OFF_TARGET_UNSENT`, or `input: post:` after a part.
fn may_have_posted(error: &str) -> bool {
    let error = error.trim();
    error == skynet_protocol::OFF_TARGET || MAY_HAVE_POSTED.iter().any(|start| error.starts_with(start))
}

/// Whether a routine step that failed with `error` hands the rest to the
/// planner: only a refusal that is explicit and happened before anything was
/// posted. A line that may have reached the app is never played again.
fn hands_off(error: &str, mode: &str) -> bool {
    error == "stale_target" || (recoverable(error, mode).is_some() && !may_have_posted(error))
}

/// Whether the client gives this refusal before it posts anything, so that
/// the screen has nothing to answer (`dispatch.posted_nothing`). Not every
/// one that `hands_off`: `selection_unverified` (Cmd+A on macOS) comes after
/// the client tried to select, and `off_target_window` only counts from a
/// client that says so itself (`OFF_TARGET_UNSENT`). Nor is it so while a key
/// or button is held (`Brain::holding`).
fn posted_nothing(error: &str, mode: &str) -> bool {
    let code = error.split(':').next().unwrap_or_default().trim();
    let unsure = matches!(code, "selection_unverified" | skynet_protocol::OFF_TARGET);
    hands_off(error, mode) && (!unsure || error == skynet_protocol::OFF_TARGET_UNSENT)
}

/// What the model is told of a scroll that was longer than the client does in
/// one line (`observed.scroll_left`: the pixels left, across and down), or None.
fn scroll_left(line: &str, observed: &Value) -> Option<String> {
    let left = observed.get("scroll_left")?.as_array()?;
    let [dx, dy] = &left[..] else { return None };
    let (dx, dy) = (dx.as_i64()?, dy.as_i64()?);
    Some(format!(
        "{line} went only part of the way, as far as one line scrolls: {dx} {dy} pixels are left. Look at the new \
         screenshot, then scroll again if you still need to."
    ))
}

/// The focused element the client told, while it counts: newer than the last
/// line that may have moved it. A client with `focus.id` waits itself until
/// the app had time for that; another's report counts only `FOCUS_REPORT_LAG_S`
/// after the line. And its `id`, of the same report.
fn focus_of(st: &State) -> Option<(Map<String, Value>, Option<String>)> {
    if !st.capabilities.contains(CAP_FOCUS_ID) && st.state_t < st.focus_moved_t + FOCUS_REPORT_LAG_S {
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
    Some((el, f.get("id").and_then(Value::as_str).map(str::to_string)))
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

/// A line that sends keys or text to where the keyboard focus is (or to an
/// element, `type #N`): it is shown masked until the client acknowledged it.
fn enters_keys(cmd: &Command) -> bool {
    cmd.verb == "el_type" || crate::gate::types_into_focus(&crate::gate::rule_command(cmd))
}

/// The verb of a rejected line (`point_at` for Guide's `point X Y`, `wait_for`
/// for a wait without a number, "wait for the user"), or None for a sentence that only starts with one ("Scroll down to the prices."): no
/// line of the plan was lost with it (`lost_verb`).
fn lost_verb(rejected: &str) -> Option<String> {
    let end = rejected.find(|c: char| !c.is_ascii_alphabetic() && c != '_').unwrap_or(rejected.len());
    let (word, rest) = (&rejected[..end], rejected[end..].trim_start());
    let place = rest.starts_with(|c: char| c == '#' || c == '-' || c.is_ascii_digit());
    let sentence = rest.split_whitespace().count() > 1 && !place && !rest.starts_with(['"', '\''])
        && word.starts_with(|c: char| c.is_ascii_uppercase());
    if word.is_empty() || sentence {
        return None;
    }
    let verb = skynet_lines::commands::alias(&word.to_ascii_lowercase());
    Some(match verb.as_str() {
        "point" if place => "point_at".into(),
        "wait" if !rest.contains(|c: char| c.is_ascii_digit()) => "wait_for".into(),
        _ => verb,
    })
}

/// A line that acts on nothing (`HARMLESS_VERBS`): the lines after a rejected
/// one still run.
fn harmless(verb: &str) -> bool {
    matches!(verb, "say" | "note" | "task" | "inspect" | "ink" | "point_at") || skynet_lines::draw::is_draw_verb(verb)
}

/// What the planner is told when a password field refused a line it will
/// not confirm (`SECURE_FIELD_ELEMENT`, `NOT_SECURE_FIELD`), or None.
fn secure_hint(error: &str) -> Option<&'static str> {
    if error.starts_with(SECURE_FIELD_ELEMENT) {
        Some(
            "that element is a password field, and SkyNet never types into one by its number. Click the field by its \
             position, then write type \"...\" without #N; the user is asked first.",
        )
    } else if error.starts_with(NOT_SECURE_FIELD) {
        Some(
            "the keyboard focus is not a password field any more, so the rest of that line was not typed. Look at \
             the screenshot to see where the focus is before you type again.",
        )
    } else {
        None
    }
}

/// What a gate's or decider's words about a line that enters keys are
/// replaced by when they could repeat keys too short to mask in place.
pub const REASON_NOT_SHOWN: &str = "reason not shown: it could repeat the keys of the line";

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

const STALE_TABLE: &str = "stale_target: this is not the newest table of the app's elements, so its numbers may mean \
                           something else now; nothing was sent. Call skynet_elements again";

/// Whether a line is about an element by its number (`press #3`).
fn names_element(line: &str) -> bool {
    let at = line.split_whitespace().nth(1).and_then(|w| w.strip_prefix('#'));
    at.is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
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
    /// The keyboard focus is a password field when the line runs.
    pub secure_focus: bool,
    /// What the line presses is what the client says has the focus, asked when
    /// the line's turn comes (`Brain::placed`).
    pub presses: bool,
    /// Its `ax_focus.id`, which the client checks right before it posts.
    pub told: Option<String>,
}

pub struct Brain {
    s: Arc<Session>,
    /// Of a Live call: what its lines do not say.
    about: Option<LiveAct>,
    cancel: Arc<AtomicBool>,
    provider: Option<Box<dyn Provider>>,
    decider: Box<dyn Decider>,
    pub task: String,
    dry_run: bool,
    guide: bool,
    max_turns: u32,
    max_seconds: f64,
    scripted: bool,
    /// The provider is the Demo model, whose lines are never sent to the
    /// client outside dry-run (see `execute`).
    demo: bool,
    /// The lines now are a saved routine's own steps, not the provider's.
    replaying: bool,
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
    /// What the gate (or the user at the pill) said to the line just denied.
    denial: Option<String>,
    /// Lines that sent text or keys into a password field, as written, each
    /// with its masked form: wherever they are shown, logged or told to a
    /// model they are the masked one (`redact::masked_entry`).
    secure_lines: BTreeMap<String, String>,
    /// Those of `secure_lines` masked only because SkyNet could not check
    /// the field ("could not check"): not known to be a password, so their
    /// text is no secret, and they are shown as written again once the
    /// client finds an ordinary field.
    unsure_lines: BTreeSet<String>,
    /// The text typed into fields known to be password fields in this task,
    /// or typed with a yes to "could not check": scrubbed from the model's
    /// own words in what is logged.
    secrets: BTreeSet<String>,
    /// The task this brain plans and the person's words for it: retitled
    /// (secrets masked) as soon as a line is known to enter a password field.
    pub title_task: Option<(i64, String)>,
    /// Direct lines (`raw`: instant commands, control `act`, Insert): a
    /// refusal stops them, the model gets no hint.
    direct: bool,
    /// The last `execute` failed with the client's own words (not the brain's).
    from_client: bool,
    /// The client's `observed.typed` of the last line it refused.
    last_typed: Option<usize>,
    recoveries: u32,
    /// Lines in a row refused as `stale_target`.
    stale_streak: u32,
    table: Option<ElementTable>,
    focus: Option<Map<String, Value>>,
    pointer_at: Option<(i64, i64)>,
    planned_held: BTreeSet<String>,
    client_stale: bool,
    /// `expect_focus` of the next line sent (`Plan::told`).
    expect: Option<String>,
    /// The keyboard focus is a password field: the client reported it so,
    /// and the lines since only typed into it.
    focus_secure: bool,
    last_mutating: Option<Command>,
    /// When the last line that may have changed the app ran. A line that was
    /// never posted is none, nor is `copy`.
    last_dispatch_t: Option<f64>,
    last_dispatch_client_t: Option<f64>,
    /// The `last_dispatch_t` the screen was already waited for (`settle`).
    settled_t: Option<f64>,
    /// The line under way was sent, and may have reached the app.
    line_posted: bool,
    /// A key or button was down before the line under way: a client lets go
    /// of it when a line fails, which is input too.
    holding: bool,
    /// How long the client took over the line under way (seconds).
    line_ack_s: f64,
    /// This turn sent a line that may have changed the app.
    turn_posted: bool,
    /// The part of the picture that was moving by itself before this turn's first action.
    moving: Option<crate::frames::Moving>,
    /// A line of this turn that was sent may open something (`may_open`).
    turn_opens: bool,
    /// This turn's action lines, and whether each ran.
    turn_acts: Vec<(String, bool)>,
    /// Those of a turn whose `done` was not taken because nobody had seen what
    /// they did (`UNSEEN_DONE`), all of them run, until another one runs.
    unseen_acts: Vec<String>,
    /// While this turn's lines are those again, they wait here, with their
    /// clocks, for how it goes on (`handle`).
    held_back: Vec<(Command, LineMarks)>,
    /// This turn's lines are not those again.
    differs: bool,
    /// They were, with `done`, and were not run a second time (as shown).
    not_run: Vec<String>,
    /// The waits before the coming turn, for the run log: `settle_ms`, `quiet_ms`.
    waited: Map<String, Value>,
    /// The line in `timings` whose effect on the screen is waited for.
    watched: Option<usize>,
    changes_at_mutation: u64,
    repeat_streak: u32,
    /// The words about a repeat for the next prompt, unless the screen moves first.
    repeat_warning: Option<String>,
    /// The ring's change count when `moved` last read it.
    changes_checked: u64,
    /// Turns in a row whose actions changed nothing on screen, and turns in a
    /// row without any command, with what the model said in the last one.
    still_streak: u32,
    wait_streak: u32,
    talk_streak: u32,
    lost_streak: u32,
    /// The step_done check on its way, with the decider it borrowed
    /// (`start_early_done`), and what it said when that ends the task.
    early: Option<std::sync::mpsc::Receiver<EarlyDone>>,
    early_done: Option<f64>,
    /// Turns in a row whose `done` was not accepted.
    done_streak: u32,
    talked: String,
    prev_actions: Vec<String>,
    turn_actions: Vec<String>,
    /// `turn_actions` as they may be shown (`shown`).
    turn_shown: Vec<String>,
    repeat_blocked: Vec<String>,
    turn_verbs: BTreeSet<String>,
    turn_mutated: bool,
    refused_turn: bool,
    /// This turn lost a line the model wrote: rejected, skipped after a
    /// rejected one, or cut off with its stream. And whether a rejected line
    /// stopped the rest of it.
    turn_dropped: bool,
    turn_halted: bool,
    /// The last line that ran in this turn is a question to the user.
    turn_question: bool,
    /// The model's reply ended before it was done.
    turn_cut: Option<Cut>,
    /// Why, for the turns in a row whose reply was cut off (`CUT_TURNS`).
    cuts: Vec<Cut>,
    /// The user is told that the model is called again.
    retry_shown: bool,
    /// What this turn's prompt used up (the feedback, the zooms, the repeat
    /// warning), for when its model call has to be made again.
    planned_with: (Vec<String>, Vec<(Image, String)>, Option<String>),
    /// A line of this turn was refused as `stale_target`.
    turn_stale: bool,
    showed: bool,
    inspected: bool,
    /// Run-log clocks of this turn (`ActionTiming`): the turn, the request
    /// and first-reply times, and the current line's start and end.
    turn_no: u32,
    turn_index: u32,
    turn_frame_t: f64,
    request_t: f64,
    headers_t: Option<f64>,
    line_marks: LineMarks,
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
    Model(CallError),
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
        let demo = provider.as_ref().is_some_and(|p| crate::provider::is_demo(p.name()));
        let (max_turns, max_seconds) = (s.cfg.turns(), s.cfg.seconds());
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
            max_seconds,
            scripted,
            demo,
            about: None,
            replaying: false,
            elements_on,
            confirmed: vec![],
            said: vec![],
            feedback: vec![],
            outcomes: vec![],
            done_summary: None,
            interrupted: false,
            killswitch: None,
            denial: None,
            secure_lines: BTreeMap::new(),
            unsure_lines: BTreeSet::new(),
            secrets: BTreeSet::new(),
            title_task: None,
            direct: false,
            from_client: false,
            last_typed: None,
            recoveries: 0,
            stale_streak: 0,
            table: None,
            focus: None,
            pointer_at: None,
            planned_held: BTreeSet::new(),
            client_stale: false,
            expect: None,
            focus_secure: false,
            last_mutating: None,
            last_dispatch_t: None,
            last_dispatch_client_t: None,
            settled_t: None,
            line_posted: false,
            holding: false,
            line_ack_s: 0.0,
            turn_posted: false,
            moving: None,
            turn_opens: false,
            turn_acts: vec![],
            unseen_acts: vec![],
            held_back: vec![],
            differs: false,
            not_run: vec![],
            waited: Map::new(),
            watched: None,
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
            repeat_warning: None,
            changes_checked: 0,
            still_streak: 0,
            wait_streak: 0,
            talk_streak: 0,
            lost_streak: 0,
            done_streak: 0,
            early: None,
            early_done: None,
            talked: String::new(),
            prev_actions: vec![],
            turn_actions: vec![],
            turn_shown: vec![],
            repeat_blocked: vec![],
            turn_verbs: BTreeSet::new(),
            turn_mutated: false,
            refused_turn: false,
            turn_dropped: false,
            turn_halted: false,
            turn_question: false,
            turn_cut: None,
            cuts: vec![],
            retry_shown: false,
            planned_with: Default::default(),
            turn_stale: false,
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

    // ------------------------------------------------- password fields

    /// This line sends text or keys into a field known to be a password
    /// field: from here on it is shown, logged and told to the model as its
    /// masked form, and the text itself is scrubbed from what is logged.
    fn mark_secure(&mut self, cmd: &Command) {
        self.unsure_lines.remove(&cmd.raw);
        self.unsure_lines.remove(cmd.as_written());
        self.mark_masked(cmd, true);
    }

    /// This line may send text or keys into a password field: SkyNet could
    /// not check the field. The line itself is masked wherever it is shown,
    /// logged or told (until the client finds an ordinary field,
    /// `unmark_unsure`), but its text is not learned as a secret: nothing
    /// else is rewritten (until it is typed there, see `gate_and_run`).
    fn mark_unsure(&mut self, cmd: &Command) {
        for key in [cmd.raw.clone(), cmd.as_written().to_string()] {
            if !self.secure_lines.contains_key(&key) {
                self.unsure_lines.insert(key);
            }
        }
        self.mark_masked(cmd, false);
    }

    /// `mark_secure` (`known`) or `mark_unsure`, as the gate's `reason` says.
    fn mark_for(&mut self, cmd: &Command, reason: &str) {
        if reason.starts_with(CONFIRM_SECURE_UNCHECKED) { self.mark_unsure(cmd) } else { self.mark_secure(cmd) }
    }

    fn mark_masked(&mut self, cmd: &Command, known: bool) {
        let masked = crate::redact::masked_entry(cmd);
        let new = self.secure_lines.insert(cmd.raw.clone(), masked.clone()).is_none();
        self.secure_lines.insert(cmd.as_written().to_string(), masked);
        if known {
            let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or_default();
            self.learn_secret(text);
        }
        if (new || known) && let Some((id, title)) = self.title_task.clone() {
            // The person's words may hold the line (or, known, the text): the task is listed masked from now on.
            let shown = self.scrub(&title);
            if shown != title {
                self.s.retitle_task(id, &shown);
            }
        }
    }

    /// The client found the field of a line masked only for "could not
    /// check" is an ordinary one: the line is shown as written again, and
    /// the task's title with it.
    fn unmark_unsure(&mut self, cmd: &Command) {
        let mut changed = false;
        for key in [cmd.raw.clone(), cmd.as_written().to_string()] {
            if self.unsure_lines.remove(&key) {
                self.secure_lines.remove(&key);
                changed = true;
            }
        }
        if changed && let Some((id, title)) = self.title_task.clone() {
            let shown = self.scrub(&title);
            self.s.retitle_task(id, &shown);
        }
    }

    /// Text that went, or may go, into a password field: scrubbed from what
    /// is kept from now on (when long enough not to hit ordinary words).
    fn learn_secret(&mut self, text: &str) {
        if text.chars().count() >= MIN_SCRUBBED_SECRET.max(skynet_protocol::MIN_SECRET_CHARS) {
            self.secrets.insert(text.to_string());
        }
    }

    /// A line as it may be shown before the client acknowledged it: a line
    /// that enters keys is masked (its keys may be a password), any other as
    /// written.
    fn shown(&self, cmd: &Command) -> String {
        if enters_keys(cmd) { crate::redact::masked_entry(cmd) } else { self.written_of(cmd) }
    }

    /// A line as it may be shown once the client acknowledged it ok: as
    /// written unless it entered a password field, or this is a dry-run (whose
    /// lines never reached a field the client could check).
    fn shown_ran(&self, cmd: &Command) -> String {
        if enters_keys(cmd) && self.dry_run { crate::redact::masked_entry(cmd) } else { self.written_of(cmd) }
    }

    /// Words from outside the brain (the gate's rules, the decider) about a
    /// line that enters keys: what it would type is masked in them; keys too
    /// short to mask in place drop the words for a fixed phrase when the
    /// words name them (`protocol::names_token`: quoted, or a word of their own).
    fn outside(&self, cmd: &Command, reason: &str) -> String {
        if !enters_keys(cmd) || secure_reason(reason) {
            return reason.to_string();
        }
        let mut out = reason.to_string();
        let mut parts = crate::redact::entered_text(cmd);
        parts.sort_by_key(|p| std::cmp::Reverse(p.chars().count()));
        for part in parts {
            if part.chars().count() >= skynet_protocol::MIN_SECRET_CHARS {
                out = out.replace(part.as_str(), crate::redact::PASSWORD_MASK);
            } else if skynet_protocol::names_token(&out, &part) {
                return REASON_NOT_SHOWN.to_string();
            }
        }
        out
    }

    /// The model's own text as it may be logged: every line in it that enters
    /// keys masked (`type "..."`, `press a`, `hold x`), and secrets scrubbed.
    fn masked_model_text(&self, text: &str) -> String {
        let lines: Vec<String> = text
            .split('\n')
            .map(|line| {
                let body = line.trim();
                let verb = body.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
                if !matches!(verb.as_str(), "type" | "press" | "hold" | "key") {
                    return line.to_string();
                }
                match parse_line(body, None, None, 0, None, cfg!(windows)) {
                    Some(Parsed::Command(c)) if enters_keys(&c) => crate::redact::masked_entry(&c),
                    Some(Parsed::Command(_)) => line.to_string(),
                    // Not a line the brain could read: nothing of it is kept.
                    _ if verb == "type" => format!("type \"{}\"", crate::redact::PASSWORD_MASK),
                    _ => format!("{verb} \u{2022}"),
                }
            })
            .collect();
        self.scrub(&lines.join("\n"))
    }

    /// `cmd.raw` as it may be shown or kept.
    fn raw_of(&self, cmd: &Command) -> String {
        self.secure_lines.get(&cmd.raw).cloned().unwrap_or_else(|| cmd.raw.clone())
    }

    /// `cmd.as_written()` as it may be shown or kept.
    fn written_of(&self, cmd: &Command) -> String {
        self.secure_lines.get(cmd.as_written()).cloned().unwrap_or_else(|| cmd.as_written().to_string())
    }

    /// `text` (what the model said, say) with every line that entered a
    /// password field, and the text typed there, masked.
    fn scrub(&self, text: &str) -> String {
        let mut lines: Vec<(&String, &String)> = self.secure_lines.iter().filter(|(l, _)| !l.is_empty()).collect();
        // The longest first: a line goes whole before one inside it.
        lines.sort_by_key(|(l, _)| std::cmp::Reverse(l.len()));
        let mut out = text.to_string();
        for (line, masked) in lines {
            out = out.replace(line.as_str(), masked);
        }
        let mut forms: Vec<String> = self.secrets.iter().flat_map(|s| spellings(s)).collect();
        forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
        for form in forms {
            out = out.replace(form.as_str(), crate::redact::PASSWORD_MASK);
        }
        out
    }

    /// The words a task stops on when `cmd` failed (`error`) or was denied
    /// (no error: the gate or the user said no): the words every client
    /// knows, then the line (masked if it entered a password field) and what
    /// went wrong.
    fn stop_why(&self, cmd: &Command, error: &str) -> String {
        let line = clip(&self.shown(cmd), STOP_LINE_CHARS);
        let why = match (error.is_empty(), &self.denial) {
            (false, _) => crate::redact::error_text(error, STOP_WHY_CHARS),
            (true, Some(denied)) => crate::redact::error_text(&format!("denied: {denied}"), STOP_WHY_CHARS),
            (true, None) => String::new(),
        };
        let message = if why.is_empty() { format!("{GENERIC_STOP}: {line}") } else { format!("{GENERIC_STOP}: {line}: {why}") };
        // What the client said may repeat the text it was given.
        self.scrub(&message)
    }

    // ---------------------------------------------------------------- focus

    /// The smallest element of this turn's table under a point; without one,
    /// the element Live found there.
    fn hit(&self, x: i64, y: i64) -> Option<Map<String, Value>> {
        let found = || self.aim(x, y)?.element.clone().filter(|e| crate::live_resolve::covers(e, x as f64, y as f64));
        self.in_table(x, y).or_else(found)
    }

    /// What Live said it means by this point of its line.
    fn aim(&self, x: i64, y: i64) -> Option<&Aim> {
        self.about.as_ref()?.aims.iter().find(|a| (a.x, a.y) == (x, y))
    }

    fn in_table(&self, x: i64, y: i64) -> Option<Map<String, Value>> {
        let t = self.table.as_ref()?;
        let n = |el: &Map<String, Value>, k: &str| el.get(k).and_then(Value::as_i64).unwrap_or(0);
        t.elements
            .iter()
            .filter(|(_, el)| n(el, "x") <= x && x < n(el, "x") + n(el, "w") && n(el, "y") <= y && y < n(el, "y") + n(el, "h"))
            .min_by_key(|(k, el)| (n(el, "w") * n(el, "h"), *k))
            .map(|(_, el)| el.clone())
    }

    /// What a click lands on, for the gate's name rule: with Live, also how its
    /// model named that.
    fn under(&self, cmd: &Command) -> String {
        let click = matches!(cmd.verb.as_str(), "click" | "double") && cmd.args.contains_key("x");
        let (x, y) = match cmd.verb.as_str() {
            "drag" if self.about.is_some() => (cmd.int("x2"), cmd.int("y2")),
            _ if click => (cmd.int("x"), cmd.int("y")),
            _ => return String::new(),
        };
        let mut text = if click { self.hit(x, y).map(|el| element_describe(&el)).unwrap_or_default() } else { String::new() };
        let Some(aim) = self.aim(x, y) else { return text };
        let found = aim.element.as_ref().map(element_describe).unwrap_or_default();
        if !found.is_empty() && found != text {
            text = if text.is_empty() { found } else { format!("{text} (found as {found})") };
        }
        if aim.asked.is_empty() {
            return text;
        }
        let asked = quote(&one_line(&aim.asked));
        if !text.is_empty() {
            return format!("{text} (asked for as {asked})");
        }
        // No element: its words count when they ask for care. Else the gate is
        // to know that it does not know the target (`gate_context` tells it).
        if crate::risky::risky(&aim.asked) { format!("{asked} (as the Live model named it)") } else { String::new() }
    }

    /// What the risk check is told about the job around a line.
    fn gate_context(&self) -> String {
        let Some(about) = &self.about else {
            return format!("Task: {}\nRecent: {}", self.task, last(&self.confirmed, 4).join("; "));
        };
        let recent: Vec<String> = about.recent.iter().chain(&self.confirmed).map(|l| crate::live::without_text(l)).collect();
        let named: Vec<String> =
            about.aims.iter().filter(|a| a.element.is_none() && !a.asked.is_empty()).map(|a| quote(&one_line(&a.asked))).collect();
        let target = if named.is_empty() { String::new() } else { format!("\nThe Live model names the target: {}", named.join(", ")) };
        format!("Task: {}{target}\nRecent: {}", one_line(&about.task), last(&recent, 4).join("; "))
    }

    /// The focused element of the target as the client last reported it,
    /// when that report is newer than the last line that moved focus; and its
    /// `id`, of the same report.
    fn client_focus(&self) -> Option<(Map<String, Value>, Option<String>)> {
        focus_of(&self.s.lock())
    }

    /// The client tells the focus with an id, or not at all (`focus.id`): then
    /// nothing remembered here says what a Return presses.
    fn focus_ids(&self) -> bool {
        self.s.lock().capabilities.contains(CAP_FOCUS_ID)
    }

    /// `plan` with what a line that presses the focus lands on, for a client
    /// with `focus.id`. Its report comes a moment after the line before this
    /// one: waited for, since without it the user would be asked. Text with a
    /// Tab or line break in it is always asked about: the client looks before
    /// the text, and the key comes after (`press return` is a line of its own).
    fn placed(&self, cmd: &Command, mut plan: Plan, asks: bool) -> Result<Plan, Cancelled> {
        if !plan.presses {
            return Ok(plan);
        }
        let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or("");
        let goes_on = skynet_gate::rules::has_line_break(text) || crate::gate::leaves_field_at(text).is_some();
        if asks && !goes_on {
            self.s.wait_until(self.cancel(), FOCUS_REPORT_WAIT, |st| {
                (focus_of(st).is_some() || st.state_t >= st.focus_moved_t + FOCUS_REPORT_LAG_S).then_some(())
            })?;
        }
        match self.client_focus() {
            Some((f, _)) if crate::gate::secure_element(&f) => plan.secure_focus = true,
            Some((f, Some(id))) if !goes_on => (plan.targets, plan.told) = (vec![f], Some(id)),
            _ => {}
        }
        Ok(plan)
    }
    /// What a line that presses the focus lands on, for a client without
    /// `focus.id`: the field planned to have it. The client's report may be
    /// old by the time the line is posted, and it cannot check it then: it is
    /// one more reason to ask, and never why nobody is asked.
    fn focused(&self) -> Vec<Map<String, Value>> {
        let mut out: Vec<Map<String, Value>> = self.focus.iter().cloned().collect();
        if !self.client_stale
            && let Some((f, _)) = self.client_focus()
            && (!out.is_empty() || crate::gate::secure_element(&f))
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
        // Before this line moves it: is the focus a password field?
        let secure_focus = self.focus_secure
            || (!self.client_stale && self.client_focus().is_some_and(|(f, _)| crate::gate::secure_element(&f)));
        let mut out: Vec<Option<Map<String, Value>>> = vec![];
        let mut presses = false;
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
            if self.focus_ids() {
                presses = true;
            } else {
                out.extend(self.focused().into_iter().map(Some));
            }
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
            // Typing that stays in a password field leaves the focus there.
            self.focus_secure = secure_focus
                && v == "type"
                && crate::gate::leaves_field_at(text).is_none()
                && !skynet_gate::rules::has_line_break(text);
            if (matches!(v, "el_type" | "type") && crate::gate::leaves_field_at(text).is_some())
                || skynet_gate::rules::has_line_break(text)
                || ks.iter().any(|k| k == "return")
                || key.as_deref() == Some("return")
            {
                // (A Return may open a dialog.)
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
        Plan { targets, held, secure_focus, presses, told: None }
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

    /// A stop skips this line before it is sent (`_skip_stopped`). A hold or
    /// release the gate counted (`held`: before and after it) never reached the
    /// client, so it is counted back, unless everything was let go meanwhile.
    fn skipped(&mut self, cmd: &Command, verdict: Action, held: &(BTreeSet<String>, BTreeSet<String>)) -> Outcome {
        {
            let mut st = self.s.lock();
            if st.gate_held == held.1 {
                st.gate_held = held.0.clone();
            }
        }
        self.release_draw(cmd);
        self.confirmed.push(format!("{} (skipped: interrupted)", self.shown(cmd)));
        Outcome { verdict: Some(verdict), error: None, skipped: true, soft: false }
    }

    /// The keys the client reports as down, as the gate names them; None: it
    /// reports none that can be read.
    fn client_holds(&self) -> Option<BTreeSet<String>> {
        let names: Vec<String> = serde_json::from_value(self.s.lock().client_state.get("held")?.clone()).ok()?;
        Some(skynet_gate::rules::reported_held(Some(&names), cfg!(windows)))
    }

    fn repeats(&mut self, cmd: &Command) -> Result<bool, Cancelled> {
        let i = self.turn_actions.len();
        self.turn_actions.push(cmd.as_written().to_string());
        // As it may be shown (a line that enters keys, masked): for the words about repeats.
        let shown = self.shown(cmd);
        self.turn_shown.push(shown);
        if self.repeat_streak == 0 || self.prev_actions.len() <= i || self.turn_actions[..] != self.prev_actions[..i + 1] {
            return Ok(false);
        }
        if self.moved_late()? {
            self.repeat_streak = 0; // the change still counts for this turn: `moved` was not asked
            return Ok(false);
        }
        Ok(true)
    }

    /// The screen changed since this was last asked. Every change falls in
    /// one such window, however late it comes: a caret can end the wait after
    /// an action (`settle`) before the app has drawn its answer. Then the
    /// actions before it were no repeats, and did change something.
    fn moved(&mut self) -> bool {
        let now = self.s.lock().ring.changes;
        let since = std::mem::replace(&mut self.changes_checked, now);
        if now <= since {
            return false;
        }
        (self.repeat_streak, self.still_streak, self.wait_streak) = (0, 0, 0);
        self.repeat_warning = None;
        true
    }

    /// Before a line is skipped, or the task ended, because nothing moved:
    /// whether the screen did after all, given the rest of the time the last
    /// action has to show.
    fn moved_late(&self) -> Result<bool, Cancelled> {
        let left = match self.last_dispatch_t {
            Some(t) if !self.dry_run => (t + self.s.cfg.app_response_timeout_s - self.s.now()).max(0.0),
            _ => 0.0,
        };
        let since = self.changes_checked;
        let moved = self.s.wait_until(self.cancel(), Duration::from_secs_f64(left), |st| (st.ring.changes > since).then_some(()))?;
        Ok(moved.is_some())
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
            self.turn_dropped = true;
            self.confirmed.push(format!("{} (skipped: interrupted)", self.shown(&cmd)));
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
            self.confirmed.push(format!("{} (refused: {why})", self.shown(&cmd)));
            self.feedback.push(format!("{} refused: {why}", self.shown(&cmd)));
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
        // Known to be a password entry by now (the gate, or the client, said so); a line that
        // enters keys is kept as written only once the client acknowledged it.
        let acked = out.as_ref().is_ok_and(|o| o.error.is_none() && !o.skipped && o.verdict != Some(Action::Deny));
        timing.command = match (enters_keys(&cmd), acked) {
            (false, _) => self.raw_of(&cmd),
            (true, true) if !self.dry_run => self.raw_of(&cmd),
            (true, _) => crate::redact::masked_entry(&cmd),
        };
        timing.dispatched_t = Some(s.now());
        if let Ok(o) = &out {
            let verdict = match o.verdict {
                Some(Action::Deny) => "deny",
                Some(Action::Confirm) => "confirm",
                Some(Action::Allow) => "allow",
                None => "none",
            };
            timing.extra.insert("verdict".into(), json!(verdict));
            let sent = s.lock().sent_cmd_id.as_deref() == Some(cmd_id.as_str());
            let took = s.now() - started;
            timing.extra.insert("cmd_id".into(), json!(cmd_id));
            timing.extra.insert("gate_ms".into(), json!(ms(took - self.line_ack_s)));
            if sent {
                timing.extra.insert("ack_ms".into(), json!(ms(self.line_ack_s)));
            }
            if o.skipped {
                timing.extra.insert("skipped".into(), json!(true));
            }
            if let Some(e) = &o.error {
                timing.extra.insert("error".into(), json!(e));
            }
        }
        self.timings.push(timing);
        if self.line_posted && ((mutating && cmd.verb != "copy") || cmd.verb == "release") {
            self.watched = Some(self.timings.len() - 1);
        }
        if preview.is_some() && s.lock().sent_cmd_id.as_deref() != Some(cmd_id.as_str()) {
            // It showed where it would act but never went out: take the overlay back.
            s.emit(ev::SAFETY_FINISHED, json!({"cmd_id": cmd_id, "withdrawn": true}));
        }
        let out = out?;
        self.report(self.timings.len() - 1);
        self.outcomes.push(out.clone());
        self.sync_replan();
        if out.skipped {
            // By a stop or a replan while it was gated, not as a repeat: a line lost.
            self.turn_dropped |= out.verdict != Some(Action::Deny);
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
                self.feedback.push(STALE_HINT.into());
                if mutating {
                    // `repeats` recorded a line that never ran: writing it again is no repeat.
                    self.turn_actions.pop();
                    self.turn_shown.pop();
                }
                self.turn_stale = true;
                self.stale_streak += 1;
                if self.stale_streak >= MAX_STALE {
                    let why = self.stop_why(&cmd, &format!("the screen kept changing at its target, {MAX_STALE} tries in a row"));
                    self.trigger(&why);
                    return Ok(());
                }
                let seq = frame.seq;
                if s.wait_until(self.cancel(), FRESH_FRAME, |st| st.ring.newest().filter(|f| f.seq > seq).map(|_| ()))?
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
                let line = if enters_keys(&cmd) { crate::redact::masked_entry(&cmd) } else { self.raw_of(&cmd) };
                self.feedback.push(self.scrub(&format!("{line} {said} ({code}){maybe}: {hint}")));
            } else if let Some(hint) =
                secure_hint(&e).filter(|_| enters_keys(&cmd) && !self.direct && self.recoveries < MAX_RECOVERIES)
            {
                // A password field the brain will not confirm this line for: the model tries
                // another way (the line is told masked); direct lines stop (below).
                self.recoveries += 1;
                self.feedback.push(self.scrub(&format!("{} did not run (bad_command): {hint}", self.shown(&cmd))));
            } else {
                let why = self.stop_why(&cmd, &e);
                self.trigger(&why);
            }
        } else if cmd.verb == "note" {
            s.publish_tasks();
        } else if mutating {
            (self.recoveries, self.stale_streak) = (0, 0);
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

    /// `clock.report` of one line: what is known of its clocks by now. A
    /// second one, with how long the app took, follows (`clocks_go_on`).
    fn report(&self, line: usize) {
        let Some(t) = self.timings.get(line) else { return };
        let mut c = t.clocks();
        if t.request_t.is_none() {
            // A direct line: no model was asked, so all of its wait was for the line to start.
            c["observation"] = t.since_frame(t.line_start_t);
        }
        self.s.emit(
            ev::CLOCK_REPORT,
            json!({"cmd_id": t.extra.get("cmd_id"), "obs": c["observation"], "net": c["transport"], "inf": c["inference"],
                   "line": c["line"], "disp": c["dispatch"], "app": c["app_response"], "fb": c["feedback"]}),
        );
    }

    /// The model is asked again, or the run is over: the lines whose effect
    /// was seen since have all their clocks.
    fn clocks_go_on(&mut self, request_t: Option<f64>) {
        for i in 0..self.timings.len() {
            let t = &mut self.timings[i];
            if t.app_response_t.is_some() && t.feedback_t.is_none() {
                t.feedback_t = request_t;
                self.report(i);
            }
        }
    }

    fn gate_and_run(&mut self, cmd: &Command, cmd_id: &str, frame: &Frame, plan: Plan) -> Result<Outcome, Cancelled> {
        (self.line_posted, self.line_ack_s) = (false, 0.0);
        let s = self.s.clone();
        self.turn_verbs.insert(cmd.verb.clone());
        self.denial = None;
        if is(&cmd.verb, MUTATING) && self.repeats(cmd)? {
            s.emit(
                ev::SAFETY_FINISHED,
                json!({"cmd_id": cmd_id, "outcome": "block", "reason": "repeated action"}),
            );
            // Named as it may be shown: a line that enters keys, masked.
            let blocked = self.shown(cmd);
            self.repeat_blocked.push(blocked);
            self.confirmed.push(format!(
                "{} (skipped: the same action already ran in the last two turns)",
                self.shown(cmd)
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
        let context = self.gate_context();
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
        // Before the gate counts this line's own hold or release.
        self.holding = !held.is_empty() || reported.as_ref().is_none_or(|r| !r.is_empty());
        let plan = self.placed(cmd, plan, live && confirmations)?;
        // Keys for the keyboard focus, in a mode that posts them: a client that can tell is asked
        // first whether the focus is a password field (`focus.kind`). A password field, or a
        // focus it could not check, is asked about with its own reason, before any risk call.
        let entering = enters_keys(cmd);
        let kind = {
            let mode = s.lock().mode.clone();
            let keys_to_focus = crate::gate::types_into_focus(&crate::gate::rule_command(cmd));
            if keys_to_focus && !plan.secure_focus && (mode == "background" || mode == "drive") {
                s.focus_kind(self.cancel())?
            } else {
                None
            }
        };
        match kind {
            Some(FocusKind::Password) => self.mark_secure(cmd),
            Some(FocusKind::Unknown) => self.mark_unsure(cmd),
            _ => {}
        }
        let shown_line = entering.then(|| self.raw_of(cmd));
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
            gate.secure_focus = plan.secure_focus || kind == Some(FocusKind::Password);
            gate.unchecked_focus = kind == Some(FocusKind::Unknown);
            gate.shown_line = shown_line.clone();
            let assessed = gate.assess(cmd, &plan.held, &under, &plan.targets, &context, &[image(frame)]);
            gate.ordered_verdict(cmd, assessed, &line)
        };
        // The user said yes to keys into a password field: the client may post them.
        let mut secure_ok = false;
        // The pill the user said yes to was "could not check" (not "a password field").
        let mut pill_unchecked = false;
        // Nobody is asked, because of the focus the client told: it checks that when it posts.
        let expect = plan.told.clone().filter(|_| live && confirmations && verdict.action == Action::Allow);
        if secure_reason(&verdict.reason) {
            // From here on the line is told masked, to the user at the pill and everywhere else.
            self.mark_for(cmd, &verdict.reason);
        }
        let outcome = match verdict.action {
            Action::Deny => "block",
            a => a.as_str(),
        };
        let mut finished = json!({"cmd_id": cmd_id, "outcome": outcome, "reason": self.outside(cmd, &verdict.reason)});
        if let Some(r) = verdict.risk {
            finished["risk"] = json!(r);
        }
        s.emit(ev::SAFETY_FINISHED, finished);
        if verdict.action == Action::Confirm && live {
            let ok = self.ask(cmd, cmd_id, &verdict)?;
            secure_ok = ok && secure_reason(&verdict.reason);
            pill_unchecked = secure_ok && verdict.reason.starts_with(CONFIRM_SECURE_UNCHECKED);
            verdict = if ok {
                Verdict { action: Action::Allow, reason: format!("{} (confirmed by user)", verdict.reason), ..verdict }
            } else {
                Verdict { action: Action::Deny, reason: format!("{} (not confirmed)", verdict.reason), ..verdict }
            };
        }
        if verdict.action == Action::Deny {
            self.release_draw(cmd);
            let reason = self.outside(cmd, &verdict.reason);
            self.denial = Some(reason.clone());
            self.confirmed.push(format!("{} (denied: {reason})", self.shown(cmd)));
            return Ok(Outcome {
                verdict: Some(Action::Deny),
                error: None,
                skipped: false,
                soft: false,
            });
        }
        // What counts as held before and after this line is counted.
        let held_was = {
            let mut st = s.lock();
            let before = st.gate_held.clone();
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
            (before, st.gate_held.clone())
        };
        if self.stopping() {
            return Ok(self.skipped(cmd, verdict.action, &held_was));
        }
        let changes0 = s.lock().ring.changes;
        // The line the client was last sent: this one, or the rest of it after a partial refusal.
        let mut sent = cmd.clone();
        self.expect = expect;
        let (mut error, mut client_t) = self.execute(cmd, cmd_id, frame, verdict.fast, secure_ok)?;
        // (Not with a key or button held: the client let go of it, and the line would be another.)
        if self.from_client
            && !self.holding
            && self.last_typed.unwrap_or(0) == 0
            && error.as_deref().is_some_and(|e| e.starts_with(FOCUS_CHANGED))
        {
            // Something else has the focus by now, or may have: asked as for any unknown one.
            verdict = Verdict::new(Action::Confirm, UNKNOWN_FOCUS);
            s.emit(ev::SAFETY_FINISHED, json!({"cmd_id": cmd_id, "outcome": "confirm", "reason": UNKNOWN_FOCUS}));
            if !self.ask(cmd, cmd_id, &verdict)? {
                verdict = Verdict::new(Action::Deny, format!("{UNKNOWN_FOCUS} (not confirmed)"));
                (error, client_t) = (Some(format!("denied: {}", verdict.reason)), None);
                self.from_client = false;
            } else if self.stopping() {
                return Ok(self.skipped(cmd, Action::Allow, &held_was));
            } else {
                verdict = Verdict::new(Action::Allow, format!("{UNKNOWN_FOCUS} (confirmed by user)"));
                (error, client_t) = self.execute(cmd, cmd_id, frame, false, false)?;
            }
        }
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
                gate.secure_focus = plan.secure_focus || kind == Some(FocusKind::Password);
                gate.unchecked_focus = kind == Some(FocusKind::Unknown);
                gate.shown_line = shown_line.clone();
                let assessed = gate.assess(cmd, &plan.held, &under, &plan.targets, &context, &[image(frame)]);
                gate.ordered_verdict(cmd, assessed, &line)
            };
            verdict = again;
            if secure_reason(&verdict.reason) {
                self.mark_for(cmd, &verdict.reason);
            }
            if verdict.action == Action::Confirm && live {
                let ok = self.ask(cmd, cmd_id, &verdict)?;
                secure_ok = ok && secure_reason(&verdict.reason);
                pill_unchecked = secure_ok && verdict.reason.starts_with(CONFIRM_SECURE_UNCHECKED);
                verdict = if ok {
                    Verdict { action: Action::Allow, reason: format!("{} (confirmed by user)", verdict.reason), ..verdict }
                } else {
                    Verdict { action: Action::Deny, reason: format!("{} (not confirmed)", verdict.reason), ..verdict }
                };
            }
            if verdict.action == Action::Deny {
                (error, client_t) = (Some(format!("denied: {}", self.outside(cmd, &verdict.reason))), None);
                self.from_client = false;
            } else if self.stopping() {
                return Ok(self.skipped(cmd, verdict.action, &held_was));
            } else {
                (error, client_t) = self.execute(cmd, cmd_id, frame, false, secure_ok)?;
            }
        }
        let refused = error.clone().filter(|e| !secure_ok && self.from_client && secure_refusal(e));
        if let Some(e) = refused {
            if e.starts_with(SECURE_FIELD_ELEMENT) {
                // An element that is a password field is never typed into by its number, and
                // never confirmed: the planner is told to click it and type (see `dispatch`).
                self.mark_secure(cmd);
            } else {
                // The client saw its keys would reach a password field (or could not check the
                // focus) and posted nothing from there on. Entering a credential asks the user,
                // whatever the gate said and with confirmations off too; waiting out the pill
                // is no. One question for the line: yes sends what was not typed yet, marked as
                // confirmed for it.
                let unchecked = e.starts_with(SECURE_FIELD_UNCHECKED);
                let reason = if unchecked { CONFIRM_SECURE_UNCHECKED } else { SECURE_ENTRY };
                self.mark_for(cmd, reason);
                let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
                let typed = self.last_typed.unwrap_or(0);
                let rest: String = text.chars().skip(typed).collect();
                if !unchecked {
                    self.learn_secret(&rest);
                }
                let resend = if typed == 0 {
                    Some(cmd.clone())
                } else if cmd.verb == "type" && typed < text.chars().count() {
                    let line = format!("type {}", skynet_lines::commands::quote(&rest));
                    match parse_line(&line, Some(frame.width as i64), Some(frame.height as i64), cmd.index, None, cfg!(windows)) {
                        Some(Parsed::Command(c)) if c.args.get("text").and_then(Value::as_str) == Some(rest.as_str()) => Some(c),
                        _ => None,
                    }
                } else {
                    None // past the end of the line, or nothing left: the failure stands
                };
                if let Some(rest_line) = resend {
                    self.mark_for(&rest_line, reason);
                    verdict = Verdict::new(Action::Confirm, reason);
                    s.emit(ev::SAFETY_FINISHED, json!({"cmd_id": cmd_id, "outcome": "confirm", "reason": reason}));
                    let ok = live && self.ask(&rest_line, cmd_id, &verdict)?;
                    if !ok {
                        verdict = Verdict::new(Action::Deny, format!("{reason} (not confirmed)"));
                        (error, client_t) = (Some(format!("denied: {}", verdict.reason)), None);
                        self.from_client = false;
                    } else if self.stopping() {
                        return Ok(self.skipped(cmd, Action::Allow, &held_was));
                    } else {
                        verdict = Verdict::new(Action::Allow, format!("{reason} (confirmed by user)"));
                        secure_ok = true;
                        pill_unchecked = unchecked;
                        (error, client_t) = self.execute(&rest_line, cmd_id, frame, false, true)?;
                        sent = rest_line;
                    }
                }
            }
        }
        if secure_ok
            && self.from_client
            && error.as_deref().is_some_and(|e| e.starts_with(NOT_SECURE_FIELD))
            && self.last_typed.unwrap_or(0) == 0
            && pill_unchecked
        {
            // Said yes to "could not check", and the client now finds the focus is no password
            // field: nothing was typed. The line is no password entry, and nobody saw its text
            // or checked its risk: it goes through the gate once more as an ordinary line (the
            // risk check, and a pill that shows it if that asks), and is typed only if that
            // lets it. Once only: sent unflagged, the client never answers this again.
            self.unmark_unsure(cmd);
            self.unmark_unsure(&sent);
            // (The focus the client told is from before all this: unknown by now.)
            let mut plan = plan.clone();
            if plan.told.take().is_some() {
                plan.targets.clear();
            }
            plan.presses = false;
            let mut again = self.assess_plain(&sent, &plan, &under, &context, frame, &held, &line);
            let outcome = match again.action {
                Action::Deny => "block",
                a => a.as_str(),
            };
            let mut finished = json!({"cmd_id": cmd_id, "outcome": outcome, "reason": self.outside(&sent, &again.reason)});
            if let Some(r) = again.risk {
                finished["risk"] = json!(r);
            }
            s.emit(ev::SAFETY_FINISHED, finished);
            if again.action == Action::Confirm && live {
                let ok = self.ask(&sent, cmd_id, &again)?;
                again = if ok {
                    Verdict { action: Action::Allow, reason: format!("{} (confirmed by user)", again.reason), ..again }
                } else {
                    Verdict { action: Action::Deny, reason: format!("{} (not confirmed)", again.reason), ..again }
                };
            }
            verdict = again;
            if verdict.action != Action::Allow {
                self.release_draw(cmd);
                let reason = self.outside(&sent, &verdict.reason);
                self.denial = Some(reason.clone());
                self.confirmed.push(format!("{} (denied: {reason})", self.shown(cmd)));
                return Ok(Outcome {
                    verdict: Some(Action::Deny),
                    error: None,
                    skipped: false,
                    soft: false,
                });
            }
            if self.stopping() {
                return Ok(self.skipped(cmd, Action::Allow, &held_was));
            }

            (error, client_t) = self.execute(&sent, cmd_id, frame, false, false)?;
            if self.from_client && error.as_deref().is_some_and(password_refusal) {
                // The focus moved to a password field meanwhile: a password entry after all.
                self.mark_secure(&sent);
                self.mark_secure(cmd);
            } else if self.from_client && error.as_deref().is_some_and(|e| e.starts_with(SECURE_FIELD_UNCHECKED)) {
                self.mark_unsure(&sent);
                self.mark_unsure(cmd);
            }
        } else if pill_unchecked && secure_ok && error.is_none() && !self.dry_run {
            // Said yes to "could not check" and it was typed: the field may be a password
            // field. Its text is masked for the rest of this task (the person's words that
            // named it, notes, what the model says), never told to anything outside it.
            let text = sent.args.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
            self.learn_secret(&text);
            if let Some((id, title)) = self.title_task.clone() {
                let shown = self.scrub(&title);
                if shown != title {
                    self.s.retitle_task(id, &shown);
                }
            }
        }
        if entering && self.from_client {
            // What a client says about keys it refused may repeat them: only its fixed words are kept.
            error = error.map(|e| safe_key_error(&e));
        }
        if error.as_deref() == Some(STOPPED_BEFORE_SEND) {
            return Ok(self.skipped(cmd, verdict.action, &held_was));
        }
        // (A line that was refused here never reached the client, and moved nothing.)
        if moves_focus(cmd) && s.lock().sent_cmd_id.as_deref() == Some(cmd_id) {
            let mut st = s.lock();
            st.focus_moved_t = s.now();
            st.focus_moved_serial = st.serial;
        }
        if is(&cmd.verb, MUTATING) {
            // A line that posted nothing, and `copy`, change nothing on screen.
            let shows = cmd.verb != "copy";
            if shows && self.line_posted {
                (self.last_dispatch_t, self.settled_t) = (Some(s.now()), None);
                self.last_dispatch_client_t = client_t;
                self.turn_posted = true;
                self.turn_opens |= may_open(cmd);
            }
            if shows && error.is_none() {
                self.last_mutating = Some(cmd.clone());
                self.changes_at_mutation = changes0;
            }
            self.turn_mutated |= error.is_none();
        } else if cmd.verb == "release" && self.line_posted {
            // A drag ends here: what it did is waited for like any action.
            (self.last_dispatch_t, self.settled_t) = (Some(s.now()), None);
            self.last_dispatch_client_t = client_t;
            (self.turn_posted, self.turn_opens) = (true, true);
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
        let line = if error.is_none() { self.shown_ran(cmd) } else { self.shown(cmd) };
        self.confirmed.push(self.scrub(&format!("{line} ({status})")));
        if cmd.verb == "note" && error.is_none() {
            // A note is kept with the task: never with text typed into a password field.
            let note = self.scrub(&text);
            s.lock().tasks.note(&note, note_task);
        }
        if let Some(e) = &error {
            self.release_draw(cmd); // not on screen: its kept slot is free
            self.feedback.push(self.scrub(&format!("{} failed: {e}", self.shown(cmd))));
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

    /// The gate's verdict on `cmd` once the client found the focus is an
    /// ordinary field: no password mark, so the rules, the risk check and
    /// (if it asks) a pill that shows the line, as for any line; never the
    /// fast path.
    /// `held` and `line`: the keys held and the typed line as they were
    /// before the line first ran, so it is judged as on its first pass (the
    /// whole typed line on a Return, the keys it holds not yet counted).
    #[allow(clippy::too_many_arguments)]
    fn assess_plain(
        &mut self,
        cmd: &Command,
        plan: &Plan,
        under: &str,
        context: &str,
        frame: &Frame,
        held: &BTreeSet<String>,
        line: &crate::gate::TypedLine,
    ) -> Verdict {
        let s = self.s.clone();
        let (platform, live, confirmations, reported) = {
            let st = s.lock();
            let reported: Option<Vec<String>> = match st.client_state.get("held") {
                None => Some(vec![]),
                Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
                    Some(a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                }
                Some(_) => None,
            };
            (st.resolved_platform(), st.mode != "dry-run", st.confirmations, reported)
        };
        let shown_line = enters_keys(cmd).then(|| self.raw_of(cmd));
        let mut gate = Gate::new(
            &platform,
            live,
            &s.cfg.risk_check,
            confirmations,
            s.cfg.risk_threshold,
            held,
            reported.as_deref(),
            self.decider.as_mut(),
        );
        gate.timeout = Duration::from_secs_f64(s.cfg.risk_timeout_s);
        gate.allow_fast = false;
        gate.shown_line = shown_line;
        let assessed = gate.assess(cmd, &plan.held, under, &plan.targets, context, &[image(frame)]);
        gate.ordered_verdict(cmd, assessed, line)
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
        // A line that enters a password field is asked about masked: the text is the user's secret
        // (the app's pill is built from this summary, so it shows dots too). So is `type #N`: its
        // element may be a password field by now, which only the client tells when it acts.
        let line = match self.secure_lines.get(&cmd.raw) {
            _ if cmd.verb == "el_type" => crate::redact::masked_entry(cmd),
            Some(masked) if masked != cmd.as_written() => masked.clone(),
            _ => crate::gate::question_line(cmd), // nothing of it is text
        };
        let what = if !target.is_empty() {
            format!("{line} ({target})")
        } else if let Some(el) = command_element(cmd) {
            format!("{line} ({})", element_describe(el))
        } else {
            line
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
    /// `secure_ok`: the user confirmed this line as keys into a password
    /// field; without it the client refuses to type into one.
    fn execute(
        &mut self,
        cmd: &Command,
        cmd_id: &str,
        frame: &Frame,
        ax_only: bool,
        secure_ok: bool,
    ) -> Result<(Option<String>, Option<f64>), Cancelled> {
        self.from_client = false;
        self.last_typed = None;
        let expect = self.expect.take();
        let s = self.s.clone();
        let mode = s.lock().mode.clone();
        // The one place a line goes to the client: the Demo model's never
        // do outside dry-run, whatever started the task or the client says.
        if self.demo && !self.replaying && mode != "dry-run" {
            return Ok((Some(crate::session::DEMO_ONLY.into()), None));
        }
        if self.scripted && !s.lock().scripted_ok(&mode) {
            return Ok((Some("dry_run_only".into()), None));
        }
        if mode == "guide" && !is(&cmd.verb, GUIDE_VERBS) {
            return Ok((Some("guide_mode: Guide never acts".into()), None));
        }
        if cmd.verb == "say" {
            let said = match cmd.args.get("text") {
                Some(Value::String(t)) => json!(self.scrub(t)),
                other => other.cloned().unwrap_or_default(),
            };
            s.emit(ev::SAY, json!({"text": said}));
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
        // Text for a password field goes to the client as typed only once the user said yes to it
        // (`secure_ok`, never in a dry-run): a dry-run plan the client shows and keeps holds dots.
        let line = if mode == "dry-run" { self.raw_of(cmd) } else { cmd.raw.clone() };
        let mut item = json!({"cmd_id": cmd_id, "line": line, "seq": frame.seq, "frame_seq": frame.seq, "mode": mode});
        if let Some(p) = target(cmd, frame) {
            item["target"] = p;
        }
        if secure_ok {
            item["secure_ok"] = json!(true);
        }
        if let Some(id) = expect {
            item["expect_focus"] = json!(id);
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
        let down = self.client_holds();
        s.lock().sent_cmd_id = Some(cmd_id.to_string());
        let (posted_before, sent_t) = (std::mem::replace(&mut self.line_posted, true), s.now());
        let reply = s.request(
            cmd_id,
            ev::COMMANDS,
            json!({"cmds": [item]}),
            Duration::from_secs(30),
            self.cancel(),
        )?;
        self.line_ack_s += s.now() - sent_t;
        // A client lets go of what it holds when a line fails, and says so before the result:
        // what it reported down before this line and no more is not held.
        if cmd.verb != "hold" && let (Some(before), Some(now)) = (down, self.client_holds()) {
            s.lock().gate_held.retain(|k| !before.contains(k) || now.contains(k));
        }
        let reply = match reply {
            Some(r) if r.get("ok") == Some(&Value::Bool(true)) => r,
            other => {
                let said = other.as_ref().and_then(|r| r.get("error")).and_then(Value::as_str);
                // How many characters of the line's text the client sent before it refused.
                self.from_client = said.is_some();
                self.last_typed = other
                    .as_ref()
                    .and_then(|r| r.get("observed"))
                    .and_then(|o| o.get("typed"))
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                let error = said.unwrap_or("no acknowledgement").to_string();
                if !self.holding && posted_nothing(&error, &mode) && self.last_typed.unwrap_or(0) == 0 {
                    self.line_posted = posted_before; // refused before anything was posted
                }
                return Ok((Some(error), None));
            }
        };
        if cmd.verb == "copy" && mode != "dry-run" && !self.clipboard_said {
            // The picture replaced whatever the user had copied: say so, once per task.
            self.clipboard_said = true;
            s.emit(ev::SAY, json!({"text": CLIPBOARD_NOTICE}));
        }
        if cmd.verb == "scroll" {
            s.lock().last_scroll = Some((s.now(), cmd.int("dx"), cmd.int("dy")));
            self.feedback.extend(scroll_left(&cmd.raw, &reply["observed"]));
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

    /// A pixel line planned on a frame over 1.5 s old whose target has changed
    /// since (`dispatch.stale`): the pixels round its points are compared, so
    /// a clock or a video elsewhere refuses nothing. Pictures that cannot be
    /// compared count as changed.
    fn stale(&self, cmd: &Command, frame: &Frame) -> bool {
        if command_element(cmd).is_some() || cmd.verb == "inspect" {
            return false;
        }
        let Some(point) = target(cmd, frame) else { return false };
        let Some(latest) = self.s.lock().ring.newest().cloned() else { return false };
        if latest.seq == frame.seq || self.s.now() - frame.t <= 1.5 {
            return false;
        }
        let at = |v: &Value| v.as_i64().unwrap_or(0);
        let (x, y) = (at(&point["x"]), at(&point["y"]));
        let (u, v) = (cmd.args.get("x2").map_or(x, at), cmd.args.get("y2").map_or(y, at));
        changed_there(frame, &latest, (x, y), (u, v))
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
        // What only says that the screen is at rest has the elements of the frame before it.
        let seq = self.s.lock().ring.elements_seq(frame.seq);
        self.s.element_table(&Frame { seq, ..frame.clone() }, self.cancel())
    }

    /// Start this turn's needs_replan watch (live modes, not Guide).
    fn start_replan_watch(&self, frame: &Frame, every: Duration) -> Option<ReplanWatch> {
        self.watch_with(frame, every, crate::decider::get_decider(&self.s.cfg.decider, &self.s.cfg).ok()?)
    }

    fn watch_with(&self, frame: &Frame, every: Duration, decider: Box<dyn Decider>) -> Option<ReplanWatch> {
        let shared = self.replan.clone()?;
        let over = Arc::new(AtomicBool::new(false));
        let (turn, ended) = std::sync::mpsc::channel();
        let job = ReplanJob {
            s: self.s.clone(),
            cancel: self.cancel.clone(),
            over: over.clone(),
            shared,
            task: self.task.clone(),
            request_t: self.s.now(),
            base: frame.clone(),
            planned: self.table.clone(),
            decider,
            every,
            ended,
        };
        let thread = std::thread::Builder::new()
            .name("skynet-replan".into())
            .spawn(move || {
                // The end of the turn ends its question; so does a stop, which ends the turn.
                let _scope = crate::cancel::scope(job.over.clone());
                job.run()
            })
            .ok()?;
        Some(ReplanWatch { over, turn: Some(turn), thread: Some(thread) })
    }

    /// One planner turn: (#commands, stopped early).
    fn turn(&mut self, turn: u32) -> Result<(u32, bool), TurnError> {
        let frames = self.turn_frames();
        let frame = frames.last().cloned().ok_or(TurnError::Model("no frame".into()))?;
        self.table = self.element_table(&frame)?;
        self.client_stale = false;
        self.focus = None; // the app may have moved it while the model thought
        self.focus_secure = false;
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
        (self.planned_with.0, self.planned_with.1) = (self.feedback.clone(), self.extra_images.clone());
        let limit = self.provider.as_ref().and_then(|p| p.max_images());
        let (shots, kept) = images_that_fit(limit, frames.len(), self.extra_images.len());
        let frames = &frames[frames.len() - shots..];
        if !self.extra_images.is_empty() {
            // The number of full screenshots is only known on this turn.
            let mut told = vec![format!("Use image {shots} for screen coordinates.")];
            if kept > 0 {
                told.push("Zooms from the previous turn use pixel bounds (left, top, right, bottom).".into());
            }
            let (zooms, left_out) = self.extra_images.split_at(kept);
            told.extend(zooms.iter().enumerate().map(|(i, (_, label))| format!("Image {} shows {label}.", i + shots + 1)));
            if let Some(limit) = limit.filter(|_| !left_out.is_empty()) {
                let labels: Vec<&str> = left_out.iter().map(|(_, label)| label.as_str()).collect();
                told.push(format!("Left out, since this model takes at most {limit} images: {}.", labels.join(", ")));
            }
            self.feedback.push(told.join(" "));
        }
        self.moved(); // a change that came after the last turn's check: no warning
        self.planned_with.2 = self.repeat_warning.take();
        self.feedback.extend(self.planned_with.2.clone());
        let mut req = self.prompt(frames, turn);
        req.images.extend(std::mem::take(&mut self.extra_images).into_iter().take(kept).map(|(img, _)| img));
        self.feedback.clear();
        (self.turn_no, self.turn_index, self.turn_frame_t, self.request_t) = (turn, 0, frame.t, self.s.now());
        (self.headers_t, self.line_marks) = (None, (None, None));
        self.clocks_go_on(Some(self.request_t));
        let mut record = json!({"turn": turn, "frame_seq": frame.seq, "frame_t": frame.t, "request_t": self.request_t,
                   "elements": self.table.as_ref().map_or(0, |t| t.elements.len())});
        for (wait, ms) in std::mem::take(&mut self.waited) {
            record[wait] = ms;
        }
        self.s.log("turn", record);
        let elements = self.table.as_ref().map(|t| Elements {
            table: Value::String(t.table.clone()),
            items: t.elements.iter().map(|(n, el)| (*n, Value::Object(el.clone()))).collect(),
        });
        let mut parser =
            LineParser::new(Some(frame.width as i64), Some(frame.height as i64), &self.space, elements, cfg!(windows))
                .map_err(|e| TurnError::Model(e.into()))?;
        let watch = self.start_replan_watch(&frame, REPLAN_EVERY);
        let mut provider = self.provider.take().ok_or(TurnError::Model("no planner".into()))?;
        let mut n = 0;
        let mut stopped = false;
        let mut done_queued = false;
        let mut text_parts = String::new();
        let mut first_chunk_t: Option<f64> = None;
        let mut guard_counts = (0, 0, 0);
        // The time spent on its lines and on the early step_done question, not on the model.
        let mut elsewhere = 0.0;
        let mut prose: Vec<String> = vec![];
        let result = (|| -> Result<(), TurnError> {
            let stream = provider.stream(&req).map_err(|e| {
                self.s.log("provider_error", json!({"error": crate::redact::error_text(&e.text, 500)}));
                TurnError::Model(e)
            })?;
            self.headers_t = Some(self.s.now());
            // Each part of the reply once, in order (`stream_guard.py`).
            let mut guard = crate::stream_guard::StreamGuard::new();
            let mut line_start: Option<f64> = None;
            let mut cut = None;
            for chunk in stream {
                self.check()?;
                if self.stopping() {
                    (self.turn_dropped, stopped) = (true, true);
                    break;
                }
                let chunk = match chunk {
                    Ok(chunk) => guard.feed(&chunk),
                    // Lines of it ran already: the reply was cut off after them.
                    Err(e) if e.dropped && n > 0 => {
                        self.s.log("provider_error", json!({"error": crate::redact::error_text(&e.text, 500)}));
                        cut = Some(Cut::Closed);
                        break;
                    }
                    Err(e) => return Err(TurnError::Model(e)),
                };
                if guard.diverged.is_some() {
                    self.feedback.push(
                        "Your reply started over with different lines after some had already run. Look at the new screenshot and plan from there."
                            .into(),
                    );
                    self.turn_dropped = true;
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
                let lines = parser.feed(&chunk);
                let asked_t = self.s.now();
                if !lines.is_empty() && self.early_done_says_so()? {
                    stopped = true;
                    break;
                }
                if !lines.is_empty() {
                    self.retry_over();
                }
                for p in lines {
                    self.line_marks = (Some(start), Some(now));
                    self.handle(p, &frame, &mut n, &mut done_queued)?;
                }
                elsewhere += self.s.now() - asked_t;
                // What follows the last line break started with this chunk.
                line_start = if chunk.ends_with('\n') { None } else { Some(now) };
            }
            if !stopped && guard.missing() > 0 {
                // A gap that was never filled: the lines after it never run.
                self.feedback.push("Part of your reply was lost in transit; the lines after it did not run.".into());
                self.turn_dropped = true;
                stopped = true;
            }
            cut = cut.or_else(|| provider.cut());
            if !stopped
                && !done_queued
                && let Some(why) = cut
            {
                if why == Cut::Closed && n == 0 {
                    return Err(TurnError::Model(CallError::ended("the model's reply ended before it was complete")));
                }
                // The line it broke off in may be half written (`click 640 35`
                // of `click 640 352`): it never runs.
                self.turn_cut = cut;
                (self.turn_dropped, self.refused_turn) = (true, true);
                self.feedback.push(cut_note(why).into());
            } else if !stopped {
                let now = self.s.now();
                let lines = if self.early_done_says_so()? { vec![] } else { parser.flush() };
                for p in lines {
                    self.line_marks = (line_start.or(Some(now)), Some(now));
                    self.handle(p, &frame, &mut n, &mut done_queued)?;
                }
                elsewhere += self.s.now() - now;
            }
            if !stopped && self.turn_cut.is_none() {
                // The same lines without `done`: the model wants them once more.
                self.run_held(&frame, &mut n, &mut done_queued)?;
            } else if !self.held_back.is_empty() {
                // Nobody knows whether `done` was to follow.
                let held: Vec<String> = self.held_back.iter().filter(|(c, _)| acts(c)).map(|(c, _)| self.shown(c)).collect();
                self.held_back.clear();
                self.feedback.push(not_run_again(&held));
                self.not_run = held;
            }
            Ok(())
        })();
        let model_ms = ms(self.s.now() - self.request_t - elsewhere);
        prose.extend(parser.prose.iter().rev().take(5).rev().cloned());
        let ttft = first_chunk_t.map(|t| (t - self.request_t) * 1000.0);
        // The model's reply is kept as it said it, except text it typed into a password field.
        // Every line in it that enters keys is kept masked, in every mode: it may be a password.
        let prose: Vec<String> = prose.iter().map(|p| self.masked_model_text(p)).collect();
        // Only the run log reads it.
        let served = if self.s.telemetry.is_some() { provider.served() } else { Default::default() };
        let mut record = json!({"turn": turn, "commands": n, "text": self.masked_model_text(&text_parts), "prose": prose, "ttft_ms": ttft, "model_ms": model_ms,
               "input_tokens": served.input_tokens, "output_tokens": served.output_tokens,
               "repeated_chunks": guard_counts.0, "reordered_chunks": guard_counts.1, "restarts": guard_counts.2});
        // Only where the model's server said so.
        if let Some(cached) = served.cached_tokens {
            record["cached_tokens"] = json!(cached);
        }
        if let Some(by) = served.by {
            record["served_by"] = json!(by);
        }
        self.s.log("turn_done", record);
        let said = self.masked_model_text(&text_parts);
        self.talked = clip(&said.split_whitespace().collect::<Vec<_>>().join(" "), TALKED_CHARS);
        self.provider = Some(provider);
        if let Some(w) = watch {
            w.end();
        }
        self.check()?; // a stop is no model error
        result?;
        // Cut short, or stopped by a rejected line: the feedback says why nothing ran.
        let cut = stopped || self.stopping() || self.turn_halted;
        if n == 0 && !cut && self.turn_cut.is_none() {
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
                if let Some(verb) = lost_verb(&r.raw) {
                    // These lose no action, and a whole question stays one before any of them.
                    self.turn_dropped |= !matches!(verb.as_str(), "note" | "task" | "wait_for") && !self.turn_question;
                    if !self.guide && !harmless(&verb) {
                        // The lines after it were written for a screen it was to change
                        // (`click #99`, then `type "x"`): they do not run (Guide never acts).
                        // Nor is the task done yet, whatever ran before it.
                        self.run_held(frame, n, done_queued)?;
                        (self.turn_halted, self.refused_turn) = (true, true);
                    }
                }
                Ok(())
            }
            Parsed::Command(cmd) if self.turn_halted && !self.lets_go(&cmd) => {
                self.turn_dropped |= !matches!(cmd.verb.as_str(), "say" | "note" | "task");
                if !self.feedback.iter().any(|f| f == REST_NOT_RUN) {
                    self.feedback.push(REST_NOT_RUN.into());
                }
                Ok(())
            }
            Parsed::Command(cmd) => {
                if self.differs || self.unseen_acts.is_empty() {
                    return self.run_line(cmd, frame, n, done_queued);
                }
                // The last `done` was not taken: were its action lines written again?
                let same = self.held_back.iter().filter(|(c, _)| acts(c)).count();
                if cmd.verb == "done" && same == self.unseen_acts.len() {
                    // Exactly those, and `done`: a second click or a text typed twice is not wanted.
                    let marks = self.line_marks;
                    for (held, clocks) in std::mem::take(&mut self.held_back) {
                        if acts(&held) {
                            let shown = self.shown(&held);
                            self.confirmed.push(format!("{shown} (skipped: it already ran, and done was written with it again)"));
                            self.not_run.push(shown);
                        } else if held.verb != "wait" {
                            self.line_marks = clocks;
                            self.run_line(held, frame, n, done_queued)?;
                        }
                    }
                    self.line_marks = marks;
                    return self.run_line(cmd, frame, n, done_queued);
                }
                let again = acts(&cmd) && self.unseen_acts.get(same).is_some_and(|l| *l == act_key(&cmd));
                if again || (!acts(&cmd) && cmd.verb != "done" && !self.held_back.is_empty()) {
                    self.held_back.push((cmd, self.line_marks));
                    return Ok(());
                }
                if acts(&cmd) || cmd.verb == "done" {
                    self.run_held(frame, n, done_queued)?;
                }
                self.run_line(cmd, frame, n, done_queued)
            }
        }
    }

    /// The lines held back run after all: the reply goes on differently.
    fn run_held(&mut self, frame: &Frame, n: &mut u32, done_queued: &mut bool) -> Result<(), Cancelled> {
        self.differs = true;
        let marks = self.line_marks;
        for (cmd, clocks) in std::mem::take(&mut self.held_back) {
            self.line_marks = clocks;
            self.run_line(cmd, frame, n, done_queued)?;
        }
        self.line_marks = marks;
        Ok(())
    }

    fn run_line(&mut self, cmd: Command, frame: &Frame, n: &mut u32, done_queued: &mut bool) -> Result<(), Cancelled> {
        if !matches!(cmd.verb.as_str(), "note" | "task") {
            let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or_default();
            self.turn_question = cmd.verb == "say" && text.trim_end().ends_with(['?', '？', '؟']);
        }
        *n += 1;
        self.turn_commands = *n;
        if cmd.verb == "done" {
            *done_queued = true;
        }
        let act = acts(&cmd).then(|| act_key(&cmd));
        if act.is_some() && self.turn_acts.is_empty() {
            self.moving = self.s.lock().ring.moving(self.request_t, self.s.now());
        }
        let plan = self.plan(&cmd);
        self.dispatch(cmd, frame, plan)?;
        if let Some(line) = act {
            let ran = self.outcomes.last().is_some_and(|o| {
                matches!(o.verdict, Some(Action::Allow | Action::Confirm)) && o.error.is_none() && !o.skipped
            });
            self.turn_acts.push((line, ran));
        }
        Ok(())
    }

    /// A line that still runs after a rejected one (`_lets_go`): letting go of
    /// what is held, and the moves of a drag under way, so it ends where it
    /// was to.
    fn lets_go(&self, cmd: &Command) -> bool {
        let dragging = self.planned_held.contains("mouse");
        match cmd.verb.as_str() {
            "release" => dragging || cmd.args.get("key").and_then(Value::as_str) != Some("mouse"),
            "move" => dragging,
            _ => false,
        }
    }

    /// This turn said something and did nothing else (`_asked`). Never when a
    /// line it wrote did not run (rejected, refused, skipped, or cut off by a
    /// replan): then it was saying what it does, and the next turn has to do
    /// it. A question that came whole stays one when the screen changes under it,
    /// and when only lines that do not parse come after it.
    fn asked(&self) -> bool {
        if self.turn_dropped || self.interrupted || self.killswitch.is_some() {
            return false;
        }
        self.turn_verbs.contains("say")
            && self.turn_verbs.iter().all(|v| matches!(v.as_str(), "say" | "note" | "task"))
    }

    fn after_repeat(&mut self, moved: bool, result: &mut RunResult) -> Result<bool, Cancelled> {
        if self.turn_actions.is_empty() {
            return Ok(false);
        }
        if self.turn_actions == self.prev_actions && !moved {
            self.repeat_streak += 1;
        } else {
            self.repeat_streak = 0;
        }
        self.prev_actions = self.turn_actions.clone();
        if self.repeat_blocked.len() == self.turn_actions.len() && !moved && !self.moved_late()? {
            result.status = "stuck".into();
            let why = format!("skipped a third attempt at the same actions: {}", self.repeat_blocked.join("; "));
            result.error = why.chars().take(300).collect();
            return Ok(true);
        }
        if self.repeat_streak == 1 {
            self.repeat_warning = Some(format!(
                "You wrote exactly the same actions as last turn: {}. They did not finish the task. Do something \
                 different, or say what is blocking you. The same actions again will be skipped.",
                self.turn_shown.join("; ")
            ));
        }
        Ok(false)
    }

    /// At the end of a turn: whether the task repeats itself
    /// (`after_repeat`), or several turns in a row changed nothing on
    /// screen. A turn that only waits (a download, an install) counts apart,
    /// with far more room.
    fn goes_nowhere(&mut self, result: &mut RunResult) -> Result<bool, Cancelled> {
        let moved = self.moved();
        if self.after_repeat(moved, result)? {
            return Ok(true);
        }
        if moved {
            return Ok(false);
        }
        if self.turn_stale && self.turn_actions.is_empty() {
            return Ok(false); // nothing ran that could change it: `stale_streak` counts these
        }
        let only_waits = self.turn_actions.is_empty() && self.turn_verbs.contains("wait");
        let (streak, limit) = if only_waits {
            (&mut self.wait_streak, WAIT_TURNS)
        } else {
            (&mut self.still_streak, if self.dry_run { DRY_TURNS } else { STILL_TURNS })
        };
        *streak += 1;
        if *streak < limit || self.moved_late()? {
            return Ok(false); // a late change resets the count at the next `moved`
        }
        result.status = "stuck".into();
        result.summary = format!("the last {limit} steps changed nothing on screen");
        Ok(true)
    }

    /// After a turn: the model's replies were cut off several times in a
    /// row, whatever ran in them. A whole reply starts the count again; a turn
    /// that was `stopped` (a replan) does not say how its reply would have ended.
    fn always_cut(&mut self, stopped: bool, result: &mut RunResult) -> bool {
        match self.turn_cut {
            Some(why) => self.cuts.push(why),
            None if !stopped => self.cuts.clear(),
            None => {}
        }
        if self.cuts.len() < CUT_TURNS {
            return false;
        }
        result.status = "stuck".into();
        let why = self.cuts[0];
        result.summary = match why {
            _ if self.cuts.iter().any(|c| *c != why) => {
                format!("the model's last {CUT_TURNS} replies were cut off. Try again, or pick another model")
            }
            Cut::Length => format!(
                "the model reached its length limit {CUT_TURNS} times in a row. Try a simpler request, or pick another \
                 model"
            ),
            Cut::Closed => format!(
                "the connection to the model keeps breaking: its last {CUT_TURNS} replies were cut off. Check the \
                 network, or pick another model"
            ),
            Cut::Blocked => format!(
                "the model service's content filter stopped the reply {CUT_TURNS} times in a row. Try another request \
                 or model"
            ),
        };
        true
    }

    /// After a turn of `n` commands: the model has only talked, several
    /// times in a row. It may be saying why it cannot do the task, so the
    /// person is told its words. A turn cut short (`cut`) before its first
    /// line says nothing about that. Turns that a rejected line stopped before
    /// any ran are counted apart (`LOST_TURNS`), also when the screen keeps
    /// changing.
    fn only_talks(&mut self, n: u32, cut: bool, result: &mut RunResult) -> bool {
        if n > 0 {
            (self.talk_streak, self.lost_streak) = (0, 0);
        }
        if n == 0 && self.turn_halted {
            self.lost_streak += 1;
            if self.lost_streak >= LOST_TURNS {
                result.status = "stuck".into();
                result.summary =
                    format!("the model wrote commands that SkyNet cannot read {LOST_TURNS} times in a row. Pick another model");
                return true;
            }
        }
        if n > 0 || cut || self.turn_halted || self.turn_cut.is_some() || self.stopping() {
            return false;
        }
        self.talk_streak += 1;
        if self.talk_streak < TALK_TURNS {
            return false;
        }
        result.status = "stuck".into();
        result.summary = if self.talked.is_empty() {
            format!("the model gave no usable answer {TALK_TURNS} times. Try again, or pick another model")
        } else {
            format!("the model answered {TALK_TURNS} times without doing anything. It said: \"{}\"", self.talked)
        };
        true
    }

    /// Wait (bounded) for the screen to react to the last line. True when a
    /// click or a Return changed nothing on screen, or, in Background on
    /// Windows, typing did (it posts characters to whatever control has
    /// focus, and a control that does not take them says nothing).
    /// A frame with other bytes ends the wait even when the client calls it a
    /// heartbeat (the caret in a field just clicked), and then it is not said
    /// that nothing changed; it still counts as no screen change (`changes`).
    /// Only after a line that may have changed the app, and once for it: what
    /// followed (a refused line, a note) gives the screen nothing to answer.
    fn settle(&mut self) -> Result<bool, Cancelled> {
        let mut no_change = false;
        if !self.dry_run
            && let Some(t) = self.last_dispatch_t
            && self.settled_t != Some(t)
        {
            let began = self.s.now();
            let client_t = self.last_dispatch_client_t;
            let timeout = Duration::from_secs_f64(self.s.cfg.app_response_timeout_s);
            let deadline = Instant::now() + timeout;
            let reacted = |ring: &crate::frames::FrameRing| {
                ring.changed_after(t, client_t).is_some() || ring.differs_after(t, client_t)
            };
            let changed = loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if self.s.wait_until(self.cancel(), left, |st| reacted(&st.ring).then_some(()))?.is_none() {
                    break false;
                }
                // Whether it counts, and when it was captured, is in its
                // metadata, right behind the pixels: a frame from before the
                // line ends nothing.
                let word = Duration::from_secs_f64(crate::frames::META_WAIT_S);
                self.s.wait_until(self.cancel(), word, |st| (!st.ring.pending()).then_some(()))?;
                if reacted(&self.s.lock().ring) {
                    break true;
                }
            };
            let moved = self.s.lock().ring.changes > self.changes_at_mutation;
            if !changed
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
            self.settled_t = Some(t);
            let seen = self.s.lock().ring.changed_after(t, client_t).map(|f| f.t);
            if let (Some(seen), Some(line)) = (seen, self.watched.take().and_then(|i| self.timings.get_mut(i))) {
                // A client's frame can come before its acknowledgement.
                line.app_response_t = Some(line.dispatched_t.map_or(seen, |d| seen.max(d)));
            }
            self.waited.insert("settle_ms".into(), json!(ms(self.s.now() - began)));
        }
        Ok(no_change)
    }

    /// The decider's step_done probability on the newest frame, or None.
    /// Element names and values for a step_done question, from a table read
    /// for this picture or later (never waited for) (`_app_state`).
    fn app_state(&self, frame: &Frame) -> String {
        let st = self.s.lock();
        let state = st
            .elements
            .for_frame(frame.width as i64, frame.height as i64)
            .filter(|t| t.frame_seq >= st.ring.elements_seq(frame.seq) as i64)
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
        if !self.decider.judges_done() {
            return None;
        }
        let (text, frame) = self.step_done_ask(expected)?;
        let timeout = self.step_done_timeout();
        step_done_of(&mut *self.decider, &text, &frame, timeout)
    }

    fn step_done_ask(&self, expected: &str) -> Option<(String, Frame)> {
        let frame = self.s.lock().ring.newest().cloned()?;
        Some((format!("Task: {}\nExpected effect: {expected}{}", self.task, self.app_state(&frame)), frame))
    }

    fn step_done_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.s.cfg.risk_timeout_s.max(10.0))
    }

    /// Ask step_done about the whole task (`_early_done`) while the next turn
    /// is planned, not before it: with a decider over the network that is a
    /// second or more of every step. Nothing the model writes runs before the
    /// answer is in (`early_done_says_so`). Not asked when the opened app is
    /// not in front, nor a decider that cannot tell.
    fn start_early_done(&mut self) {
        if !self.decider.judges_done() || self.app_check().is_some() {
            return;
        }
        let Some((text, frame)) = self.step_done_ask("everything the task asks for is complete.") else { return };
        let timeout = self.step_done_timeout();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut decider = std::mem::replace(&mut self.decider, Box::new(crate::decider::LocalDecider));
        let cancel = self.cancel.clone();
        std::thread::spawn(move || {
            let _scope = crate::cancel::scope(cancel);
            let p = step_done_of(&mut *decider, &text, &frame, timeout);
            let _ = tx.send((decider, p));
        });
        self.early = Some(rx);
    }

    /// The model plans from the newest picture: let the app finish drawing
    /// first (`QUIET_LEAST`, `QUIET`). Ends at once when the early step_done
    /// answer ends the task, and, without that question, when the client says
    /// that the screen is at rest (after a line that may open something, only
    /// once more than a control changed).
    fn quiet(&mut self) -> Result<(), Cancelled> {
        let step = Duration::from_millis(20);
        let start = Instant::now();
        let (mut changes, mut since) = (self.s.lock().ring.changes, start);
        while self.early_done.is_none() && start.elapsed() < QUIET_MOST {
            let rests = if self.early.is_some() {
                since.elapsed() >= QUIET
            } else {
                let now = self.s.now();
                let st = self.s.lock();
                let (acted, client_t) = (self.last_dispatch_t.unwrap_or(now), self.last_dispatch_client_t);
                let least = if self.turn_opens { CONTROL_SHARE } else { 0.0 };
                // Beside a spinner: what the action did elsewhere, and not sooner after it than on a still screen.
                let beside = self.moving.as_ref().and_then(|m| st.ring.last_outside_t(m, acted, client_t));
                let last = beside.map(|t| t.max(acted)).or_else(|| st.ring.last_differing_t());
                st.ring.rest_after(acted, client_t, least) || last.is_none_or(|t| now - t >= QUIET_LEAST.as_secs_f64())
            };
            if rests {
                break;
            }
            if self.early.is_some() {
                self.early_done_within(step)?;
            } else {
                self.s.wait_until(self.cancel(), step, |_| None::<()>)?;
            }
            let now = self.s.lock().ring.changes;
            if now != changes {
                (changes, since) = (now, Instant::now());
            }
        }
        self.waited.insert("quiet_ms".into(), json!(ms(start.elapsed().as_secs_f64())));
        Ok(())
    }

    /// Take the answer of `start_early_done` if it comes within `wait`.
    fn early_done_within(&mut self, wait: Duration) -> Result<bool, Cancelled> {
        use std::sync::mpsc::RecvTimeoutError;
        self.check()?;
        let Some(rx) = &self.early else { return Ok(true) };
        match rx.recv_timeout(wait) {
            Ok((decider, p)) => {
                self.decider = decider;
                self.early_done = p.filter(|p| *p >= EARLY_DONE_THRESHOLD);
            }
            Err(RecvTimeoutError::Timeout) => return Ok(false),
            // It panicked, the decider with it: a new one.
            Err(RecvTimeoutError::Disconnected) => {
                if let Ok(d) = crate::decider::get_decider(&self.s.cfg.decider, &self.s.cfg) {
                    self.decider = d;
                }
            }
        }
        self.early = None;
        Ok(true)
    }

    /// Wait for the answer: whether the task is done already.
    fn early_done_says_so(&mut self) -> Result<bool, Cancelled> {
        while !self.early_done_within(Duration::from_millis(50))? {}
        Ok(self.early_done.is_some())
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

    /// The turn whose model call failed is planned again: what its prompt
    /// used up is due once more.
    fn plan_again(&mut self) {
        let (feedback, images, warning) = std::mem::take(&mut self.planned_with);
        self.feedback.splice(0..0, feedback);
        self.extra_images.splice(0..0, images);
        self.repeat_warning = warning;
    }

    /// The model answers again: the user no longer needs to know.
    fn retry_over(&mut self) {
        if std::mem::take(&mut self.retry_shown) {
            self.s.label_detail("");
        }
    }

    /// Before the model is called again after `e`: say so and wait. A stop
    /// ends the wait.
    fn wait_to_retry(&mut self, e: &CallError, wait: Duration, n: usize) -> Result<(), Cancelled> {
        self.s.log(
            "turn_retry",
            json!({"turn": self.turn_no, "error": crate::redact::error_text(&e.text, 500), "wait_s": wait.as_secs_f64()}),
        );
        let why = match e.status {
            Some(429) => "The model service is limiting requests",
            Some(_) => "The model service had an error",
            None => "The connection to the model failed",
        };
        self.retry_shown = true;
        self.s.label_detail(&format!("{why}. Trying again ({n} of {})", RETRY_WAITS.len()));
        self.s.wait_until(self.cancel(), wait, |_| None::<()>)?;
        Ok(())
    }

    /// Before the turn that follows a connection lost mid-reply: say so and
    /// wait, for it may be gone for a moment. A stop ends the wait.
    fn wait_to_go_on(&mut self) -> Result<(), Cancelled> {
        self.retry_shown = true;
        self.s.label_detail("The connection to the model was lost. Going on with the next step");
        self.s.wait_until(self.cancel(), RETRY_WAITS[0], |_| None::<()>)?;
        Ok(())
    }

    /// Run a task (`Brain._run`).
    pub fn run(&mut self, task: &str) -> Result<RunResult, Cancelled> {
        self.task = task.to_string();
        let start = self.s.now();
        if self.s.wait_first(self.cancel())?.is_none() {
            let mut r = RunResult::new("error");
            r.error = no_picture(&self.s.lock().resolved_platform(), false).into();
            return Ok(r);
        }
        let mut result = RunResult::new("max_turns");
        self.changes_checked = self.s.lock().ring.changes;
        self.unseen_acts.clear();
        let mut turn = 0;
        // This turn was already planned again after an unreadable reply (#1060).
        let mut reread = false;
        // How often this turn's model call was made again after a failure.
        let mut retries = 0;
        while turn < self.max_turns {
            if let Some(why) = &self.killswitch {
                result.status = "stopped".into();
                result.summary = why.clone();
                break;
            }
            if self.s.now() - start > self.max_seconds {
                result.status = "timeout".into();
                break;
            }
            if self.turn_cut == Some(Cut::Closed) {
                self.wait_to_go_on()?;
            }
            self.take_replan();
            // Only the brain itself interrupts a turn here (a refused line, a
            // replan), and the feedback has its reason: a person's stop ends the task.
            self.interrupted = false;
            turn += 1;
            let verified = |p: f64| format!("verified complete by step_done (p={p:.2}) without another planner turn");
            let ask = self.turn_mutated && !self.refused_turn;
            if (ask || self.turn_posted) && !self.dry_run {
                if ask {
                    self.start_early_done();
                }
                self.quiet()?;
                if let Some(p) = self.early_done.take() {
                    result.status = "done".into();
                    result.summary = verified(p);
                    turn -= 1;
                    break;
                }
            }
            (self.turn_mutated, self.turn_posted) = (false, false);
            (self.moving, self.turn_opens, self.differs) = (None, false, false);
            self.turn_acts.clear();
            self.held_back.clear();
            self.not_run.clear();
            self.inspected = false;
            self.showed = false;
            self.refused_turn = false;
            (self.turn_dropped, self.turn_halted, self.turn_question, self.turn_stale) = (false, false, false, false);
            self.turn_cut = None;
            self.turn_verbs.clear();
            self.turn_actions.clear();
            self.turn_shown.clear();
            self.repeat_blocked.clear();
            self.turn_commands = 0;
            let planned = self.turn(turn);
            if !matches!(planned, Err(TurnError::Cancelled)) {
                // A reply without a command, or a failed one, did not wait for it.
                self.early_done_says_so()?;
            }
            if let Some(p) = self.early_done.take() {
                // Nothing of what the model planned meanwhile ran.
                result.status = "done".into();
                result.summary = verified(p);
                turn -= 1;
                break;
            }
            let (n, cut) = match planned {
                Ok(planned) => planned,
                Err(TurnError::Cancelled) => return Err(Cancelled),
                Err(TurnError::Model(e)) => {
                    let unreadable = unreadable_reply(&e.text);
                    // Then planning it once more is safe: it can repeat no action.
                    let nothing_ran = self.turn_commands == 0 && self.killswitch.is_none();
                    if nothing_ran
                        && !unreadable
                        && let Some(wait) = retry_wait(&e, retries)
                        // Else the error says more than the time limit would.
                        && self.s.now() - start + wait.as_secs_f64() < self.max_seconds
                    {
                        retries += 1;
                        self.wait_to_retry(&e, wait, retries)?;
                        self.plan_again();
                        turn -= 1;
                        continue;
                    }
                    if unreadable && !reread && nothing_ran {
                        reread = true;
                        self.plan_again();
                        self.feedback.push(
                            "Your last reply could not be read by the model server. Answer in plain command lines \
                             only, one per line, with no XML or tool-call markup."
                                .into(),
                        );
                        turn -= 1;
                        continue;
                    }
                    result.status = "error".into();
                    result.error = gave_up(&e, retries);
                    if unreadable && reread {
                        let short: String = e.text.chars().take(200).collect();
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
            retries = 0;
            self.retry_over();
            if !self.turn_acts.is_empty() {
                self.unseen_acts.clear(); // something else was done since
            }
            result.commands += n;
            if let Some(why) = &self.killswitch {
                result.status = "stopped".into();
                result.summary = why.clone();
                break;
            }
            if self.always_cut(cut, &mut result) || self.only_talks(n, cut, &mut result) {
                break;
            }
            // The rest of an answer that was cut off is due in the next turn.
            let goes_on = self.turn_cut.is_some() && turn < self.max_turns;
            if self.guide && self.showed && !goes_on && (self.done_summary.is_some() || !self.inspected) {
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
            // An accepted `done` ends the task, so this counts the ones that were not.
            self.done_streak = if self.done_summary.is_some() { self.done_streak + 1 } else { 0 };
            let last_done = turn >= self.max_turns || self.done_streak >= DONE_TURNS;
            let no_more = if self.done_streak >= DONE_TURNS {
                format!("it said so {DONE_TURNS} times in a row")
            } else {
                "no turns left".into()
            };
            if let Some(summary) = self.done_summary.clone() {
                if self.settle()? {
                    self.feedback.push(
                        "You wrote done, but your last action changed nothing on screen, so it did not take effect. \
                         If the task was already complete before it, reply with done alone; otherwise try another \
                         way."
                            .into(),
                    );
                    if !last_done {
                        if self.goes_nowhere(&mut result)? {
                            break;
                        }
                        self.done_summary = None;
                        continue;
                    }
                    result.status = "unverified".into();
                    result.summary = summary;
                    result.error = format!("model said done but its last action changed nothing on screen ({no_more})");
                    break;
                }
                let judged = self.decider.judges_done();
                let unseen = self.turn_posted || !self.not_run.is_empty();
                if !self.dry_run && !judged && unseen && self.app_check().is_none() {
                    // Nobody has looked at what the action did: the model does.
                    if self.goes_nowhere(&mut result)? {
                        break;
                    }
                    if !last_done {
                        if self.not_run.is_empty() {
                            self.feedback.push(UNSEEN_DONE.into());
                            self.unseen_acts = all_that_ran(&self.turn_acts);
                        } else {
                            self.feedback.push(not_run_again(&self.not_run));
                        }
                        self.done_summary = None;
                        continue;
                    }
                    result.status = "unverified".into();
                    result.summary = summary;
                    result.error = format!("model said done without seeing the result of its last action ({no_more})");
                    break;
                }
                let p = self.verify_done(&summary);
                if !self.dry_run && p.is_none() && judged {
                    result.status = "unverified".into();
                    result.summary = summary;
                    result.error = "model said done but step_done returned no verdict".into();
                    break;
                }
                if let Some(p) = p
                    && p < DONE_THRESHOLD
                {
                    if !self.dry_run && !last_done {
                        if self.goes_nowhere(&mut result)? {
                            break;
                        }
                        self.feedback.push(format!(
                            "Verifier thinks the task is not done yet (p={p:.2}). Check the screen and continue."
                        ));
                        self.done_summary = None;
                        continue;
                    }
                    let why = if self.dry_run { "dry-run: the screen never changes" } else { &no_more };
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
            if self.goes_nowhere(&mut result)? {
                break;
            }
        }
        result.turns = turn;
        if !self.not_run.is_empty() && matches!(result.status.as_str(), "unverified" | "max_turns") {
            // The model is not asked again: the user hears it.
            let why = if result.error.is_empty() { "" } else { "; " };
            result.error += &format!("{why}{NOT_RUN_TWICE}");
        }
        self.log_run_done(&result);
        Ok(result)
    }

    /// The run log's last records (`timing` per command, then `run_done`).
    pub fn log_run_done(&mut self, result: &RunResult) {
        self.clocks_go_on(None);
        for t in std::mem::take(&mut self.timings) {
            self.s.log("timing", t.to_json());
        }
        self.s.log(
            "run_done",
            json!({"status": result.status, "summary": self.scrub(&result.summary), "turns": result.turns,
                   "commands": result.commands,
                   "error": if result.error.is_empty() { Value::Null } else { json!(self.scrub(&result.error)) }}),
        );
    }

    /// Direct lines (instant commands, Insert): each through the gate and the
    /// client, stopping at the first refusal.
    pub fn raw(&mut self, lines: &[String]) -> Result<Vec<String>, String> {
        self.raw_with(lines, None, None, None)
    }

    /// `raw` for lines whose `#N` were read from the table `id`
    /// (`Session::element_table_id`): if it is not the newest, nothing is sent.
    pub fn raw_from(&mut self, lines: &[String], id: Option<&str>) -> Result<Vec<String>, String> {
        self.raw_with(lines, None, None, id)
    }

    /// `raw` for lines planned on `seen` (their points are its pixels); None: the newest frame.
    pub fn raw_on(&mut self, lines: &[String], seen: Option<Frame>) -> Result<Vec<String>, String> {
        self.raw_with(lines, seen, None, None)
    }

    /// `raw` for Live's lines: `about` is what the gate is to know of them, and
    /// the frame their points are from.
    pub fn raw_about(&mut self, lines: &[String], about: Option<LiveAct>) -> Result<Vec<String>, String> {
        let seen = about.as_ref().and_then(|a| a.frame.clone());
        self.raw_with(lines, seen, about, None)
    }

    fn raw_with(
        &mut self,
        lines: &[String],
        seen: Option<Frame>,
        about: Option<LiveAct>,
        table_id: Option<&str>,
    ) -> Result<Vec<String>, String> {
        self.about = about;
        let frame = seen.or_else(|| self.s.lock().ring.newest().cloned()).ok_or("need a frame and at least one command")?;
        if lines.is_empty() {
            return Err("need a frame and at least one command".into());
        }
        let table = match table_id {
            None => self.s.lock().elements.for_frame(frame.width as i64, frame.height as i64).cloned(),
            Some(_) => self.element_table(&frame).map_err(|_| "interrupted")?,
        };
        // The client reads the elements after it sent the picture: until they
        // are here, nobody knows whether the numbers still hold.
        let holds = |t: &ElementTable, id: &str| t.frame_seq >= frame.seq as i64 && self.s.element_table_id(t) == id;
        let old = table_id.is_some_and(|id| !table.as_ref().is_some_and(|t| holds(t, id)));
        let elements = table.as_ref().map(|t| Elements {
            table: Value::String(t.table.clone()),
            items: t.elements.iter().map(|(n, el)| (*n, Value::Object(el.clone()))).collect(),
        });
        if old && lines.iter().any(|l| names_element(l)) {
            return Err(STALE_TABLE.into());
        }
        let mut cmds = vec![];
        for (i, line) in lines.iter().enumerate() {
            match parse_line(line, Some(frame.width as i64), Some(frame.height as i64), i as i64, elements.as_ref(), cfg!(windows)) {
                Some(Parsed::Command(c)) if !line.contains('\n') && !line.contains('\r') => cmds.push(c),
                _ => return Err("invalid command batch".into()),
            }
        }
        if old && cmds.iter().any(|c| command_element(c).is_some()) {
            return Err(STALE_TABLE.into());
        }
        self.task = self.about.as_ref().map_or("Direct commands".into(), |a| a.task.clone());
        self.direct = true;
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
            let ran = cmd.clone();
            self.dispatch(cmd, &frame, plan)?;
            let last = self.outcomes.last().cloned();
            let verdict_ok = last.as_ref().is_some_and(|o| matches!(o.verdict, Some(Action::Allow | Action::Confirm)));
            if self.killswitch.is_some() || !verdict_ok {
                let mut r = RunResult::new("stopped");
                // The stop's own words say which action and why (see `stop_why`).
                r.summary = match self.killswitch.as_deref() {
                    Some(k) => format!("routine action refused: {}", k.strip_prefix(&format!("{GENERIC_STOP}: ")).unwrap_or(k)),
                    None => "routine action refused".into(),
                };
                return Ok(Some(r));
            }
            if let Some(error) = last.and_then(|o| o.error) {
                let mode = self.s.lock().mode.clone();
                // Only explicit, unposted refusals hand off to the planner.
                if hands_off(&error, &mode) {
                    return Ok(None);
                }
                let mut r = RunResult::new("stopped");
                r.summary = format!(
                    "routine action failed: {}: {}",
                    clip(&self.shown(&ran), STOP_LINE_CHARS),
                    crate::redact::error_text(&error, STOP_WHY_CHARS)
                );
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

/// When the model's line started and when it was whole.
type LineMarks = (Option<f64>, Option<f64>);

/// A line that acts on the app (`loop.acts`). `move` and `release` are part of
/// a drag, and a `move` alone may open a menu.
fn acts(cmd: &Command) -> bool {
    is(&cmd.verb, MUTATING) || matches!(cmd.verb.as_str(), "move" | "release")
}

/// A turn's action lines, or none when one of them did not run: written again
/// they are then no second time.
fn all_that_ran(acts: &[(String, bool)]) -> Vec<String> {
    if acts.iter().all(|(_, ran)| *ran) { acts.iter().map(|(line, _)| line.clone()).collect() } else { vec![] }
}

/// A line that may open something, so that a small change right after it is no
/// effect yet (`CONTROL_SHARE`, `loop.may_open`): any but typing that stays in
/// its field, focusing one, and scrolling.
fn may_open(cmd: &Command) -> bool {
    let text = cmd.args.get("text").and_then(Value::as_str).unwrap_or_default();
    match cmd.verb.as_str() {
        "type" | "el_type" => skynet_gate::rules::has_line_break(text) || crate::gate::leaves_field_at(text).is_some(),
        verb => !matches!(verb, "scroll" | "el_focus"),
    }
}

/// What tells an action line from another (`loop.act_key`): as written, and with
/// `#N` which element that is, since each turn numbers them anew.
fn act_key(cmd: &Command) -> String {
    let Some(el) = command_element(cmd) else { return cmd.as_written().to_string() };
    let part = |k: &str| el.get(k).and_then(Value::as_str).unwrap_or_default();
    [cmd.as_written(), &element_describe(el), part("id"), part("dialog")].join("\n")
}

/// What the needs_replan watch and the planner share.
#[derive(Debug, Default)]
pub struct Replan {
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
    /// The turn it watches is over: whatever it still finds out is about a
    /// plan that no longer stands.
    over: Arc<AtomicBool>,
    shared: Arc<Mutex<Replan>>,
    task: String,
    request_t: f64,
    base: Frame,
    planned: Option<ElementTable>,
    decider: Box<dyn Decider>,
    /// How often it looks for a new frame.
    every: Duration,
    /// Nothing is ever sent on it: it closes when the turn is over.
    ended: std::sync::mpsc::Receiver<()>,
}

/// The running watch of one turn. Dropped without `end` (the turn failed
/// early or panicked), its thread still ends, by itself.
struct ReplanWatch {
    over: Arc<AtomicBool>,
    turn: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ReplanWatch {
    /// The turn is over: wake the watch if it waits, give up the question it
    /// may be asking the decider, and wait for it to end.
    fn end(mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    fn stop(&mut self) {
        self.over.store(true, Ordering::SeqCst);
        self.turn = None;
    }
}

impl Drop for ReplanWatch {
    fn drop(&mut self) {
        self.stop();
    }
}

const REPLAN_EVERY: Duration = Duration::from_millis(100);
const REPLAN_MIN_AREA: f64 = 0.02;

impl ReplanJob {
    fn lock(&self) -> std::sync::MutexGuard<'_, Replan> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run(mut self) {
        let mut checked_seq = 0;
        loop {
            // Returns at once when the turn is over: `turn` joins this thread.
            if self.ended.recv_timeout(self.every) != Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            if self.cancel.load(Ordering::SeqCst) || self.lock().fired {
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
                if !self.over.load(Ordering::SeqCst) {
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
            .wait_until(Some(&self.over), Duration::from_millis(200), |st| {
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

/// Whether two frames differ round the points `a` and `b`. Pictures that
/// cannot be compared count as different.
pub(crate) fn changed_there(was: &Frame, is: &Frame, (x, y): (i64, i64), (u, v): (i64, i64)) -> bool {
    if (was.width, was.height, was.display) != (is.width, is.height, is.display) {
        return true;
    }
    if was.jpeg == is.jpeg {
        return false;
    }
    let pixels = |f: &Frame| {
        let px = |v: i64| v.max(0) as u32;
        crate::image::decode(&f.jpeg).map(|img| {
            let (left, top) = (px(x.min(u) - 8).min(img.width), px(y.min(v) - 8).min(img.height));
            img.crop(left, top, px(x.max(u) + 9), px(y.max(v) + 9))
        })
    };
    match (pixels(was), pixels(is)) {
        (Ok(was), Ok(is)) => (was.width, was.height) != (is.width, is.height) || was.data != is.data,
        _ => true,
    }
}

/// Words from outside, as one line of the gate's context.
/// The head and the tail of a long text ("... but do not send it"), and that
/// there was more.
pub(crate) fn one_line(text: &str) -> String {
    const KEEP: usize = 300;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = text.chars().count();
    if n <= 2 * KEEP {
        return text;
    }
    let head: String = text.chars().take(KEEP).collect();
    let tail: String = text.chars().skip(n - KEEP).collect();
    format!("{head} [...] {tail}")
}

/// Seconds as milliseconds, one decimal.
fn ms(s: f64) -> f64 {
    (s * 10_000.0).round() / 10.0
}

fn last<T: Clone>(v: &[T], n: usize) -> Vec<T> {
    v[v.len().saturating_sub(n)..].to_vec()
}

/// Why no screen picture ever arrived, in words that fit the client's system
/// (`instant`: for a command that runs without the model, not a task). Only
/// macOS asks for a Screen Recording permission; on Windows (and anywhere else)
/// no app is connected or the one that is could not capture the screen.
fn no_picture(platform: &str, instant: bool) -> &'static str {
    match (platform, instant) {
        ("macos", false) => "no frames captured (Screen Recording permission?)",
        ("macos", true) => "No screen frame yet: SkyNet needs Screen Recording to act.",
        (_, false) => {
            "no screen picture arrived: no app is connected, or the app could not capture the screen. \
             Open SkyNet and try again."
        }
        (_, true) => {
            "No screen picture yet: no app is connected, or the app could not capture the screen. \
             Open SkyNet and try again."
        }
    }
}

/// A decider lent to a check on another thread, and what it answered.
type EarlyDone = (Box<dyn Decider>, Option<f64>);

/// The step_done probability `decider` gives for `text` on `frame`, or None.
fn step_done_of(decider: &mut dyn Decider, text: &str, frame: &Frame, timeout: Duration) -> Option<f64> {
    let answers = decider.decide(&[step_done_question()], text, &[image(frame)], Some(timeout)).ok()?;
    answers.iter().find(|a| a.name == "step_done")?.probability
}

/// This many turns in a row that change nothing on screen, only wait, have
/// no command, or say a `done` that is not accepted, end the task: it goes
/// nowhere, and each turn is a paid model call. Dry-run only writes its
/// commands down, so its screen never answers: it gets more.
const STILL_TURNS: u32 = 5;
const DRY_TURNS: u32 = 20;
const WAIT_TURNS: u32 = 60;
const TALK_TURNS: u32 = 3;
/// Turns in a row that a line that does not parse stopped before any ran
/// (`loop.LOST_TURNS`).
const LOST_TURNS: u32 = 5;
/// So many turns in a row whose reply was cut off, whatever ran in them, end
/// the task (`loop.CUT_TURNS`).
const CUT_TURNS: usize = 3;
const DONE_TURNS: u32 = 4;
/// How much of the model's words `only_talks` tells.
const TALKED_CHARS: usize = 200;

/// `s` cut to `n` characters, ending in an ellipsis when something was cut.
fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>()) }
}

/// How long to wait before a failed model call is made again; None: it is
/// not (`loop.retry_wait`). `retries`: how often it was already.
fn retry_wait(e: &CallError, retries: usize) -> Option<Duration> {
    let wait = *RETRY_WAITS.get(retries).filter(|_| e.transient())?;
    let asked = e.retry_after.unwrap_or_default();
    (asked <= RETRY_AFTER_MAX).then(|| wait.max(asked))
}

/// The error of a model call that is not made again (`loop.gave_up`).
fn gave_up(e: &CallError, retries: usize) -> String {
    let text = crate::redact::error_text(&e.text, 300);
    if let Some(asked) = e.retry_after.filter(|t| e.transient() && *t > RETRY_AFTER_MAX) {
        let seconds = asked.as_secs_f64().ceil() as u64;
        let wait = if seconds < 120 { format!("{seconds} seconds") } else { format!("{} minutes", seconds.div_ceil(60)) };
        let why = if e.status == Some(429) { "limiting requests" } else { "not available" };
        return format!("the model service is {why} and asks to wait {wait}. Try again then, or pick another model. {text}");
    }
    if retries > 0 {
        // Cut shorter, so that `failure_message` has room for the count.
        return format!("{} (tried {} times)", crate::redact::error_text(&e.text, 180), retries + 1);
    }
    text
}

/// What the model is told about a reply that ended too early (`loop.CUT_NOTES`).
fn cut_note(why: Cut) -> &'static str {
    match why {
        Cut::Length => {
            "Your last reply was cut off at its length limit. The line it broke off in did not run. Look at the new \
             screenshot and continue from there, with fewer lines."
        }
        Cut::Closed => {
            "Your last reply was cut off by a lost connection. The line it broke off in did not run. Look at the new \
             screenshot and continue from there."
        }
        Cut::Blocked => {
            "The model service stopped your last reply before its end. The line it broke off in did not run. Look at \
             the new screenshot and continue from there."
        }
    }
}

/// What the user sees when a task ends without `done` (`failure_message`).
pub fn failure_message(r: &RunResult) -> String {
    let reason = r.error.split_whitespace().collect::<Vec<_>>().join(" ");
    let with = |head: &str| if reason.is_empty() { head.to_string() } else { format!("{head}: {reason}") };
    let text = match r.status.as_str() {
        "error" if !r.failed_model.is_empty() => with(&format!("Model call failed ({})", r.failed_model)),
        "error" => with("Task failed"),
        "max_turns" => with(&format!("Stopped after {} {} without finishing", r.turns, if r.turns == 1 { "turn" } else { "turns" })),
        "timeout" => "Task exceeded its time limit".into(),
        "stuck" if !r.summary.is_empty() => format!("Stopped: {}", r.summary),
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
#[allow(clippy::too_many_arguments)]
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
    b.title_task = Some((task_id, title.clone()));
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
        // A routine's steps are its own; the planner that takes over after
        // them is a new brain (below), whose lines are the provider's.
        b.replaying = routine.is_some();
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
                    let mut next = Brain::new(s.clone(), Some(provider), decider, cancel.clone());
                    // What the routine's steps typed into a password field stays masked.
                    next.secure_lines = std::mem::take(&mut b.secure_lines);
                    next.unsure_lines = std::mem::take(&mut b.unsure_lines);
                    next.secrets = std::mem::take(&mut b.secrets);
                    next.title_task = b.title_task.take();
                    b = next;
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
    let Ok(mut result) = outcome else {
        return; // stopped: Session::stop marks the task and says Paused
    };
    if cancel.load(Ordering::SeqCst) {
        return; // the same: what ended it early was the stop
    }
    // What is kept of the task (its notes, the history, the message that ends it) is as the
    // model and the person said it, except text it typed into a password field.
    result.summary = b.scrub(&result.summary);
    result.error = b.scrub(&result.error);
    let title = b.scrub(&title);
    if !b.secure_lines.is_empty() {
        // Listed under the person's words with what went into a password field masked.
        s.lock().tasks.retitle(task_id, &title);
    }
    let user = s.lock().user_tasks.contains(&task_id);
    if b.guide {
        s.remember_guide(&title, &b.confirmed.join("; "));
    } else {
        let said = b.scrub(&last(&b.said, 2).join(" "));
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

/// How `secret` may be written: as it is, and as a command line spells it
/// (quotes and backslashes escaped, line breaks and tabs too, and perhaps the
/// other quote), each also without the Enter or Tab typed after it. The rule
/// of the app's `session::spellings`; the two stay the same.
fn spellings(secret: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for s in [secret, secret.trim_end_matches(['\r', '\n', '\t'])] {
        if s.chars().count() < MIN_SCRUBBED_SECRET.max(skynet_protocol::MIN_SECRET_CHARS) {
            continue;
        }
        let double = s.replace('\\', "\\\\").replace('"', "\\\"");
        let single = s.replace('\\', "\\\\").replace('\'', "\\'");
        let both = double.replace('\'', "\\'");
        out.extend([double.clone(), s.to_string()]);
        out.extend([double, single, both].map(|t| t.replace('\n', "\\n").replace('\t', "\\t")));
    }
    out.into_iter().collect()
}

/// The job of an instant command (`Session.run_instant`). `pointer`: where the
/// person's pointer was when they asked, on the desktop; None: not known, or
/// not over what the client captures.
pub fn run_instant(
    s: Arc<Session>,
    task_id: i64,
    title: String,
    intent: Intent,
    pointer: Option<skynet_protocol::brain::Point>,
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
            let msg = no_picture(&s.lock().resolved_platform(), true);
            fail(msg);
            s.error("instant", msg);
            return Ok(());
        };
        // Where the frame lies on the desktop comes right behind it (`media.frame.meta`).
        let frame = match pointer {
            Some(_) => s
                .wait_until(Some(&cancel), Duration::from_secs_f64(crate::frames::META_WAIT_S), |st| {
                    st.ring.newest().filter(|f| f.region.is_some() || f.captured.is_some()).cloned()
                })?
                .unwrap_or(frame),
            None => frame,
        };
        let at = pointer.and_then(|p| {
            let st = s.lock();
            // An app's picture maps by its own region only, never as if it were the display.
            let placed = frame.region.is_some() || !st.private_capture();
            placed.then(|| instant::pointer_in_frame(p.x, p.y, &frame, &st.displays)).flatten()
        });
        let lines = match instant::plan(&intent, frame.width as i64, frame.height as i64, at) {
            Ok(l) => l,
            Err(e) => {
                fail(&e.0);
                s.error("instant", &e.0);
                return Ok(());
            }
        };
        let mut b = Brain::new(s.clone(), None, decider, cancel.clone());
        // The person's words title the task: once a line is known to enter a password field it
        // is retitled masked at once (`mark_secure`), before anyone is asked about it.
        b.title_task = Some((task_id, title.clone()));
        s.publish_tasks();
        let _lock = match b.acting() {
            Ok(lock) => lock,
            Err(e) => {
                fail(&e.message());
                s.error(e.code(), &e.message());
                return Ok(());
            }
        };
        let ran = b.raw_on(&lines, Some(frame.clone()));
        b.check()?;
        if let Err(e) = ran {
            fail(&format!("Task failed: {e}"));
            s.error("task", &format!("Task failed: {e}"));
            return Ok(());
        }
        let failed: Vec<&Outcome> = b
            .outcomes
            .iter()
            .filter(|o| o.error.is_some() || o.verdict == Some(Action::Deny))
            .collect();
        let mut shown_title = b.scrub(&title);
        // A line that enters keys and was not acknowledged ok may have been a password: the
        // person's words for it (which may repeat it) give way to its masked lines.
        let unacked: Vec<String> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| match parse_line(line, Some(frame.width as i64), Some(frame.height as i64), i as i64, None, cfg!(windows)) {
                Some(Parsed::Command(c)) if enters_keys(&c) => {
                    let ok = b.outcomes.get(i).is_some_and(|o| o.error.is_none() && !o.skipped && o.verdict != Some(Action::Deny));
                    (!ok || b.dry_run).then(|| crate::redact::masked_entry(&c))
                }
                _ => None,
            })
            .collect();
        if !unacked.is_empty() {
            shown_title = unacked.join("; ");
        }
        if shown_title != title {
            // The person's own words named the task before the brain knew the line went into a
            // password field: from here on it is listed under the masked line.
            s.lock().tasks.retitle(task_id, &shown_title);
        }
        s.lock().tasks.note(&b.scrub(&format!("instant: {}", b.confirmed.join("; "))), Some(task_id));
        if !failed.is_empty() || b.outcomes.len() < lines.len() {
            s.lock().stopped.insert(task_id);
            let why = match failed.first() {
                Some(o) if o.error.is_some() => o.error.clone().unwrap_or_default(),
                Some(_) if b.guide => "guide_mode".into(),
                // The gate's (or the user's) own words, when it gave any.
                Some(_) => match &b.denial {
                    Some(d) => format!("blocked by the safety gate: {}", crate::redact::error_text(d, STOP_WHY_CHARS)),
                    None => "blocked by the safety gate".into(),
                },
                None => "stopped".into(),
            };
            let why = instant_reason(&why);
            // What the user typed, but not text for a password field.
            let short: String = shown_title.chars().take(80).collect();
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

/// `images_that_fit`: how many of the screenshots (the newest) and of the
/// zooms (the first) go to a model that takes at most `limit` images. The
/// newest screenshot always goes: coordinates are read from it.
fn images_that_fit(limit: Option<usize>, frames: usize, zooms: usize) -> (usize, usize) {
    let Some(limit) = limit else { return (frames, zooms) };
    let kept = zooms.min(limit - 1);
    (frames.min(limit - kept), kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_messages() {
        let mut r = RunResult::new("max_turns");
        r.turns = 1;
        assert_eq!(failure_message(&r), "Stopped after 1 turn without finishing");
        r.error = NOT_RUN_TWICE.into();
        assert_eq!(failure_message(&r), format!("Stopped after 1 turn without finishing: {NOT_RUN_TWICE}"));
        r.status = "error".into();
        r.error = "boom\n  bang".into();
        assert_eq!(failure_message(&r), "Task failed: boom bang");
        r.failed_model = "fake:x".into();
        assert_eq!(failure_message(&r), "Model call failed (fake:x): boom bang");
        r.status = "unverified".into();
        r.summary = "did it".into();
        assert_eq!(failure_note(&r, "m"), "Not verified: did it");
        assert!(recoverable("off_target_app: x", "background").is_some());
        assert_eq!(recoverable("off_target_app", "drive"), None);
    }

    use skynet_protocol::OFF_TARGET_UNSENT;

    const NO_MODIFIERS: &str = "bad_command: shortcuts with modifiers need drive mode on Windows";

    /// What the gate is told of a Live click with no element table: the element,
    /// where it is, and the model's words; not what was typed before.
    #[test]
    fn the_gate_hears_what_a_live_line_means() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let s = Session::new(crate::Config::default(), Arc::new(crate::session::Hub::default()), tx);
        let decider = crate::decider::get_decider("fake", &crate::Config::default()).unwrap();
        let mut b = Brain::new(s, None, decider, Arc::default());
        let element = json!({"role": "button", "title": "Back", "x": 0, "y": 0, "w": 90, "h": 20}).as_object().cloned();
        let aim = |x, y, element: &Option<Map<String, Value>>, asked: &str| Aim { x, y, element: element.clone(), asked: asked.into() };
        b.about = Some(LiveAct {
            task: "go back".into(),
            aims: vec![
                aim(45, 10, &element, "second button"),
                aim(45, 25, &element, ""),
                aim(300, 300, &None, "the delete icon"),
                aim(400, 400, &None, "the blue arrow"),
            ],
            recent: vec!["type \"hunter2\" (ok)".into()],
            ..LiveAct::default()
        });
        let click = |line: &str| match parse_line(line, None, None, 0, None, cfg!(windows)) {
            Some(Parsed::Command(c)) => c,
            _ => panic!("{line}"),
        };
        assert_eq!(b.under(&click("click 45 10")), "button \"Back\" (asked for as \"second button\")");
        assert!(b.hit(45, 10).is_some() && b.hit(45, 25).is_none(), "only where it is");
        assert_eq!(b.under(&click("click 300 300")), "\"the delete icon\" (as the Live model named it)");
        assert_eq!(b.under(&click("click 400 400")), "", "the task decides");
        let told = b.gate_context();
        assert!(told.starts_with("Task: go back\nThe Live model names the target: ") && told.contains("the blue arrow"), "{told}");
        assert!(told.ends_with("Recent: type [text not shown] (ok)"), "{told}");
    }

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
            "no_accessibility: allow SkyNet in Accessibility",
            "stale_target",
            "no acknowledgement",
            "off_target_windows",
        ] {
            assert_eq!(recoverable(e, "background"), None, "{e:?}");
        }
    }

    #[test]
    fn a_failed_call_may_have_reached_the_app_but_a_refusal_never_did() {
        for e in ["uia: act: The element is not available.", "input: post: Access is denied.", skynet_protocol::FOCUS_MOVED] {
            assert!(may_have_posted(e) && !hands_off(e, "background") && !posted_nothing(e, "background"), "{e}");
        }
        assert!(may_have_posted("off_target_window"), "an older client does not say how far the line got");
        for e in [OFF_TARGET_UNSENT, NO_MODIFIERS, "bad_command: element takes no text", "no_target_app", "background_focus: x"] {
            assert!(!may_have_posted(e), "{e}");
        }
        // The macOS client's Cmd+A in an app that does not answer.
        assert!(recoverable("selection_unverified", "background").is_some());
        assert!(!may_have_posted("selection_unverified"));
        // Every message that is matched by its start and may have posted has a hint.
        for p in ["uia: act:", "input: post:"] {
            assert!(recoverable(&format!("{p} x"), "background").is_some(), "{p}");
        }
    }

    #[test]
    fn a_routine_hands_off_only_after_a_refusal_that_posted_nothing() {
        for e in [
            "stale_target",
            OFF_TARGET_UNSENT,
            NO_MODIFIERS,
            "bad_command: element takes no text",
            "bad_command: the field takes digits only",
            "bad_command: the field is not on the screen",
            "no_target_app",
            "no_shortcut_key: Cmd or Control is held and a character of this text has no key of its own; nothing was typed",
            "off_target_app: Background acts only in Notepad.",
        ] {
            assert!(hands_off(e, "background"), "{e}");
            assert!(posted_nothing(e, "background"), "{e}");
        }
        assert!(!posted_nothing("selection_unverified", "background"));
        assert!(!posted_nothing("off_target_window: the target app is not in front", "background"));
        assert!(posted_nothing("stale_target", "drive") && !posted_nothing("no_target_app", "drive"));
        for e in [
            "uia: act: The element is not available.",
            "input: post: Access is denied.",
            "input: post: only part of the line reached the app: the app's window there went away",
            "off_target_window",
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
    fn a_scroll_that_was_cut_tells_what_is_left() {
        let told = scroll_left("scroll 5 5 0 20000", &json!({"via": "pid-events", "scroll_left": [0, 8000]})).unwrap();
        assert!(told.starts_with("scroll 5 5 0 20000 went only part of the way") && told.contains(": 0 8000 pixels"), "{told}");
        for observed in [json!(null), json!({"via": "x"}), json!({"scroll_left": 5}), json!({"scroll_left": ["a", 1]}), json!({"scroll_left": [1]})] {
            assert_eq!(scroll_left("scroll", &observed), None, "{observed}");
        }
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

    /// A session of a client in `mode` bound to an app, its first frame in,
    /// and the channel everything the brain says to that client leaves on.
    fn client_in(mode: &str) -> (Arc<Session>, std::sync::mpsc::Receiver<crate::session::Out>) {
        client_waiting(mode, 0.2)
    }

    /// `client_in`, its screen given `response_s` to react to a line.
    fn client_waiting(mode: &str, response_s: f64) -> (Arc<Session>, std::sync::mpsc::Receiver<crate::session::Out>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let cfg = crate::Config { drive_allowed: true, app_response_timeout_s: response_s, ..Default::default() };
        let s = Session::new(cfg, Arc::new(crate::session::Hub::default()), tx);
        s.create(json!({"client": "t/0", "modes": ["dry-run", "guide", mode], "mode": mode, "target_app": "Shop",
                        "platform": "windows", "drive_consent": mode == "drive", "capture": "app"}))
            .unwrap();
        let mut media = vec![1u8];
        media.extend(0.5f64.to_be_bytes());
        media.extend(1u32.to_be_bytes());
        media.extend_from_slice(include_bytes!("../../../core/fixtures/frame.jpg"));
        s.receive_binary(&media).unwrap();
        (s, rx)
    }

    /// The lines the brain sent that client, in order.
    fn sent_lines(rx: &std::sync::mpsc::Receiver<crate::session::Out>) -> Vec<String> {
        rx.try_iter()
            .filter_map(|out| match out {
                crate::session::Out::Text(t) => serde_json::from_str::<Value>(&t).ok(),
                _ => None,
            })
            .filter(|m| m["type"] == "computer.commands")
            .flat_map(|m| {
                m["data"]["cmds"].as_array().unwrap().iter().map(|c| c["line"].as_str().unwrap().to_string()).collect::<Vec<_>>()
            })
            .collect()
    }

    fn parsed(line: &str) -> Command {
        match skynet_lines::parse_line(line, Some(1280), Some(800), 0, None, true) {
            Some(skynet_lines::Parsed::Command(c)) => c,
            other => panic!("{line}: {other:?}"),
        }
    }

    /// Keys too short to mask in place drop the gate's words only when the
    /// words name them (quoted, or as a word of their own): a reason that
    /// merely holds the letters is shown.
    #[test]
    fn a_reason_is_dropped_only_when_it_names_the_short_keys() {
        let (s, _rx) = client_in("background");
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let b = Brain::new(s, None, decider, Arc::new(AtomicBool::new(false)));
        let a = parsed("press a");
        assert_eq!(b.outside(&a, "dangerous shell text"), "dangerous shell text", "holds an 'a', names no key");
        assert_eq!(b.outside(&a, "risk 0.80 >= 0.6"), "risk 0.80 >= 0.6");
        assert_eq!(b.outside(&a, "presses \"a\" in a password field"), REASON_NOT_SHOWN);
        assert_eq!(b.outside(&a, "the key A closes it"), REASON_NOT_SHOWN, "a word of its own, any case");
        let ok = parsed("type \"ok\"");
        assert_eq!(b.outside(&ok, "looks like a booking form"), "looks like a booking form");
        assert_eq!(b.outside(&ok, "types 'ok' into the dialog"), REASON_NOT_SHOWN);
        // Long enough to mask in place.
        let pw = parsed("type \"hunter2\"");
        assert_eq!(b.outside(&pw, "types hunter2 somewhere"), "types ••••••• somewhere");
        let bang = parsed("type \"!\"");
        assert_eq!(b.outside(&bang, "denied!"), "denied!");
        assert_eq!(b.outside(&bang, "types \"!\""), REASON_NOT_SHOWN);
    }

    #[test]
    fn a_stop_says_which_line_and_why_and_a_password_is_never_in_it() {
        let (s, _rx) = client_in("background");
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let mut b = Brain::new(s, None, decider, Arc::new(AtomicBool::new(false)));
        let click = parsed("click 10 10");
        assert_eq!(
            b.stop_why(&click, "uia: the target app exited"),
            "command failed or denied: click 10 10: uia: the target app exited"
        );
        b.denial = Some("dangerous shell text".into());
        // A line that enters keys stops masked: it never ran, so it may have been a password.
        assert_eq!(
            b.stop_why(&parsed("type \"ls\""), ""),
            "command failed or denied: type \"•••••••\": denied: dangerous shell text"
        );
        assert_eq!(b.stop_why(&click, ""), "command failed or denied: click 10 10: denied: dangerous shell text");
        b.denial = None;
        assert_eq!(b.stop_why(&click, ""), "command failed or denied: click 10 10", "no reason is not made up");
        // Long lines and reasons are cut, so the whole message fits.
        let long = parsed(&format!("type \"{}\"", "x".repeat(400)));
        assert!(b.stop_why(&long, &"e".repeat(900)).chars().count() < 300);

        // Once a line is known to enter a password field it is shown and kept masked, and so is its text.
        let pw = parsed("type \"hunter2-secret\"");
        b.mark_secure(&pw);
        assert_eq!(b.written_of(&pw), "type \"•••••••\"");
        assert_eq!(b.raw_of(&pw), "type \"•••••••\"");
        assert_eq!(
            b.stop_why(&pw, "input: could not type hunter2-secret"),
            "command failed or denied: type \"•••••••\": input: could not type •••••••"
        );
        assert_eq!(b.scrub("typed type \"hunter2-secret\" then hunter2-secret again"), "typed type \"•••••••\" then ••••••• again");
        // However it is spelled: escaped as in a line, and without the Enter typed after it.
        b.mark_secure(&parsed(r#"type "hun\"ter\\2\n""#));
        assert_eq!(b.scrub("could not type hun\"ter\\2"), "could not type •••••••");
        assert_eq!(b.scrub(r#"I will type "hun\"ter\\2" and Enter"#), "I will type \"•••••••\" and Enter");
        assert_eq!(b.scrub(r#"press then type 'hun"ter\\2\n'"#), "press then type '•••••••'");
        // Other lines, and texts too short to tell from other words, are left as they are.
        assert_eq!(b.written_of(&click), "click 10 10");
        let short = parsed("type \"ab\"");
        b.mark_secure(&short);
        assert_eq!(b.written_of(&short), "type \"•••••••\"");
        assert_eq!(b.scrub("a cab ab"), "a cab ab");
    }

    #[test]
    fn the_demo_models_lines_never_reach_the_client_outside_dry_run() {
        // Where a task starts is refused already (`start_task_with`); this is the last check,
        // at the one place a line is sent, for a task that got past it (a mode changed
        // after the start) or whatever else may one day start one.
        for mode in ["background", "drive", "guide"] {
            let (s, rx) = client_in(mode);
            let provider = crate::provider::get_provider("fake:demo", &s.cfg).unwrap();
            let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
            let mut b = Brain::new(s.clone(), Some(provider), decider, Arc::new(AtomicBool::new(false)));
            let r = b.run("show me a dry run").unwrap();
            assert_eq!(sent_lines(&rx), Vec::<String>::new(), "{mode}: nothing the Demo planned was sent");
            assert_eq!(r.status, "stopped", "{mode}: {r:?}");
        }
    }

    /// The end of a turn waits for the watch, so it must not sit out its pause.
    #[test]
    fn the_replan_watch_ends_with_the_turn_not_after_its_pause() {
        let (s, _rx) = client_in("background");
        let frame = crate::frames::tests::frame(1, 0.0, b"one", true);
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let b = Brain::new(s, None, decider, Arc::default());
        let watch = b.start_replan_watch(&frame, Duration::from_secs(30)).expect("a watch in Background");
        let start = Instant::now();
        watch.end();
        assert!(start.elapsed() < Duration::from_secs(10), "it slept on for {:?}", start.elapsed());

        // A turn that fails before its end drops the watch: no thread stays behind.
        let mut watch = b.start_replan_watch(&frame, Duration::from_secs(30)).unwrap();
        let thread = watch.thread.take().unwrap();
        drop(watch);
        assert!(crate::cancel::join_within(thread, Duration::from_secs(10)));
    }

    /// Says yes to every question, but only once the wait it makes is over:
    /// after ten seconds, or as soon as its thread's flag is set.
    struct LateDecider(std::sync::mpsc::Sender<()>);
    impl Decider for LateDecider {
        fn name(&self) -> &str {
            "late"
        }
        fn decide(
            &mut self,
            questions: &[crate::decider::Question],
            _: &str,
            _: &[crate::provider::Image],
            _: Option<Duration>,
        ) -> Result<Vec<crate::decider::Answer>, crate::decider::DecideError> {
            let _ = self.0.send(());
            let (_tx, never) = std::sync::mpsc::channel::<()>();
            let _ = crate::cancel::recv(&never, Duration::from_secs(10), &crate::cancel::current());
            let mut fake = crate::decider::FakeDecider::default();
            fake.answers.insert("needs_replan".into(), 1.0);
            fake.decide(questions, "", &[], None)
        }
    }

    /// The watch asks the decider about a change just as the turn ends: the
    /// turn does not wait the ten seconds, and the answer stops no later turn.
    #[test]
    fn a_turn_ends_without_the_answer_to_a_question_about_its_plan() {
        let (s, _rx) = client_in("background");
        let base = crate::frames::tests::frame(1, 0.0, b"one", true);
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let b = Brain::new(s.clone(), None, decider, Arc::default());
        let (tx, asked) = std::sync::mpsc::channel();
        let watch = b.watch_with(&base, Duration::from_millis(5), Box::new(LateDecider(tx))).expect("a watch");
        s.lock().ring.push(crate::frames::tests::frame(2, s.now() + 0.01, b"two", true));
        asked.recv_timeout(Duration::from_secs(10)).expect("it asked");
        let start = Instant::now();
        watch.end();
        assert!(start.elapsed() < Duration::from_secs(2), "it waited {:?}", start.elapsed());
        assert!(!b.replan_fired() && b.replan.as_ref().unwrap().lock().unwrap().feedback.is_empty());
    }

    /// Its whole reply came, then the needs_replan watch fired: `after`
    /// chunks follow.
    struct AskingPlanner(Arc<Mutex<Replan>>, Vec<&'static str>);
    impl crate::provider::Provider for AskingPlanner {
        fn name(&self) -> &str {
            "test:asking"
        }
        fn stream(&mut self, _: &Request) -> Result<crate::provider::Stream<'_>, CallError> {
            let watch = self.0.clone();
            let mut after = self.1.clone().into_iter();
            let mut first = Some("say \"Which account?\"\n");
            Ok(Box::new(std::iter::from_fn(move || {
                if let Some(c) = first.take() {
                    return Some(Ok(c.to_string().into()));
                }
                watch.lock().unwrap().fired = true;
                after.next().map(|c| Ok(c.to_string().into()))
            })))
        }
    }

    #[test]
    fn a_whole_question_stays_one_when_the_screen_changes_just_after_it() {
        for (after, status) in [(vec![], "asked"), (vec!["click 10 10\n"], "max_turns")] {
            let (s, _rx) = client_in("background");
            let client = s.clone();
            let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
            let mut b = Brain::new(s, None, decider, Arc::default());
            b.provider = Some(Box::new(AskingPlanner(b.replan.clone().unwrap(), after)));
            b.max_turns = 1;
            // The client acknowledges the question.
            let done = Arc::new(AtomicBool::new(false));
            let over = done.clone();
            let acks = std::thread::spawn(move || {
                while !over.load(Ordering::SeqCst) {
                    let id = client.lock().sent_cmd_id.clone();
                    if let Some(id) = id {
                        let data = json!({"results": [{"cmd_id": id, "ok": true, "at": 1.0}]});
                        let ack = json!({"type": "computer.command.results", "id": "evt_1", "session": null, "ts": 0.0, "data": data});
                        client.receive_text(&ack.to_string()).unwrap();
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let r = b.run("log in").unwrap();
            done.store(true, Ordering::SeqCst);
            acks.join().unwrap();
            assert_eq!(r.status, status, "{r:?}");
        }
    }

    /// The needs_replan watch fires while a line is gated.
    struct ReplanningDecider(Arc<Mutex<Replan>>);
    impl Decider for ReplanningDecider {
        fn name(&self) -> &str {
            "replanning"
        }
        fn decide(
            &mut self,
            questions: &[crate::decider::Question],
            _: &str,
            _: &[crate::provider::Image],
            _: Option<Duration>,
        ) -> Result<Vec<crate::decider::Answer>, crate::decider::DecideError> {
            self.0.lock().unwrap().fired = true;
            crate::decider::FakeDecider::default().decide(questions, "", &[], None)
        }
    }

    #[test]
    fn a_line_skipped_while_it_was_gated_is_a_line_lost() {
        let (s, rx) = client_in("background");
        let mut b = Brain::new(s.clone(), None, Box::new(crate::decider::LocalDecider), Arc::default());
        b.decider = Box::new(ReplanningDecider(b.replan.clone().unwrap()));
        b.turn_verbs.insert("say".into());
        assert!(b.asked());
        let frame = s.lock().ring.newest().cloned().unwrap();
        b.dispatch(parsed("click 10 10"), &frame, Plan::default()).unwrap();
        assert!(b.outcomes[0].skipped && sent_lines(&rx).is_empty());
        assert!(b.turn_dropped && b.last_dispatch_t.is_none() && !b.turn_posted);
    }

    /// A `hold` or `release` that a stop skips never reached the client, so what
    /// counts as held stays as it was (`Brain._skip_stopped`): with the button
    /// down there, a refusal after it still lets go of it in the app.
    #[test]
    fn a_skipped_hold_or_release_changes_nothing_that_is_held() {
        for (line, held) in [("release mouse", vec!["mouse"]), ("release all", vec!["mouse", "shift"]), ("hold shift", vec![])] {
            for before_send in [false, true] {
                let (s, rx) = client_in("background");
                let cancel = Arc::new(AtomicBool::new(false));
                let mut b = Brain::new(s.clone(), None, Box::new(crate::decider::LocalDecider), cancel.clone());
                let held: BTreeSet<String> = held.iter().map(|k| k.to_string()).collect();
                s.lock().gate_held = held.clone();
                let frame = s.lock().ring.newest().cloned().unwrap();
                if before_send {
                    cancel.store(true, Ordering::SeqCst); // seen only where the line is sent
                } else {
                    b.replan.as_ref().unwrap().lock().unwrap().fired = true;
                }
                let out = b.gate_and_run(&parsed(line), "c_1", &frame, Plan::default()).unwrap();
                assert!(out.skipped && sent_lines(&rx).is_empty(), "{line} {before_send}");
                assert_eq!(s.lock().gate_held, held, "{line} {before_send}");
            }
        }
    }

    /// `run_instant` maps the pointer on a frame and sends the line for that
    /// frame, with the element table of that frame under it, although a newer
    /// one came while the gate looked at the line.
    #[test]
    fn an_instant_click_keeps_its_frame_and_the_table_of_it() {
        let (s, rx) = client_in("background");
        let seq = s.lock().ring.newest().unwrap().seq as u32;
        let say = |kind: &str, data: Value| {
            s.receive_text(&json!({"type": kind, "id": "e", "session": null, "ts": 0.0, "data": data}).to_string()).unwrap();
        };
        say("media.frame.meta", json!({"seq": seq, "width": 1280, "height": 800, "display": 1, "scale": 1.0, "region": [0, 0, 1280, 800], "captured": 0.5}));
        say("ax.elements", json!({"table": "t1", "frame_seq": seq, "frame": [1280, 800],
            "elements": [{"n": 1, "role": "button", "title": "Save", "x": 100, "y": 100, "w": 80, "h": 30}]}));
        /// The gate's question: a newer frame and table come meanwhile.
        struct NewFrame(Arc<Session>, u32, bool);
        impl Decider for NewFrame {
            fn name(&self) -> &str {
                "new frame"
            }
            fn decide(
                &mut self,
                questions: &[crate::decider::Question],
                _: &str,
                _: &[crate::provider::Image],
                _: Option<Duration>,
            ) -> Result<Vec<crate::decider::Answer>, crate::decider::DecideError> {
                if !std::mem::replace(&mut self.2, true) {
                    let mut media = vec![1u8];
                    media.extend(0.6f64.to_be_bytes());
                    media.extend((self.1 + 1).to_be_bytes());
                    media.extend_from_slice(include_bytes!("../../../core/fixtures/frame.jpg"));
                    self.0.receive_binary(&media).unwrap();
                }
                crate::decider::FakeDecider::default().decide(questions, "", &[], None)
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1500));
                cancel.store(true, Ordering::SeqCst); // nobody answers the line
            })
        };
        let intent = Intent::Click { count: 1, right: false };
        let at = Some(skynet_protocol::brain::Point { x: 120.0, y: 110.0 });
        run_instant(s.clone(), 1, "click".into(), intent, at, Box::new(NewFrame(s.clone(), seq, false)), cancel);
        stop.join().unwrap();
        let sent: Vec<Value> = rx
            .try_iter()
            .filter_map(|out| match out {
                crate::session::Out::Text(t) => serde_json::from_str::<Value>(&t).ok(),
                _ => None,
            })
            .collect();
        let line = sent.iter().find(|m| m["type"] == "computer.commands").expect("no line was sent");
        assert_eq!((&line["data"]["cmds"][0]["line"], &line["data"]["cmds"][0]["frame_seq"]), (&json!("click 120 110"), &json!(seq)));
        assert!(s.lock().ring.newest().unwrap().seq as u32 > seq, "a newer one came");
    }

    /// A client that fails a line lets go of everything, and tells that before
    /// the result: what it let go of is not held here either. A client that
    /// reports nothing, or still holds it, changes nothing.
    #[test]
    fn what_the_client_let_go_of_with_a_failed_line_is_not_held() {
        for (first, then, left) in [
            (json!(["mouse_left", "shift"]), json!([]), vec!["control"]),
            (json!(["mouse_left", "shift"]), json!(["shift"]), vec!["control", "shift"]),
            (Value::Null, Value::Null, vec!["control", "mouse", "shift"]),
        ] {
            let (s, rx) = client_in("background");
            let state = |held: &Value| {
                let data = if held.is_null() { json!({"held": []}) } else { json!({"held": held}) };
                json!({"type": "client.state", "id": "e", "session": null, "ts": 0.0, "data": data}).to_string()
            };
            s.receive_text(&state(&first)).unwrap();
            // (Control: the gate counts it, the client has not said so yet.)
            s.lock().gate_held = ["control", "mouse", "shift"].map(String::from).into();
            s.lock().cmd_id = Some("c_000000000001".into()); // as `dispatch` does
            let (client, told) = (s.clone(), state(&then));
            let answer = std::thread::spawn(move || {
                while let Ok(out) = rx.recv_timeout(Duration::from_secs(10)) {
                    let crate::session::Out::Text(t) = out else { continue };
                    let m: Value = serde_json::from_str(&t).unwrap();
                    if m["type"] == "computer.commands" {
                        client.receive_text(&told).unwrap();
                        let result = json!({"cmd_id": m["data"]["cmds"][0]["cmd_id"], "ok": false, "at": 1.0, "error": "off_target_window"});
                        let data = json!({"results": [result]});
                        let results = json!({"type": "computer.command.results", "id": "e", "session": null, "ts": 0.0, "data": data});
                        return client.receive_text(&results.to_string()).unwrap();
                    }
                }
                panic!("no line came");
            });
            let mut b = Brain::new(s.clone(), None, Box::new(crate::decider::LocalDecider), Arc::default());
            let frame = s.lock().ring.newest().cloned().unwrap();
            let (error, _) = b.execute(&parsed("move 10 10"), "c_000000000001", &frame, false, false).unwrap();
            answer.join().unwrap();
            assert_eq!(error.as_deref(), Some("off_target_window"));
            assert_eq!(s.lock().gate_held.iter().collect::<Vec<_>>(), left, "{first} {then}");
        }
    }

    /// The frame a pointer was mapped on is the one its line names, whatever
    /// came since.
    #[test]
    fn a_line_names_the_frame_it_was_planned_on() {
        let (s, rx) = client_in("background");
        let seen = s.lock().ring.newest().cloned().unwrap();
        let mut media = vec![1u8];
        media.extend(0.6f64.to_be_bytes());
        media.extend((seen.seq as u32 + 1).to_be_bytes());
        media.extend_from_slice(include_bytes!("../../../core/fixtures/frame.jpg"));
        s.receive_binary(&media).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut b = Brain::new(s.clone(), None, Box::new(crate::decider::LocalDecider), cancel.clone());
        let stop = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            cancel.store(true, Ordering::SeqCst); // nobody answers the line
        });
        let _ = b.raw_on(&["scroll 10 10 0 360".into()], Some(seen.clone()));
        stop.join().unwrap();
        let sent = rx.try_iter().find_map(|out| match out {
            crate::session::Out::Text(t) => serde_json::from_str::<Value>(&t).ok().filter(|m| m["type"] == "computer.commands"),
            _ => None,
        });
        assert_eq!(sent.expect("no line was sent")["data"]["cmds"][0]["frame_seq"], json!(seen.seq));
    }

    /// Pixels that keep coming hold the next turn up; a picture at rest does not.
    /// A client that sends four pictures a second is still drawing between two of them.
    #[test]
    fn the_next_turn_waits_for_new_pixels_to_come_to_rest() {
        let (s, _rx) = client_in("background");
        let decider = crate::decider::get_decider("local", &s.cfg).unwrap();
        let mut b = Brain::new(s.clone(), None, decider, Arc::default());
        let client = s.clone();
        let parts = std::thread::spawn(move || {
            for seq in 2..6 {
                client.lock().ring.push(crate::frames::tests::frame(seq, client.now(), &[seq as u8], true));
                std::thread::sleep(Duration::from_millis(if seq == 4 { 250 } else { 60 }));
            }
        });
        std::thread::sleep(Duration::from_millis(20));
        b.quiet().unwrap();
        parts.join().unwrap();
        let last = s.lock().ring.last_differing_t().unwrap();
        assert_eq!(s.lock().ring.seq, 5);
        assert!(s.now() - last >= QUIET_LEAST.as_secs_f64(), "{}", s.now() - last);
        let start = Instant::now();
        b.quiet().unwrap();
        assert!(start.elapsed() < Duration::from_millis(100), "at rest already: {:?}", start.elapsed());
    }

    /// A frame as a client sends it: the pixels, then what changed ([]: nothing).
    fn shows(s: &Arc<Session>, seq: u64, jpeg: &str, rect: &[i64]) {
        let mut st = s.lock();
        let differs = st.ring.newest().unwrap().jpeg.as_slice() != jpeg.as_bytes();
        st.ring.push(crate::frames::tests::frame(seq, s.now(), jpeg.as_bytes(), differs));
        st.ring.get_mut(seq).unwrap().changed_rect = Some(rect.to_vec());
        st.ring.told(seq, Some(rect));
    }

    /// How long `quiet` waits (ms) after a line, while the client sends these
    /// frames: when (ms after the line), the bytes, and what changed.
    fn quiet_for(before: &'static [(u64, &str, &[i64])], after: &'static [(u64, &str, &[i64])]) -> u128 {
        quiet_after("type \"hello\"", before, after)
    }

    fn quiet_after(line: &str, before: &'static [(u64, &str, &[i64])], after: &'static [(u64, &str, &[i64])]) -> u128 {
        let (s, _rx) = client_in("background");
        let decider = crate::decider::get_decider("local", &s.cfg).unwrap();
        let mut b = Brain::new(s.clone(), None, decider, Arc::default());
        s.lock().ring.told(1, None);
        (b.request_t, b.turn_opens) = (s.now(), may_open(&parsed(line)));
        let send = |s: &Arc<Session>, first: u64, frames: &[(u64, &str, &[i64])]| {
            let start = Instant::now();
            for (i, (at, jpeg, rect)) in frames.iter().enumerate() {
                std::thread::sleep(Duration::from_millis(*at).saturating_sub(start.elapsed()));
                shows(s, first + i as u64, jpeg, rect);
            }
        };
        send(&s, 2, before);
        b.moving = s.lock().ring.moving(b.request_t, s.now());
        std::thread::sleep(Duration::from_millis(20));
        b.last_dispatch_t = Some(s.now());
        let (client, start) = (s.clone(), Instant::now());
        let app = std::thread::spawn(move || send(&client, 2 + before.len() as u64, after));
        std::thread::sleep(Duration::from_millis(70)); // `settle` returned at the first change
        b.quiet().unwrap();
        let took = start.elapsed().as_millis();
        app.join().unwrap();
        took
    }

    /// The lines that are not to run again belong to one task, and all of them ran.
    #[test]
    fn lines_are_remembered_for_one_task_and_only_when_all_ran() {
        let line = |s: &str, ran| (s.to_string(), ran);
        assert_eq!(all_that_ran(&[line("a", true), line("b", true)]), ["a", "b"]);
        assert!(all_that_ran(&[line("a", true), line("b", false)]).is_empty());
        let (mut b, _rx, _) = shaky(vec![]); // it answers without a command
        b.unseen_acts = vec!["click 10 10".into()];
        b.run("another task").unwrap();
        assert!(b.unseen_acts.is_empty());
    }

    /// `#3` of another table may be another element.
    #[test]
    fn a_number_names_another_element_in_another_table() {
        let press = |name: &str, x: i64| {
            let el = json!({"role": "button", "title": name, "frame": [x, 10, 80, 20]});
            let elements = Elements { table: json!("t"), items: [(3, el)].into_iter().collect() };
            match skynet_lines::parse_line("press #3", Some(1280), Some(800), 0, Some(&elements), true) {
                Some(Parsed::Command(c)) => act_key(&c),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(press("Open", 10), press("Open", 90));
        assert_ne!(press("Open", 10), press("Save", 10));
    }

    const PAGE: &[i64] = &[0, 0, 1000, 600];
    const SPIN: &[i64] = &[1100, 20, 48, 48];
    const TEXT: &[i64] = &[200, 200, 300, 20];

    /// The client says that the screen is at rest: the model is asked at once.
    #[test]
    fn the_next_turn_starts_when_the_client_says_the_screen_is_at_rest() {
        let t = quiet_for(&[], &[(50, "page", PAGE), (210, "page", &[])]);
        assert!((210..340).contains(&t), "{t}");
        // With a caret that blinked meanwhile.
        let t = quiet_for(&[], &[(50, "page", PAGE), (210, "caret", &[])]);
        assert!((210..340).contains(&t), "{t}");
        // A client that never says so (an older one, or macOS): 300 ms.
        let t = quiet_for(&[], &[(50, "page", PAGE)]);
        assert!((350..700).contains(&t), "{t}");
        // The same picture as before the line is no rest after it.
        let t = quiet_for(&[], &[(50, "caret", &[]), (100, "caret", &[])]);
        assert!((350..700).contains(&t), "{t}");
    }

    const BUTTON: &[i64] = &[600, 300, 80, 24];

    /// The button lights up at once, and the page it opens comes 250 ms later.
    #[test]
    fn a_small_change_is_no_rest_after_a_line_that_may_open_something() {
        const LATE: &[(u64, &str, &[i64])] = &[(50, "lit", BUTTON), (210, "lit", &[]), (300, "page", PAGE)];
        const LIT: &[(u64, &str, &[i64])] = &[(50, "lit", BUTTON), (210, "lit", &[])];
        for line in ["click 640 310", "press return", "press ctrl+o", "type \"hello\\n\"", "open \"Notepad\""] {
            let t = quiet_after(line, &[], LATE);
            assert!(t > 580, "{line}: {t}");
        }
        // What was typed is the effect, and so is a page that came at once.
        for line in ["type \"hello\"", "scroll 10 10 0 300"] {
            let t = quiet_after(line, &[], LIT);
            assert!((210..340).contains(&t), "{line}: {t}");
        }
        let t = quiet_after("click 640 310", &[], &[(50, "page", PAGE), (210, "page", &[])]);
        assert!((210..340).contains(&t), "{t}");
        // First the button, then the page: at rest after the page.
        let t = quiet_after("click 640 310", &[], &[(50, "lit", BUTTON), (130, "page", PAGE), (290, "page", &[])]);
        assert!((290..420).contains(&t), "{t}");
    }

    /// A mark that moves about in 200 x 200, and a dialog drawn over it later.
    #[test]
    fn a_dialog_inside_a_moving_area_is_waited_for() {
        const DIALOG: &[(u64, &str, &[i64])] =
            &[(50, "typed", TEXT), (200, "d", &[560, 460, 40, 40]), (330, "dialog", &[410, 320, 180, 150])];
        const MARK: &[(u64, &str, &[i64])] =
            &[(20, "a", &[400, 300, 40, 40]), (60, "b", &[560, 460, 40, 40]), (100, "c", &[400, 300, 40, 40])];
        // A panel of 27 % is no spinner, whatever moved in it.
        const PANEL: &[(u64, &str, &[i64])] =
            &[(20, "a", &[300, 200, 500, 500]), (60, "b", &[400, 300, 40, 40]), (100, "c", &[400, 300, 40, 40])];
        for before in [MARK, PANEL] {
            let t = quiet_for(before, DIALOG);
            assert!(t > 610, "{t}");
        }
    }

    /// The frame that shows it can come before the acknowledgement.
    #[test]
    fn beside_a_spinner_the_wait_counts_from_the_action() {
        let (s, _rx) = client_in("background");
        let decider = crate::decider::get_decider("local", &s.cfg).unwrap();
        let mut b = Brain::new(s.clone(), None, decider, Arc::default());
        s.lock().ring.told(1, None);
        let asked = s.now();
        let show = |s: &Arc<Session>, seq: u64, jpeg: &str, rect: &[i64], captured: f64| {
            shows(s, seq, jpeg, rect);
            s.lock().ring.get_mut(seq).unwrap().captured = Some(captured);
        };
        for (i, jpeg) in ["a", "b", "c"].into_iter().enumerate() {
            std::thread::sleep(Duration::from_millis(20));
            show(&s, 2 + i as u64, jpeg, SPIN, 0.5);
        }
        b.moving = s.lock().ring.moving(asked, s.now());
        assert!(b.moving.is_some());
        show(&s, 5, "typed", TEXT, 2.0);
        std::thread::sleep(Duration::from_millis(200));
        (b.last_dispatch_t, b.last_dispatch_client_t) = (Some(s.now()), Some(1.0));
        let (client, start) = (s.clone(), Instant::now());
        let app = std::thread::spawn(move || {
            for i in 0..12 {
                std::thread::sleep(Duration::from_millis(90));
                shows(&client, 6 + i, &format!("spin {i}"), SPIN);
            }
        });
        b.quiet().unwrap();
        let t = start.elapsed().as_millis();
        app.join().unwrap();
        assert!((300..700).contains(&t), "{t}");
    }

    /// The elements that go out with a frame that only says that the screen is
    /// at rest: those read for the change. When these never came, the planner
    /// waits for the ones of that frame, and step_done is told none.
    #[test]
    fn what_only_says_rest_goes_out_with_the_elements_of_the_change() {
        let table = |value: &str, seq: u64| {
            let el = json!({"n": 1, "role": "field", "title": "Name", "value": value, "x": 10, "y": 10, "w": 80, "h": 20});
            let data = json!({"table": value, "frame_seq": seq, "frame": [1280, 720], "elements": [el]});
            skynet_lines::elements::parse_table(data.as_object().unwrap()).unwrap()
        };
        for came in [true, false] {
            let (s, _rx) = client_in("background");
            let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
            let mut b = Brain::new(s.clone(), None, decider, Arc::default());
            b.elements_on = true;
            s.lock().ring.told(1, None);
            shows(&s, 2, "page", PAGE);
            s.lock().elements.put(table("old", 1));
            if came {
                s.lock().elements.put(table("new", 2));
            }
            shows(&s, 3, "page", &[]);
            let rest = s.lock().ring.newest().cloned().unwrap();
            let told = b.app_state(&rest);
            assert_eq!(told.contains("\"new\""), came, "{told}");
            assert_eq!(told.is_empty(), !came, "{told}");
            let (client, start) = (s.clone(), Instant::now());
            let read = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                client.lock().elements.put(table("newest", 3));
                client.notify();
            });
            let planned = b.element_table(&rest).unwrap().unwrap().table;
            let waited = start.elapsed();
            read.join().unwrap();
            assert_eq!(planned, if came { "new" } else { "newest" });
            assert_eq!(waited >= Duration::from_millis(90), !came, "{waited:?}");
            // A usual heartbeat: the elements may have changed since the last one.
            shows(&s, 4, "page", &[]);
            let usual = s.lock().ring.newest().cloned().unwrap();
            assert_eq!(b.app_state(&usual), "");
        }
    }

    const SPUN: &[(u64, &str, &[i64])] = &[(20, "a", SPIN), (60, "b", SPIN), (100, "c", SPIN)];

    /// A spinner somewhere else does not hold the next turn up once what the
    /// line did was seen; until then, and when nobody knows that it is one, it does.
    #[test]
    fn what_moves_by_itself_does_not_hold_the_next_turn_up() {
        const BESIDE: &[(u64, &str, &[i64])] = &[
            (50, "d", TEXT), (150, "e", SPIN), (250, "f", SPIN), (350, "g", SPIN), (450, "h", SPIN), (550, "i", SPIN),
            (650, "j", SPIN), (750, "k", SPIN), (850, "l", SPIN), (950, "m", SPIN), (1050, "n", SPIN),
        ];
        let t = quiet_for(SPUN, BESIDE);
        assert!((350..700).contains(&t), "{t}");
        let t = quiet_for(&[], BESIDE);
        assert!(t >= 1050, "it only began with the line: {t}");
        // Only the spinner moves: what the line did may lie in it, or still come.
        const ONLY: &[(u64, &str, &[i64])] = &[
            (50, "d", SPIN), (250, "f", SPIN), (450, "h", SPIN), (650, "j", SPIN), (850, "l", SPIN), (1050, "n", SPIN),
        ];
        let t = quiet_for(SPUN, ONLY);
        assert!(t >= 1050, "{t}");
        // Something else goes on: that is waited for.
        const MORE: &[(u64, &str, &[i64])] = &[
            (50, "d", TEXT), (200, "e", SPIN), (300, "f", TEXT), (400, "g", SPIN), (500, "h", SPIN), (600, "i", SPIN),
        ];
        let t = quiet_for(SPUN, MORE);
        assert!((600..950).contains(&t), "{t}");
    }

    struct SlowPlanner(&'static str);
    impl crate::provider::Provider for SlowPlanner {
        fn name(&self) -> &str {
            "test:slow"
        }
        fn stream(&mut self, _: &Request) -> Result<crate::provider::Stream<'_>, CallError> {
            std::thread::sleep(Duration::from_millis(1200));
            Ok(Box::new(std::iter::once(Ok(self.0.to_string().into()))))
        }
    }

    /// Fails its first calls, then answers; keeps what each call was told.
    struct ShakyPlanner(Vec<CallError>, &'static str, Told);
    /// Each call's user message and its number of images.
    type Told = Arc<Mutex<Vec<(String, usize)>>>;
    impl crate::provider::Provider for ShakyPlanner {
        fn name(&self) -> &str {
            "test:shaky"
        }
        fn stream(&mut self, r: &Request) -> Result<crate::provider::Stream<'_>, CallError> {
            self.2.lock().unwrap().push((r.messages[1].content.clone(), r.images.len()));
            match self.0.pop() {
                Some(e) => Err(e),
                None => Ok(Box::new(std::iter::once(Ok(self.1.to_string().into())))),
            }
        }
    }

    fn shaky(errors: Vec<CallError>) -> (Brain, std::sync::mpsc::Receiver<crate::session::Out>, Told) {
        let (s, rx) = client_in("dry-run");
        let told = Told::default();
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let planner = ShakyPlanner(errors, "hm\n", told.clone());
        let mut b = Brain::new(s, Some(Box::new(planner)), decider, Arc::default());
        b.max_turns = 1;
        (b, rx, told)
    }

    /// Takes at most so many images; keeps the text and the images' widths of its call.
    struct FewImages(Option<usize>, Arc<Mutex<(String, Vec<u32>)>>);
    impl crate::provider::Provider for FewImages {
        fn name(&self) -> &str {
            "test:few"
        }
        fn max_images(&self) -> Option<usize> {
            self.0
        }
        fn stream(&mut self, r: &Request) -> Result<crate::provider::Stream<'_>, CallError> {
            *self.1.lock().unwrap() = (r.messages[1].content.clone(), r.images.iter().map(|i| i.width).collect());
            Ok(Box::new(std::iter::once(Ok("hm\n".to_string().into()))))
        }
    }

    /// Groq takes 3 images: with 3 zooms the screenshot was the one left out.
    #[test]
    fn a_model_with_an_image_limit_always_gets_the_screenshot() {
        for (limit, frames, zooms, want) in [
            (Some(3), 1, 3, (1, 2)),
            (Some(3), 3, 3, (1, 2)),
            (Some(4), 3, 3, (1, 3)),
            (Some(5), 3, 3, (2, 3)),
            (Some(3), 5, 0, (3, 0)),
            (Some(1), 2, 3, (1, 0)),
            (None, 3, 3, (3, 3)),
        ] {
            assert_eq!(images_that_fit(limit, frames, zooms), want, "{limit:?}");
        }
        for (limit, kept) in [(Some(3), 2), (Some(1), 0), (Some(4), 3), (None, 3)] {
            let (s, _rx) = client_in("dry-run");
            let screen = s.lock().ring.latest(1)[0].width;
            let told = Arc::new(Mutex::new((String::new(), vec![])));
            let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
            let mut b = Brain::new(s.clone(), Some(Box::new(FewImages(limit, told.clone()))), decider, Arc::default());
            for i in 0..3 {
                b.extra_images.push((Image { jpeg: Arc::new(vec![]), width: i, height: 1 }, format!("zoom {i}")));
            }
            b.max_turns = 1;
            b.run("open the page").unwrap();
            let (text, widths) = told.lock().unwrap().clone();
            let want: Vec<u32> = std::iter::once(screen).chain(0..kept).collect();
            assert_eq!(widths, want, "{limit:?}: the screenshot, then the zooms that fit");
            assert!(text.contains("Use image 1 for screen coordinates."), "{text}");
            for i in 0..3 {
                assert_eq!(text.contains(&format!("Image {} shows zoom {i}", i + 2)), i < kept, "{text}");
            }
            let left: Vec<String> = (kept..3).map(|i| format!("zoom {i}")).collect();
            let said = format!("Left out, since this model takes at most {} images: {}.", limit.unwrap_or(0), left.join(", "));
            assert_eq!((text.contains(&said), text.contains("Left out")), (kept < 3, kept < 3), "{text}");
        }
    }

    #[test]
    fn a_retried_turn_is_told_all_the_failed_one_was_and_the_user_sees_why() {
        let (mut b, rx, told) = shaky(vec![CallError::dropped("network error (reset)")]);
        b.feedback.push("click 1 2 did not run".into());
        b.repeat_warning = Some("You wrote exactly the same".into());
        b.changes_checked = b.s.lock().ring.changes;
        let zoom = Image { jpeg: Arc::new(vec![]), width: 10, height: 10 };
        b.extra_images.push((zoom, "a zoom".into()));
        let r = b.run("open the page").unwrap();
        assert_eq!((r.status.as_str(), r.turns), ("max_turns", 1), "{r:?}");
        let told = told.lock().unwrap();
        assert_eq!(told.len(), 2);
        for part in ["click 1 2 did not run", "You wrote exactly the same", "shows a zoom", "Turn 1 of"] {
            assert_eq!((told[0].0.matches(part).count(), told[1].0.matches(part).count()), (1, 1), "{part}: {}", told[1].0);
        }
        assert_eq!(told[0].1, told[1].1, "the zoom is sent again");
        let details: Vec<Value> = rx
            .try_iter()
            .filter_map(|out| match out {
                crate::session::Out::Text(t) => serde_json::from_str::<Value>(&t).ok(),
                _ => None,
            })
            .filter(|m| m["type"] == ev::LABEL_UPDATED)
            .map(|m| m["data"]["detail"].clone())
            .collect();
        let detail = json!("The connection to the model failed. Trying again (1 of 2)");
        assert!(details.windows(2).any(|d| d[0] == detail && d[1].is_null()), "{details:?}");
    }

    #[test]
    fn cut_replies_in_a_row_end_the_task_and_say_why() {
        let (mut b, _rx, _) = shaky(vec![]);
        let mut after = |turns: &[(Option<Cut>, bool)]| {
            b.cuts.clear();
            let mut r = RunResult::new("max_turns");
            let ends: Vec<bool> = turns
                .iter()
                .map(|(cut, stopped)| {
                    b.turn_cut = *cut;
                    b.always_cut(*stopped, &mut r)
                })
                .collect();
            (ends.iter().position(|e| *e).map(|i| i + 1), r.summary)
        };
        let (length, closed, blocked) = ((Some(Cut::Length), false), (Some(Cut::Closed), false), (Some(Cut::Blocked), false));
        for (turns, says) in [
            ([length; 3], "length limit 3 times in a row"),
            ([closed; 3], "the connection to the model keeps breaking"),
            ([blocked; 3], "content filter stopped the reply 3 times"),
            ([length, length, blocked], "the model's last 3 replies were cut off"),
        ] {
            let (end, summary) = after(&turns);
            assert!(end == Some(3) && summary.contains(says), "{end:?} {summary}");
        }
        assert_eq!(after(&[closed, closed, (None, false), closed, closed]).0, None, "a whole reply starts it again");
        assert_eq!(after(&[closed, (None, true), closed, closed]).0, Some(4), "a stopped turn says nothing");
        // A cut reply is no talk: two of those and a cut one end nothing.
        let mut r = RunResult::new("max_turns");
        let talks = [None, None, Some(Cut::Length), None].map(|c| {
            b.turn_cut = c;
            b.only_talks(0, false, &mut r)
        });
        assert_eq!(talks, [false, false, false, true]);
    }

    #[test]
    fn the_user_is_told_that_the_task_goes_on_after_a_lost_connection() {
        let (mut b, rx, _) = shaky(vec![]);
        let start = Instant::now();
        assert!(b.wait_to_go_on().is_ok());
        assert!(start.elapsed() >= RETRY_WAITS[0]);
        b.retry_over();
        let details: Vec<Value> = rx
            .try_iter()
            .filter_map(|out| match out {
                crate::session::Out::Text(t) => serde_json::from_str::<Value>(&t).ok(),
                _ => None,
            })
            .filter(|m| m["type"] == ev::LABEL_UPDATED)
            .map(|m| m["data"]["detail"].clone())
            .collect();
        // The first is the session's own label.
        assert_eq!(details[1..], [json!("The connection to the model was lost. Going on with the next step"), Value::Null]);
        b.cancel.store(true, Ordering::SeqCst);
        assert!(b.wait_to_go_on().is_err(), "a stop ends it");
    }

    #[test]
    fn a_retry_the_time_limit_leaves_no_room_for_is_not_made() {
        let (mut b, _rx, told) = shaky(vec![CallError::dropped("timed out")]);
        b.max_seconds = 0.9;
        let r = b.run("open the page").unwrap();
        assert_eq!((r.status.as_str(), r.failed_model.as_str(), told.lock().unwrap().len()), ("error", "test:shaky", 1), "{r:?}");
    }

    #[test]
    fn a_stop_ends_the_wait_before_a_retry() {
        let slow = CallError { status: Some(429), retry_after: Some(RETRY_AFTER_MAX), ..Default::default() };
        let (mut b, _rx, told) = shaky(vec![slow]);
        let cancel = b.cancel.clone();
        let stop = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500)); // the first call failed long before
            cancel.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        assert!(b.run("open the page").is_err());
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        assert_eq!(told.lock().unwrap().len(), 1);
        stop.join().unwrap();
    }

    #[test]
    fn a_failed_call_is_made_again_at_most_twice_and_never_after_a_long_wait() {
        let http = |status, after: Option<u64>| CallError {
            text: "HTTP".into(),
            status: Some(status),
            retry_after: after.map(Duration::from_secs),
            ..Default::default()
        };
        let secs = |e: &CallError, n| retry_wait(e, n).map(|d| d.as_secs());
        assert_eq!([0, 1, 2].map(|n| secs(&http(503, None), n)), [Some(1), Some(3), None]);
        assert_eq!([0, 1].map(|n| secs(&http(429, Some(2)), n)), [Some(2), Some(3)]);
        assert_eq!((secs(&http(429, Some(10)), 0), secs(&http(429, Some(11)), 0), secs(&http(400, None), 0)), (Some(10), None, None));
        assert_eq!(gave_up(&http(400, Some(60)), 0), "HTTP");
        assert_eq!(gave_up(&http(503, None), 2), "HTTP (tried 3 times)");
        let long = RunResult {
            error: gave_up(&CallError::dropped("x ".repeat(400)), 2),
            failed_model: "openrouter:some-company/some-long-model-name".into(),
            ..RunResult::new("error")
        };
        assert!(failure_message(&long).ends_with("(tried 3 times)"), "{}", failure_message(&long));
        assert!(gave_up(&http(503, Some(90)), 1).starts_with("the model service is not available and asks to wait 90 seconds."));
        assert!(gave_up(&http(429, Some(3601)), 0).starts_with("the model service is limiting requests and asks to wait 61 minutes."));
    }

    /// Its turn is stopped by the needs_replan watch before the first line.
    struct ReplannedPlanner(Arc<Mutex<Replan>>, Arc<Mutex<Vec<String>>>);
    impl crate::provider::Provider for ReplannedPlanner {
        fn name(&self) -> &str {
            "test:replanned"
        }
        fn stream(&mut self, r: &Request) -> Result<crate::provider::Stream<'_>, CallError> {
            self.1.lock().unwrap().push(format!("{:?}", r.messages));
            let mut watch = self.0.lock().unwrap();
            watch.fired = true;
            watch.feedback.push("The screen changed unexpectedly; re-plan from the new screenshot.".into());
            Ok(Box::new(std::iter::once(Ok("click 10 10\n".to_string().into()))))
        }
    }

    #[test]
    fn a_replan_before_the_first_line_is_not_a_model_that_only_talks() {
        let (s, rx) = client_in("background");
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let mut b = Brain::new(s, None, decider, Arc::default());
        let told = Arc::new(Mutex::new(vec![]));
        b.provider = Some(Box::new(ReplannedPlanner(b.replan.clone().expect("a watch"), told.clone())));
        b.max_turns = TALK_TURNS + 1;
        let r = b.run("open the page").unwrap();
        assert_eq!(r.status, "max_turns", "{r:?}");
        assert_eq!(sent_lines(&rx), Vec::<String>::new());
        let told = told.lock().unwrap();
        assert_eq!(told.len(), TALK_TURNS as usize + 1);
        assert!(told[1].contains("The screen changed unexpectedly"), "{}", told[1]);
        assert!(!told[1].contains("no valid command lines") && !told[1].contains("The user interrupted"), "{}", told[1]);
    }

    /// A click into a text field shows a caret and nothing else: the wait for
    /// the screen ends with that frame, which still is no screen change.
    #[test]
    fn a_caret_ends_the_wait_after_a_click_but_is_no_screen_change() {
        // An hour to react: only the frame can end the wait. If it does not, the stop does.
        let (s, _rx) = client_waiting("background", 3600.0);
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut b = Brain::new(s.clone(), None, decider, cancel.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(20));
            cancel.store(true, Ordering::SeqCst);
        });
        let mut click = |seq: u64, jpeg: &[u8], rect: &[i64]| {
            let t = s.now();
            let changes = {
                let mut st = s.lock();
                let newest = st.ring.seq;
                st.ring.told(newest, None);
                let changes = st.ring.changes;
                st.ring.push(crate::frames::tests::frame(seq, t + 0.001, jpeg, true));
                changes
            };
            (b.last_dispatch_t, b.last_mutating, b.changes_at_mutation) = (Some(t), Some(parsed("click 200 300")), changes);
            // What changed is said a little after the pixels came.
            let (client, rect) = (s.clone(), rect.to_vec());
            let meta = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                client.lock().ring.told(seq, Some(&rect));
            });
            assert!(!b.settle().expect("the frame did not end the wait"));
            meta.join().unwrap();
            assert!(b.feedback.is_empty(), "{:?}", b.feedback);
            s.lock().ring.changes - changes
        };
        assert_eq!(click(2, b"a window", &[0, 0, 900, 700]), 1, "counted before the wait returns");
        assert_eq!(click(3, b"a caret", &[]), 0, "a heartbeat");
    }

    /// The change a click made comes after the turn was checked: it counts at
    /// the next look, whenever that is, for the repeats and for the turns
    /// that changed nothing.
    #[test]
    fn a_late_change_is_counted_by_the_next_look() {
        let (s, _rx) = client_in("background");
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let mut b = Brain::new(s.clone(), None, decider, Arc::default());
        let next = parsed("click 900 700");
        let page = || s.lock().ring.changes += 1;
        let mut result = RunResult::new("max_turns");
        b.changes_checked = s.lock().ring.changes;
        for turn in 0..3 * STILL_TURNS {
            (b.turn_actions, b.turn_shown, b.repeat_blocked) = (vec![], vec![], vec![]);
            assert!(!b.repeats(&next).unwrap(), "turn {turn}: it would be skipped");
            assert!(!b.goes_nowhere(&mut result).unwrap(), "turn {turn}: {result:?}");
            page();
            if turn % 2 == 0 {
                // Before the next prompt is built; else while the model writes.
                b.moved();
                assert_eq!(b.repeat_warning, None, "turn {turn}");
            }
        }
        // While nothing comes, the third copy is skipped, and that ends the task.
        b.moved();
        b.prev_actions.clear();
        for (turn, skipped) in [false, false, true].into_iter().enumerate() {
            (b.turn_actions, b.turn_shown) = (vec![], vec![]);
            assert_eq!(b.repeats(&next).unwrap(), skipped, "{turn}");
            b.repeat_blocked = if skipped { vec!["click 900 700".into()] } else { vec![] };
            assert_eq!(b.goes_nowhere(&mut result).unwrap(), skipped, "{turn}");
        }
        assert_eq!(result.status, "stuck");
    }

    /// Pixels that come after the acknowledgement but were captured before the
    /// line: the metadata says so, and the wait goes on.
    #[test]
    fn a_frame_captured_before_the_line_does_not_end_the_wait() {
        let (s, _rx) = client_waiting("background", 3600.0);
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut b = Brain::new(s.clone(), None, decider, cancel.clone());
        let t = s.now();
        (b.last_dispatch_t, b.last_dispatch_client_t) = (Some(t), Some(2.0));
        let newest = s.lock().ring.seq;
        s.lock().ring.told(newest, None);
        let client = s.clone();
        std::thread::spawn(move || {
            for (seq, captured) in [(2, 1.0), (3, 3.0)] {
                client.lock().ring.push(crate::frames::tests::frame(seq, client.now(), &[seq as u8], true));
                std::thread::sleep(Duration::from_millis(20));
                let mut st = client.lock();
                st.ring.get_mut(seq).unwrap().captured = Some(captured);
                st.ring.told(seq, Some(&[0, 0, 900, 700]));
                drop(st);
                std::thread::sleep(Duration::from_millis(100));
            }
            std::thread::sleep(Duration::from_secs(20));
            cancel.store(true, Ordering::SeqCst);
        });
        b.settle().expect("the second frame did not end the wait");
        assert_eq!(s.lock().ring.seq, 3);
    }

    /// 1280 x 720 with an 8 x 8 mark at `at`.
    fn picture(at: (usize, usize), luma: u8) -> Vec<u8> {
        let mut data = vec![200u8; 1280 * 720 * 3];
        for y in at.1..at.1 + 8 {
            data[(y * 1280 + at.0) * 3..(y * 1280 + at.0 + 8) * 3].fill(luma);
        }
        crate::image::encode(&crate::image::Rgb { width: 1280, height: 720, data }, 80)
    }

    /// `dispatch.stale`: an old frame is compared round the line's points only.
    #[test]
    fn a_late_line_is_stale_only_when_its_target_changed() {
        let stale = |line: &str, at: (usize, usize), age: f64| {
            let (s, _rx) = client_in("background");
            // Drawn first: that takes a while, and the frame ages meanwhile.
            let (was, is) = (picture(at, 200), picture(at, 0));
            let now = s.now();
            let old = crate::frames::tests::frame(2, now - age, &was, true);
            let new = crate::frames::tests::frame(3, now, &is, true);
            s.lock().ring.push(old.clone());
            s.lock().ring.push(new);
            let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
            Brain::new(s, None, decider, Arc::default()).stale(&parsed(line), &old)
        };
        assert!(!stale("click 640 400", (100, 100), 5.0), "a clock far from it");
        assert!(stale("click 640 400", (636, 396), 5.0), "right under it");
        assert!(!stale("click 640 400", (636, 396), 1.0), "a fresh frame is not compared");
        // A drag: the box round both its ends.
        assert!(stale("drag 200 200 600 600", (400, 400), 5.0));
        assert!(!stale("drag 200 200 600 600", (800, 400), 5.0));
        // At the edge, part of the box lies outside the picture.
        assert!(stale("click 1279 719", (1270, 710), 5.0));
        assert!(!stale("click 0 0", (100, 100), 5.0));
        // Posts nothing, or no place on screen.
        assert!(!stale("inspect 600 380 80 80", (636, 396), 5.0) && !stale("press return", (636, 396), 5.0));
    }

    #[test]
    fn a_frame_that_cannot_be_compared_is_stale() {
        let (s, _rx) = client_in("background");
        let now = s.now();
        let old = crate::frames::tests::frame(2, now - 5.0, &picture((0, 0), 200), true);
        s.lock().ring.push(old.clone());
        let decider = crate::decider::get_decider("fake", &s.cfg).unwrap();
        let b = Brain::new(s.clone(), None, decider, Arc::default());
        let click = parsed("click 640 400");
        s.lock().ring.push(crate::frames::tests::frame(3, now, b"not a picture", true));
        assert!(b.stale(&click, &old));
        let mut other = crate::frames::tests::frame(4, now, &old.jpeg, false);
        other.display = 2;
        s.lock().ring.push(other);
        assert!(b.stale(&click, &old), "another monitor");
        s.lock().ring.push(crate::frames::tests::frame(5, now, &old.jpeg, false));
        assert!(!b.stale(&click, &old), "the same picture");
    }

    struct SlowDecider(f64);
    impl Decider for SlowDecider {
        fn name(&self) -> &str {
            "slow"
        }
        fn decide(
            &mut self,
            _: &[crate::decider::Question],
            _: &str,
            _: &[crate::provider::Image],
            _: Option<Duration>,
        ) -> Result<Vec<crate::decider::Answer>, crate::decider::DecideError> {
            std::thread::sleep(Duration::from_millis(1500));
            Ok(vec![crate::decider::Answer {
                name: "step_done".into(),
                probability: Some(self.0),
                choice: None,
                probabilities: None,
                score: None,
                latency_ms: 1500.0,
                backend: "slow".into(),
                confidence: None,
            }])
        }
    }

    /// The check whether the task is done and the plan of the next step used
    /// to take turns: 1.5 s and then 1.2 s here. They run together, and
    /// nothing planned runs before the check has spoken.
    #[test]
    fn the_done_check_runs_while_the_next_step_is_planned() {
        for (p, status) in [(0.95, "done"), (0.1, "max_turns")] {
            let (s, rx) = client_in("background");
            s.lock().ring.push(crate::frames::tests::frame(1, 0.0, b"one", true));
            let words = if p > 0.5 { "click 10 10\n" } else { "I am only talking.\n" };
            let mut b = Brain::new(s, Some(Box::new(SlowPlanner(words))), Box::new(SlowDecider(p)), Arc::default());
            (b.turn_mutated, b.max_turns) = (true, 1);
            let start = Instant::now();
            let r = b.run("book it").unwrap();
            let took = start.elapsed().as_millis();
            assert_eq!(r.status, status, "{r:?}");
            assert_eq!(sent_lines(&rx), Vec::<String>::new(), "nothing ran");
            assert_eq!(b.decider.name(), "slow", "it has its decider back");
            assert!(took < 2600, "{status}: {took} ms");
        }
    }
}
