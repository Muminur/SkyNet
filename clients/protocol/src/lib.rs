//! Client <-> brain wire contract, v1, shared by the Rust clients and the
//! Rust brain. The source of truth is `protocol/skynet-protocol.v1.json`;
//! `clients/core/tests/spec.rs` checks the client side of this file against
//! it and `clients/protocol/tests/spec.rs` the brain side ([`brain`]).
//!
//! The client payload types below are what the Windows and Linux clients
//! send (a subset of each schema). [`brain`] holds what the brain receives:
//! every field of every client-to-brain payload.

pub mod brain;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SESSION_PATH: &str = "/v1/session";
pub const DEFAULT_BRAIN_URL: &str = "ws://127.0.0.1:8765/v1/session";

pub mod ev {
    // client -> brain
    pub const SESSION_CREATE: &str = "session.create";
    pub const INPUT_TEXT_APPEND: &str = "input.text.append";
    pub const INPUT_AUDIO_END: &str = "input.audio.end";
    pub const COMMAND_RESULTS: &str = "computer.command.results";
    pub const INPUT_NACK: &str = "computer.input.nack";
    pub const TASK_ACTIVATE: &str = "task.activate";
    pub const TASK_DISMISS: &str = "task.dismiss";
    pub const TASK_FINISH: &str = "task.finish";
    pub const CONFIRM_REPLY: &str = "confirm.reply";
    pub const CLIENT_STATE: &str = "client.state";
    pub const FRAME_META: &str = "media.frame.meta";
    pub const LIVE_START: &str = "live.start";
    pub const LIVE_STOP: &str = "live.stop";
    pub const AX_RESULT: &str = "ax.result";
    pub const AX_ELEMENTS: &str = "ax.elements";
    /// macOS app companion events; this skeleton does not send them yet.
    pub const MEMORY_SET: &str = "memory.set";
    pub const ROUTINES_SET: &str = "routines.set";
    pub const ANSWER_INSERT: &str = "answer.insert";
    /// TODO(draw): drawing feedback (docs/draw.md); sent only by clients with
    /// the `draw` capability, which this client does not have yet.
    pub const DRAW_EVENT: &str = "draw.event";
    // brain -> client
    pub const SESSION_CREATED: &str = "session.created";
    pub const LABEL_UPDATED: &str = "computer.label.updated";
    pub const COMMANDS: &str = "computer.commands";
    pub const SAFETY_STARTED: &str = "computer.safety.started";
    pub const SAFETY_FINISHED: &str = "computer.safety.finished";
    pub const CONFIRM_REQUEST: &str = "confirm.request";
    pub const INK_DRAW: &str = "ink.draw";
    pub const SAY: &str = "say";
    pub const TASK_UPDATED: &str = "task.updated";
    pub const CLOCK_REPORT: &str = "clock.report";
    pub const ERROR: &str = "error";
    pub const LIVE_STATE: &str = "live.state";
    pub const LIVE_TRANSCRIPT: &str = "live.transcript";
    pub const LIVE_ACTIVITY: &str = "live.activity";
    pub const AX_QUERY: &str = "ax.query";
}

pub const CLIENT_TO_BRAIN: [&str; 19] = [
    ev::SESSION_CREATE,
    ev::INPUT_TEXT_APPEND,
    ev::INPUT_AUDIO_END,
    ev::COMMAND_RESULTS,
    ev::INPUT_NACK,
    ev::TASK_ACTIVATE,
    ev::TASK_DISMISS,
    ev::TASK_FINISH,
    ev::CONFIRM_REPLY,
    ev::CLIENT_STATE,
    ev::FRAME_META,
    ev::LIVE_START,
    ev::LIVE_STOP,
    ev::AX_RESULT,
    ev::AX_ELEMENTS,
    ev::MEMORY_SET,
    ev::ROUTINES_SET,
    ev::ANSWER_INSERT,
    ev::DRAW_EVENT,
];
pub const BRAIN_TO_CLIENT: [&str; 15] = [
    ev::SESSION_CREATED,
    ev::LABEL_UPDATED,
    ev::COMMANDS,
    ev::SAFETY_STARTED,
    ev::SAFETY_FINISHED,
    ev::CONFIRM_REQUEST,
    ev::INK_DRAW,
    ev::SAY,
    ev::TASK_UPDATED,
    ev::CLOCK_REPORT,
    ev::ERROR,
    ev::LIVE_STATE,
    ev::LIVE_TRANSCRIPT,
    ev::LIVE_ACTIVITY,
    ev::AX_QUERY,
];

/// A client that can tell whether the focus is a password field: it answers
/// an `ax.query` with `focus: true` with [`AxResult::focus`].
pub const CAP_FOCUS_KIND: &str = "focus.kind";

/// Capabilities this skeleton implements. `live` and `voice.out` come later.
pub const CAPABILITIES: [&str; 3] = ["ax.query", "ax.elements", CAP_FOCUS_KIND];

/// What the client's password-field floor would decide for the focus at the
/// instant it was asked: a password field, not one, or it could not check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusKind {
    Password,
    Plain,
    Unknown,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Plan every event, post nothing. The default.
    #[default]
    DryRun,
    /// Act on the bound target app only, without the user's pointer.
    Background,
    /// Post real input; needs explicit drive consent.
    Drive,
    /// Explain, point and draw; never act. The client refuses every
    /// input-posting command itself, whatever the brain sends.
    Guide,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::DryRun => "dry-run",
            Mode::Background => "background",
            Mode::Drive => "drive",
            Mode::Guide => "guide",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "dry-run" => Some(Mode::DryRun),
            "background" => Some(Mode::Background),
            "drive" => Some(Mode::Drive),
            "guide" => Some(Mode::Guide),
            _ => None,
        }
    }
    /// Modes where nothing is ever posted to an app.
    pub fn posts_nothing(self) -> bool {
        matches!(self, Mode::DryRun | Mode::Guide)
    }
}

/// `platform` in session.create: which keyboard the planner writes for
/// (ctrl shortcuts on Windows and Linux, cmd on macOS).
pub const PLATFORMS: [&str; 3] = ["macos", "windows", "linux"];

/// The platform a client binary declares, from its name: "skynet-windows/…"
/// is windows, "skynet-linux/…" linux. Other names (tests) declare none and
/// the brain assumes macOS.
pub fn platform_of(client_name: &str) -> Option<&'static str> {
    let base = client_name.split('/').next().unwrap_or_default();
    match base {
        "skynet-windows" => Some("windows"),
        "skynet-linux" => Some("linux"),
        _ => None,
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Envelope {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default)]
    pub ts: f64,
    pub data: Value,
}

// ------------------------------------------------------------------ client -> brain

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    pub width_pt: f64,
    pub height_pt: f64,
    pub scale: f64,
    pub origin: [f64; 2],
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SessionCreate {
    pub client: String,
    pub displays: Vec<DisplayInfo>,
    pub modes: Vec<Mode>,
    pub mode: Mode,
    pub input_backend: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_app: Option<String>,
    pub capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drive_consent: Option<bool>,
    /// macos, windows or linux; absent: the brain assumes its own OS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FrameMeta {
    pub seq: u32,
    pub width: u32,
    pub height: u32,
    pub display: u32,
    pub scale: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_rect: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<[f64; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows: Option<u32>,
    /// When the pixels were captured (session clock, never after the frame's
    /// ts). The brain counts a frame captured after a command's `at` as
    /// showing it, even when the frame arrives before the acknowledgement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured: Option<f64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CommandResult {
    pub cmd_id: String,
    pub ok: bool,
    pub at: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<Value>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CommandResults {
    pub results: Vec<CommandResult>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum NackScope {
    UserInput,
    Escape,
    Permission,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct InputNack {
    pub scope: NackScope,
    pub cmd_ids: Vec<String>,
    pub released: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ConfirmReply {
    pub confirm_id: String,
    pub approved: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// The element the control keys would reach: its role and name, never a value.
/// A password field is [`AxFocus::PASSWORD`] with an empty title.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AxFocus {
    pub role: String,
    pub title: String,
    /// The last command run when the focus was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_cmd: Option<String>,
    /// The client's own word for this very element (`WireCommand::expect_focus`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl AxFocus {
    pub const PASSWORD: &str = "password";
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ClientState {
    pub held: Vec<String>,
    /// The target's name when it is frontmost, else null: never another app's name.
    pub frontmost_app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drive_consent: Option<bool>,
    /// None: the focus is unknown, or in another app than the target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ax_focus: Option<AxFocus>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct AxElement {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// `Some(true)` for a field whose text was not read, so it may hold some; omitted otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    /// `Some(false)` for a disabled element; omitted when enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AxElements {
    pub table: String,
    pub frame_seq: u32,
    pub frame: [u32; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elements: Option<Vec<AxElement>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unchanged: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AxResult {
    pub query_id: String,
    pub app: Option<String>,
    pub elements: Vec<AxElement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<[u32; 2]>,
    /// Only in the answer to a query with `focus: true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<FocusKind>,
}

// ------------------------------------------------------------------ brain -> client

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SessionCreated {
    pub session: String,
    pub brain: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub decider: Option<String>,
    /// The brain reads the pointer of a request and takes a `client.state`
    /// without one. An older brain refuses what it does not know, so it gets neither.
    #[serde(default)]
    pub request_pointer: bool,
    /// The brain sends `WireCommand::expect_focus`. Only such a brain is told
    /// of an ordinary focus: another would press Return on an old report.
    #[serde(default)]
    pub expect_focus: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct LabelUpdated {
    pub label: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Target {
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub display: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ElementRef {
    pub table: String,
    pub n: u32,
}

/// A client's refusal of a line that would type keys or text into a
/// password field without `WireCommand::secure_ok`. Nothing was posted. Same
/// family as the element refusal (`bad_command: secure text fields are never
/// read or typed by element`): it stops a task, unless the brain asks the
/// user and sends the line again with `secure_ok`.
pub const SECURE_FIELD_KEYS: &str =
    "bad_command: secure text fields are never typed into without the user's confirmation";

/// The start every refusal of the secure-field family shares.
pub const SECURE_FIELD_PREFIX: &str = "bad_command: secure text fields are never";

/// The client could not check whether the focus is a password field (UI
/// Automation failed, timed out or found no focus): it refuses as for
/// [`SECURE_FIELD_KEYS`], and the brain asks with [`CONFIRM_SECURE_UNCHECKED`].
pub const SECURE_FIELD_UNCHECKED: &str =
    "bad_command: secure text fields are never typed into unchecked: SkyNet could not check whether this is a password field";

/// A `type #N` or `press #N` on an element that is a password field. Never
/// confirmed: the brain tells the model to click the field and type.
pub const SECURE_FIELD_ELEMENT: &str = "bad_command: secure text fields are never read or typed by element";

/// A line sent with `secure_ok` while the focus is now known not to be a
/// password field. Nothing was posted for the part it refused.
pub const NOT_SECURE_FIELD: &str =
    "bad_command: not a password field: the line was confirmed for a password field and the focus is not one now";

/// The refusal of a line whose `WireCommand::expect_focus` has the focus no
/// more, or is not known to. Nothing was posted from there on; the brain asks
/// the user, as for an unknown focus.
pub const FOCUS_CHANGED: &str = "focus_changed: the keyboard focus is not known to be where it was, so nothing was sent";

/// The focus moved, or is no longer known, while text was typed: the rest was
/// not. `CommandResult.observed.typed` counts what was.
pub const FOCUS_MOVED: &str = "focus_moved: the keyboard focus moved while the text was typed, so only a part of it was typed";

/// Capability of a client that tells the focus with an `AxFocus::id`, or not at
/// all: the brain then counts on nothing else for what a Return presses.
pub const CAP_FOCUS_ID: &str = "focus.id";

/// Keyboard-layout refusals of a key: fixed sentences, the key is never echoed.
pub const KEY_NOT_ON_LAYOUT: &str =
    "bad_command: that key is not on the target's keyboard layout; use type for the character";
pub const KEY_NEEDS_MODIFIER: &str =
    "bad_command: that key needs a modifier on the target's keyboard layout; use type for the character";
pub const KEY_NEEDS_LAYOUT: &str = "bad_command: that key needs the target's keyboard layout";

/// Confirm reasons of the password-field pill.
pub const CONFIRM_SECURE_ENTRY: &str = "enters text into a password field";
pub const CONFIRM_SECURE_UNCHECKED: &str = "SkyNet could not check whether this is a password field";

/// What stands for keys or text that went, or may go, into a password field.
pub const PASSWORD_MASK: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

/// Typed texts shorter than this are never learned as secrets to scrub: they
/// would blank ordinary words.
pub const MIN_SECRET_CHARS: usize = 3;

/// A refusal of the secure-field family: nothing was posted for it.
pub fn secure_refusal(error: &str) -> bool {
    error.starts_with(SECURE_FIELD_PREFIX)
}

/// Whether `text` names `part` (case ignored) as a token of its own: a word
/// (`part` of letters and digits, between non-alphanumeric characters) or,
/// for any other `part`, between spaces, quotes or the ends of `text`. For
/// keys or text too short to replace in place: a message that merely holds
/// the letters ("dangerous" holds "a") does not name them.
pub fn names_token(text: &str, part: &str) -> bool {
    let (text, part) = (text.to_lowercase(), part.to_lowercase());
    !token_spans(&text, &part).is_empty()
}

/// `text` with every place it names `part` as a token of its own
/// (`names_token`, case kept) replaced by `with`.
pub fn replace_token(text: &str, part: &str, with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (i, end) in token_spans(text, part) {
        out.push_str(&text[at..i]);
        out.push_str(with);
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

/// The byte spans where `text` holds `part` as a token of its own.
fn token_spans(text: &str, part: &str) -> Vec<(usize, usize)> {
    if part.trim().is_empty() {
        return vec![];
    }
    let word = part.chars().all(char::is_alphanumeric);
    let edge = |c: Option<char>| match c {
        None => true,
        Some(c) if word => !c.is_alphanumeric(),
        Some(c) => c.is_whitespace() || matches!(c, '"' | '\'' | '`'),
    };
    text.match_indices(part)
        .map(|(i, m)| (i, i + m.len()))
        .filter(|(i, end)| edge(text[..*i].chars().next_back()) && edge(text[*end..].chars().next()))
        .collect()
}

/// A refusal that says the field IS a password field ([`SECURE_FIELD_KEYS`],
/// [`SECURE_FIELD_ELEMENT`]); not one that could not check
/// ([`SECURE_FIELD_UNCHECKED`]). Only these, or a yes to
/// [`CONFIRM_SECURE_ENTRY`], teach that a text is a password.
pub fn password_refusal(error: &str) -> bool {
    error.starts_with(SECURE_FIELD_KEYS) || error.starts_with(SECURE_FIELD_ELEMENT)
}

/// Fixed `bad_command` sentences of the Rust clients (core and windows) that
/// carry no part of the line: safe to show or keep as they are.
pub const SAFE_BAD_COMMANDS: [&str; 32] = [
    FOCUS_CHANGED,
    FOCUS_MOVED,
    SECURE_FIELD_KEYS,
    SECURE_FIELD_UNCHECKED,
    SECURE_FIELD_ELEMENT,
    NOT_SECURE_FIELD,
    KEY_NOT_ON_LAYOUT,
    KEY_NEEDS_MODIFIER,
    KEY_NEEDS_LAYOUT,
    "bad_command: shortcuts with modifiers need drive mode on Windows",
    "bad_command: release Shift, Ctrl, Alt and Win before SkyNet types",
    "bad_command: element takes no text",
    "bad_command: nothing is posted in this mode",
    "bad_command: could not read the current field value",
    "bad_command: element has no press action",
    "bad_command: the field is read-only",
    "bad_command: the field takes digits only",
    "bad_command: the field is not on the screen",
    "bad_command: no point for the click",
    "bad_command: no point for the scroll",
    "bad_command: point outside the frame",
    "bad_command: guide mode never acts",
    "bad_command: drive needs consent",
    "bad_command: stopped by the user",
    "bad_command: interrupted by the user",
    "bad_command: not a drawing",
    "bad_command: copy came without a picture",
    "bad_command: this client cannot open apps or folders yet",
    "bad_command: element line without a table",
    "bad_command: element id differs from the table reference",
    "bad_command: that key name is not a Windows key",
    "bad_command: that key name is not a Linux key",
];

/// Client error codes whose messages the clients write without any part of
/// the line: kept whole.
const SAFE_ERROR_CODES: [&str; 12] = [
    "stale_target",
    "no_frame_mapping",
    "no_target_app",
    "off_target_window",
    "off_target_app",
    "off_target_element",
    "element_disabled",
    "background_focus",
    "selection_unverified",
    "interrupted",
    "input",
    "uia",
];

/// The point, or the window keys would go to, is not the target app's. Bare,
/// from an older Windows client, it may also come part way through a line.
pub const OFF_TARGET: &str = "off_target_window";
/// [`OFF_TARGET`] from a client that knows no part of the line went out.
pub const OFF_TARGET_UNSENT: &str = "off_target_window: nothing was sent to the app";

/// A client error as it may be shown or kept for a line that enters keys or
/// text: a fixed sentence or a known code's message as it is, else only
/// `bad_command`, else `failed`. Never the typed text.
pub fn safe_key_error(error: &str) -> String {
    if SAFE_BAD_COMMANDS.contains(&error) {
        return error.to_string();
    }
    let code = error.split(':').next().unwrap_or_default();
    if SAFE_ERROR_CODES.contains(&code) {
        return error.to_string();
    }
    if code == "bad_command" { "bad_command".into() } else { "failed".into() }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct WireCommand {
    pub cmd_id: String,
    pub line: String,
    #[serde(default)]
    pub seq: Option<u32>,
    #[serde(default)]
    pub frame_seq: Option<u32>,
    #[serde(default)]
    pub mode: Option<Mode>,
    #[serde(default)]
    pub target: Option<Target>,
    #[serde(default)]
    pub element: Option<ElementRef>,
    /// The user confirmed this line, in the confirm pill, as keys typed into
    /// a password field. Without it the client never posts keys or text to
    /// a password field: it refuses the line with [`SECURE_FIELD_KEYS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure_ok: Option<bool>,
    /// `AxFocus::id`: nobody was asked about this line because that element
    /// had the focus. The client looks again right before it posts, and
    /// refuses with [`FOCUS_CHANGED`] when another has it or it cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_focus: Option<String>,
    /// Only with `copy X Y W H`: that region of the frame, cut by the brain,
    /// for the clipboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<CopyImage>,
}

/// `WireCommand.image`: a base64 PNG and its size.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CopyImage {
    pub png: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Commands {
    pub cmds: Vec<WireCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_seq: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ConfirmRequest {
    pub confirm_id: String,
    #[serde(default)]
    pub cmd_id: Option<String>,
    pub summary: String,
    pub countdown_s: f64,
    /// Why the safety gate asks ("deletes: ctrl+backspace"). Clients fill it
    /// from the `computer.safety.finished` that comes just before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Say {
    pub text: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ErrorEvent {
    pub code: String,
    pub message: String,
    /// More for a client to act on. With the Demo model's refusal
    /// (`dry_run_only`): the providers whose key the brain has, comma
    /// separated (`openai,gemini`); never a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AxQuery {
    pub query_id: String,
    #[serde(default)]
    pub app: Option<String>,
    /// Asks only for the focus kind (needs [`CAP_FOCUS_KIND`]): the answer
    /// holds no elements and [`AxResult::focus`].
    #[serde(default)]
    pub focus: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TaskUpdated {
    pub task_id: Value,
    pub state: String,
    pub title: String,
    /// The task's notes: a list, or one string from older brains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<Value>,
    /// "user" (typed, spoken or re-activated) or "model"; memory keeps only user tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// The six clocks of one command, in ms (None: not measured).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct ClockReport {
    pub cmd_id: String,
    #[serde(default)]
    pub obs: Option<f64>,
    #[serde(default)]
    pub net: Option<f64>,
    #[serde(default)]
    pub inf: Option<f64>,
    #[serde(default)]
    pub line: Option<f64>,
    #[serde(default)]
    pub disp: Option<f64>,
    #[serde(default)]
    pub app: Option<f64>,
    #[serde(default)]
    pub fb: Option<f64>,
}

/// A decoded brain event. Events this skeleton does not act on stay `Other`.
#[derive(Debug, Clone, PartialEq)]
pub enum BrainEvent {
    SessionCreated(SessionCreated),
    Label(LabelUpdated),
    Commands(Commands),
    ConfirmRequest(ConfirmRequest),
    Say(Say),
    Error(ErrorEvent),
    AxQuery(AxQuery),
    TaskUpdated(TaskUpdated),
    Clock(ClockReport),
    Other(String),
}

impl BrainEvent {
    pub fn parse(text: &str) -> Result<BrainEvent, String> {
        let env: Envelope = serde_json::from_str(text).map_err(|e| format!("bad envelope: {e}"))?;
        fn data<T: serde::de::DeserializeOwned>(env: &Envelope) -> Result<T, String> {
            serde_json::from_value(env.data.clone()).map_err(|e| format!("bad {} data: {e}", env.kind))
        }
        Ok(match env.kind.as_str() {
            ev::SESSION_CREATED => BrainEvent::SessionCreated(data(&env)?),
            ev::LABEL_UPDATED => BrainEvent::Label(data(&env)?),
            ev::COMMANDS => {
                let mut batch: Commands = data(&env)?;
                // As on Swift, the batch supplies only missing frame references.
                // The session still handles legacy seq and validates the mapping.
                if let Some(seq) = batch.frame_seq {
                    for cmd in &mut batch.cmds {
                        cmd.frame_seq.get_or_insert(seq);
                    }
                }
                BrainEvent::Commands(batch)
            }
            ev::CONFIRM_REQUEST => BrainEvent::ConfirmRequest(data(&env)?),
            ev::SAY => BrainEvent::Say(data(&env)?),
            ev::ERROR => BrainEvent::Error(data(&env)?),
            ev::AX_QUERY => BrainEvent::AxQuery(data(&env)?),
            ev::TASK_UPDATED => BrainEvent::TaskUpdated(data(&env)?),
            ev::CLOCK_REPORT => BrainEvent::Clock(data(&env)?),
            other if BRAIN_TO_CLIENT.contains(&other) => BrainEvent::Other(other.to_string()),
            other => return Err(format!("unknown event {other}")),
        })
    }
}

/// One client envelope as JSON text.
pub fn encode(kind: &str, session: Option<&str>, ts: f64, id: u64, data: &impl Serialize) -> String {
    let env = Envelope {
        kind: kind.to_string(),
        id: Some(format!("evt_{id:016x}")),
        session: session.map(str::to_string),
        ts,
        data: serde_json::to_value(data).expect("payload serializes"),
    };
    serde_json::to_string(&env).expect("envelope serializes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_use_wire_names() {
        assert_eq!(serde_json::to_string(&Mode::DryRun).unwrap(), "\"dry-run\"");
        assert_eq!(Mode::parse("drive"), Some(Mode::Drive));
        assert_eq!(Mode::default(), Mode::DryRun);
        assert_eq!(serde_json::to_string(&Mode::Guide).unwrap(), "\"guide\"");
        assert_eq!(Mode::parse("guide"), Some(Mode::Guide));
        assert!(Mode::Guide.posts_nothing() && Mode::DryRun.posts_nothing() && !Mode::Background.posts_nothing());
    }

    #[test]
    fn platform_comes_from_the_client_binary() {
        assert_eq!(platform_of("skynet-windows/0.1"), Some("windows"));
        assert_eq!(platform_of("skynet-linux/0.1"), Some("linux"));
        assert_eq!(platform_of("skynet-test/0.1"), None);
        assert_eq!(platform_of("skynet-windows-evil/0.1"), None);
        assert!(PLATFORMS.contains(&"windows"));
    }

    #[test]
    fn parses_commands_and_rejects_unknown_events() {
        let text = r#"{"type":"computer.commands","id":"e","session":"s","ts":1,
            "data":{"cmds":[{"cmd_id":"c1","line":"click 10 20","seq":3,"frame_seq":3,"mode":"dry-run",
            "target":{"x":10,"y":20,"display":1}}]}}"#;
        match BrainEvent::parse(text).unwrap() {
            BrainEvent::Commands(c) => {
                assert_eq!(c.cmds[0].mode, Some(Mode::DryRun));
                assert_eq!(c.cmds[0].target.unwrap().display, Some(1));
            }
            other => panic!("{other:?}"),
        }
        assert!(BrainEvent::parse(r#"{"type":"nope","data":{}}"#).is_err());
        assert_eq!(
            BrainEvent::parse(r#"{"type":"clock.report","data":{"cmd_id":"c","inf":300.5,"app":null}}"#).unwrap(),
            BrainEvent::Clock(ClockReport { cmd_id: "c".into(), inf: Some(300.5), ..ClockReport::default() })
        );
        assert_eq!(
            BrainEvent::parse(r#"{"type":"live.state","data":{"on":false}}"#).unwrap(),
            BrainEvent::Other("live.state".into())
        );
    }

    #[test]
    fn an_element_says_that_its_text_was_not_read_only_when_it_was_not() {
        let mut el = AxElement {
            n: Some(1),
            role: "field".into(),
            title: Some("Name".into()),
            value: Some("Jo".into()),
            enabled: Some(false),
            x: 1,
            y: 2,
            w: 3,
            h: 4,
            ..Default::default()
        };
        // As it was before there was an `unread`.
        assert_eq!(
            serde_json::to_string(&el).unwrap(),
            r#"{"n":1,"role":"field","title":"Name","value":"Jo","enabled":false,"x":1,"y":2,"w":3,"h":4}"#
        );
        let old: AxElement = serde_json::from_str(r#"{"role":"field","x":1,"y":2,"w":3,"h":4}"#).unwrap();
        assert_eq!(old.unread, None);
        el.value = None;
        el.unread = Some(true);
        assert_eq!(
            serde_json::to_string(&el).unwrap(),
            r#"{"n":1,"role":"field","title":"Name","unread":true,"enabled":false,"x":1,"y":2,"w":3,"h":4}"#
        );
    }

    #[test]
    fn focus_kinds_use_wire_names() {
        assert_eq!(serde_json::to_string(&FocusKind::Password).unwrap(), "\"password\"");
        assert_eq!(serde_json::to_string(&FocusKind::Plain).unwrap(), "\"plain\"");
        assert_eq!(serde_json::to_string(&FocusKind::Unknown).unwrap(), "\"unknown\"");
        assert_eq!(serde_json::from_str::<FocusKind>("\"plain\"").unwrap(), FocusKind::Plain);
        assert!(serde_json::from_str::<FocusKind>("\"Password\"").is_err());
        assert_eq!(CAPABILITIES, ["ax.query", "ax.elements", "focus.kind"]);
        assert_eq!(CAP_FOCUS_KIND, "focus.kind");
        // The query and the answer: `focus` is optional both ways.
        let q: AxQuery = serde_json::from_str(r#"{"query_id":"q1","focus":true}"#).unwrap();
        assert_eq!(q.focus, Some(true));
        let q: AxQuery = serde_json::from_str(r#"{"query_id":"q1"}"#).unwrap();
        assert_eq!(q.focus, None);
        let r = AxResult { query_id: "q1".into(), app: None, elements: vec![], frame: None, focus: Some(FocusKind::Unknown) };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["focus"], "unknown");
        let r = AxResult { focus: None, ..r };
        assert!(serde_json::to_value(&r).unwrap().get("focus").is_none());
        assert_eq!(PASSWORD_MASK.chars().count(), 7);
        assert_eq!(MIN_SECRET_CHARS, 3);
    }

    #[test]
    fn secure_refusals_are_one_family() {
        for e in [SECURE_FIELD_KEYS, SECURE_FIELD_UNCHECKED, SECURE_FIELD_ELEMENT] {
            assert!(secure_refusal(e), "{e}");
        }
        assert!(!secure_refusal(NOT_SECURE_FIELD));
        assert!(!secure_refusal("input: blocked part way"));
        assert!(!secure_refusal("x bad_command: secure text fields are never"));
        // Only a refusal that found a password field says the text is one.
        assert!(password_refusal(SECURE_FIELD_KEYS) && password_refusal(SECURE_FIELD_ELEMENT));
        assert!(!password_refusal(SECURE_FIELD_UNCHECKED), "could not check is not a password field");
        assert!(!password_refusal(NOT_SECURE_FIELD));
    }

    #[test]
    fn a_short_part_is_named_only_as_a_token_of_its_own() {
        assert!(!names_token("dangerous shell text", "a"));
        assert!(names_token("presses \"a\" here", "a") && names_token("the key A", "a") && names_token("a", "a"));
        assert!(!names_token("booking", "ok") && names_token("types 'ok' now", "ok"));
        assert!(!names_token("denied!", "!") && names_token("types \"!\"", "!") && names_token("press ! now", "!"));
        assert!(!names_token("anything", " "));
        assert_eq!(replace_token("the other one, the end", "the", "•"), "• other one, • end");
        assert_eq!(replace_token("she sells shells", "she", "•"), "• sells shells");
        assert_eq!(replace_token("nothing here", "xyz", "•"), "nothing here");
    }

    #[test]
    fn key_errors_never_carry_what_was_typed() {
        // Fixed sentences stay as they are.
        for e in [
            SECURE_FIELD_KEYS,
            SECURE_FIELD_UNCHECKED,
            SECURE_FIELD_ELEMENT,
            NOT_SECURE_FIELD,
            KEY_NOT_ON_LAYOUT,
            KEY_NEEDS_MODIFIER,
            KEY_NEEDS_LAYOUT,
            "bad_command: shortcuts with modifiers need drive mode on Windows",
            "bad_command: release Shift, Ctrl, Alt and Win before SkyNet types",
            "bad_command: element takes no text",
            "bad_command: nothing is posted in this mode",
            "bad_command: could not read the current field value",
        ] {
            assert_eq!(safe_key_error(e), e);
        }
        // Client codes the client writes without the line's text.
        for e in [
            "stale_target",
            "no_frame_mapping",
            "no_target_app",
            "off_target_window: the target app is no longer in front",
            OFF_TARGET_UNSENT,
            "input: post: only part of the line reached the app: the app's window there went away",
            "off_target_app: Background acts only in Notepad. Use Drive.",
            "off_target_element",
            "element_disabled",
            "selection_unverified",
            "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode",
            "interrupted: user input while typing",
            "input: SendInput was blocked part way (UIPI or a secure desktop); held keys released",
            "uia: the target app exited",
        ] {
            assert_eq!(safe_key_error(e), e);
        }
        // Anything else is cut to its code.
        assert_eq!(safe_key_error("bad_command: key 'q' is not on the target's keyboard layout"), "bad_command");
        assert_eq!(safe_key_error("bad_command: secure text fields are never typed into hunter2"), "bad_command");
        assert_eq!(safe_key_error("bad_command: hunter2"), "bad_command");
        assert_eq!(safe_key_error("bad_command"), "bad_command");
        assert_eq!(safe_key_error("hunter2: typed"), "failed");
        assert_eq!(safe_key_error("no acknowledgement for type \"hunter2\""), "failed");
        assert_eq!(safe_key_error(""), "failed");
        assert_eq!(safe_key_error("stale_targets: hunter2"), "failed");
    }

    /// Every fixed `bad_command` sentence the Rust clients write (outside
    /// their tests) is in `SAFE_BAD_COMMANDS`: else the brain and the app cut
    /// it to `bad_command` and the person never learns what went wrong.
    #[test]
    fn every_fixed_client_sentence_is_known_safe() {
        fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    sources(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        for c in ["core", "windows"] {
            sources(&root.join(c).join("src"), &mut files);
        }
        assert!(files.len() > 10, "{files:?}");
        let mut missing = Vec::new();
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            // Only what ships: a file's own tests start at its first `#[cfg(test)]`.
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            for part in code.split("\"bad_command: ").skip(1) {
                let Some(end) = part.find('"') else { continue };
                let sentence = format!("bad_command: {}", &part[..end]);
                if part[..end].contains('{') || part[..end].contains('\\') {
                    continue; // formatted: cut to its code, as it may hold the line
                }
                if !SAFE_BAD_COMMANDS.contains(&sentence.as_str()) {
                    missing.push(format!("{}: {sentence}", f.display()));
                }
            }
        }
        assert!(missing.is_empty(), "not in SAFE_BAD_COMMANDS: {missing:#?}");
    }
}
