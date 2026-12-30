//! Live mode (`live/agent.py`): one always-on realtime model hears the user
//! and watches the screen; its function calls become SkyNet line commands.
//!
//! ```text
//!     mic PCM ──────────────┐
//!     screen frames (≤fps) ─┼─> LiveBackend (Gemini Live / OpenAI Realtime / Qwen / fake)
//!                           │         │ tool calls          │ transcripts, audio
//!                           │         v                     v
//!                           │   act / find / check / say / draw / task   -> client
//!                           │     │      │      │                  └─ delegate -> planner
//!                           │     │      │      └─ the decider
//!                           │     │      └─ Resolver: AX tree -> choice -> grounder
//!                           │     └─ Session::live_act -> safety gate -> computer.commands
//! ```
//!
//! Threads: one reads the backend's events, one paces frames, one feeds
//! audio, and each tool call runs on its own, cancellable by a stop.
//!
//! Order: the calls of one model turn run one after another, as the model gave
//! them, and so do all `act`, `draw` and `check` calls (`Inner::waits`). A call
//! that fails takes the rest of its turn with it. The model sees what an
//! action did before it hears the result (`show_after`). What `find` returned is
//! good until the next action, or until the screen changes there (`gone`).
//!
//! Stop means stop (`stop_calls`): a call that had not started never runs,
//! nor does one that comes later, until the user says or types something new
//! (`Halt`). The model's own `task stop` ends only what came before it.
//! Both are answered, so the model does not wait for them.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use fancy_regex::Regex as FancyRegex;
use skynet_lines::commands::{POINTER, Parsed, VERB_ALIASES, parse_line};
use regex::Regex;
use serde_json::{Value, json};

use crate::decider::{Decider, Kind, Question};
use crate::live_backends::{Asked, LiveBackend, LiveEvent, Moved, Usage, voiced};
use crate::frames::Frame;
use crate::live_resolve::{Aim, Found, LiveAct, Look, Resolver, disabled};
use crate::provider::Image;
use crate::session::Session;

pub const RAW_TOLERANCE_PX: i64 = 16;
/// Targets kept for a later call, the newest; each holds its frame.
const MAX_REFS: usize = 64;
/// How long a lookup waits for a picture of what the last action did: the
/// client sends one a second even of a screen that does not change.
const FRESH: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 2000 });
/// Lines that leave the screen as it is, with every drawing: what `find`
/// returned stays good.
const KEEPS_REFS: &[&str] = &["move", "wait", "say", "point", "inspect", "note", "task"];
/// Words that come this long after the model's turn ended are a new request.
const NEW_WORDS_S: f64 = 2.0;
/// `live.state` when the provider closed Live, before the provider's reason.
const CLOSED: &str = "live session closed";
/// How long `close` waits for Live's threads.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// Outcome words that mean a line did not run.
const ACT_FAIL: &[&str] = &["denied", "error", "skipped", "busy", "refused"];
use crate::session::BUSY;
/// The answer to a call a stop cancelled.
const STOPPED: &str = "stopped by the user";
/// The answer to a call that came too late: it says what the model may do now,
/// or it would only try again.
const SHUT: &str = "stopped by the user: call no tool until the user says something new";
/// How long a call after a stop waits for the words it may belong to, in
/// seconds (`Halt::may_wait`).
const PARK_S: f64 = 3.0;
/// From here on after a stop, words count without a voice: a microphone can
/// be too quiet for `voiced`.
const QUIET_S: f64 = 10.0;
/// The end of a turn that comes this soon after an answer was sent before it.
const HEARD_S: f64 = 0.3;
/// The answer to a call whose turn has failed before it.
const NOT_RUN: &str = "not run: the step before failed";
/// How long the answer to an action waits for a picture of what it did.
const SHOW_WAIT: Duration = Duration::from_secs(1);
/// A model that goes on calling tools after a stop, this many times: Live ends.
const MAX_REFUSED: u32 = 20;
/// How much of a session's history is kept (a Live can stay on for days).
const KEEP: usize = 2000;
const KEEP_TEXT: usize = 4000;

/// Add to a history that never grows past `KEEP`.
fn note<T>(list: &mut Vec<T>, item: T) {
    if list.len() >= KEEP {
        list.drain(..KEEP / 2);
    }
    list.push(item);
}

/// The Live prompt for the brain's own OS.
pub fn live_prompt() -> &'static str {
    if cfg!(windows) { crate::live_text::LIVE_PROMPT_WINDOWS } else { crate::live_text::LIVE_PROMPT_MAC }
}

/// The tools: name, description, parameters each.
pub fn tools() -> Vec<Value> {
    serde_json::from_str::<Value>(crate::live_text::TOOLS_JSON)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn verb_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\s*(?:[-*•>]+\s*|\d+[.)]\s+|`+)?([A-Za-z_]+(?:-[A-Za-z]+)*)\b").unwrap())
}

/// The command of a line, by its own name.
fn verb_of(line: &str) -> String {
    let written = verb_re().captures(line).map_or(String::new(), |m| m[1].to_lowercase());
    let v = written.replace('-', "_"); // ("right-click", as the parser reads it)
    match VERB_ALIASES.iter().find(|(a, _)| *a == v) {
        Some((_, b)) => b.to_string(),
        None => written.split('-').next().unwrap_or_default().to_string(),
    }
}

fn ref_re() -> &'static FancyRegex {
    static R: OnceLock<FancyRegex> = OnceLock::new();
    R.get_or_init(|| FancyRegex::new(r#"(?:(?<=^)|(?<=[\s(,]))@(?:"([^"]+)"|'([^']+)'|(t\d+)\b)"#).unwrap())
}

/// Whether the quote at byte `i` is escaped: an odd run of backslashes before it.
fn escaped(text: &[u8], i: usize) -> bool {
    let mut n = 0;
    while i > n && text[i - n - 1] == b'\\' {
        n += 1;
    }
    n % 2 == 1
}

/// The text inside the last balanced parenthesis group at the end of
/// `text`; parentheses inside double-quoted text do not count.
fn trailing_group(text: &str) -> Option<&str> {
    if !text.ends_with(')') {
        return None;
    }
    let b = text.as_bytes();
    let (mut depth, mut quoted) = (0i32, false);
    for i in (0..b.len()).rev() {
        let c = b[i];
        if c == b'"' && !escaped(b, i) {
            quoted = !quoted;
        } else if quoted {
            continue;
        } else if c == b')' {
            depth += 1;
        } else if c == b'(' {
            depth -= 1;
            if depth == 0 {
                return Some(&text[i + 1..text.len() - 1]);
            }
        }
    }
    None
}

/// True when one `act` result says that line did not run. A result is a
/// bare outcome (`busy: ...`) or a command plus the brain's outcome group
/// (`type "busy" (ok)`, `click 1 2 (denied: ...)`). Fails closed.
pub fn act_failed(status: &str) -> bool {
    let text = status.trim();
    if text.is_empty() || text == "no result" {
        return true;
    }
    let outcome = trailing_group(text);
    let known = outcome.is_some_and(|o| ACT_FAIL.iter().chain(&["ok", "pointer "]).any(|p| o.starts_with(p)));
    let Some(outcome) = outcome.filter(|_| known) else {
        return !text.ends_with("(ok)");
    };
    if outcome.starts_with("ok") {
        return false;
    }
    if outcome.starts_with("pointer ") {
        let kind = outcome.split_whitespace().nth(1).map(|k| k.trim_end_matches(',')).unwrap_or_default();
        return !["done", "pressed"].contains(&kind);
    }
    ACT_FAIL.iter().any(|p| outcome.starts_with(p))
}

/// Keys that type nothing one could read (`press`, `hold`, `release`).
const KEYS: &[&str] = &[
    "enter", "return", "tab", "backtab", "escape", "esc", "backspace", "delete", "del", "forwarddelete", "home", "end",
    "up", "down", "left", "right", "page", "pageup", "pagedown", "pgup", "pgdn", "arrow", "arrowup", "arrowdown",
    "arrowleft", "arrowright", "insert", "capslock", "menu", "space", "shift", "ctrl", "control", "alt", "option", "opt",
    "cmd", "command", "win", "windows", "super", "meta", "fn", "mouse", "all", "printscreen", "volumeup", "volumedown",
    "mute",
];
const CHORDS: &[&str] = &["ctrl", "control", "cmd", "command", "win", "windows", "super", "meta"];

/// The line uses the mouse or the keyboard, or changes something.
fn acts(verb: &str) -> bool {
    crate::routines::MUTATING.contains(&verb) || ["move", "release"].contains(&verb)
}

/// The key of this line types a character, by itself or with shift or alt.
fn types(done: &str) -> bool {
    let Some(verb) = verb_re().find(done) else { return true };
    let keys = done[verb.end()..].split('(').next().unwrap_or_default();
    let keys = keys.trim().trim_matches(['`', '"', '\'']).to_lowercase();
    let mut mods: Vec<&str> = keys.split('+').map(str::trim).collect();
    let key = mods.pop().unwrap_or_default();
    let key = key.split(|c: char| c.is_whitespace() || ",;\"'".contains(c)).next().unwrap_or_default().replace('_', "");
    let has = |some: &[&str]| mods.iter().any(|m| some.contains(m));
    let chord = has(CHORDS) && !has(&["alt", "option", "opt", "altgr"]);
    let function = key.strip_prefix('f').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    !chord && !KEYS.contains(&key.as_str()) && !function
}

/// A line with its outcome, as it may be told to somebody else: not what was
/// typed, which can be a password the person dictated.
pub fn without_text(done: &str) -> String {
    let said = match verb_of(done).as_str() {
        "type" | "el_type" => "type [text not shown]".to_string(),
        v @ ("press" | "hold" | "release") if types(done) => format!("{v} [key not shown]"), // a PIN, key by key
        _ => return done.into(),
    };
    match trailing_group(done.trim()).filter(|o| ACT_FAIL.iter().chain(&["ok"]).any(|p| o.starts_with(p))) {
        Some(outcome) => format!("{said} ({outcome})"),
        None => said,
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Default)]
pub struct Metrics {
    pub started_t: f64,
    pub frames_sent: u64,
    pub frames_skipped: u64,
    pub audio_s: f64,
    /// The newest calls (`KEEP`), and how many there were.
    pub tool_calls: Vec<Value>,
    pub calls: u64,
    pub usage: Usage,
    pub decisions: u64,
    pub interrupts: u64,
    pub errors: Vec<String>,
    pub speech_events: Vec<(f64, bool)>,
}

struct ToolRun {
    /// Its place in the order the model gave: the number of the run, and for
    /// the watcher of a delegated task that of the call that delegated it.
    seq: u64,
    batch: u64,
    /// `act`, `draw`, `check`: one at a time, across the model's turns too.
    ordered: bool,
    /// `task stop` (`only_stops`): it runs at once.
    stops: bool,
    /// Watches a delegated task: nobody waits for it.
    watches: bool,
    call_id: String,
    cancel: Arc<AtomicBool>,
    thread: ThreadId,
    handle: Option<JoinHandle<()>>,
}

/// A call of the model.
struct Call {
    /// Its place in the order of all calls; 0: it has just come.
    seq: u64,
    batch: u64,
    asked: Asked,
    call_id: String,
    name: String,
    args: Value,
}

/// A call that came after a stop and before any words of the user.
struct Parked {
    t: f64,
    call: Call,
}

/// Sound of the microphone, and how many stops there had been.
type Heard = (u64, Vec<u8>);

/// A point of a line, and what `find` or a name said is there.
type Used = (i64, i64, Found);

/// A finished call.
struct Answer {
    call_id: String,
    result: Value,
    /// A stop dropped the call: the model is not asked to go on.
    dropped: bool,
}

/// What a stop holds back. The backend puts a mark behind what had arrived
/// when the stop came (`LiveBackend::mark_stop`), so an old event the loop
/// has not looked at yet is not taken for a new one.
#[derive(Default)]
struct Halt {
    /// Stops so far, and the newest whose mark the events loop has passed.
    stops: u64,
    passed: u64,
    /// When the newest stop came, on the session's clock.
    stopped_t: f64,
    /// Stopped, and the user has said nothing new since.
    waiting: bool,
    /// When new words or speech last ended that.
    opened_t: f64,
    /// The microphone heard a voice since the stop.
    heard: bool,
    /// When it last did, before the stop too.
    voice_t: Option<f64>,
    /// And since when, without a pause.
    voice_from: Option<f64>,
    /// The user spoke when the stop came, and has not paused since: the rest
    /// of that sentence is no new voice.
    mid_voice: bool,
    /// This model tells when the user starts to speak (`Activity`).
    tells_speech: bool,
    /// The model has begun a turn that has not ended, and its newest word in
    /// it was a call.
    mid_turn: bool,
    calling: bool,
    /// That turn is from before the stop: what it calls is no new request.
    old_turn: bool,
    /// It was cut off, and the end of it may still come.
    cut: bool,
    /// When the model last got something it owes a turn for: words of the
    /// user, or the answer to a call (also "stopped").
    owed_t: Option<f64>,
    typed: Typed,
    /// Words typed since, before that reply was over: as many turns more.
    more: u32,
    /// Calls refused since the stop.
    refused: u32,
}

/// Words the user typed after a stop, for a model without response ids: they
/// let through the calls of its reply to them, and no others.
#[derive(Default, Clone, Copy, PartialEq)]
enum Typed {
    #[default]
    No,
    /// Sent (when), and an older turn is still to end.
    Sent(f64),
    /// What the model does now is the reply.
    Reply,
}

impl Halt {
    /// No call may start: the next one is from before a stop, or the user
    /// has asked for nothing since.
    fn shut(&self, now: f64) -> bool {
        self.passed != self.stops || (!self.replies(now) && (self.waiting || self.in_old_turn(now)))
    }

    fn replies(&self, now: f64) -> bool {
        match self.typed {
            Typed::No => false,
            Typed::Sent(t) => now - t >= QUIET_S, // no end of a turn came: there was none
            Typed::Reply => true,
        }
    }

    fn in_old_turn(&self, now: f64) -> bool {
        self.old_turn && now - self.stopped_t < QUIET_S
    }

    fn stop(&mut self, now: f64, silence_s: f64) {
        self.stops += 1;
        self.stopped_t = now;
        self.waiting = true;
        self.heard = false;
        self.mid_voice = self.voice_t.is_some_and(|t| now - t < silence_s);
        (self.typed, self.more) = (Typed::No, 0);
        self.refused = 0;
    }

    /// The microphone hears a voice.
    fn voice(&mut self, now: f64, silence_s: f64) {
        if self.waiting {
            self.mid_voice &= self.voice_t.is_some_and(|t| now - t < silence_s);
            self.heard |= !self.mid_voice;
        }
        if self.voice_t.is_none_or(|t| now - t >= silence_s) {
            self.voice_from = Some(now);
        }
        self.voice_t = Some(now);
    }

    /// The model speaks or calls a tool. (Not its transcript: Gemini sends that
    /// on its own, in no promised order.)
    fn output(&mut self, call: bool, now: f64) {
        if !self.mid_turn && matches!(self.typed, Typed::Sent(_)) && self.replies(now) {
            self.typed = Typed::Reply;
        }
        self.mid_turn = true;
        self.calling = call;
        self.cut = false;
        // Nobody has asked for anything since the stop: it is an older turn.
        if self.waiting && !self.heard && !self.replies(now) {
            self.old_turn = true;
        }
    }

    /// The model's turn is over, or was cut off. `open`: a call has no answer
    /// yet, or got it so lately that the model had not heard it here.
    /// True: the model goes on all the same.
    fn turn_end(&mut self, cut_off: bool, open: bool) -> bool {
        // Right after a call: the model goes on with its answer.
        let goes_on = self.mid_turn && self.calling && !cut_off && open;
        match self.typed {
            Typed::Sent(_) => self.typed = Typed::Reply,
            Typed::Reply if !goes_on && (cut_off || !self.cut) && self.more > 0 => self.more -= 1,
            Typed::Reply if !goes_on && (cut_off || !self.cut) => self.typed = Typed::No,
            _ => {}
        }
        if !goes_on {
            self.owed_t = None;
        }
        self.mid_turn = false;
        self.old_turn = false;
        self.cut = cut_off;
        goes_on
    }

    /// What comes from here on is from a new connection: the turn on the old
    /// one has no end. The model may go on from a state before the stop: what it
    /// calls then is no new request. Nor is it from a state before the words the
    /// user said since.
    fn moved(&mut self, m: &Moved, now: f64) {
        let last = self.stopped_t.max(self.opened_t);
        if self.stops > 0 && m.state_age.is_some_and(|age| now - age.as_secs_f64() <= last) {
            (self.waiting, self.heard) = (true, false);
        }
        (self.mid_turn, self.calling, self.old_turn, self.cut) = (false, false, false, false);
        (self.owed_t, self.more) = (None, 0);
        self.typed = match m.state_age {
            // The words typed after the stop are the first it hears.
            _ if m.typed == 0 || self.typed == Typed::No || self.passed != self.stops => Typed::No,
            None => Typed::Reply,
            Some(_) => Typed::Sent(now),
        };
        if self.typed != Typed::No {
            self.more = m.typed - 1;
        }
    }

    /// The events from here on came after stop `n`.
    fn mark(&mut self, n: u64) {
        self.passed = n;
        self.old_turn = self.mid_turn;
    }

    /// The events from here on came after the words typed after stop `n`.
    fn typed(&mut self, n: u64, now: f64) {
        if n == self.stops {
            if self.replies(now) {
                // No stop since the words before these: what runs for them goes on.
                self.more += u32::from(self.typed == Typed::Reply);
                self.typed = Typed::Reply;
                return;
            }
            let owed = self.owed_t.is_some_and(|t| now - t < QUIET_S);
            self.typed = if self.mid_turn || owed { Typed::Sent(now) } else { Typed::Reply };
        }
    }

    /// The user starts to speak. Only a start after the stop is new input: the
    /// words of an older sentence can come long after it (a transcript has
    /// no guaranteed order), and so can the end of it.
    fn speech(&mut self, now: f64) {
        self.tells_speech = true;
        if self.passed == self.stops {
            if self.waiting {
                self.opened_t = now;
            }
            self.waiting = false;
            self.old_turn = false;
        }
    }

    /// Words of the user count as new only from a model that has never told
    /// when speech starts, and only after a voice since the stop (or long
    /// after it: `QUIET_S`).
    fn words_count(&self, now: f64) -> bool {
        !self.tells_speech && self.passed == self.stops && (self.heard || now - self.stopped_t >= QUIET_S)
    }

    /// A call that comes now may be about words that are still to come. Not
    /// while the user speaks: the model answers a sentence only after
    /// `silence_s` without a voice, so that call is about an older one.
    fn may_wait(&self, now: f64, silence_s: f64) -> bool {
        self.words_count(now) && !self.in_old_turn(now) && (!self.heard || self.voice_t.is_none_or(|t| now - t >= silence_s))
    }

    fn words(&mut self, now: f64) {
        if self.waiting && self.words_count(now) {
            (self.waiting, self.opened_t) = (false, now);
        }
    }
}

#[derive(Default)]
struct Inner {
    halt: Halt,
    last_voice_t: f64,
    last_tool_t: f64,
    last_act_t: Option<f64>,
    /// When somebody last talked or the model last did something.
    last_used_t: f64,
    /// The session's job when `idle_too_long` last looked.
    last_job: Option<ThreadId>,
    /// In Drive the model decides its next step (`LiveAgent::decides`): since
    /// when, and when it last gave a sign of life.
    deciding: Option<f64>,
    sign_t: f64,
    /// A line of this turn has acted (`acts`).
    acted: bool,
    /// The provider's last error: why Live ended, when it did.
    last_error: Option<String>,
    /// What `find` returned, by its number (`@t<n>`): the newest `MAX_REFS`.
    refs: VecDeque<(u64, Found)>,
    last_ref: u64,
    /// The newest lines that changed something, and when (`moved`).
    ran: VecDeque<(f64, String)>,
    /// How many of the session's commands were lines of ours that `KEEPS_REFS`.
    still: u64,
    /// One of these runs: the count of commands before it.
    still_from: Option<u64>,
    runs: HashMap<u64, ToolRun>,
    next_run: u64,
    /// Calls the model cancelled (`toolCallCancellation`): they get no reply.
    cancelled_calls: BTreeSet<String>,
    /// Answers to finished calls by id (the newest 64): a call delivered
    /// again after a reconnect gets its answer again and never runs twice.
    answered: VecDeque<Answer>,
    /// Calls that wait for the user's words, oldest first: Gemini promises
    /// no order between the two.
    parked: Vec<Parked>,
    /// The newest batches with a call that failed.
    failed: VecDeque<u64>,
    /// Batches whose action the model has not seen yet, and when it was done.
    unseen: HashMap<u64, f64>,
    repeated_calls: u64,
    agent_text: String,
    user_text: String,
    /// What the model said in its last finished turn.
    last_said: String,
    /// The client was told that the connection is lost.
    told_lost: bool,
    /// The person's newest request, for the safety gate, when its last words
    /// came, and whether the model has ended a turn since.
    said: String,
    said_t: Option<f64>,
    said_over: bool,
    trace: Vec<Value>,
    metrics: Metrics,
}

impl Inner {
    /// Whether run `id` is not next yet: a call before it, of the same turn or
    /// on the same screen, has no answer so far.
    fn waits(&self, id: u64) -> bool {
        let Some(me) = self.runs.get(&id).filter(|r| !r.stops) else { return false };
        let before = |r: &ToolRun| r.seq < me.seq && !r.watches;
        self.runs.values().any(|r| before(r) && (r.stops || r.batch == me.batch || (r.ordered && me.ordered)))
    }

    /// Words of the person. `whole`: all of what they said.
    fn hear(&mut self, text: &str, whole: bool, now: f64) {
        if whole || self.said_over && self.said_t.is_none_or(|t| now - t > NEW_WORDS_S) {
            self.said.clear();
        }
        self.said.push_str(text);
        keep_tail(&mut self.said);
        (self.said_over, self.said_t) = (whole, Some(now));
    }

    /// Note the answer to a call, before anybody can find the call gone.
    fn answer(&mut self, call_id: &str, result: &Value, dropped: bool) {
        if call_id.is_empty() {
            return;
        }
        self.answered.retain(|a| a.call_id != call_id);
        self.answered.push_back(Answer { call_id: call_id.into(), result: result.clone(), dropped });
        while self.answered.len() > 64 {
            self.answered.pop_front();
        }
    }

    /// Take the parked calls that `which` picks, each answered with `error`.
    /// `LiveAgent::send_dropped` tells the model.
    fn drop_parked(&mut self, error: &str, which: impl Fn(&Parked) -> bool) -> Vec<(Parked, Value)> {
        let (out, keep) = std::mem::take(&mut self.parked).into_iter().partition(which);
        self.parked = keep;
        let out: Vec<Parked> = out;
        out.into_iter()
            .map(|p| {
                let result = refusal(error);
                self.answer(&p.call.call_id, &result, true);
                (p, result)
            })
            .collect()
    }
}

fn refusal(error: &str) -> Value {
    json!({"ok": false, "error": error})
}

/// `task stop` and nothing more: it only stops things, so it runs while no
/// other call may. `text` is in the tool's schema, and `stop` ignores it.
fn only_stops(name: &str, args: &Value) -> bool {
    name == "task"
        && args.as_object().is_some_and(|a| {
            a.get("op").and_then(Value::as_str) == Some("stop") && a.iter().all(|(k, v)| k == "op" || (k == "text" && v.is_string()))
        })
}

pub struct LiveAgent {
    pub s: Arc<Session>,
    pub backend: Arc<dyn LiveBackend>,
    resolver: Resolver,
    decider: Mutex<Box<dyn Decider>>,
    speak: bool,
    keepalive_s: f64,
    idle_gap_s: f64,
    busy_hold_s: f64,
    inner: Mutex<Inner>,
    /// With `inner`: a run has ended or was cancelled.
    next: Condvar,
    act_lock: Mutex<()>,
    /// The screen as the model has it.
    shown: Mutex<Shown>,
    closed: AtomicBool,
    /// The session has told the client that Live is on (`told_on`): only
    /// then may anything else of it be told, its end too.
    on: AtomicBool,
    /// Set by close: the pumps end.
    stop: Arc<AtomicBool>,
    audio_tx: Mutex<Option<SyncSender<Heard>>>,
    loops: Mutex<Vec<JoinHandle<()>>>,
    /// The session's label when `told_on` was called.
    #[cfg(test)]
    pub(crate) label_at_on: Mutex<String>,
    /// Runs on a call's thread before its tool begins.
    #[cfg(test)]
    before_tool: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once the words have come and before the calls they start.
    #[cfg(test)]
    before_parked: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// The newest frame that went out or looked the same, when one last went out,
/// and which.
#[derive(Default)]
struct Shown {
    seq: u64,
    sent: Option<Instant>,
    jpeg: Option<Arc<Vec<u8>>>,
}

/// The lines of an `act` are over, however they end; `owed`: the last one that
/// ran left the label as it was.
struct Listening<'a> {
    s: &'a Session,
    cancel: &'a AtomicBool,
    owed: std::cell::Cell<bool>,
}

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        // (A stop has a label of its own.)
        let stopped = self.cancel.load(Ordering::SeqCst) && self.s.lock().status != "Working";
        if self.owed.get() && !stopped {
            self.s.label("Listening");
        }
    }
}

/// A run is over, however it ends: the next one may begin.
struct Leave<'a>(&'a LiveAgent, u64);

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        self.0.inner().runs.remove(&self.1);
        self.0.next.notify_all();
    }
}

/// A started agent on its way to `told_on`. When that never comes (a return
/// or a panic on the way), Live ends: it must not stay on without a word
/// while the microphone and the screen go out. Dropped without the session's
/// lock held.
pub struct Starting(pub Arc<LiveAgent>);

impl Drop for Starting {
    fn drop(&mut self) {
        if !self.0.on.load(Ordering::SeqCst) {
            self.0.s.live_ended(&self.0, CLOSED);
            self.0.close(); // also when the session never had it
        }
    }
}

impl LiveAgent {
    pub fn new(s: Arc<Session>, backend: Arc<dyn LiveBackend>, resolver: Resolver, decider: Box<dyn Decider>, speak: bool) -> LiveAgent {
        LiveAgent {
            s,
            backend,
            resolver,
            decider: Mutex::new(decider),
            speak,
            keepalive_s: 60.0,
            idle_gap_s: 3.0,
            busy_hold_s: 4.0,
            inner: Mutex::new(Inner { last_voice_t: -1e9, last_tool_t: -1e9, ..Inner::default() }),
            next: Condvar::new(),
            act_lock: Mutex::new(()),
            shown: Mutex::default(),
            closed: AtomicBool::new(false),
            on: AtomicBool::new(false),
            stop: Arc::new(AtomicBool::new(false)),
            audio_tx: Mutex::new(None),
            loops: Mutex::new(vec![]),
            #[cfg(test)]
            label_at_on: Mutex::default(),
            #[cfg(test)]
            before_tool: Mutex::default(),
            #[cfg(test)]
            before_parked: Mutex::default(),
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    // ------------------------------------------------------------ lifecycle

    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        self.backend.connect(live_prompt(), &tools())?;
        {
            let now = self.s.now();
            let mut inner = self.inner();
            inner.metrics.started_t = now;
            inner.last_used_t = now;
        }
        let (tx, rx) = sync_channel::<Heard>(500);
        *lock(&self.audio_tx) = Some(tx);
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| std::thread::Builder::new().name(name.into()).spawn(f).ok();
        let (a, b, c) = (self.clone(), self.clone(), self.clone());
        let loops: Vec<JoinHandle<()>> = [
            spawn("skynet-live-events", Box::new(move || a.events_loop())),
            spawn("skynet-live-frames", Box::new(move || b.frames_loop())),
            spawn("skynet-live-audio", Box::new(move || c.audio_loop(rx))),
        ]
        .into_iter()
        .flatten()
        .collect();
        *lock(&self.loops) = loops;
        Ok(())
    }

    /// Set `flag` under the session's lock, as `wait_until` reads it, and wake
    /// the waiters. Never called with that lock held.
    fn set(&self, flag: &AtomicBool) {
        let st = self.s.lock();
        flag.store(true, Ordering::SeqCst);
        drop(st);
        self.s.notify();
    }

    /// The session told the client that Live is on.
    pub fn told_on(&self) {
        self.set(&self.on);
        // After it: this takes the session's lock too, and would hide that `set` does not.
        #[cfg(test)]
        self.label_at_on.lock().unwrap().clone_from(&self.s.lock().status);
    }

    /// Stop everything: the tools, the pumps, the backend. The microphone and
    /// the screen stop first. Never joins the calling thread (a disconnect
    /// ends the session from the event loop), and never waits long for one
    /// that does not end (`CLOSE_WAIT`).
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.set(&self.stop);
        self.backend.close();
        lock(&self.audio_tx).take();
        let mut threads = self.cancel_tools(None);
        self.s.notify();
        threads.extend(lock(&self.loops).drain(..));
        let me = std::thread::current().id();
        let end = Instant::now() + CLOSE_WAIT;
        for h in threads {
            if h.thread().id() != me {
                crate::cancel::join_within(h, end.saturating_duration_since(Instant::now()));
            }
        }
    }

    /// The model's own `task stop`, on its thread: cancel what it called before
    /// that. What it called after it, in the same message too, still runs.
    pub fn stop_earlier(&self) -> Vec<JoinHandle<()>> {
        let me = std::thread::current().id();
        let seq = self.inner().runs.values().find(|r| r.thread == me).map(|r| r.seq);
        self.cancel_tools(seq)
    }

    /// Cancel the running tool calls (`before`: only those before this one) and
    /// return their threads, so the caller can wait until they let go of the
    /// session. The calling thread is left alone: `task stop` is itself a tool
    /// and must finish its stop.
    fn cancel_tools(&self, before: Option<u64>) -> Vec<JoinHandle<()>> {
        let me = std::thread::current().id();
        let mut inner = self.inner();
        let mut out = vec![];
        for run in inner.runs.values_mut() {
            if run.thread != me && before.is_none_or(|b| run.seq < b && !run.stops) {
                run.cancel.store(true, Ordering::SeqCst);
                if let Some(h) = run.handle.take() {
                    out.push(h);
                }
            }
        }
        if before.is_none() {
            inner.acted = false; // also when a line has ended since the stop
        }
        // Closing: the model is gone, and there is nobody to answer.
        let dropped = match self.stop.load(Ordering::SeqCst) {
            true => {
                inner.parked.clear();
                vec![]
            }
            false => inner.drop_parked(STOPPED, |p| before.is_none_or(|b| p.call.seq < b)),
        };
        drop(inner);
        self.next.notify_all();
        self.s.notify();
        self.send_dropped(dropped);
        out
    }

    /// The user pressed stop: cancel the running calls (`cancel_tools`) and
    /// start no other until the user says something new.
    pub fn stop_calls(&self) -> Vec<JoinHandle<()>> {
        {
            // Under the lock a call starts under: it either runs by now, and
            // is cancelled below, or finds this and never runs.
            let now = self.s.now();
            let mut inner = self.inner();
            inner.halt.stop(now, self.silence_s());
            (inner.deciding, inner.acted) = (None, false); // the stop has a label of its own
            self.backend.mark_stop(inner.halt.stops);
        }
        self.cancel_tools(None)
    }

    fn silence_s(&self) -> f64 {
        f64::from(self.s.cfg.live_silence_ms) / 1000.0
    }

    /// Stopped, and what the user types can wake it (`typed`): how many stops
    /// there have been.
    pub fn wakes(&self) -> Option<u64> {
        let inner = self.inner();
        (inner.halt.waiting && self.backend.takes_text()).then_some(inner.halt.stops)
    }

    /// Words the user typed after stop `stops`, for its model: the reply to
    /// them may act. False: they did not get there. A stop since then drops them.
    pub fn typed(&self, text: &str, stops: u64) -> bool {
        let now = self.s.now();
        if self.inner().halt.stops != stops {
            self.s.label("Paused");
            return true;
        }
        {
            // Under the lock a stop takes: one that comes now is after them.
            let mut inner = self.inner();
            if inner.halt.stops != stops {
                return true; // this very moment: its label comes after ours
            }
            if !inner.halt.waiting || self.stop.load(Ordering::SeqCst) {
                return false;
            }
            if let Err(e) = self.backend.typed(text, inner.halt.stops) {
                note(&mut inner.metrics.errors, cut(&format!("typed: {e}"), 200));
                return false;
            }
            inner.last_used_t = now;
            inner.hear(text, true, now);
            note(&mut inner.trace, json!({"t": now, "typed": tail(text, 200)}));
        }
        self.s.emit("live.transcript", json!({"role": "user", "text": tail(text, 400), "final": true}));
        true
    }

    /// Client mic PCM16 24 kHz. Never blocks the receive loop.
    pub fn feed_audio(&self, pcm: &[u8]) {
        let stops = {
            // Here and not on the audio thread: a stop comes on this one.
            let now = self.s.now();
            let mut inner = self.inner();
            if voiced(pcm, 0.01) {
                inner.halt.voice(now, self.silence_s());
            }
            inner.halt.stops
        };
        if let Some(tx) = lock(&self.audio_tx).as_ref() {
            let _ = tx.try_send((stops, pcm.to_vec()));
        }
    }

    // ------------------------------------------------------------ pumps

    fn audio_loop(self: Arc<Self>, rx: Receiver<Heard>) {
        while !self.stop.load(Ordering::SeqCst) {
            let Ok((stops, pcm)) = rx.recv_timeout(Duration::from_millis(100)) else { continue };
            let now = self.s.now();
            // Under the lock a stop takes: sound from before one never goes out after it.
            let mut inner = self.inner();
            if stops != inner.halt.stops {
                continue;
            }
            inner.metrics.audio_s += pcm.len() as f64 / 2.0 / 24_000.0;
            if voiced(&pcm, 0.01) {
                inner.last_voice_t = now;
            }
            if let Err(e) = self.backend.send_audio(&pcm, 24_000) {
                note(&mut inner.metrics.errors, cut(&format!("audio: {e}"), 200));
            }
        }
    }

    /// Seconds between frames now: the backend's max fps while the user
    /// speaks or a tool runs, one frame per `idle_gap_s` otherwise.
    pub fn frame_gap(&self) -> f64 {
        let now = self.s.now();
        let inner = self.inner();
        let busy = now - inner.last_voice_t < 1.0 || now - inner.last_tool_t < self.busy_hold_s || !inner.runs.is_empty();
        let fast = 1.0 / self.backend.max_fps().max(0.05);
        if busy { fast } else { fast.max(self.idle_gap_s) }
    }

    /// Change-gated frames at no more than the backend's fps, paced by
    /// activity. The gate compares JPEG bytes (this brain decodes no JPEG).
    fn frames_loop(self: Arc<Self>) {
        let stop = self.stop.clone();
        let mut looked = 0;
        while !stop.load(Ordering::SeqCst) {
            let last_seq = lock(&self.shown).seq.max(looked);
            let next = self.s.wait_until(Some(&stop), Duration::from_secs(5), |st| {
                st.ring.newest().filter(|f| f.seq > last_seq).map(|_| ())
            });
            match next {
                Err(_) => return,
                Ok(None) => {
                    // Keep the provider's idle timer away with the same frame.
                    let f = self.s.lock().ring.newest().cloned();
                    if let Some(f) = f
                        && lock(&self.shown).jpeg.is_some()
                        && self.backend.idle_s() > self.keepalive_s
                    {
                        let _ = self.backend.send_frame(&f, "");
                    }
                    continue;
                }
                Ok(Some(())) => {}
            }
            // Wait out the gap, waking early when the user starts talking.
            loop {
                let since = lock(&self.shown).sent.map_or(f64::INFINITY, |t| t.elapsed().as_secs_f64());
                let wait = self.frame_gap() - since;
                if wait <= 0.0 || stop.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_secs_f64(wait.min(0.1)));
            }
            let f = self.s.lock().ring.newest().cloned();
            if let Some(f) = f {
                match self.show(&f, false) {
                    true => looked = f.seq,
                    false => std::thread::sleep(Duration::from_millis(200)), // the rate cap: once more
                }
            }
        }
    }

    /// Send `f` unless the model has it, or a newer one. `now`: past the
    /// provider's rate cap. False: that cap kept it back.
    fn show(&self, f: &crate::frames::Frame, now: bool) -> bool {
        let mut shown = lock(&self.shown);
        if f.seq <= shown.seq {
            return true;
        }
        if shown.jpeg.as_ref().is_some_and(|p| **p == *f.jpeg) {
            shown.seq = f.seq;
            self.inner().metrics.frames_skipped += 1;
            return true;
        }
        let sent = if now { self.backend.send_frame_now(f, "") } else { self.backend.send_frame(f, "") };
        match sent {
            Ok(true) => {
                shown.seq = f.seq;
                shown.sent = Some(Instant::now());
                shown.jpeg = Some(f.jpeg.clone());
                self.inner().metrics.frames_sent += 1;
            }
            Ok(false) => return false,
            Err(e) => note(&mut self.inner().metrics.errors, cut(&format!("frame: {e}"), 200)),
        }
        true
    }

    /// Run `id` of `batch` is done. When the turn has acted and this was its
    /// last call, the model gets a picture taken after the action first.
    fn show_after(&self, id: u64, batch: u64, cancel: &AtomicBool) {
        let acted = {
            let mut inner = self.inner();
            if inner.runs.values().any(|r| r.batch == batch && r.seq > id && !r.stops && !r.watches) {
                return; // the last one does it
            }
            inner.unseen.remove(&batch)
        };
        if let Some(t) = acted
            && let Ok(Some(f)) = self.s.wait_until(Some(cancel), SHOW_WAIT, |st| st.ring.newest().filter(|f| f.t > t + 0.15).cloned())
        {
            self.show(&f, true);
        }
    }

    fn events_loop(self: Arc<Self>) {
        // A provider can talk, or close, before the session has even told the
        // client that Live is on: that comes first, and the events wait.
        while !self.on.load(Ordering::SeqCst) {
            let told = self.s.wait_until(Some(&self.stop), Duration::from_secs(5), |_| self.on.load(Ordering::SeqCst).then_some(()));
            if told.is_err() {
                return; // turned off meanwhile
            }
        }
        while !self.stop.load(Ordering::SeqCst) {
            let ev = self.backend.next_event(Duration::from_millis(100));
            let (quiet, closed) = (ev.is_none(), ev == Some(LiveEvent::Closed));
            self.turn(ev);
            // (Each time, so that it sees what runs. Off only once all that
            // was said is handled.)
            let idle = self.idle_too_long();
            if quiet {
                if let Some(why) = idle {
                    return self.s.live_ended(&self, &why);
                }
            } else if closed {
                let why = self.inner().last_error.clone();
                return self.s.live_ended(&self, &why.map_or(CLOSED.into(), |e| cut(&format!("{CLOSED}: {e}"), 300)));
            }
        }
    }

    /// One turn of the events loop: what the model said, or that it said nothing.
    fn turn(self: &Arc<Self>, ev: Option<LiveEvent>) {
        // First: words that come after the limit start none of these.
        let now = self.s.now();
        let late = self.inner().drop_parked(SHUT, |p| now - p.t >= PARK_S);
        let calls = late.len();
        self.send_dropped(late);
        if calls > 0 {
            self.refuse(calls as u32);
        }
        let silent = {
            let inner = self.inner();
            inner.deciding.is_some() && now - inner.sign_t >= QUIET_S && inner.runs.values().all(|r| r.watches)
        };
        if silent {
            self.decided(); // a model that says no more has no next step
        }
        if let Some(ev) = ev {
            self.on_event(ev);
        }
    }

    /// Nobody has talked to Live for `Config::live_idle_s`, and nothing runs:
    /// why it turns off (a forgotten Live streams a room and a screen).
    fn idle_too_long(&self) -> Option<String> {
        let limit = self.s.cfg.live_idle_s;
        if limit <= 0.0 {
            return None;
        }
        {
            let now = self.s.now();
            let st = self.s.lock();
            let mut inner = self.inner();
            let job = st.job.as_ref().map(|j| j.handle.thread().id());
            // Work keeps it on, and the wait starts when it ends: also when a
            // task was so short that no look saw it run. The model's own `task
            // stop` is no work, and only let finish.
            let begun = job.is_some() && job != inner.last_job;
            inner.last_job = job;
            if begun || st.job_running() || inner.runs.values().any(|r| !r.stops) {
                inner.last_used_t = now;
                return None;
            }
            if !inner.runs.is_empty() || now - inner.last_used_t < limit {
                return None;
            }
        }
        let time = if limit < 90.0 { format!("{limit:.0} seconds") } else { format!("{:.0} minutes", limit / 60.0) };
        Some(format!("nobody talked to it for {time}, so it turned itself off. Your microphone and screen are no longer shared."))
    }

    fn used(&self) {
        let now = self.s.now();
        self.inner().last_used_t = now;
    }

    /// A step is over and the model decides what comes next. In Drive the label
    /// says so once the turn has acted: input of the person then stops Live, as
    /// it does between two steps of a task (the client goes by the label). Not
    /// in a turn that only drew: the person may click what a drawing shows.
    /// Never over the label of a stop or of a task.
    fn decides(&self, cancel: &AtomicBool) {
        let now = self.s.now();
        let mut st = self.s.lock();
        let calm = ["Listening", "Thinking"].contains(&st.status.as_str());
        if st.mode != "drive" || !calm || st.stopping || st.job_running() {
            return;
        }
        {
            // Under the lock a stop takes: after one, no next step comes.
            let mut inner = self.inner();
            if !inner.acted || cancel.load(Ordering::SeqCst) || self.stop.load(Ordering::SeqCst) {
                return;
            }
            (inner.deciding, inner.sign_t) = (Some(now), now);
        }
        self.s.label_in(&mut st, "Thinking");
    }

    /// No next step comes: the model's turn is over, the person asks for
    /// something new, the model is silent, its connection is a new one, or Live
    /// ends.
    pub fn decided(&self) {
        let mut st = self.s.lock();
        let was = {
            let mut inner = self.inner();
            inner.acted = false;
            inner.deciding.take()
        };
        if was.is_some() && st.status == "Thinking" && !st.job_running() {
            self.s.label_in(&mut st, "Listening");
        }
    }

    fn trace(&self, v: Value) {
        note(&mut self.inner().trace, v);
    }

    fn on_event(self: &Arc<Self>, ev: LiveEvent) {
        let s = &self.s;
        let now = s.now();
        let t = (now * 1000.0).round() / 1000.0;
        let mut over = false;
        // Whether this says that somebody talks to Live. A loud room does not,
        // nor does what the model says: neither keeps a forgotten Live on. (The
        // calls it makes: `take_call`.)
        let talk = {
            let mut inner = self.inner();
            if matches!(ev, LiveEvent::TranscriptOut(_) | LiveEvent::AudioOut(_) | LiveEvent::ToolCall { .. }) {
                inner.sign_t = now;
            }
            let shut = inner.halt.shut(now);
            match ev {
                LiveEvent::TranscriptOut(_) => {
                    inner.halt.cut = false;
                    false
                }
                LiveEvent::AudioOut(_) => {
                    inner.halt.output(false, now);
                    false
                }
                LiveEvent::ToolCall { .. } => {
                    inner.halt.output(true, now);
                    false
                }
                LiveEvent::TurnComplete | LiveEvent::Interrupted => {
                    let open = inner.runs.values().any(|r| !r.watches)
                        || !inner.parked.is_empty()
                        || inner.halt.owed_t.is_some_and(|t| now - t < HEARD_S);
                    over = !inner.halt.turn_end(ev == LiveEvent::Interrupted, open);
                    ev == LiveEvent::Interrupted && !shut // by a voice, unless a stop cut it off
                }
                LiveEvent::Activity(active) => {
                    over = active; // a new request
                    true
                }
                LiveEvent::TranscriptIn { .. } => {
                    // (Without a new voice since: the words of the request, come late.)
                    let since = |t: f64| inner.deciding.is_some_and(|d| t > d);
                    over = !inner.halt.tells_speech && inner.halt.voice_from.is_some_and(since);
                    true
                }
                _ => false,
            }
        };
        if over {
            self.decided();
        }
        if talk {
            self.used();
        }
        match ev {
            LiveEvent::ToolCall { call_id, name, args, batch, asked } => {
                self.take_call(Call { seq: 0, batch, asked, call_id, name, args });
            }
            LiveEvent::ToolCancel(ids) => {
                let mut inner = self.inner();
                for cid in ids {
                    // No answer, and never run when it is delivered again.
                    inner.drop_parked("cancelled", |p| p.call.call_id == cid);
                    let hit = inner.runs.values().find(|r| r.call_id == cid).map(|r| r.cancel.clone());
                    if let Some(c) = hit {
                        inner.cancelled_calls.insert(cid);
                        c.store(true, Ordering::SeqCst);
                    }
                }
                drop(inner);
                self.next.notify_all();
                s.notify();
            }
            LiveEvent::TranscriptIn { text, last } => {
                let (user, calls) = {
                    let mut inner = self.inner();
                    if !inner.halt.waiting {
                        inner.halt.owed_t = Some(now);
                    }
                    inner.halt.words(now);
                    let calls = if inner.halt.shut(now) { vec![] } else { std::mem::take(&mut inner.parked) };
                    inner.hear(&text, last, now);
                    inner.user_text = if last { text } else { format!("{}{text}", inner.user_text) };
                    keep_tail(&mut inner.user_text);
                    let user = inner.user_text.clone();
                    note(&mut inner.trace, json!({"t": t, "user": tail(&user, 200)}));
                    (user, calls)
                };
                #[cfg(test)]
                if let Some(hook) = { lock(&self.before_parked).take() } {
                    hook();
                }
                // Like calls that come now: a stop meanwhile holds them back.
                for p in calls {
                    self.take_call(p.call);
                }
                self.recap();
                s.emit("live.transcript", json!({"role": "user", "text": tail(&user, 400), "final": last}));
            }
            LiveEvent::TranscriptOut(text) => {
                let agent = {
                    let mut inner = self.inner();
                    inner.agent_text.push_str(&text);
                    keep_tail(&mut inner.agent_text);
                    inner.agent_text.clone()
                };
                s.emit("live.transcript", json!({"role": "agent", "text": tail(&agent, 400), "final": false}));
            }
            LiveEvent::AudioOut(audio) => {
                if self.speak {
                    s.emit_media(3, &audio);
                }
            }
            LiveEvent::Activity(active) => {
                let older = {
                    let mut inner = self.inner();
                    note(&mut inner.metrics.speech_events, (now, active));
                    note(&mut inner.trace, json!({"t": t, "vad": if active { "start" } else { "end" }}));
                    if active {
                        inner.halt.owed_t = Some(now);
                        inner.halt.speech(now);
                        inner.user_text.clear();
                        inner.said.clear(); // what comes is a new request
                        // This model does tell: what it called before this
                        // speech is not about it.
                        inner.drop_parked(SHUT, |_| true)
                    } else {
                        vec![]
                    }
                };
                self.send_dropped(older);
                s.emit("live.activity", json!({"who": "user", "active": active}));
            }
            LiveEvent::Interrupted => {
                let cut_off = {
                    let mut inner = self.inner();
                    inner.agent_text.clear(); // the partial reply is gone
                    inner.metrics.interrupts += 1;
                    inner.drop_parked(SHUT, |_| true) // and so are its calls
                };
                self.send_dropped(cut_off);
                s.emit("live.activity", json!({"who": "agent", "active": false, "interrupted": true}));
            }
            LiveEvent::TurnComplete => {
                let said = {
                    let mut inner = self.inner();
                    inner.said_over = true;
                    let said = std::mem::take(&mut inner.agent_text);
                    if !said.trim().is_empty() {
                        inner.last_said.clone_from(&said);
                    }
                    said
                };
                self.recap();
                if !said.trim().is_empty() {
                    self.trace(json!({"t": t, "agent": tail(&said, 200)}));
                    s.emit("live.transcript", json!({"role": "agent", "text": tail(&said, 400), "final": true}));
                }
            }
            LiveEvent::Usage(u) => self.inner().metrics.usage.add(&u),
            LiveEvent::Error(e) => {
                let mut inner = self.inner();
                note(&mut inner.metrics.errors, cut(&e, 200));
                inner.last_error = Some(e);
            }
            LiveEvent::Closed => {}
            LiveEvent::Reconnecting => {
                self.inner().told_lost = true;
                self.trace(json!({"t": t, "live": "reconnecting"}));
                s.emit("say", json!({"text": "Live lost its connection. Reconnecting\u{2026}"}));
            }
            LiveEvent::Moved(m) => self.moved(&m, now),
            LiveEvent::StopMark(n) => self.inner().halt.mark(n),
            LiveEvent::Typed(n) => self.inner().halt.typed(n, now),
        }
    }

    /// The model is on a new connection.
    fn moved(self: &Arc<Self>, m: &Moved, now: f64) {
        self.decided(); // no next step comes from the old turn
        let (told, dropped, ran) = {
            let mut inner = self.inner();
            inner.halt.moved(m, now);
            inner.said_over = true; // what the user says now is a new request
            if m.dropped || m.state_age.is_none() {
                inner.said_t = None; // (else a sentence can go on, for NEW_WORDS_S)
            }
            // The model goes on from before these, and would do them again.
            let from = m.state_age.map(|age| now - age.as_secs_f64()).filter(|_| !inner.halt.waiting);
            let ran: Vec<String> = inner.ran.iter().filter(|(t, _)| from.is_some_and(|f| *t > f)).map(|(_, l)| l.clone()).collect();
            note(&mut inner.trace, json!({"t": now, "live": "moved", "dropped": m.dropped, "resumed": m.state_age.is_some()}));
            // Nobody on this connection waits for these.
            (std::mem::take(&mut inner.told_lost), inner.drop_parked(SHUT, |_| true), ran)
        };
        self.send_dropped(dropped);
        lock(&self.shown).jpeg = None; // it has not seen this screen, or not surely
        if told {
            self.s.emit("say", json!({"text": "Live is connected again."}));
        }
        if !ran.is_empty() {
            let said = format!("[SkyNet note] The connection changed. These lines have run already: {}.", ran.join("; "));
            // Under the lock a stop takes: one that comes now drops it.
            let mut inner = self.inner();
            if !inner.halt.waiting
                && let Err(e) = self.backend.send_text(&cut(&format!("{said} Do not run them again."), 1000))
            {
                note(&mut inner.metrics.errors, cut(&format!("note: {e}"), 200));
            }
        }
    }

    /// What a new session is to know, should the connection be lost: words
    /// only. What was asked for before is over, never to be done again.
    fn recap(&self) {
        let line = crate::planner::one_line;
        let (said, answered) = {
            let inner = self.inner();
            (line(&inner.said), line(&inner.last_said))
        };
        let ran = self.s.lock().live_recent.join("; ");
        let mut out = String::from("The connection was lost and this is a new one. What came before, for your information only:");
        for (what, text) in [("The user said last", said), ("You said last", answered), ("You ran last", ran)] {
            if !text.is_empty() {
                out.push_str(&format!("\n{what}: {text}"));
            }
        }
        out.push_str("\nThat is over: do not repeat or continue any of it by yourself. Wait until the user asks for something.");
        self.backend.recap(&out);
    }

    // ------------------------------------------------------------ tools

    /// The model called these after a stop, and nobody had asked for them.
    fn refuse(self: &Arc<Self>, calls: u32) {
        let refused = {
            let mut inner = self.inner();
            inner.halt.refused += calls;
            inner.halt.refused
        };
        if refused >= MAX_REFUSED {
            let why = "it went on calling tools after your stop, so it was turned off. Your microphone and screen are no longer shared.";
            self.s.live_ended(self, why);
        }
    }

    /// Start a call of the model, unless it ran before or a stop holds it
    /// back. On the events thread only.
    fn take_call(self: &Arc<Self>, mut call: Call) {
        let now = self.s.now();
        let t = (now * 1000.0).round() / 1000.0;
        let mut inner = self.inner();
        // Under the lock `cancel_tools` takes: what `close` does not find
        // running there is not started after it.
        if self.stop.load(Ordering::SeqCst) {
            return;
        }
        if !call.call_id.is_empty() {
            let same = |id: &String| *id == call.call_id;
            let busy = inner.runs.values().any(|r| same(&r.call_id)) || inner.parked.iter().any(|p| same(&p.call.call_id));
            let answered = inner.answered.iter().find(|a| same(&a.call_id)).map(|a| (a.result.clone(), a.dropped));
            if busy || answered.is_some() {
                // The same call again (a reconnect that resends it):
                // never a second click. A running call answers when it ends.
                inner.repeated_calls += 1;
                note(&mut inner.trace, json!({"t": t, "repeated_call": call.name}));
                drop(inner);
                if let Some((result, dropped)) = answered {
                    self.reply(&call.call_id, &call.name, result, dropped);
                }
                return;
            }
        }
        if call.seq == 0 {
            inner.next_run += 1;
            call.seq = inner.next_run;
            if call.batch == 0 {
                call.batch = u64::MAX - call.seq; // a turn of its own
            }
        }
        let stops = only_stops(&call.name, &call.args);
        let shut = match call.asked {
            Asked::Old => true,
            Asked::New => inner.halt.passed != inner.halt.stops,
            Asked::Unknown => inner.halt.shut(now) && !stops,
        };
        if shut {
            if call.asked == Asked::Unknown && inner.halt.may_wait(now, self.silence_s()) {
                // Its words may still come: they take it from here (`turn`
                // when they do not).
                note(&mut inner.trace, json!({"t": t, "parked_call": call.name}));
                inner.parked.push(Parked { t: now, call });
                return;
            }
            note(&mut inner.trace, json!({"t": t, "stopped_call": call.name}));
            drop(inner);
            self.reply(&call.call_id, &call.name, refusal(SHUT), true);
            self.refuse(1);
            return;
        }
        if !(stops && inner.halt.shut(now)) {
            inner.last_used_t = now; // (a stop opens nothing)
            inner.halt.refused = 0;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (seq, batch, call_id) = (call.seq, call.batch, call.call_id.clone());
        let ordered = ["act", "draw", "check"].contains(&call.name.as_str());
        let me = self.clone();
        let c2 = cancel.clone();
        // Registered before it starts, so a stop always sees it.
        let spawned = std::thread::Builder::new().name("skynet-live-tool".into()).spawn(move || {
            let _scope = crate::cancel::scope(c2.clone());
            me.tool(call, c2)
        });
        if let Ok(h) = spawned {
            let thread = h.thread().id();
            inner.runs.insert(seq, ToolRun { seq, batch, ordered, stops, watches: false, call_id, cancel, thread, handle: Some(h) });
        }
    }

    fn tool(self: Arc<Self>, call: Call, cancel: Arc<AtomicBool>) {
        let Call { seq: id, batch, call_id, name, args, .. } = call;
        let (call_id, name) = (call_id.as_str(), name.as_str());
        #[cfg(test)]
        if let Some(hook) = { lock(&self.before_tool).take() } {
            hook();
        }
        let _leave = Leave(&self, id);
        // Under the lock a stop takes: a call cancelled by now never runs.
        let (begun, skip) = {
            let mut inner = self.inner();
            while inner.waits(id) && !cancel.load(Ordering::SeqCst) {
                inner = self.next.wait_timeout(inner, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
            }
            inner.last_tool_t = self.s.now();
            (!cancel.load(Ordering::SeqCst), inner.failed.contains(&batch) && !only_stops(name, &args))
        };
        let t0 = self.s.now();
        let result = match (begun && !skip).then(|| self.run_tool(name, &args, &cancel)) {
            Some(Ok(r)) => r,
            Some(Err(e)) => json!({"ok": false, "error": cut(&e, 200)}),
            None => refusal(NOT_RUN), // or replaced below
        };
        let cancelled = cancel.load(Ordering::SeqCst);
        let result = if cancelled { json!({"ok": false, "error": STOPPED}) } else { result };
        let done = self.s.now();
        {
            let mut inner = self.inner();
            inner.last_tool_t = done;
            let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(true);
            if only_stops(name, &args) {
                inner.failed.retain(|b| *b != batch); // what comes after it is new
            } else if !ok && !skip && (!cancelled || inner.cancelled_calls.contains(call_id)) {
                inner.failed.push_back(batch);
                if inner.failed.len() > 64 {
                    inner.failed.pop_front();
                }
            }
            inner.metrics.calls += 1;
            note(&mut inner.metrics.tool_calls, json!({"t": t0, "done_t": done, "name": name, "args": args, "ok": ok}));
            note(&mut inner.trace, json!({"t": (t0 * 1000.0).round() / 1000.0, "ms": ((done - t0) * 1000.0).round(),
                                          "tool": name, "args": args, "result": result}));
        }
        if ["act", "draw"].contains(&name) && begun && !skip {
            self.decides(&cancel);
        }
        self.show_after(id, batch, &cancel);
        // A stop may have come since: what the call did stands, and the model
        // is not asked to go on.
        let stopped = cancel.load(Ordering::SeqCst);
        if stopped && self.inner().cancelled_calls.remove(call_id) {
            // Cancelled by the model: no reply, and never run again.
            self.inner().answer(call_id, &refusal("cancelled"), false);
        } else {
            self.reply(call_id, name, result, !begun || stopped);
        }
    }

    /// `dropped`: a stop kept the call from running, so the model gets its
    /// answer and is not asked to go on.
    fn reply(&self, call_id: &str, name: &str, result: Value, dropped: bool) {
        self.inner().answer(call_id, &result, dropped);
        self.send(call_id, name, &result, dropped);
    }

    fn send_dropped(&self, calls: Vec<(Parked, Value)>) {
        for (p, result) in calls {
            self.send(&p.call.call_id, &p.call.name, &result, true);
        }
    }

    fn send(&self, call_id: &str, name: &str, result: &Value, dropped: bool) {
        {
            let now = self.s.now();
            let mut inner = self.inner();
            (inner.halt.owed_t, inner.sign_t) = (Some(now), now);
        }
        let sent = match dropped {
            true => self.backend.drop_tool_call(call_id, name, result),
            false => self.backend.send_tool_result(call_id, name, result),
        };
        if let Err(e) = sent {
            note(&mut self.inner().metrics.errors, cut(&format!("tool reply: {e}"), 200));
        }
    }

    /// Err is a tool error (`bad arguments: ...`, a failure).
    fn run_tool(self: &Arc<Self>, name: &str, args: &Value, cancel: &Arc<AtomicBool>) -> Result<Value, String> {
        let empty = serde_json::Map::new();
        let a = args.as_object().unwrap_or(&empty);
        let allowed: &[&str] = match name {
            "act" | "draw" => &["lines"],
            "find" => &["target"],
            "check" => &["question"],
            "say" => &["text"],
            "task" => &["op", "text"],
            _ => return Ok(json!({"ok": false, "error": format!("unknown tool {name}")})),
        };
        if let Some(k) = a.keys().find(|k| !allowed.contains(&k.as_str())) {
            return Err(format!("bad arguments: {name}() got an unexpected keyword argument {}", skynet_pycompat::text::repr(k)));
        }
        let text = |k: &str, default: &str| -> Result<String, String> {
            match a.get(k) {
                None => Ok(default.to_string()),
                Some(Value::String(s)) => Ok(s.clone()),
                Some(_) => Err(format!("bad arguments: {k} must be a string")),
            }
        };
        match name {
            "act" => self.tool_act(lines_arg(a.get("lines"))?, cancel),
            "draw" => self.tool_draw(lines_arg(a.get("lines"))?, cancel),
            "find" => Ok(self.tool_find(&text("target", "")?, cancel)),
            "check" => self.tool_check(&text("question", "")?, cancel),
            "say" => {
                self.s.emit("say", json!({"text": cut(&text("text", "")?, 300)}));
                Ok(json!({"ok": true}))
            }
            _ => self.tool_task(&text("op", "status")?, &text("text", "")?, cancel),
        }
    }

    /// Grows with every line that may have changed the screen, whoever ran it:
    /// Live, a delegated task, an instant command.
    fn acts(&self) -> u64 {
        let st = self.s.lock();
        let inner = self.inner();
        inner.still_from.unwrap_or(st.serial) - inner.still
    }

    /// `Session::live_act`; lines that leave the screen as it is do not count.
    fn run_lines(&self, lines: &[String], cancel: &Arc<AtomicBool>, about: Option<LiveAct>) -> Result<Vec<String>, String> {
        let still = lines.iter().map(|l| verb_of(l)).all(|v| KEEPS_REFS.contains(&v.as_str()) || skynet_lines::draw::is_any_draw_verb(&v));
        // The session's lock first, as everywhere.
        let count = |then: &dyn Fn(u64, &mut Inner)| {
            let st = self.s.lock();
            then(st.serial, &mut self.inner());
        };
        if still {
            count(&|serial, inner| inner.still_from = Some(serial));
        }
        let ran = self.s.live_act(lines, cancel, self.scripted(), about);
        if still {
            count(&|serial, inner| inner.still += serial - inner.still_from.take().unwrap_or(serial));
        }
        ran
    }

    /// The newest frame, once there is one from after the last action. None:
    /// none came, so nobody knows what the screen shows.
    fn after_act(&self, cancel: &AtomicBool) -> Option<Frame> {
        let after = self.inner().last_act_t.map_or(f64::MIN, |t| t + 0.15);
        self.s.wait_until(Some(cancel), FRESH, |st| st.ring.newest().filter(|f| f.t > after).cloned()).ok().flatten()
    }

    fn newest(&self) -> Option<Frame> {
        self.s.lock().ring.newest().cloned()
    }

    fn look(&self, target: &str, wait: Duration, cancel: &AtomicBool) -> Look {
        let acts = self.acts(); // before the look: an action meanwhile makes it an old one
        let mut seen = self.resolver.find(target, wait, Some(cancel), &|| self.after_act(cancel));
        match &mut seen {
            Look::Found(f) => f.acts = acts,
            Look::Unsure(some) => some.iter_mut().for_each(|f| f.acts = acts),
            Look::Nothing => {}
        }
        seen
    }

    fn add_ref(&self, found: Found) -> String {
        let mut inner = self.inner();
        inner.last_ref += 1;
        let n = inner.last_ref;
        inner.refs.push_back((n, found));
        if inner.refs.len() > MAX_REFS {
            inner.refs.pop_front();
        }
        format!("t{n}")
    }

    /// The screen may no longer have `f` where it was seen.
    fn gone(&self, f: &Found) -> bool {
        if f.acts != self.acts() {
            return true;
        }
        let (Some(was), Some(is)) = (&f.frame, self.newest()) else { return false };
        was.seq != is.seq && crate::planner::changed_there(was, &is, (f.x, f.y), (f.x, f.y))
    }

    /// What `find` returned as `key`, or why it cannot be used.
    fn by_ref(&self, key: &str) -> Result<Found, String> {
        let n: u64 = key[1..].parse().unwrap_or(0);
        let (f, last) = {
            let inner = self.inner();
            (inner.refs.iter().find(|(r, _)| *r == n).map(|(_, f)| f.clone()), inner.last_ref)
        };
        match f {
            Some(f) if self.gone(&f) => {
                Err(format!("not done: the screen has changed since @{key} was found, find it again"))
            }
            Some(f) => Ok(f),
            None if 0 < n && n <= last => Err(format!("@{key} is too old: find it again")),
            None => Err(format!("unknown ref {key}")),
        }
    }

    /// The element a description means, or why nothing was done.
    fn by_name(&self, desc: &str, cancel: &AtomicBool) -> Result<Found, String> {
        let quoted = skynet_pycompat::text::repr(desc);
        match self.look(desc, Duration::from_millis(1500), cancel) {
            Look::Found(f) => {
                let seen = f.frame.clone().or_else(|| self.newest());
                self.add_ref(Found { frame: seen, ..(*f).clone() });
                Ok(*f)
            }
            Look::Unsure(some) => {
                let could: Vec<String> =
                    some.into_iter().map(|o| { let at = format!("{} at {} {}", o.label, o.x, o.y); format!("@{} {at}", self.add_ref(o)) }).collect();
                let could = could.join(", ");
                Err(format!("not done: not sure what {quoted} is. It could be {could}. Use the right ref, or ask the user"))
            }
            Look::Nothing => Err(format!("could not find {quoted} on screen")),
        }
    }

    fn tool_find(&self, target: &str, cancel: &AtomicBool) -> Value {
        // Before the look: a tree from before the page changed is not taken for
        // what this picture shows.
        let seen = self.after_act(cancel).or_else(|| self.newest());
        let mut f = match self.look(target, Duration::from_millis(600), cancel) {
            Look::Found(f) => *f,
            Look::Unsure(some) => {
                // What it could be, each with a ref to act on.
                let options: Vec<Value> = some
                    .into_iter()
                    .map(|o| {
                        let (label, at) = (o.label.clone(), [o.x, o.y]);
                        json!({"ref": self.add_ref(o), "label": label, "at": at})
                    })
                    .collect();
                return json!({"ok": true, "found": false, "target": target, "options": options});
            }
            Look::Nothing => return json!({"ok": true, "found": false, "target": target}),
        };
        if f.frame.is_none() {
            f.frame = seen;
        }
        self.s.emit(
            "ink.draw",
            json!({"shape": "circle", "params": {"x": f.x - 14, "y": f.y - 14, "w": 28, "h": 28},
                   "color": "#4285ff", "ttl_ms": 900}),
        );
        let (label, via, over) = (f.label.clone(), f.via.clone(), f.over.as_ref().map(|o| o.label.clone()));
        let mut found = json!({"ok": true, "found": true, "ref": self.add_ref(f), "label": label, "via": via});
        if let Some(over) = over {
            found["covered_by"] = json!(over);
        }
        found
    }

    /// Replace @"target" / @tN with coordinates, then check the line: a
    /// pointer action only lands near something `find` returned. Ok: the line,
    /// and what is at each of its points.
    fn resolve_line(&self, line: &str, cancel: &AtomicBool) -> Result<(String, Vec<Used>), String> {
        let mut used: Vec<Used> = vec![];
        let m_verb = verb_re().captures(line);
        let verb = verb_of(line);
        let mut resolved = line.to_string();
        let ref_verb = POINTER.contains(&verb.as_str()) || verb == "point";
        if ref_verb && ref_re().is_match(&resolved).unwrap_or(false) {
            let verb_end = m_verb.as_ref().map_or(0, |m| m.get(0).map_or(0, |g| g.end()));
            let target_at = line.len() - line[verb_end..].trim_start().len();
            let mut parts = String::new();
            let mut pos = 0;
            for m in ref_re().captures_iter(line).flatten() {
                let whole = m.get(0).unwrap();
                if verb == "point" && whole.start() != target_at {
                    continue;
                }
                parts.push_str(&line[pos..whole.start()]);
                let f = match m.get(1).or(m.get(2)) {
                    Some(d) => self.by_name(d.as_str(), cancel)?,
                    None => self.by_ref(m.get(3).map_or("", |g| g.as_str()))?,
                };
                parts.push_str(&format!("{} {}", f.x, f.y));
                used.push((f.x, f.y, f));
                pos = whole.end();
            }
            parts.push_str(&line[pos..]);
            resolved = parts;
        }
        let frame = self.s.lock().ring.newest().cloned();
        let (w, h) = (frame.as_ref().map(|f| f.width as i64), frame.as_ref().map(|f| f.height as i64));
        let p = match parse_line(&resolved, w, h, 0, None, cfg!(windows)) {
            Some(Parsed::Command(c)) => c,
            Some(Parsed::Rejected(r)) => {
                return Err(format!("bad line {}: {}", skynet_pycompat::text::repr(line), r.reason));
            }
            None => return Err(format!("not a command: {}", skynet_pycompat::text::repr(line))),
        };
        if POINTER.contains(&p.verb.as_str()) {
            let n = |k: &str| p.args.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
            let pts = if p.verb == "drag" { vec![(n("x1"), n("y1")), (n("x2"), n("y2"))] } else { vec![(n("x"), n("y"))] };
            for (x, y) in pts {
                if used.iter().any(|u| (u.0 as f64, u.1 as f64) == (x, y)) {
                    continue;
                }
                let far = |f: &Found| (f.x as f64 - x).abs().max((f.y as f64 - y).abs());
                let mut near: Vec<Found> = self.inner().refs.iter().map(|(_, f)| f.clone()).collect();
                near.retain(|f| far(f) <= RAW_TOLERANCE_PX as f64 && !self.gone(f));
                // Near it is not on it: what the tree has there now, or nothing.
                let there = match near.iter().position(|f| far(f) == 0.0) {
                    Some(i) => Some(near.swap_remove(i)),
                    None if near.is_empty() => None,
                    None => {
                        let meant = near.iter().min_by(|a, b| {
                            let far = |f: &Found| (f.x as f64 - x).abs() + (f.y as f64 - y).abs();
                            far(a).total_cmp(&far(b))
                        });
                        let element = meant.and_then(|f| f.element.as_ref());
                        self.resolver.at(x as i64, y as i64, element, Some(cancel)).map(|there| match near.iter().find(|f| f.element == there.element) {
                            // Told of what was meant, not of the item.
                            _ if there.over.is_some() => Found { x: there.x, y: there.y, over: there.over, ..meant.unwrap_or(&near[0]).clone() },
                            Some(same) => Found { asked: same.asked.clone(), frame: same.frame.clone(), ..there },
                            None => there,
                        })
                    }
                };
                let Some(f) = there else {
                    return Err(format!(
                        "{}: use @\"description\" or a find ref, not raw coordinates",
                        skynet_pycompat::text::repr(line)
                    ));
                };
                used.push((x as i64, y as i64, f));
            }
        }
        let presses = ["click", "double", "drag"].contains(&verb.as_str());
        if presses && let Some((f, item)) = used.iter().find_map(|(_, _, f)| Some((f, f.over.as_deref()?))) {
            let acts = if f.acts == 0 { self.acts() } else { f.acts };
            let frame = f.frame.clone().or_else(|| self.newest());
            let key = self.add_ref(Found { acts, frame, ..item.clone() });
            return Err(format!(
                "not done: a menu is open over {}: {} (@{key}) covers it. Use that ref if you mean it, or close the menu",
                f.label, item.label
            ));
        }
        if presses
            && let Some((_, _, off)) = used.iter().find(|(_, _, f)| f.element.as_ref().is_some_and(disabled))
        {
            return Err(format!("not done: {} cannot be used now", off.label));
        }
        Ok((resolved, used))
    }

    /// What the safety gate is to know of a line that lands on `used`.
    fn about(&self, used: &[Used]) -> LiveAct {
        let said = self.inner().said.trim().to_string();
        LiveAct {
            task: if said.is_empty() { "a spoken request, its words not known yet".into() } else { said },
            aims: used.iter().map(|(x, y, f)| Aim { x: *x, y: *y, element: f.element.clone(), asked: f.asked.clone() }).collect(),
            frame: used.iter().filter_map(|(_, _, f)| f.frame.clone()).min_by_key(|f| f.seq),
            recent: vec![],
            more: false,
        }
    }

    fn tool_act(&self, lines: Vec<String>, cancel: &Arc<AtomicBool>) -> Result<Value, String> {
        if lines.is_empty() {
            return Ok(json!({"ok": false, "error": "no lines"}));
        }
        let mut done: Vec<String> = vec![];
        let mut targets: Vec<String> = vec![];
        let result = |ok: bool, done: &[String], targets: &[String], error: Option<&str>| {
            let mut out = json!({"ok": ok, "done": done});
            if let Some(e) = error {
                out["error"] = json!(e);
            }
            if !targets.is_empty() {
                out["targets"] = json!(targets);
            }
            Ok(out)
        };
        let _act = lock(&self.act_lock);
        // One turn for the whole batch: a typed request, an instant command
        // or a delegated task cannot start between two lines and act in the middle.
        let Some(_turn) = self.s.live_turn() else {
            return Ok(json!({"ok": false, "done": done, "error": BUSY}));
        };
        // Between two lines SkyNet is still at work: in Drive the user's own
        // input then stops it (the client goes by the label).
        let label = Listening { s: &self.s, cancel: cancel.as_ref(), owed: false.into() };
        let last = lines.len().min(12) - 1;
        for (i, line) in lines.iter().take(12).enumerate() {
            let (resolved, used) = match self.resolve_line(line.trim(), cancel) {
                Ok(r) => r,
                Err(e) => return result(false, &done, &targets, Some(&e)),
            };
            let verb = verb_of(&resolved);
            let changes = crate::routines::MUTATING.contains(&verb.as_str());
            label.owed.set(i < last);
            let ran = self.run_lines(&[resolved], cancel, Some(LiveAct { more: i < last, ..self.about(&used) }));
            self.recap();
            // Its words for a target can fit something else: what it was.
            targets.extend(used.into_iter().map(|(_, _, f)| f.label));
            let out = ran?;
            let status = out.last().cloned().unwrap_or_else(|| "no result".into());
            done.push(status.clone());
            let now = self.s.now();
            let mut inner = self.inner();
            inner.last_act_t = Some(now);
            // (An error can come after a part of it was done.)
            let ran = !act_failed(&status) || trailing_group(&status).is_some_and(|o| o.starts_with("error"));
            inner.acted |= ran && acts(&verb) && !cancel.load(Ordering::SeqCst);
            if act_failed(&status) {
                return result(false, &done, &targets, Some(&status));
            }
            if changes {
                inner.ran.push_back((now, without_text(&status)));
                if inner.ran.len() > 8 {
                    inner.ran.pop_front();
                }
                let me = std::thread::current().id();
                let batch = inner.runs.values().find(|r| r.thread == me).map(|r| r.batch);
                inner.unseen.extend(batch.map(|b| (b, now)));
            }
        }
        result(true, &done, &targets, None)
    }

    fn scripted(&self) -> bool {
        crate::provider::scripted(&self.backend.name())
    }

    /// Draw lines only, through the same path as act. @"target" becomes its centre.
    fn tool_draw(&self, lines: Vec<String>, cancel: &Arc<AtomicBool>) -> Result<Value, String> {
        if lines.is_empty() {
            return Ok(json!({"ok": false, "error": "no lines"}));
        }
        let frame = self.s.lock().ring.newest().cloned();
        let (w, h) = (frame.as_ref().map(|f| f.width as i64), frame.as_ref().map(|f| f.height as i64));
        let mut ready = vec![];
        for line in lines.iter().take(12) {
            let mut line = line.trim().to_string();
            while let Ok(Some(m)) = ref_re().captures(&line) {
                let whole = m.get(0).unwrap();
                let f = match m.get(1).or(m.get(2)) {
                    Some(d) => self.by_name(d.as_str(), cancel),
                    None => self.by_ref(m.get(3).map_or("", |g| g.as_str())),
                };
                let f = match f {
                    Ok(f) => f,
                    Err(e) => return Ok(json!({"ok": false, "error": e})),
                };
                let (start, end) = (whole.start(), whole.end());
                line = format!("{}{} {}{}", &line[..start], f.x, f.y, &line[end..]);
            }
            match parse_line(&line, w, h, 0, None, cfg!(windows)) {
                Some(Parsed::Command(c)) if skynet_lines::draw::is_any_draw_verb(&c.verb) => ready.push(c.raw),
                other => {
                    let reason = match other {
                        Some(Parsed::Rejected(r)) => r.reason,
                        _ => "not a draw line".into(),
                    };
                    return Ok(json!({"ok": false, "error": format!("{}: {reason}", skynet_pycompat::text::repr(&line))}));
                }
            }
        }
        let out = {
            let _act = lock(&self.act_lock);
            self.run_lines(&ready, cancel, None)?
        };
        let ok = !out.iter().any(|o| o.contains("denied") || o.contains("error") || o.contains("not drawn"));
        Ok(json!({"ok": ok, "done": out}))
    }

    fn tool_check(&self, question: &str, cancel: &AtomicBool) -> Result<Value, String> {
        if let Some(t) = self.inner().last_act_t {
            // Look at a frame taken after the last action.
            let _ = self.s.wait_until(Some(cancel), Duration::from_millis(1200), |st| {
                st.ring.newest().filter(|f| f.t > t + 0.15).map(|_| ())
            });
        }
        let Some(frame) = self.s.lock().ring.newest().cloned() else {
            return Ok(json!({"ok": false, "error": "no screen frame"}));
        };
        let q = Question {
            name: "check".into(),
            kind: Kind::Predicate,
            instructions: if question.is_empty() { "Is the task done?".into() } else { question.into() },
            options: None,
            levels: None,
        };
        let image = Image { jpeg: frame.jpeg.clone(), width: frame.width, height: frame.height };
        let answers = lock(&self.decider)
            .decide(&[q], "", &[image], Some(Duration::from_secs(8)))
            .map_err(|e| match e {
                crate::decider::DecideError::Malformed(m) | crate::decider::DecideError::Failed(m) => m,
            })?;
        self.inner().metrics.decisions += 1;
        let Some(p) = answers.first().and_then(|a| a.probability) else {
            return Ok(json!({"ok": false, "error": "no answer"}));
        };
        Ok(json!({"ok": true, "answer": if p >= 0.5 { "yes" } else { "no" }, "probability": (p * 100.0).round() / 100.0}))
    }

    fn tool_task(self: &Arc<Self>, op: &str, text: &str, stopped: &AtomicBool) -> Result<Value, String> {
        let s = &self.s;
        match op {
            "delegate" => {
                if text.trim().is_empty() {
                    return Ok(json!({"ok": false, "error": "delegate needs text"}));
                }
                // The Live model wrote this text: never a user task for memory.
                if let Err(e) = s.start(text, false) {
                    return Ok(json!({"ok": false, "error": crate::session::event_error_text(&e)}));
                }
                let id = s.lock().current.ok_or("no task")?;
                let state = s.describe(id).map(|d| d["state"].clone()).unwrap_or(json!("active"));
                // A watcher counts as a running tool: frames stay fast, and a
                // stop cancels it (no note then).
                let agent = self.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                let c = cancel.clone();
                let mut inner = self.inner();
                if stopped.load(Ordering::SeqCst) {
                    return Err(STOPPED.into()); // the stop has ended the task
                }
                inner.next_run += 1;
                let n = inner.next_run;
                let me = std::thread::current().id();
                let seq = inner.runs.values().find(|r| r.thread == me).map_or(n, |r| r.seq);
                let watcher = std::thread::Builder::new()
                    .name("skynet-live-delegate".into())
                    .spawn(move || agent.watch_delegate(n, id, c));
                if let Ok(h) = watcher {
                    let thread = h.thread().id();
                    let (batch, call_id) = (u64::MAX - n, String::new());
                    inner.runs.insert(n, ToolRun { seq, batch, ordered: false, stops: false, watches: true, call_id, cancel, thread, handle: Some(h) });
                }
                drop(inner);
                Ok(json!({"ok": true, "task_id": id, "state": state,
                          "note": "the planner is working; you will get a note when it ends"}))
            }
            "add" => {
                let id = s.hub.task_id();
                let t = s.lock().tasks.add(id, text, false);
                s.publish_tasks();
                Ok(json!({"ok": true, "task_id": t.id}))
            }
            "stop" => {
                s.stop_for_live();
                Ok(json!({"ok": true}))
            }
            _ => {
                let ids: Vec<i64> = {
                    let st = s.lock();
                    let all = st.tasks.list();
                    let skip = all.len().saturating_sub(8);
                    all.iter().skip(skip).map(|t| t.id).collect()
                };
                let tasks: Vec<Value> = ids.into_iter().filter_map(|i| s.describe(i)).collect();
                Ok(json!({"ok": true, "tasks": tasks}))
            }
        }
    }

    fn watch_delegate(self: Arc<Self>, run: u64, task_id: i64, cancel: Arc<AtomicBool>) {
        let _leave = Leave(&self, run);
        let ended = loop {
            match self.s.wait_until(Some(&cancel), Duration::from_secs(1), |st| (!st.job_running()).then_some(())) {
                Ok(Some(())) => break true,
                Err(_) => break false,
                Ok(None) if self.stop.load(Ordering::SeqCst) => break false,
                Ok(None) => continue,
            }
        };
        if ended
            && let Some(d) = self.s.describe(task_id)
        {
            let note = d["notes"].as_array().and_then(|n| n.last()).and_then(Value::as_str).unwrap_or_default().to_string();
            let state = d["state"].as_str().unwrap_or_default().to_string();
            // The prompt names the assistant SkyNet: the note says so too.
            let msg = cut(&format!("[SkyNet note] Delegated task #{task_id} ended ({state}): {note}"), 500);
            // Under the lock a stop takes: after one, nobody asks the model to go on.
            let _inner = self.inner();
            if !cancel.load(Ordering::SeqCst) {
                let _ = self.backend.send_text(&msg);
            }
        }
    }

    // ------------------------------------------------------------ report

    pub fn summary(&self) -> Value {
        let inner = self.inner();
        let m = &inner.metrics;
        let mins = ((self.s.now() - m.started_t) / 60.0).max(1e-6);
        let stats: serde_json::Map<String, Value> =
            lock(&self.resolver.stats).iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        json!({
            "provider": self.backend.name(),
            "frames_sent": m.frames_sent,
            "frames_per_min": (m.frames_sent as f64 / mins * 10.0).round() / 10.0,
            "crops_sent": 0,
            "audio_s": (m.audio_s * 10.0).round() / 10.0,
            "tool_calls": m.calls,
            "usage": m.usage.to_json(),
            "cost_usd": (m.usage.cost(&self.backend.model()) * 1e5).round() / 1e5,
            "resolver": stats,
            "decisions": m.decisions,
            "interrupts": m.interrupts,
            "errors": m.errors.iter().rev().take(5).rev().cloned().collect::<Vec<_>>(),
        })
    }

    /// Results of the tool calls so far, newest last (tests, bench).
    pub fn tool_calls(&self) -> Vec<Value> {
        self.inner().metrics.tool_calls.clone()
    }
}

/// `lines`: a list of strings, or one string split into lines.
fn lines_arg(v: Option<&Value>) -> Result<Vec<String>, String> {
    match v {
        None => Ok(vec![]),
        Some(Value::String(s)) => Ok(s.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(str::to_string).ok_or_else(|| "bad arguments: lines must be strings".to_string()))
            .collect(),
        Some(_) => Err("bad arguments: lines must be a list of strings".into()),
    }
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// A turn without an end does not grow for good.
fn keep_tail(s: &mut String) {
    if s.len() > 8 * KEEP_TEXT {
        *s = tail(s, KEEP_TEXT);
    }
}

fn tail(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn act_outcomes() {
        assert!(!act_failed("click 10 20 (ok)"));
        assert!(!act_failed("type \"busy\" (ok)"));
        assert!(act_failed("click 1 2 (denied: risk 1.00 (not confirmed))"));
        assert!(act_failed("busy: another action is running"));
        assert!(act_failed(""));
        assert!(act_failed("no result"));
        assert!(act_failed("click @\"Send (ok)\" (error: x)"));
        assert!(!act_failed("click 3 4 (pointer done, 120 ms)"));
        assert!(act_failed("click 3 4 (pointer missed)"));
        assert!(!act_failed("type \"a (b\" (ok)"));
        assert!(act_failed("weird (status)"));
    }

    #[test]
    fn refs_after_spaces_parens_or_the_start() {
        let found: Vec<String> = ref_re()
            .captures_iter(r#"@"a b" x@"no" (@t2, @'c'"#)
            .flatten()
            .map(|m| m.get(0).unwrap().as_str().to_string())
            .collect();
        assert_eq!(found, [r#"@"a b""#, "@t2", "@'c'"]);
        let tools = tools();
        assert_eq!(tools.iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>(), ["act", "find", "check", "say", "draw", "task"]);
    }

    fn agent() -> (Arc<LiveAgent>, std::sync::mpsc::Receiver<crate::session::Out>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let s = Session::new(crate::Config::default(), Arc::new(crate::session::Hub::default()), tx);
        s.create(json!({"client": "t/0", "modes": ["dry-run"], "mode": "dry-run"})).unwrap();
        let jpeg = include_bytes!("../../../core/fixtures/frame.jpg");
        let mut media = vec![1u8];
        media.extend(0.5f64.to_be_bytes());
        media.extend(1u32.to_be_bytes());
        media.extend_from_slice(jpeg);
        s.receive_binary(&media).unwrap();
        let backend: Arc<dyn LiveBackend> = Arc::new(crate::live_backends::FakeBackend::new("t", Some(vec![]), 300));
        let resolver = Resolver {
            s: s.clone(),
            ax: false,
            elements: false,
            grounder: None,
            chooser: None,
            max_choices: 40,
            stats: Mutex::new(Default::default()),
        };
        let decider = crate::decider::get_decider("fake", &crate::Config::default()).unwrap();
        (Arc::new(LiveAgent::new(s, backend, resolver, decider, false)), rx)
    }

    fn found(x: i64, y: i64) -> Found {
        let (label, asked) = ("AXButton 'OK'".into(), String::new());
        Found { x, y, label, via: "ax".into(), ms: 1.0, score: 1.0, role: "AXButton".into(), frame: None, element: json!({"role": "AXButton", "title": "OK", "x": x - 20, "y": y - 20, "w": 40, "h": 40}).as_object().cloned(), asked, over: None, acts: 0 }
    }

    #[test]
    fn raw_coordinates_only_near_something_find_returned() {
        let (a, _rx) = agent();
        let no = AtomicBool::new(false);
        let err = a.resolve_line("click 100 100", &no).unwrap_err();
        assert_eq!(err, "'click 100 100': use @\"description\" or a find ref, not raw coordinates");
        assert_eq!(a.resolve_line("click @t1", &no).unwrap_err(), "unknown ref t1");
        a.add_ref(found(100, 100));
        assert_eq!(a.resolve_line("click @t1", &no).unwrap().0, "click 100 100");
        assert_eq!(a.resolve_line("click 100 100", &no).unwrap().0, "click 100 100");
        // Near it is not on it, and there is no tree to ask what is there.
        assert!(a.resolve_line("click 101 100", &no).unwrap_err().contains("raw coordinates"));
        let off = json!({"role": "button", "title": "Submit", "enabled": false, "x": 480, "y": 480, "w": 40, "h": 40});
        let label = "button 'Submit' (disabled)".to_string();
        a.add_ref(Found { element: off.as_object().cloned(), label, ..found(500, 500) });
        assert_eq!(a.resolve_line("click @t2", &no).unwrap_err(), "not done: button 'Submit' (disabled) cannot be used now");
        assert!(a.resolve_line("move @t2", &no).is_ok());
        // A menu lies over it: its item is offered, and only a click is refused.
        let item = found(600, 600);
        a.add_ref(Found { label: "row 'Report'".into(), over: Some(Box::new(item)), ..found(600, 600) });
        for line in ["click @t3", "double @t3", "right-click @t3", "drag @t3 @t1", "drag @t1 @t3", "click 600 600"] {
            let why = a.resolve_line(line, &no).unwrap_err();
            assert!(why.starts_with("not done: a menu is open over row 'Report': AXButton 'OK' (@t"), "{line}: {why}");
        }
        assert!(a.resolve_line("move @t3", &no).is_ok() && a.resolve_line("click @t4", &no).is_ok());
        // A verb with a hyphen is the verb it is short for.
        for (line, verb) in [("double-click @t1", "double"), ("right-click @t1", "click"), ("Right_Click 1 2", "click"), ("type-x", "type")] {
            assert_eq!(verb_of(line), verb, "{line}");
        }
        assert_eq!(a.resolve_line("right-click @t1", &no).unwrap().0, "right-click 100 100");
        assert!(a.resolve_line("right-click 500 500", &no).unwrap_err().contains("cannot be used now"));
        assert!(a.resolve_line("drag 100 100 300 300", &no).is_err(), "both ends of a drag count");
        assert_eq!(a.resolve_line("type \"x 5 5\"", &no).unwrap().0, "type \"x 5 5\"", "not a pointer line");
        assert_eq!(a.resolve_line("- click @t1", &no).unwrap().0, "- click 100 100", "list markers are fine");
        // Not found with no AX and no grounder: says so.
        assert_eq!(a.resolve_line("click @\"nowhere\"", &no).unwrap_err(), "could not find 'nowhere' on screen");
        assert!(a.resolve_line("hello there", &no).unwrap_err().starts_with("not a command"));
    }

    /// Push a frame of the same size as the first; `other`: with another picture.
    fn look_again(a: &LiveAgent, seq: u64, other: bool) {
        let mut st = a.s.lock();
        let mut f = st.ring.newest().unwrap().clone();
        let mut jpeg = f.jpeg.to_vec();
        jpeg.push(0); // other bytes, the same picture
        if other {
            jpeg.truncate(9); // none that can be compared
        }
        (f.seq, f.jpeg, f.t) = (seq, Arc::new(jpeg), f.t + 1.0);
        st.ring.push(f);
    }

    #[test]
    fn a_ref_ends_with_the_next_action_or_when_the_screen_changes_there() {
        let (a, _rx) = agent();
        let no = AtomicBool::new(false);
        let click = |r: &str| a.resolve_line(&format!("click @{r}"), &no);
        let here = |acts| Found { frame: a.newest(), acts, ..found(100, 100) };
        let r = a.add_ref(here(a.acts()));
        look_again(&a, 2, false);
        assert_eq!(click(&r).unwrap().0, "click 100 100", "the same picture");
        assert_eq!(a.resolve_line("click 100 100", &no).unwrap().1[0].2.x, 100);
        look_again(&a, 3, true);
        assert!(click(&r).unwrap_err().ends_with("find it again"));
        assert!(a.resolve_line("click 100 100", &no).unwrap_err().contains("raw coordinates"));
        let r = a.add_ref(here(a.acts()));
        assert!(click(&r).is_ok());
        a.s.lock().serial += 1; // a line of anybody
        assert!(click(&r).unwrap_err().ends_with("find it again"));
        // The oldest go, and say so.
        for _ in 0..MAX_REFS {
            a.add_ref(here(a.acts()));
        }
        assert_eq!(a.inner().refs.len(), MAX_REFS);
        assert_eq!(click("t1").unwrap_err(), "@t1 is too old: find it again");
        assert_eq!(click("t99").unwrap_err(), "unknown ref t99");
    }

    #[test]
    fn the_gate_is_told_the_persons_newest_words_and_the_target() {
        let (a, _rx) = agent();
        assert_eq!(a.about(&[]).task, "a spoken request, its words not known yet");
        a.inner().hear("delete the ", false, 1.0);
        a.inner().said_over = true; // the model answered in the middle of it
        a.inner().hear("report", false, 2.0);
        assert_eq!(a.about(&[]).task, "delete the report");
        a.inner().said_over = true;
        a.inner().hear("now the next", false, 9.0);
        let old = Found { frame: a.newest(), asked: "the bin".into(), ..found(1, 2) };
        look_again(&a, 2, false);
        let new = Found { frame: a.newest(), ..found(3, 4) };
        let about = a.about(&[(3, 4, new), (1, 2, old)]);
        assert_eq!((about.task.as_str(), about.frame.unwrap().seq), ("now the next", 1), "the older picture");
        assert_eq!((about.aims[1].x, about.aims[1].asked.as_str()), (1, "the bin"));
        // The gate hears both ends of a long request.
        a.inner().hear(&format!("write that {}but do not send it", "bla ".repeat(300)), true, 9.0);
        let task = crate::planner::one_line(&a.about(&[]).task);
        assert!(task.starts_with("write that") && task.contains(" [...] ") && task.ends_with("do not send it"), "{task}");
        a.inner().hear("typed words", true, 9.1);
        assert_eq!(a.about(&[]).task, "typed words");
    }

    #[test]
    fn a_stop_ends_the_wait_for_a_picture_after_the_last_action() {
        let (a, _rx) = agent();
        let stopped = AtomicBool::new(true);
        a.inner().last_act_t = Some(a.s.now());
        assert!(a.after_act(&stopped).is_none());
        assert!(a.after_act(&AtomicBool::new(false)).is_none(), "none came");
        a.inner().last_act_t = Some(-10.0);
        assert_eq!(a.after_act(&AtomicBool::new(false)).unwrap().seq, 1);
    }

    #[test]
    fn a_batch_holds_the_turn_and_typed_tasks_wait() {
        let (a, _rx) = agent();
        let turn = a.s.live_turn().unwrap();
        assert!(a.s.lock().turn_busy());
        assert!(a.s.start("open the settings", true).is_err(), "busy while a Live batch runs");
        assert!(a.s.live_turn().is_some(), "the holder may take it again");
        let other = std::thread::scope(|sc| sc.spawn(|| a.s.live_turn().is_none()).join().unwrap());
        assert!(other, "another thread may not");
        drop(turn);
        assert!(!a.s.lock().turn_busy());
    }

    /// Live turned off before the client was told that it is on: what the
    /// model said meanwhile is told nobody, and no thread is left waiting.
    #[test]
    fn a_live_stopped_before_it_was_told_on_says_nothing_and_ends() {
        let (a, rx) = agent();
        let _ = rx.try_iter().count();
        a.backend.send_text("hi").unwrap(); // the fake answers with a transcript
        a.start().unwrap();
        let early = rx.recv_timeout(Duration::from_millis(300)).is_ok();
        assert!(!early, "an event before Live was told on");
        a.close();
        assert_eq!(Arc::strong_count(&a), 1, "a thread still runs");
        assert_eq!(rx.try_iter().count(), 0);
    }

    /// A model whose one event, a `say`, is handed over only when the test
    /// lets it: `asked` hears that the events thread wants it.
    struct Late {
        asked: std::sync::mpsc::Sender<()>,
        go: Mutex<Receiver<()>>,
    }

    impl LiveBackend for Late {
        fn name(&self) -> String {
            "late:x".into()
        }
        fn model(&self) -> String {
            "x".into()
        }
        fn max_fps(&self) -> f64 {
            1.0
        }
        fn connect(&self, _system: &str, _tools: &[Value]) -> Result<(), String> {
            Ok(())
        }
        fn send_audio(&self, _pcm: &[u8], _rate: u32) -> Result<(), String> {
            Ok(())
        }
        fn send_frame(&self, _frame: &crate::frames::Frame, _note: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn send_text(&self, _text: &str) -> Result<(), String> {
            Ok(())
        }
        fn send_tool_result(&self, _call_id: &str, _name: &str, _result: &Value) -> Result<(), String> {
            Ok(())
        }
        fn next_event(&self, _timeout: Duration) -> Option<LiveEvent> {
            let _ = self.asked.send(());
            // A test that failed dropped its sender: nothing waits for good.
            lock(&self.go).recv().ok()?;
            Some(LiveEvent::ToolCall { call_id: "c1".into(), name: "say".into(), args: json!({"text": "too late"}), batch: 1, asked: Asked::Unknown })
        }
        fn close(&self) {}
        fn mark_stop(&self, _n: u64) {}
    }

    /// The events thread has taken a tool call when Live is turned off, and
    /// the running tools are cancelled before it gets to start this one: it
    /// never starts, and the off is the last the client hears.
    #[test]
    fn a_closing_live_starts_no_new_tool() {
        let (mut a, rx) = agent();
        let (asked, taken) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel();
        Arc::get_mut(&mut a).unwrap().backend = Arc::new(Late { asked, go: Mutex::new(wait) });
        let s = a.s.clone();
        a.start().unwrap();
        s.lock().live = Some(a.clone());
        a.told_on();
        taken.recv_timeout(Duration::from_secs(10)).unwrap();
        let _ = rx.try_iter().count();
        let off = std::thread::spawn(move || s.live_stop(true));
        // `close` takes the loops to wait for them once the tools are cancelled.
        let end = Instant::now() + Duration::from_secs(10);
        while !lock(&a.loops).is_empty() {
            assert!(Instant::now() < end, "Live does not close");
            std::thread::sleep(Duration::from_millis(1));
        }
        go.send(()).unwrap();
        off.join().unwrap();
        assert_eq!(a.inner().next_run, 0, "a tool started");
        assert_eq!(Arc::strong_count(&a), 1, "a thread still runs");
        let told: Vec<String> = rx
            .try_iter()
            .filter_map(|o| match o {
                crate::session::Out::Text(t) => serde_json::from_str::<Value>(&t).ok()?["type"].as_str().map(str::to_string),
                _ => None,
            })
            .collect();
        assert_eq!(told, ["live.state"]);
    }

    /// `wait_until` looks at its flags under the session's lock: a flag set
    /// without it could change between that look and the wait, and its notify
    /// would wake nobody.
    #[test]
    fn on_and_stop_are_set_under_the_session_lock() {
        let (a, _rx) = agent();
        let check = |flag: &AtomicBool, set: &(dyn Fn() + Sync)| {
            let st = a.s.lock();
            std::thread::scope(|sc| {
                let t = sc.spawn(set);
                let end = Instant::now() + Duration::from_millis(200);
                while !flag.load(Ordering::SeqCst) && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let early = flag.load(Ordering::SeqCst);
                drop(st);
                t.join().unwrap();
                assert!(!early, "set while somebody else held the lock");
            });
            assert!(flag.load(Ordering::SeqCst));
        };
        check(&a.on, &|| a.told_on());
        check(&a.stop, &|| a.close());
    }

    #[test]
    fn lines_arguments() {
        assert_eq!(lines_arg(Some(&json!("a\n\n b"))).unwrap(), ["a", " b"]);
        assert!(lines_arg(Some(&json!([1]))).is_err());
        assert_eq!(tail("abcdef", 2), "ef");
    }

    /// A Live model the test speaks for: what it says waits in `said` until
    /// `step` hands it to the agent, and `answers` are the replies it got.
    #[derive(Default)]
    struct Model {
        said: Mutex<VecDeque<LiveEvent>>,
        answers: Mutex<Vec<(String, Value)>>,
        /// The ids answered without asking the model to go on.
        quiet: Mutex<Vec<String>>,
        /// It takes typed words, and these came.
        takes_text: bool,
        typed: Mutex<Vec<String>>,
        /// What SkyNet told it, and what a new one of it is to be told.
        notes: Mutex<Vec<String>>,
        recap: Mutex<String>,
        sound: Mutex<Vec<Vec<u8>>>,
        /// Its rate cap takes no frame now.
        capped: AtomicBool,
        /// What happens while it closes.
        closing: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl LiveBackend for Model {
        fn takes_text(&self) -> bool {
            self.takes_text
        }
        fn typed(&self, text: &str, n: u64) -> Result<(), String> {
            lock(&self.typed).push(text.into());
            self.say(LiveEvent::Typed(n));
            Ok(())
        }
        fn drop_tool_call(&self, call_id: &str, name: &str, result: &Value) -> Result<(), String> {
            lock(&self.quiet).push(call_id.into());
            self.send_tool_result(call_id, name, result)
        }
        fn name(&self) -> String {
            "model:x".into()
        }
        fn model(&self) -> String {
            "x".into()
        }
        fn max_fps(&self) -> f64 {
            1.0
        }
        fn connect(&self, _system: &str, _tools: &[Value]) -> Result<(), String> {
            Ok(())
        }
        fn send_audio(&self, pcm: &[u8], _rate: u32) -> Result<(), String> {
            lock(&self.sound).push(pcm.to_vec());
            Ok(())
        }
        fn send_frame(&self, _frame: &crate::frames::Frame, _note: &str) -> Result<bool, String> {
            Ok(!self.capped.load(Ordering::SeqCst))
        }
        fn send_text(&self, text: &str) -> Result<(), String> {
            lock(&self.notes).push(text.into());
            Ok(())
        }
        fn recap(&self, text: &str) {
            *lock(&self.recap) = text.into();
        }
        fn send_tool_result(&self, call_id: &str, _name: &str, result: &Value) -> Result<(), String> {
            lock(&self.answers).push((call_id.into(), result.clone()));
            Ok(())
        }
        fn next_event(&self, _timeout: Duration) -> Option<LiveEvent> {
            lock(&self.said).pop_front()
        }
        fn close(&self) {
            if let Some(hook) = { lock(&self.closing).take() } {
                hook();
            }
        }
        fn mark_stop(&self, n: u64) {
            self.say(LiveEvent::StopMark(n));
        }
    }

    impl Model {
        fn say(&self, ev: LiveEvent) {
            lock(&self.said).push_back(ev);
        }
    }

    /// Live on with a `Model`, and no pump: the test takes every step itself.
    struct Stage {
        a: Arc<LiveAgent>,
        m: Arc<Model>,
        rx: Receiver<crate::session::Out>,
    }

    /// Longer than any step takes; only a test that failed waits for it.
    const LONG: Duration = Duration::from_secs(20);

    impl Stage {
        fn new() -> Stage {
            Stage::with(|_| ())
        }

        fn with(set: impl FnOnce(&mut LiveAgent)) -> Stage {
            let (mut a, rx) = agent();
            let m = Arc::new(Model { takes_text: true, ..Model::default() });
            let own = Arc::get_mut(&mut a).unwrap();
            own.backend = m.clone();
            set(own);
            a.s.lock().live = Some(a.clone());
            let _ = rx.try_iter().count();
            Stage { a, m, rx }
        }

        fn say(&self, ev: LiveEvent) {
            self.m.say(ev);
        }

        fn call(&self, id: &str, name: &str, args: Value) {
            self.turn_call(0, Asked::Unknown, id, name, args);
        }

        /// A call of the model's turn `batch`.
        fn turn_call(&self, batch: u64, asked: Asked, id: &str, name: &str, args: Value) {
            self.say(LiveEvent::ToolCall { call_id: id.into(), name: name.into(), args, batch, asked });
        }

        /// The ids answered since the last look, and with which error.
        fn answers(&self) -> Vec<(String, String)> {
            let all = std::mem::take(&mut *lock(&self.m.answers));
            all.into_iter().map(|(id, r)| (id, r["error"].as_str().unwrap_or("").to_string())).collect()
        }

        /// The events so far are handled; the tools they started may go on.
        fn hand_over(&self) {
            while let Some(ev) = self.m.next_event(Duration::ZERO) {
                self.a.turn(Some(ev));
            }
        }

        /// A `say` whose text is its id: what ran is seen at the client.
        fn call_say(&self, id: &str) {
            self.call(id, "say", json!({"text": id}));
        }

        /// The events loop goes on: everything that waits is handled, and the
        /// tools it started have ended.
        fn step(&self) {
            self.hand_over();
            self.a.turn(None);
            let started: Vec<JoinHandle<()>> = self.a.inner().runs.values_mut().filter_map(|r| r.handle.take()).collect();
            for h in started {
                h.join().unwrap();
            }
        }

        /// The session clock stands at `t`, and the events loop looks at it.
        fn at(&self, t: f64) {
            self.a.s.clock.set(t);
            self.step();
        }

        /// The model hears words of the user; it tells nothing else of speech.
        fn words(&self) {
            self.say(LiveEvent::TranscriptIn { text: "open the mail".into(), last: false });
        }

        /// The texts of the `say` tools that ran.
        fn ran(&self) -> Vec<String> {
            self.told().into_iter().filter(|m| m["type"] == "say").map(|m| m["data"]["text"].as_str().unwrap().into()).collect()
        }

        fn told(&self) -> Vec<Value> {
            self.rx.try_iter().filter_map(message).collect()
        }

        /// The ids answered since the last look; each one a stop's answer.
        fn cancelled(&self) -> Vec<String> {
            let answers = std::mem::take(&mut *lock(&self.m.answers));
            for (id, r) in &answers {
                assert_eq!(r["ok"], false, "{id}: {r}");
                assert!(r["error"].as_str().unwrap().starts_with("stopped by the user"), "{id}: {r}");
            }
            answers.into_iter().map(|(id, _)| id).collect()
        }

        /// Nothing runs, and nobody else holds the agent but the session.
        fn nothing_left(&self) {
            assert!(self.a.inner().runs.is_empty(), "a tool still counts as running");
            assert_eq!(Arc::strong_count(&self.a), 2, "a thread still runs");
            assert!(!self.a.s.lock().turn_busy());
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            self.a.s.lock().live = None; // the session and the agent hold each other
        }
    }

    fn message(o: crate::session::Out) -> Option<Value> {
        match o {
            crate::session::Out::Text(t) => serde_json::from_str(&t).ok(),
            _ => None,
        }
    }

    fn loud() -> Vec<u8> {
        (0..480).flat_map(|i| (if i % 2 == 0 { 9000i16 } else { -9000 }).to_le_bytes()).collect()
    }

    const NONE: [&str; 0] = [];

    #[test]
    fn a_stop_drops_the_call_that_waits() {
        let st = Stage::new();
        st.call_say("c1");
        st.a.s.stop(true);
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["c1"]);
        assert!(st.a.s.lock().live.is_some(), "Live stays on");
        st.nothing_left();
    }

    #[test]
    fn a_stop_cancels_the_running_call_and_drops_the_waiting_one() {
        let st = Stage::new();
        // It runs until the client acknowledges its key, which never happens.
        st.call("c1", "act", json!({"lines": ["press enter"]}));
        st.a.on_event(st.m.next_event(Duration::ZERO).unwrap());
        while message(st.rx.recv_timeout(LONG).unwrap()).is_none_or(|m| m["type"] != "computer.commands") {}
        st.call("c2", "act", json!({"lines": ["wait 1"]}));
        st.call_say("c3");
        st.a.s.stop(true);
        assert_eq!(st.cancelled(), ["c1"], "as before");
        // A frame newer than the stop: nothing but the stop holds c2 back.
        let mut media = vec![1u8];
        media.extend(9.0f64.to_be_bytes());
        media.extend(2u32.to_be_bytes());
        media.extend_from_slice(include_bytes!("../../../core/fixtures/frame.jpg"));
        st.a.s.receive_binary(&media).unwrap();
        st.step();
        let ran: Vec<Value> = st.a.tool_calls().iter().map(|c| c["args"].clone()).collect();
        assert_eq!(ran, [json!({"lines": ["press enter"]})]);
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["c2", "c3"]);
        st.nothing_left();
    }

    #[test]
    fn after_a_stop_no_call_runs_until_the_user_speaks() {
        let st = Stage::new();
        st.say(LiveEvent::Activity(true));
        st.say(LiveEvent::Activity(false));
        st.step();
        st.a.s.stop(true);
        st.a.feed_audio(&loud());
        st.call_say("late");
        // None of these is the user saying something new: the words of what
        // they said before the stop, its end, the model talking.
        st.say(LiveEvent::TranscriptIn { text: "click send".into(), last: true });
        st.say(LiveEvent::Activity(false));
        st.say(LiveEvent::TranscriptOut("Sure".into()));
        st.say(LiveEvent::Interrupted);
        st.say(LiveEvent::TurnComplete);
        st.call_say("again");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["late", "again"]);
        st.say(LiveEvent::Activity(true));
        st.call_say("new");
        st.step();
        assert_eq!(st.ran(), ["new"]);
        assert_eq!(*lock(&st.m.answers), [("new".to_string(), json!({"ok": true}))]);
        // The dropped call, delivered again, is answered and still never runs.
        lock(&st.m.answers).clear();
        st.call_say("late");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["late"]);
        st.nothing_left();
    }

    /// Speech that arrived before the stop and was not looked at yet is not
    /// new, and new speech does not bring an old call back.
    #[test]
    fn what_waited_at_the_stop_is_not_new_input() {
        let st = Stage::new();
        st.say(LiveEvent::Activity(true));
        st.call_say("old");
        st.a.s.stop(true);
        st.call_say("late");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["old", "late"]);

        st.call_say("old2");
        st.a.s.stop(true);
        st.say(LiveEvent::Activity(true));
        st.call_say("new");
        st.step();
        assert_eq!(st.ran(), ["new"]);
        assert_eq!(lock(&st.m.answers)[0].0, "old2");
    }

    /// A model that never tells when speech starts: its transcript counts,
    /// once the microphone has heard a voice after the stop.
    #[test]
    fn without_speech_signals_a_transcript_counts_with_a_voice_after_the_stop() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        st.a.feed_audio(&loud());
        st.a.s.stop(true);
        st.a.feed_audio(&[0; 960]);
        st.words();
        st.call_say("late");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["late"]);
        // The rest of the sentence the stop fell into is not new, and neither
        // is a call of the turn that ran then.
        st.a.feed_audio(&loud());
        st.words();
        st.call_say("late2");
        st.step();
        assert_eq!(st.cancelled(), ["late2"]);
        st.a.s.clock.set(101.0);
        st.a.feed_audio(&loud());
        st.words();
        st.call_say("late3");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["late3"]);
        st.say(LiveEvent::Interrupted);
        st.call_say("new");
        st.step();
        assert_eq!(st.ran(), ["new"]);
    }

    /// The voice before a second stop is not one after it.
    #[test]
    fn a_stop_forgets_the_voice_heard_before_it() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        st.a.s.stop(true);
        st.a.feed_audio(&loud());
        st.a.s.stop(true);
        st.words();
        st.call_say("late");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["late"]);
    }

    /// A Live where the user has stopped and spoken again, and the model's
    /// call `c1` came before the words it is about.
    fn parked() -> Stage {
        let st = Stage::new();
        st.a.s.clock.set(99.0);
        st.a.s.stop(true);
        st.a.s.clock.set(99.5);
        st.a.feed_audio(&loud());
        st.a.s.clock.set(100.0);
        st.call_say("c1");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), NONE, "it waits for the words");
        st
    }

    /// "Click Send", stop, "no, open the calendar": the call for the first
    /// comes while the user says the second, and never waits for its words.
    #[test]
    fn a_call_that_comes_while_the_user_speaks_is_older_than_that() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        st.a.s.stop(true);
        for t in [100.2, 100.5] {
            st.a.s.clock.set(t);
            st.a.feed_audio(&loud());
        }
        st.a.s.clock.set(100.6);
        st.a.feed_audio(&[0; 960]);
        st.call_say("click Send");
        st.step();
        st.words();
        st.at(101.0);
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["click Send"]);
        st.nothing_left();
    }

    /// The model's turn was cut off, and the call was part of it.
    #[test]
    fn an_interrupted_turn_takes_the_call_that_waits_with_it() {
        let st = parked();
        st.say(LiveEvent::Interrupted);
        st.words();
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["c1"]);
        assert_eq!(*lock(&st.m.quiet), ["c1"]);
        st.at(200.0);
        assert_eq!(st.cancelled(), NONE, "answered once");
        st.nothing_left();
    }

    /// The words have come, and the stop finds the call neither waiting nor
    /// running.
    #[test]
    fn a_stop_between_the_words_and_the_calls_they_start_is_not_missed() {
        let st = parked();
        let s = st.a.s.clone();
        *lock(&st.a.before_parked) = Some(Box::new(move || s.stop(true)));
        st.words();
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["c1"]);
        st.nothing_left();
    }

    #[test]
    fn a_call_that_comes_before_its_words_runs_once() {
        let st = parked();
        st.call_say("c1"); // delivered again meanwhile
        st.call_say("c2");
        st.at(102.9);
        assert_eq!(st.cancelled(), NONE);
        st.words();
        st.step();
        let mut ran = st.ran();
        ran.sort();
        assert_eq!(ran, ["c1", "c2"]);
        st.words();
        st.at(200.0);
        assert_eq!(st.ran(), NONE);
        assert_eq!(lock(&st.m.answers).len(), 2);
        assert_eq!(*lock(&st.m.quiet), NONE);
        st.nothing_left();
    }

    #[test]
    fn a_call_whose_words_never_come_is_refused_once() {
        let st = parked();
        st.call_say("c1"); // delivered again meanwhile
        st.at(102.9);
        assert_eq!(st.cancelled(), NONE);
        st.at(103.0);
        assert_eq!(st.cancelled(), ["c1"]);
        st.at(200.0);
        st.words(); // too late for that call
        st.step();
        assert_eq!(st.cancelled(), NONE);
        assert_eq!(st.ran(), NONE);
        st.nothing_left();
    }

    /// The limit has passed when the words come, and nobody looked meanwhile.
    #[test]
    fn words_after_the_limit_do_not_start_the_call() {
        let st = parked();
        st.a.s.clock.set(103.0);
        st.words();
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["c1"]);
    }

    #[test]
    fn a_stop_answers_a_call_that_waits_for_its_words() {
        let st = parked();
        st.a.s.stop(true);
        assert_eq!(st.cancelled(), ["c1"]);
        st.a.feed_audio(&loud());
        st.words();
        st.at(200.0);
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), NONE);
        st.nothing_left();
    }

    /// "Stop that" said to Live: what it called before is off too.
    #[test]
    fn the_models_own_stop_answers_a_call_that_waits_for_its_words() {
        let st = parked();
        st.call("c2", "task", json!({"op": "stop"}));
        st.step();
        let answers = std::mem::take(&mut *lock(&st.m.answers));
        assert_eq!(answers, [("c1".to_string(), refusal(STOPPED)), ("c2".to_string(), json!({"ok": true}))]);
        st.words();
        st.step();
        assert_eq!(st.ran(), NONE);
        st.call_say("c3");
        st.step();
        assert_eq!(st.ran(), ["c3"]);
    }

    #[test]
    fn the_model_takes_back_a_call_that_waits_for_its_words() {
        let st = parked();
        st.say(LiveEvent::ToolCancel(vec!["c1".into()]));
        st.words();
        st.step();
        st.at(200.0);
        assert_eq!(st.ran(), NONE);
        assert_eq!(*lock(&st.m.answers), [], "no answer to a call taken back");
        st.call_say("c1");
        st.step();
        assert_eq!(st.ran(), NONE, "delivered again");
        st.nothing_left();
    }

    #[test]
    fn closing_live_drops_a_call_that_waits_for_its_words() {
        let st = parked();
        st.a.s.live_stop(false);
        st.words();
        st.at(200.0);
        assert_eq!(st.ran(), NONE);
        assert_eq!(*lock(&st.m.answers), []);
        assert_eq!(Arc::strong_count(&st.a), 1);
    }

    /// This model does tell when speech starts: the call came before that, so
    /// it belongs to something older.
    #[test]
    fn a_call_that_waits_is_older_than_speech_that_starts_now() {
        let st = parked();
        st.say(LiveEvent::Activity(true));
        st.call_say("c2");
        st.step();
        assert_eq!(st.ran(), ["c2"]);
        assert_eq!(*lock(&st.m.quiet), ["c1"]);
    }

    /// A microphone too quiet for `voiced`: words count without a voice from
    /// ten seconds after the stop.
    #[test]
    fn a_quiet_microphone_does_not_shut_the_user_out() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        st.a.s.stop(true);
        st.a.feed_audio(&[0; 960]);
        st.a.s.clock.set(109.9);
        st.words();
        st.call_say("early");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["early"]);
        st.a.s.clock.set(110.0);
        st.call_say("before its words");
        st.step();
        assert_eq!(st.cancelled(), NONE);
        st.words();
        st.step();
        assert_eq!(st.ran(), ["before its words"]);
    }

    /// Nobody asks the model to go on after a refusal, and a model that
    /// calls all the same does not keep a forgotten Live on.
    #[test]
    fn a_refused_call_neither_loops_nor_keeps_live_on() {
        let st = Stage::new();
        st.a.s.clock.set(1.0);
        st.say(LiveEvent::Activity(true)); // its own signal, so no call waits for words
        st.step();
        st.call_say("c0");
        st.a.s.stop(true);
        st.step();
        let limit = st.a.s.cfg.live_idle_s;
        assert!(limit > 0.0);
        st.a.s.clock.set(limit + 2.0);
        st.call_say("c1");
        st.call_say("c1"); // delivered again: the same answer, as quiet
        st.step();
        assert_eq!(st.cancelled(), ["c0", "c1", "c1"]);
        assert_eq!(*lock(&st.m.quiet), ["c0", "c1", "c1"]);
        assert!(st.a.idle_too_long().is_some(), "a refused call counts as use");
        st.say(LiveEvent::Activity(true));
        st.call_say("c2");
        st.step();
        assert_eq!(st.ran(), ["c2"]);
        assert_eq!(lock(&st.m.quiet).len(), 3, "a call that ran is answered as ever");
        assert!(st.a.idle_too_long().is_none());
    }

    /// What the model itself says is no use of Live, and what a person says is.
    #[test]
    fn only_a_person_starts_the_idle_wait_again() {
        let spoken = |text: &str| LiveEvent::TranscriptIn { text: text.into(), last: true };
        for (ev, counts) in [
            (LiveEvent::TranscriptOut("Still here".into()), false),
            (LiveEvent::AudioOut(vec![0, 0]), false),
            (LiveEvent::TurnComplete, false),
            (LiveEvent::Error("busy".into()), false),
            (LiveEvent::Reconnecting, false),
            (LiveEvent::Activity(true), true),
            (LiveEvent::Activity(false), true),
            (spoken("click send"), true),
            (LiveEvent::Interrupted, true),
        ] {
            let st = Stage::new();
            let limit = st.a.s.cfg.live_idle_s;
            st.a.s.clock.set(limit - 1.0);
            let said = format!("{ev:?}");
            st.say(ev);
            st.step();
            st.a.s.clock.set(limit);
            assert_eq!(st.a.idle_too_long().is_none(), counts, "{said}");
        }
        // A reply that a stop cut off is no voice.
        let st = Stage::new();
        st.a.s.stop(true);
        st.a.s.clock.set(st.a.s.cfg.live_idle_s - 1.0);
        st.say(LiveEvent::Interrupted);
        st.step();
        st.a.s.clock.set(st.a.s.cfg.live_idle_s);
        assert!(st.a.idle_too_long().is_some());
    }

    /// The wait starts when the work ends, not when it was asked for.
    #[test]
    fn work_that_ends_starts_the_idle_wait_again() {
        let job = |st: &Stage| {
            let (end, ended) = std::sync::mpsc::channel::<()>();
            let handle = std::thread::spawn(move || {
                let _ = ended.recv();
            });
            st.a.s.lock().job = Some(crate::session::Job { handle, cancel: Arc::new(AtomicBool::new(false)) });
            end
        };
        let ended = |st: &Stage| {
            let t0 = Instant::now();
            while st.a.s.lock().job_running() {
                assert!(t0.elapsed() < LONG);
                std::thread::yield_now();
            }
        };
        let is_on = |st: &Stage, t: f64| {
            st.a.s.clock.set(t);
            st.a.idle_too_long().is_none()
        };
        // A long task, over before the time is up.
        let st = Stage::new();
        let limit = st.a.s.cfg.live_idle_s;
        let end = job(&st);
        assert!(is_on(&st, limit - 5.0));
        drop(end);
        ended(&st);
        assert!(is_on(&st, limit + 1.0));
        assert!(is_on(&st, 2.0 * limit - 6.0));
        assert!(!is_on(&st, 2.0 * limit - 5.0), "a task that is over goes on counting");
        // One so short that nobody saw it run.
        let st = Stage::new();
        assert!(is_on(&st, limit - 5.0));
        drop(job(&st));
        ended(&st);
        assert!(is_on(&st, limit - 4.0));
        assert!(is_on(&st, limit + 1.0));
        assert!(!is_on(&st, 2.0 * limit - 4.0));
        // A call.
        let st = Stage::new();
        st.call("c1", "act", json!({"lines": ["press enter"]}));
        st.hand_over();
        while message(st.rx.recv_timeout(LONG).unwrap()).is_none_or(|m| m["type"] != "computer.commands") {}
        assert!(is_on(&st, limit - 5.0));
        st.a.s.stop(true);
        st.step();
        assert!(is_on(&st, limit + 1.0));
        assert!(!is_on(&st, 2.0 * limit - 5.0));
        // The model's own `task stop` is no work, and is let finish.
        let st = Stage::new();
        let (cancel, thread) = (Arc::new(AtomicBool::new(false)), std::thread::current().id());
        let run = ToolRun { seq: 1, batch: 1, ordered: false, stops: true, watches: false, call_id: String::new(), cancel, thread, handle: None };
        st.a.inner().runs.insert(1, run);
        assert!(is_on(&st, limit));
        st.a.inner().runs.clear();
        assert!(!is_on(&st, limit));
    }

    /// The client streams its microphone until it hears that Live is off.
    #[test]
    fn the_room_is_not_in_the_next_push_to_talk() {
        for by_itself in [true, false] {
            let st = Stage::new();
            let s = st.a.s.clone();
            *lock(&st.m.closing) = Some(Box::new(move || {
                let mut media = vec![2u8];
                media.extend([0u8; 12]);
                media.extend(loud());
                s.receive_binary(&media).unwrap();
            }));
            if by_itself {
                st.a.s.live_ended(&st.a, "nobody talked to it");
            } else {
                st.a.s.live_stop(true); // the client knows: this is a push to talk
            }
            assert!(st.told().iter().any(|m| m["type"] == "live.state" && m["data"]["on"] == false));
            let state = st.a.s.lock();
            assert_eq!((state.audio.is_empty(), state.early.is_none() || !by_itself), (by_itself, true));
        }
    }

    fn type_text(st: &Stage, text: &str) {
        let typed = json!({"type": "input.text.append", "id": "evt_1", "session": null, "ts": 0.0, "data": {"text": text}});
        st.a.s.receive_text(&typed.to_string()).unwrap();
    }

    /// Typed after a stop: Live's model does it (and no task does it too), and
    /// only the reply to it may act.
    #[test]
    fn typing_after_a_stop_wakes_live_for_the_reply() {
        let st = Stage::new();
        st.call_say("old");
        st.a.s.stop(true);
        st.call_say("late"); // of a turn from before the stop, which has not ended
        type_text(&st, "scroll down");
        assert_eq!(*lock(&st.m.typed), ["scroll down"]);
        assert!(st.a.s.lock().tasks.list().is_empty(), "done twice");
        assert!(st.told().iter().any(|m| m["type"] == "computer.label.updated" && m["data"]["label"] == "Listening"));
        st.call_say("late2");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["old", "late", "late2"]);
        st.say(LiveEvent::TurnComplete);
        st.call_say("new");
        st.step();
        st.say(LiveEvent::TurnComplete); // the reply goes on with the result
        st.call_say("new2");
        st.step();
        assert_eq!(st.ran(), ["new", "new2"]);
        lock(&st.m.answers).clear();
        st.say(LiveEvent::AudioOut(vec![1]));
        st.say(LiveEvent::TranscriptOut("Done".into()));
        st.say(LiveEvent::TurnComplete);
        st.call_say("more");
        st.step();
        assert_eq!(st.ran(), NONE, "the reply is over");
        assert_eq!(st.cancelled(), ["more"]);
        // Nothing runs: what comes next is the reply. And a stop ends that.
        type_text(&st, "scroll up");
        st.step();
        st.a.s.stop(true);
        st.call_say("stopped");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["stopped"]);
        // One that came between the words and their mark is after them.
        type_text(&st, "scroll left");
        st.a.s.stop(true);
        st.call_say("stopped2");
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["stopped2"]);
        // And one that came before they went out drops them.
        lock(&st.m.typed).clear();
        assert!(st.a.typed("scroll right", 1));
        assert_eq!(*lock(&st.m.typed), NONE);
        st.nothing_left();
    }

    /// Gemini's answer to "stopped by the user" may be a turn of its own.
    #[test]
    fn typed_words_wait_for_the_reaction_to_a_stopped_call() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        st.call("c1", "act", json!({"lines": ["press enter"]}));
        st.say(LiveEvent::TurnComplete);
        st.hand_over();
        while message(st.rx.recv_timeout(LONG).unwrap()).is_none_or(|m| m["type"] != "computer.commands") {}
        st.a.s.stop(true);
        type_text(&st, "scroll down");
        st.call_say("reaction");
        st.say(LiveEvent::TurnComplete);
        st.call_say("reply");
        st.step();
        assert_eq!(st.ran(), ["reply"]);
        lock(&st.m.answers).retain(|(id, _)| id != "reply");
        assert_eq!(st.cancelled(), ["c1", "reaction"]);
        // The words go on with a reply that is allowed already.
        st.say(LiveEvent::TurnComplete);
        st.step();
        type_text(&st, "and up");
        st.call_say("reply2");
        st.step();
        assert_eq!(st.ran(), ["reply2"]);
        // A call refused at once: the end of its own turn comes after the answer.
        st.a.s.stop(true);
        st.call_say("late");
        st.say(LiveEvent::TurnComplete);
        st.step();
        type_text(&st, "scroll left");
        st.call_say("reaction2");
        st.say(LiveEvent::TurnComplete);
        st.call_say("reply3");
        st.step();
        assert_eq!(st.ran(), ["reply3"]);
        // Long after it no reaction is to come.
        st.a.s.stop(true);
        st.call_say("late2");
        st.say(LiveEvent::TurnComplete);
        st.step();
        st.a.s.clock.set(111.0);
        type_text(&st, "scroll right");
        st.call_say("reply4");
        st.step();
        assert_eq!(st.ran(), ["reply4"]);
    }

    /// Nothing at all, its words alone, and nothing after a call's own end.
    #[test]
    fn the_reply_to_typed_words_ends_whatever_was_in_it() {
        let text = || LiveEvent::TranscriptOut("Done".into());
        for i in 0..4 {
            let st = Stage::new();
            st.a.s.stop(true);
            type_text(&st, "scroll down");
            if i >= 2 {
                st.call_say("reply");
                st.say(LiveEvent::TurnComplete);
            }
            if i % 2 == 1 {
                st.say(text());
            }
            st.say(LiveEvent::TurnComplete);
            st.step();
            assert_eq!(st.ran().len(), i / 2);
            st.call_say("more");
            st.step();
            assert_eq!(st.ran(), NONE, "{i}");
        }
        // The end of the turn the words cut off is not the end of the reply.
        let st = Stage::new();
        st.say(LiveEvent::AudioOut(vec![1]));
        st.step();
        st.a.s.stop(true);
        type_text(&st, "scroll down");
        st.say(LiveEvent::Interrupted);
        st.say(LiveEvent::TurnComplete);
        st.call_say("reply");
        st.step();
        assert_eq!(st.ran(), ["reply"]);
    }

    /// Nobody pressed stop between the two: the first goes on, and the second
    /// has a turn of its own.
    #[test]
    fn a_second_typed_message_does_not_stop_the_first_ones_work() {
        let st = Stage::new();
        st.a.s.stop(true);
        type_text(&st, "open the mail");
        st.call_say("mail1");
        st.step();
        type_text(&st, "then answer Anna");
        st.call_say("mail2");
        st.step();
        assert_eq!(st.ran(), ["mail1", "mail2"]);
        st.a.s.clock.set(5.0);
        st.say(LiveEvent::TranscriptOut("Open.".into()));
        st.say(LiveEvent::TurnComplete);
        st.call_say("anna");
        st.step();
        assert_eq!(st.ran(), ["anna"]);
        st.say(LiveEvent::AudioOut(vec![1]));
        st.say(LiveEvent::TurnComplete);
        st.call_say("more");
        st.step();
        assert_eq!(st.ran(), NONE, "both replies are over");
        // And a stop ends both.
        type_text(&st, "one");
        type_text(&st, "two");
        st.a.s.stop(true);
        for id in ["s1", "s2"] {
            st.call_say(id);
            st.say(LiveEvent::TurnComplete);
        }
        st.step();
        assert_eq!(st.ran(), NONE);
    }

    /// The reply is one call, and the model ends without a word once it has the
    /// result: that is the end of the reply.
    #[test]
    fn a_reply_that_ends_silently_after_its_result_is_over() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        st.a.s.stop(true);
        type_text(&st, "scroll down");
        st.call_say("reply");
        st.step();
        st.a.s.clock.set(101.0);
        st.say(LiveEvent::TurnComplete);
        st.call_say("more");
        st.step();
        assert_eq!(st.ran(), ["reply"]);
        lock(&st.m.answers).retain(|(id, _)| id != "reply");
        assert_eq!(st.cancelled(), ["more"]);
    }

    /// A new connection never opens the gate a stop has shut, and shuts it
    /// again when the model goes on from a state before the stop.
    #[test]
    fn a_stop_holds_on_a_new_connection() {
        let moved = |age: Option<u64>, typed| {
            LiveEvent::Moved(Moved { dropped: true, state_age: age.map(Duration::from_secs), typed: u32::from(typed) })
        };
        for (age, spoke, typed, sent, runs) in [
            (None, false, false, false, false),
            (Some(1), false, false, false, false),
            (Some(8), true, false, false, false), // the state is older than the stop
            (Some(1), true, false, false, true),
            (Some(3), true, false, false, false), // it is older than what the user said since
            (None, true, false, false, true),
            (None, false, true, false, true), // typed after the stop, and about to go out
            (None, false, true, true, false), // gone with the old connection
            (Some(1), false, true, false, false), // an older turn may come first
        ] {
            let st = Stage::new();
            st.a.s.clock.set(100.0);
            st.say(LiveEvent::Activity(true));
            st.step();
            st.a.s.stop(true);
            st.a.s.clock.set(103.0);
            if spoke {
                st.say(LiveEvent::Activity(true));
                st.hand_over();
            }
            if typed {
                type_text(&st, "scroll down");
            }
            st.a.s.clock.set(105.0);
            st.say(moved(age, typed && !sent));
            st.call_say("c1");
            st.step();
            assert_eq!(st.ran().len(), usize::from(runs), "{age:?} {spoke} {typed} {sent}");
            // New speech opens it as ever, and a stop shuts it.
            st.say(LiveEvent::Activity(true));
            st.call_say("c2");
            st.step();
            assert_eq!(st.ran(), ["c2"]);
            st.a.s.stop(true);
            st.say(moved(None, false));
            st.call_say("c3");
            st.step();
            assert_eq!(st.ran(), NONE);
        }
    }

    #[test]
    fn both_texts_typed_while_the_connection_was_away_are_answered() {
        let st = Stage::new();
        st.a.s.stop(true);
        type_text(&st, "open the mail");
        type_text(&st, "answer Anna");
        st.say(LiveEvent::Moved(Moved { dropped: true, state_age: None, typed: 2 }));
        for id in ["mail", "anna", "more"] {
            st.call_say(id);
            st.step();
            st.a.s.clock.set(st.a.s.now() + 1.0);
            st.say(LiveEvent::TurnComplete);
        }
        st.step();
        assert_eq!(st.ran(), ["mail", "anna"]);
    }

    /// A line that leaves the screen as it is does not count while it runs either.
    #[test]
    fn a_ref_found_beside_a_wait_ends_with_the_click_after_it() {
        let (a, _rx) = agent();
        let during = std::cell::Cell::new(0);
        a.s.lock().serial = 7;
        {
            let st = a.s.lock();
            a.inner().still_from = Some(st.serial);
        }
        a.s.lock().serial += 1; // the wait has its number
        during.set(a.acts());
        {
            let st = a.s.lock();
            let mut inner = a.inner();
            inner.still += st.serial - inner.still_from.take().unwrap();
        }
        assert_eq!(a.acts(), during.get());
        a.s.lock().serial += 1; // the click
        assert_ne!(a.acts(), during.get());
    }

    #[test]
    fn typed_text_is_told_to_nobody_else() {
        for line in ["type \"hunter2 (x)\" (ok)", "type hunter2", "- type \"hunter2\" (denied: x)", "type #3 \"hunter2\" (hunter2)"] {
            let told = without_text(line);
            assert!(told.starts_with("type [text not shown]") && !told.contains("hunter2"), "{told}");
        }
        for line in ["press minus (ok)", "press opt+5 (ok)", "press ctrl+alt+q (ok)", "press + (ok)", "press a, b (ok)", "press numpad5 (ok)", "press shift+a (ok)", "press 4 now (ok)", "press 4 (ok)", "press \"a\" (ok, simulated)", "hold x (denied: y)"] {
            assert!(without_text(line).contains("[key not shown] ("), "{line}");
        }
        for line in ["click 1 2 (ok)", "press enter (ok)", "press ctrl+a (ok)", "press f4 (ok)", "press shift+tab (ok)",
                     "press cmd+shift+4 (ok)", "hold mouse (ok)", "press page_down (ok)"] {
            assert_eq!(without_text(line), line);
        }
    }

    /// New speech, or a new connection: what comes is a new request. Calls that
    /// waited for words are refused, and a model that goes on from before a
    /// click hears that it ran.
    #[test]
    fn a_new_connection_starts_a_new_request() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        let words = |text: &str| LiveEvent::TranscriptIn { text: text.into(), last: false };
        let moved = |age: f64| LiveEvent::Moved(Moved { dropped: true, state_age: Some(Duration::from_secs_f64(age)), typed: 0 });
        st.say(words("delete the report"));
        st.step();
        st.a.inner().parked.push(Parked {
            t: 100.0,
            call: Call { seq: 1, batch: 1, asked: Asked::Unknown, call_id: "p".into(), name: "say".into(), args: json!({"text": "p"}) },
        });
        st.say(moved(1.0));
        st.say(words(" open the settings"));
        st.step();
        assert_eq!(st.a.about(&[]).task, "open the settings");
        assert_eq!((st.ran(), st.cancelled()), (vec![], vec!["p".to_string()]));
        // Left in time, the sentence goes on.
        st.say(LiveEvent::Moved(Moved { dropped: false, state_age: Some(Duration::from_secs(1)), typed: 0 }));
        st.say(words(" and no more"));
        st.step();
        assert_eq!(st.a.about(&[]).task, "open the settings and no more");
        st.say(LiveEvent::Activity(true));
        st.step();
        assert_eq!(st.a.about(&[]).task, "a spoken request, its words not known yet");
        st.a.inner().ran = [(91.0, "click 1 1 (ok)".to_string()), (98.0, "click 2 2 (ok)".into())].into();
        st.say(moved(1.0));
        st.step();
        assert!(lock(&st.m.notes).is_empty());
        st.say(moved(5.0));
        st.step();
        let told = std::mem::take(&mut *lock(&st.m.notes));
        assert!(told.len() == 1 && told[0].contains("click 2 2") && !told[0].contains("click 1 1"), "{told:?}");
        st.a.s.stop(true);
        st.say(moved(50.0));
        st.step();
        assert!(lock(&st.m.notes).is_empty(), "stopped");
    }

    #[test]
    fn sound_from_before_a_stop_is_not_sent_after_it() {
        let st = Stage::new();
        let (tx, rx) = sync_channel(9);
        *lock(&st.a.audio_tx) = Some(tx);
        st.a.feed_audio(&[1, 0]);
        st.a.s.stop(true);
        st.a.feed_audio(&[2, 0]);
        let a = st.a.clone();
        let pump = std::thread::spawn(move || a.audio_loop(rx));
        let end = Instant::now() + LONG;
        while lock(&st.m.sound).is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        st.a.stop.store(true, Ordering::SeqCst);
        pump.join().unwrap();
        assert_eq!(*lock(&st.m.sound), [vec![2, 0]]);
    }

    /// Between two lines SkyNet still works, for the client: in Drive the
    /// user's own input then takes over.
    #[test]
    fn the_label_stays_at_working_between_the_lines_of_a_call() {
        let st = Stage::new();
        let _ = st.told();
        st.call("c1", "act", json!({"lines": ["press tab", "press enter"]}));
        st.hand_over();
        let mut labels = vec![];
        for _ in 0..2 {
            let id = loop {
                let Some(m) = message(st.rx.recv_timeout(LONG).unwrap()) else { continue };
                match m["type"].as_str().unwrap() {
                    "computer.label.updated" => labels.push(m["data"]["label"].as_str().unwrap().to_string()),
                    "computer.commands" => break m["data"]["cmds"][0]["cmd_id"].clone(),
                    _ => {}
                }
            };
            let done = json!({"type": "computer.command.results", "id": "evt_1", "session": null, "ts": 0.0,
                              "data": {"results": [{"cmd_id": id, "ok": true, "at": 1.0}]}});
            st.a.s.receive_text(&done.to_string()).unwrap();
        }
        st.step();
        assert_eq!(labels, ["Working"]);
        let recap = lock(&st.m.recap).clone();
        assert!(recap.contains("press tab (ok") && recap.contains("; press enter (ok"), "{recap}");
        assert_eq!(st.a.s.lock().status, "Listening");
    }

    /// A Live in `mode`, at 100 s on the clock.
    fn stage_in(mode: &str) -> Stage {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        {
            let mut s = st.a.s.lock();
            s.modes.insert(mode.into());
            (s.mode, s.consent) = (mode.into(), true);
        }
        st
    }

    impl Stage {
        fn labels(&self) -> Vec<String> {
            let of = |m: Value| (m["type"] == "computer.label.updated").then(|| m["data"]["label"].as_str().unwrap().to_string());
            self.told().into_iter().filter_map(of).collect()
        }

        /// The model's call `id` presses Tab, the client does it, and the
        /// answer goes back: the labels meanwhile.
        fn acts(&self, id: &str) -> Vec<String> {
            self.runs(id, "act", "press tab")
        }

        fn runs(&self, id: &str, tool: &str, line: &str) -> Vec<String> {
            self.answers();
            self.call(id, tool, json!({"lines": [line]}));
            self.hand_over();
            let mut labels = vec![];
            let end = Instant::now() + LONG;
            while !self.a.inner().runs.is_empty() {
                assert!(Instant::now() < end, "{id} does not end: {labels:?}");
                let Ok(o) = self.rx.recv_timeout(Duration::from_millis(20)) else { continue };
                let Some(m) = message(o) else { continue };
                let (kind, data) = match m["type"].as_str().unwrap() {
                    "computer.label.updated" => {
                        labels.push(m["data"]["label"].as_str().unwrap().to_string());
                        // Not only once the picture for the model has come.
                        assert!(labels.last().unwrap() != "Thinking" || tool != "act" || lock(&self.m.answers).is_empty(), "{:?}", self.m.answers);
                        continue;
                    }
                    "computer.commands" => {
                        let id = &m["data"]["cmds"][0]["cmd_id"];
                        ("computer.command.results", json!({"results": [{"cmd_id": id, "ok": true, "at": 1.0}]}))
                    }
                    "confirm.request" => ("confirm.reply", json!({"confirm_id": m["data"]["confirm_id"], "approved": true})),
                    _ => continue,
                };
                let env = json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data});
                self.a.s.receive_text(&env.to_string()).unwrap();
            }
            self.step();
            labels.extend(self.labels());
            labels
        }
    }

    /// In Drive the person's own input stops Live between two of its steps
    /// too. The client goes by the label.
    #[test]
    fn in_drive_the_label_says_thinking_while_the_model_decides_its_next_step() {
        for over in [LiveEvent::TurnComplete, LiveEvent::Interrupted, LiveEvent::Activity(true)] {
            let st = stage_in("drive");
            let _ = st.told();
            for id in ["c1", "c2"] {
                let labels = st.acts(id);
                assert_eq!(labels[labels.len() - 2..], ["Listening", "Thinking"], "{id}: {labels:?}");
            }
            // The model looks for its next target: that is still the same work.
            st.call("c3", "find", json!({"target": "nothing"}));
            st.step();
            assert_eq!(st.labels(), NONE);
            st.a.s.clock.set(101.0);
            st.say(over.clone());
            st.step();
            assert_eq!(st.labels(), ["Listening"], "{over:?}");
        }
        // Live is turned off meanwhile.
        let st = stage_in("drive");
        st.acts("c1");
        st.a.s.live_stop(true);
        assert_eq!(st.labels(), ["Listening"]);
    }

    /// Live draws a circle round Save and the person clicks Save: that must not
    /// cut off its answer. Once the turn has acted, a drawing is one step of it.
    #[test]
    fn a_turn_that_only_drew_leaves_the_mouse_to_the_person() {
        let st = stage_in("drive");
        let thinks = |labels: Vec<String>| labels.last().is_some_and(|l| l == "Thinking");
        assert!(!thinks(st.runs("d1", "draw", "circle 50 50 20")));
        assert!(!thinks(st.runs("d2", "act", "say \"here\"")));
        assert!(thinks(st.acts("c1")));
        assert!(thinks(st.runs("d3", "draw", "clear")));
        st.say(LiveEvent::AudioOut(vec![0, 0]));
        st.say(LiveEvent::TurnComplete);
        st.step();
        assert_eq!(st.labels(), ["Listening"]);
        assert!(!thinks(st.runs("d4", "draw", "clear")));
        assert!(thinks(st.acts("c2")));
        st.a.s.stop(true);
        st.say(LiveEvent::Activity(true));
        st.step();
        assert!(!thinks(st.runs("d5", "draw", "clear")));
    }

    /// No next step can come from the turn on the old one.
    #[test]
    fn a_new_connection_ends_the_label() {
        let st = stage_in("drive");
        st.acts("c1");
        st.say(LiveEvent::Moved(Moved { dropped: true, state_age: Some(Duration::from_secs(1)), typed: 0 }));
        st.step();
        assert_eq!(st.labels(), ["Listening"]);
    }

    /// The end of the response that held the call can come after the call ran.
    #[test]
    fn the_end_of_the_turn_that_called_is_not_the_end_of_the_work() {
        let st = stage_in("drive");
        st.acts("c1");
        st.say(LiveEvent::TurnComplete);
        st.step();
        assert_eq!(st.labels(), NONE);
        st.say(LiveEvent::AudioOut(vec![0, 0]));
        st.say(LiveEvent::TurnComplete);
        st.step();
        assert_eq!(st.labels(), ["Listening"]);
    }

    /// The words of the request can come after its first step, and the person
    /// can still be saying them. New ones, after a pause, are a new request.
    #[test]
    fn only_new_words_end_the_decision() {
        let st = stage_in("drive");
        st.a.feed_audio(&loud());
        st.acts("c1");
        st.a.s.clock.set(100.2);
        st.a.feed_audio(&loud());
        st.words();
        st.step();
        assert_eq!(st.labels(), NONE);
        st.a.s.clock.set(101.0);
        st.a.feed_audio(&loud());
        st.words();
        st.step();
        assert_eq!(st.labels(), ["Listening"]);
    }

    /// A model that never ends its turn keeps neither the label nor Live.
    #[test]
    fn the_thinking_label_ends_after_ten_quiet_seconds() {
        let st = stage_in("drive");
        st.acts("c1");
        st.at(105.0);
        st.say(LiveEvent::TranscriptOut("Next".into()));
        st.step();
        st.at(105.0 + QUIET_S - 0.1);
        assert_eq!(st.labels(), NONE);
        st.at(105.0 + QUIET_S + 0.1);
        assert_eq!(st.labels(), ["Listening"]);
        let st = stage_in("drive");
        st.a.used();
        st.acts("c1");
        st.a.s.clock.set(100.1 + st.a.s.cfg.live_idle_s);
        assert!(st.a.idle_too_long().is_some());
    }

    #[test]
    fn outside_drive_no_thinking_label_is_sent() {
        for mode in ["dry-run", "background", "guide"] {
            let st = stage_in(mode);
            let labels = st.acts("c1");
            assert!(!labels.contains(&"Thinking".to_string()), "{mode}: {labels:?}");
        }
    }

    #[test]
    fn a_stop_while_the_model_decides_stays_paused() {
        let st = stage_in("drive");
        st.acts("c1");
        st.a.s.stop(true);
        assert_eq!(st.labels(), ["Paused"]);
        st.say(LiveEvent::TurnComplete);
        st.call("c2", "act", json!({"lines": ["press tab"]}));
        st.step();
        assert_eq!(st.answers().last().unwrap(), &("c2".to_string(), SHUT.to_string()));
        st.at(100.0 + QUIET_S + 1.0);
        st.a.s.live_stop(true);
        let told = st.told();
        assert!(told.iter().all(|m| m["type"] != "computer.label.updated" && m["type"] != "computer.commands"), "{told:?}");
        // The same while the answer still waits for its picture.
        let st = stage_in("drive");
        st.call("c1", "draw", json!({"lines": ["clear"]}));
        st.hand_over();
        st.a.s.stop(true);
        st.step();
        assert_eq!(st.labels().last().unwrap(), "Paused");
    }

    #[test]
    fn a_noise_before_a_stop_is_no_older_request() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        st.a.feed_audio(&loud());
        st.say(LiveEvent::AudioOut(vec![1]));
        st.say(LiveEvent::TurnComplete);
        st.say(LiveEvent::TranscriptOut("late".into()));
        st.step();
        st.a.s.stop(true);
        st.a.s.clock.set(103.0);
        type_text(&st, "scroll down");
        st.call_say("reply");
        st.step();
        assert_eq!(st.ran(), ["reply"]);
    }

    /// Calls that waited for words in vain count, and its own stop is no use.
    #[test]
    fn a_model_that_goes_on_long_after_a_stop_is_turned_off_too() {
        let st = Stage::new();
        st.a.s.clock.set(100.0);
        st.a.s.stop(true);
        for i in 0..MAX_REFUSED {
            assert_eq!(st.a.inner().halt.refused, i);
            st.a.s.clock.set(120.0 + 10.0 * f64::from(i));
            st.call(&format!("s{i}"), "task", json!({"op": "stop"}));
            st.call_say(&format!("c{i}"));
            st.step();
            st.at(124.0 + 10.0 * f64::from(i));
        }
        assert!(st.a.s.lock().live.is_none());
        assert_eq!(st.ran(), NONE);
    }

    /// A frame the rate cap kept back is not one the model has.
    #[test]
    fn a_frame_that_did_not_go_out_is_sent_after_an_action() {
        let st = Stage::with(|_| ());
        let f = st.a.s.lock().ring.newest().cloned().unwrap();
        st.m.capped.store(true, Ordering::SeqCst);
        assert!(!st.a.show(&f, false));
        st.m.capped.store(false, Ordering::SeqCst);
        assert!(st.a.show(&f, true));
        assert_eq!(st.a.inner().metrics.frames_sent, 1);
        assert!(st.a.show(&f, true));
        assert_eq!(st.a.inner().metrics.frames_sent, 1, "the model has it");
    }

    /// Typed words are a task as ever while Live is not stopped, and with a
    /// model that takes no text.
    #[test]
    fn typing_is_a_task_when_live_does_not_take_it() {
        let st = Stage::new();
        type_text(&st, "scroll down");
        assert_eq!(st.a.s.lock().tasks.list().len(), 1);
        assert_eq!(*lock(&st.m.typed), NONE);
        st.a.s.stop(true);

        let st = Stage::with(|a| a.backend = Arc::new(crate::live_backends::FakeBackend::new("t", Some(vec![]), 300)));
        st.a.s.stop(true);
        type_text(&st, "scroll down");
        assert_eq!(st.a.s.lock().tasks.list().len(), 1);
        st.a.s.stop(true);
    }

    /// A model that names its responses: the ids decide, not the gate.
    #[test]
    fn a_call_of_a_response_asked_for_after_the_stop_runs_and_an_older_one_never() {
        let st = Stage::new();
        let say = |asked, id: &str| st.turn_call(0, asked, id, "say", json!({"text": id}));
        st.a.s.stop(true);
        say(Asked::Old, "old");
        say(Asked::New, "typed");
        st.step();
        assert_eq!(st.ran(), ["typed"]);
        st.say(LiveEvent::Activity(true));
        say(Asked::Old, "old2");
        st.turn_call(0, Asked::Old, "old3", "task", json!({"op": "stop"}));
        st.step();
        assert_eq!(st.ran(), NONE);
        lock(&st.m.answers).retain(|(id, _)| id != "typed");
        assert_eq!(st.cancelled(), ["old", "old2", "old3"]);
        // New when it came, and the stop is newer.
        say(Asked::New, "c1");
        st.a.s.stop(true);
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["c1"]);
    }

    /// Two acts, the first slow: the second waits for it, in one turn and over
    /// two. `client` answers the lines as they come.
    #[test]
    fn calls_run_in_the_order_the_model_gave_them() {
        for batches in [[1, 1, 1], [1, 2, 3]] {
            let st = Stage::with(|a| {
                a.before_tool = Mutex::new(Some(Box::new(|| std::thread::sleep(Duration::from_millis(200)))));
            });
            for (b, (id, line)) in batches.into_iter().zip([("c1", "press a"), ("c2", "press b"), ("c3", "press c")]) {
                st.turn_call(b, Asked::Unknown, id, "act", json!({"lines": [line]}));
            }
            st.hand_over();
            let mut lines = vec![];
            while lines.len() < 3 {
                let Some(m) = message(st.rx.recv_timeout(LONG).unwrap()) else { continue };
                if m["type"] == "computer.commands" {
                    let c = &m["data"]["cmds"][0];
                    lines.push(c["line"].as_str().unwrap()[..7].to_string());
                    let r = json!({"results": [{"cmd_id": c["cmd_id"], "ok": true, "at": 1.0}]});
                    let env = json!({"type": "computer.command.results", "id": "e", "session": null, "ts": 0.0, "data": r});
                    st.a.s.receive_text(&env.to_string()).unwrap();
                }
            }
            assert_eq!(lines, ["press a", "press b", "press c"], "{batches:?}");
            st.step();
            assert_eq!(st.answers().into_iter().map(|a| a.0).collect::<Vec<_>>(), ["c1", "c2", "c3"], "answered in order too");
            st.nothing_left();
        }
    }

    #[test]
    fn a_failed_call_takes_the_rest_of_its_turn_with_it() {
        let st = Stage::with(|a| {
            a.before_tool = Mutex::new(Some(Box::new(|| std::thread::sleep(Duration::from_millis(100)))));
        });
        st.turn_call(1, Asked::Unknown, "c1", "act", json!({"lines": ["click 5 5"]}));
        st.turn_call(1, Asked::Unknown, "c2", "say", json!({"text": "sent it"}));
        st.turn_call(2, Asked::Unknown, "c3", "say", json!({"text": "next turn"}));
        st.step();
        assert_eq!(st.ran(), ["next turn"]);
        let mut got = st.answers();
        got.retain(|(id, _)| id != "c1");
        got.sort();
        assert_eq!(got, [("c2".to_string(), NOT_RUN.to_string()), ("c3".to_string(), String::new())]);
        assert_eq!(*lock(&st.m.quiet), NONE, "the model goes on");
        // "Stop that and say hi": the failure was before the stop.
        st.turn_call(3, Asked::Unknown, "c4", "nonsense", json!({}));
        st.step();
        st.turn_call(3, Asked::Unknown, "c5", "task", json!({"op": "stop"}));
        st.turn_call(3, Asked::Unknown, "c6", "say", json!({"text": "hi"}));
        st.step();
        assert_eq!(st.ran(), ["hi"]);
    }

    /// The model's own stop, in one message with other calls: what is before it
    /// ends, what is after it runs.
    #[test]
    fn the_models_own_stop_ends_only_what_came_before_it() {
        let st = Stage::new();
        st.turn_call(1, Asked::Unknown, "c1", "act", json!({"lines": ["press enter"]}));
        st.hand_over();
        while message(st.rx.recv_timeout(LONG).unwrap()).is_none_or(|m| m["type"] != "computer.commands") {}
        st.turn_call(1, Asked::Unknown, "c2", "say", json!({"text": "before"}));
        st.turn_call(2, Asked::Unknown, "c3", "say", json!({"text": "never held"}));
        st.turn_call(3, Asked::Unknown, "c4", "task", json!({"op": "stop"}));
        st.turn_call(3, Asked::Unknown, "c5", "say", json!({"text": "after"}));
        st.step();
        let ran = st.ran();
        assert!(ran.contains(&"after".to_string()) && !ran.contains(&"before".to_string()), "{ran:?}");
        let got = st.answers();
        let of = |id: &str| got.iter().find(|a| a.0 == id).unwrap().1.clone();
        assert_eq!([of("c1"), of("c2"), of("c4"), of("c5")], [STOPPED, STOPPED, "", ""]);
        st.nothing_left();
    }

    /// A user stop drops every call that waits its turn, of every message, and
    /// the model's own stop does not save one that came after it.
    #[test]
    fn a_user_stop_drops_the_calls_that_wait_their_turn() {
        let st = Stage::new();
        st.turn_call(1, Asked::New, "c1", "act", json!({"lines": ["press enter"]}));
        st.hand_over();
        while message(st.rx.recv_timeout(LONG).unwrap()).is_none_or(|m| m["type"] != "computer.commands") {}
        st.turn_call(1, Asked::New, "c2", "say", json!({"text": "c2"}));
        st.turn_call(2, Asked::New, "c3", "act", json!({"lines": ["press tab"]}));
        st.turn_call(2, Asked::New, "c4", "say", json!({"text": "c4"}));
        st.hand_over();
        st.a.s.stop(true);
        st.step();
        assert_eq!(st.ran(), NONE);
        let mut got = st.cancelled();
        got.sort();
        assert_eq!(got, ["c1", "c2", "c3", "c4"]);
        assert_eq!(lock(&st.m.quiet).len(), 4, "nobody asks the model to go on");
        assert_eq!(st.a.tool_calls().iter().filter(|c| c["ok"] == true).count(), 0);
        st.nothing_left();
    }

    #[test]
    fn a_model_that_goes_on_after_a_stop_is_turned_off() {
        let st = Stage::new();
        st.a.s.stop(true);
        for i in 0..MAX_REFUSED {
            assert!(st.a.s.lock().live.is_some(), "{i}");
            st.call_say(&format!("c{i}"));
            st.step();
        }
        assert!(st.a.s.lock().live.is_none());
        let off = st.told().into_iter().find(|m| m["type"] == "live.state").unwrap();
        assert!(off["data"]["error"].as_str().unwrap().contains("after your stop"), "{off}");
        // And one that only talks does not keep a stopped Live on.
        let st = Stage::new();
        st.a.s.clock.set(1.0);
        st.a.s.stop(true);
        st.a.s.clock.set(st.a.s.cfg.live_idle_s + 2.0);
        st.say(LiveEvent::TranscriptOut("Sure".into()));
        st.say(LiveEvent::TurnComplete);
        st.step();
        assert!(st.a.idle_too_long().is_some());
    }

    #[test]
    fn histories_do_not_grow_for_good() {
        let mut list = vec![];
        (0..3 * KEEP).for_each(|i| note(&mut list, i));
        assert!(list.len() <= KEEP && list.last() == Some(&(3 * KEEP - 1)), "{}", list.len());
        let mut text = "ab".repeat(5 * KEEP_TEXT);
        keep_tail(&mut text);
        assert_eq!(text.len(), KEEP_TEXT);
    }

    /// "Stop" said to Live gets through a gate that is shut, and nothing else
    /// does under its name.
    #[test]
    fn the_models_own_stop_always_gets_through() {
        for args in [json!({"op": "stop"}), json!({"op": "stop", "text": ""})] {
            let st = Stage::new();
            st.a.s.stop(true);
            st.a.s.start("scroll down", true).unwrap(); // from the app, meanwhile
            assert!(st.a.s.lock().job_running());
            st.call("c1", "task", args);
            st.step();
            assert_eq!(*lock(&st.m.answers), [("c1".to_string(), json!({"ok": true}))]);
            assert!(!st.a.s.lock().turn_busy(), "the task has stopped");
            lock(&st.m.answers).clear();
            st.call_say("c2");
            st.step();
            assert_eq!(st.ran(), NONE, "the gate stays shut");
            assert_eq!(st.cancelled(), ["c2"]);
        }
        let st = Stage::new();
        st.a.s.stop(true);
        for (name, args) in [
            ("task", json!({"op": "delegate", "text": "stop"})),
            ("task", json!({"op": "add", "text": "stop"})),
            ("task", json!({"op": "status"})),
            ("task", json!({"op": "Stop"})),
            ("task", json!({"op": ["stop"]})),
            ("task", json!({"text": "stop"})),
            ("task", json!({"op": "stop", "text": ["x"]})),
            ("task", json!({"op": "stop", "lines": ["press enter"]})),
            ("task", json!(["stop"])),
            ("act", json!({"op": "stop"})),
            ("act", json!({"op": "stop", "lines": ["press enter"]})),
        ] {
            st.call("c1", name, args.clone());
            st.step();
            assert_eq!(st.cancelled(), ["c1"], "{name} {args}");
            st.a.inner().answered.clear();
        }
        assert!(st.a.s.lock().tasks.list().is_empty());
    }

    /// The stop came after the task had been handed over and before its
    /// watcher: the stop has ended that task, and nobody waits for it.
    #[test]
    fn a_stopped_delegate_leaves_no_watcher() {
        let st = Stage::new();
        let r = st.a.tool_task("delegate", "scroll down", &AtomicBool::new(true));
        assert_eq!(r, Err(STOPPED.into()));
        assert!(st.a.inner().runs.is_empty(), "a watcher runs");
        st.a.s.stop(false);
    }

    #[test]
    fn stopping_twice_or_with_nothing_to_stop_leaves_nothing_behind() {
        let st = Stage::new();
        st.a.s.stop(true);
        st.a.s.stop(true);
        st.step();
        assert_eq!(st.cancelled(), NONE, "nothing to answer");
        st.call_say("c1");
        st.a.s.stop(true);
        st.a.s.stop(true);
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["c1"], "answered once");
        // One new input is enough after any number of stops.
        st.say(LiveEvent::Activity(true));
        st.call_say("c2");
        st.step();
        let told = st.told();
        assert!(told.iter().any(|m| m["type"] == "say") && !told.iter().any(|m| m["type"] == "error"), "{told:?}");
        st.nothing_left();
        st.a.s.live_stop(false);
        assert_eq!(Arc::strong_count(&st.a), 1);
    }

    /// The events loop has taken the call and not looked at it when the stop
    /// comes.
    #[test]
    fn a_stop_between_taking_a_call_and_starting_it_is_not_missed() {
        let st = Stage::new();
        st.call_say("c1");
        let taken = st.m.next_event(Duration::ZERO).unwrap();
        st.a.s.stop(true);
        st.a.on_event(taken);
        st.step();
        assert_eq!(st.ran(), NONE);
        assert_eq!(st.cancelled(), ["c1"]);
        st.nothing_left();
    }

    /// The call has its thread, which has not begun the tool when the stop
    /// comes: `before_tool` holds it there.
    #[test]
    fn a_stop_between_the_thread_and_the_tool_is_not_missed() {
        for (name, args) in [("say", json!({"text": "c1"})), ("task", json!({"op": "add", "text": "later"}))] {
            let (here, at) = std::sync::mpsc::channel();
            let (go, wait) = std::sync::mpsc::channel::<()>();
            let st = Stage::with(|a| {
                a.before_tool = Mutex::new(Some(Box::new(move || {
                    here.send(()).unwrap();
                    let _ = wait.recv();
                })));
            });
            st.call("c1", name, args);
            st.a.on_event(st.m.next_event(Duration::ZERO).unwrap());
            at.recv_timeout(LONG).unwrap();
            let flag = st.a.inner().runs.values().next().unwrap().cancel.clone();
            let s = st.a.s.clone();
            let stop = std::thread::spawn(move || s.stop(true));
            while !flag.load(Ordering::SeqCst) {
                std::thread::yield_now(); // the stop has not got to this call yet
            }
            go.send(()).unwrap();
            stop.join().unwrap();
            st.step();
            assert_eq!(st.ran(), NONE);
            assert!(st.a.s.lock().tasks.list().is_empty(), "{name} ran");
            assert_eq!(st.cancelled(), ["c1"]);
            st.nothing_left();
        }
    }

    /// A stopped Live call that is about to hand over a task starts none,
    /// however late it gets there.
    #[test]
    fn a_stopped_thread_starts_no_task() {
        let (a, _rx) = agent();
        let flag = Arc::new(AtomicBool::new(true));
        let _scope = crate::cancel::scope(flag.clone());
        assert!(a.s.start("scroll down", false).is_err());
        assert!(a.s.lock().tasks.list().is_empty());
        flag.store(false, Ordering::SeqCst);
        assert!(a.s.start("scroll down", false).is_ok());
        a.s.stop(false);
    }

    /// `task stop` is the model's own tool: the user has just asked for
    /// something, so what the model does next still runs.
    #[test]
    fn the_models_own_task_stop_does_not_shut_it_out() {
        let st = Stage::new();
        st.call("c1", "task", json!({"op": "stop"}));
        st.step();
        st.call_say("c2");
        st.step();
        assert_eq!(st.ran(), ["c2"]);
    }
}
