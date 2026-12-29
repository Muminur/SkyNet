//! The app's session with its brain, on a thread of its own: the core
//! `Client` against the supervised brain, with the UI's requests (ask, stop,
//! connect) coming in and what the user should see (label, tasks, replies,
//! errors, the confirm pill) going out.
//!
//! Frames are captured only while a request runs (and right before it is
//! sent), so nothing is shared while SkyNet sits idle in the tray.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use skynet_client_core::backend::{Backends, PointerAt};
use skynet_client_core::displays::DisplayRule;
use skynet_client_core::privacy::{CaptureScope, TargetBinding};
use skynet_client_core::lines::Line;
use skynet_client_core::looks::Looks;
use skynet_client_core::protocol::{
    BrainEvent, CONFIRM_SECURE_ENTRY, CONFIRM_SECURE_UNCHECKED, ClockReport, CommandResult, MIN_SECRET_CHARS, Mode,
    NOT_SECURE_FIELD, SAFE_BAD_COMMANDS, password_refusal, replace_token, safe_key_error,
};
use skynet_client_core::safety::{ConfirmPolicy, STOPPED_BY_USER, line_enters_keys};
use skynet_client_core::session::{CAPTURE_NOTE, ELEMENTS_NOT_READ, NOT_CREATED, UserMonitor};
use skynet_client_core::transport::{Transport, Waker};
use skynet_client_core::{Client, ClientConfig};

use crate::history::{Step, TaskUpdate};
use crate::pill::{Pill, wait_s};
use crate::supervisor::Watchdog;

pub const CLIENT_NAME: &str = "skynet-app/0.2";

/// Where and how to connect.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub url: String,
    pub mode: Mode,
    /// Private mode: share and act on this app only.
    pub app: Option<String>,
    /// Settings' countdown for the confirm pill.
    pub countdown_s: f64,
    /// The user accepted Drive's consent. Without it the core refuses every
    /// drive command (`safety::check_mode`) and the brain is told so.
    pub drive_consent: bool,
    /// Which monitor is shared (`monitors::rule`).
    pub display: DisplayRule,
}

impl Target {
    /// The session the settings ask for, on the brain at `url`. Drive
    /// without consent is dry-run (`Settings::clamped` does the same).
    pub fn for_settings(s: &crate::Settings, url: String) -> Target {
        let drive_consent = s.drive_allowed();
        let mode = match crate::mode_of(&s.mode) {
            Mode::Drive if !drive_consent => Mode::DryRun,
            m => m,
        };
        let app = (s.mode == "background" && !s.app.trim().is_empty()).then(|| s.app.trim().to_string());
        Target {
            url,
            mode,
            countdown_s: s.countdown_s as f64,
            drive_consent,
            display: crate::monitors::rule(s, app.is_some()),
            app,
        }
    }
}

/// Resolves the session for the current settings (the brain's port from
/// `Supervisor::ensure`, so a brain that died is started again). Run once per
/// `Prepare`, and again before each reconnect.
pub type Prepare = Box<dyn Fn() -> Result<Option<Target>, String> + Send>;

pub enum Cmd {
    /// Resolve the new session in queue order, before input for the new
    /// mode. None means Background is waiting for a window.
    Prepare(Prepare),
    Connect(Target),
    Ask(String),
    /// History's "Replay in Dry-run": this request again in a dry-run
    /// session (nothing is clicked), then back to the user's own mode.
    Replay(String),
    Stop,
    /// A push to talk begins (the keys went down), with a number of its own.
    /// What comes of one that is not open, or no longer (it was stopped, or
    /// the session began after it), is dropped.
    Talk(u64),
    /// A push to talk's audio, PCM16 24 kHz mono.
    Said(u64, Vec<u8>),
    /// That push to talk ended: it is a request.
    AudioEnd(u64),
    /// That push to talk ended and is no request (a tap, or cut off).
    Unsaid(u64),
    /// Live's microphone audio, PCM16 24 kHz mono.
    Audio(Vec<u8>),
    /// Live mode on or off; `speak`: the model answers aloud.
    Live { on: bool, speak: bool },
    /// The planner context for `memory.set` ("" clears it): sent now when
    /// connected, and again at the start of every later session.
    Memory(String),
    Quit,
    /// `Ask` or `AudioEnd`, with where the pointer was when it was asked
    /// ([`pointing`]).
    Pointing(PointerAt, Box<Cmd>),
    /// One of the above, with the count of Esc twice when it was asked (`asked_now`).
    At(u64, Box<Cmd>),
}

/// The request `cmd` with where the pointer was at that moment, if anywhere a
/// click could go: a spoken "click" is meant for that place.
pub fn pointing(at: Option<PointerAt>, cmd: Cmd) -> Cmd {
    match at {
        Some(at) => Cmd::Pointing(at, Box::new(cmd)),
        None => cmd,
    }
}

/// [`pointing`] undone.
fn pointed(cmd: Cmd) -> (Option<PointerAt>, Cmd) {
    match cmd {
        Cmd::Pointing(at, cmd) => (Some(at), *cmd),
        cmd => (None, cmd),
    }
}

/// `cmd` as the person asks for it now. The session's thread may take it much
/// later: an Esc twice pressed meanwhile came after it.
pub fn asked_now(cmd: Cmd) -> Cmd {
    Cmd::At(crate::hotkey::escapes(JUST_SENT), Box::new(cmd))
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    pub id: String,
    pub title: String,
    pub state: String,
}

impl TaskRow {
    /// Done or stopped: it will not change any more.
    pub fn finished(&self) -> bool {
        matches!(self.state.as_str(), "done" | "stopped")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Connected { brain: String },
    Disconnected(String),
    /// Background's app is not there to bind (never opened, closed, or
    /// closed under a running session): the brain is fine and nothing is
    /// retried until the person opens the app (Refresh, a pick or a request
    /// binds it again). `why` in the binder's words.
    TargetMissing { app: String, why: String },
    Label(String),
    /// What the brain says it is doing, as a label's second line ("Typing in
    /// Search": `LabelUpdated.detail`), in its words. Sent right after the
    /// `Label` it belongs to, and only when it said something: the next
    /// `Label` replaces it.
    Detail(String),
    Tasks(Vec<TaskRow>),
    Said(String),
    Error(String),
    /// As `Error`, about something the next connection must not wipe: it stays
    /// said with that one.
    Note(String),
    /// This typed request was not sent: back to where it was typed.
    NotSent(String),
    /// The command lines of a batch the brain sent (in dry-run: what it
    /// would do; nothing was clicked).
    Planned(Vec<String>),
    /// The confirm pill has something to show (read it from the `Pill`).
    Confirm,
    /// The agent's voice, PCM16 24 kHz mono, to play.
    Voice(Vec<u8>),
    /// Live mode turned on or off (with why, when it failed).
    Live { on: bool, error: Option<String> },
    /// The message just told (a Live refusal, the Demo's) is fixed in this
    /// part of Settings: the popover offers a button to it.
    Fix(crate::live::Fix),
    /// What was heard (`user`) or said (`agent`) in Live mode.
    Transcript { role: String, text: String, last: bool },
    /// Live mode: the person (`user`) or SkyNet (`agent`) started or stopped
    /// speaking; `interrupted`: SkyNet was talked over (its voice stops).
    Activity { who: String, active: bool, interrupted: bool },
    /// Stop or Esc twice: whatever SkyNet is saying stops too.
    Stopped,
    /// Everything asked for so far was dropped (Esc twice, a problem of the
    /// app's own): a push to talk that is open ends unsent.
    EndTalk,
    /// The brain at this address does not answer: it takes no connection any
    /// more, or nothing on it. If this app started it, it is started again.
    BrainSilent(String),
    /// Every `task.updated`, in full, for History and Memory.
    Task(TaskUpdate),
    /// A command finished (for History).
    Step { session: String, step: Step },
    /// A command's clocks added up, in ms (for History's log).
    Clock { session: String, cmd_id: String, ms: f64 },
    /// A password entry's text just became known (the client refused it for
    /// a password field, or the person confirmed it for one): History and
    /// Memory mask it in every record, earlier sessions' too, and save.
    Secret(SecretText),
}

/// A lost connection is tried again after this long, then twice as long
/// each time up to `RETRY_MAX`, for as long as the brain may be there.
pub const RETRY_FIRST: Duration = Duration::from_millis(500);
pub const RETRY_MAX: Duration = Duration::from_secs(10);

/// The wait before the next try after one that failed.
pub fn next_retry(d: Duration) -> Duration {
    (d * 2).min(RETRY_MAX)
}

/// What a request without a session is told: with a target the session is
/// reconnecting on its own.
pub fn offline_note(reconnecting: bool) -> String {
    if reconnecting {
        "SkyNet is not connected to its brain right now; it is reconnecting. Try again in a moment.".into()
    } else {
        "SkyNet is not connected to its brain yet.".into()
    }
}

impl Event {
    /// The words of the person's to put back into the ask field: a request
    /// that did not go out. Not what setup's Try it asks: nobody typed that,
    /// and the field would run it in the user's own mode.
    pub fn gives_back(&self) -> Option<&str> {
        match self {
            Event::NotSent(text) if text != crate::onboarding::TRY_TEXT => Some(text),
            _ => None,
        }
    }
}

/// Why `connect` made no connection.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectError {
    /// The brain (or the OS side) failed: tried again with a growing wait.
    Brain(String),
    /// The brain takes no connection, or does not finish making one. After
    /// `SILENT_TRIES` of these in a row it is taken to hang.
    Silent(String),
    /// Background's app has no window to bind: not retried, see
    /// `Event::TargetMissing`.
    Target(String),
}

impl From<String> for ConnectError {
    fn from(e: String) -> Self {
        ConnectError::Brain(e)
    }
}

impl From<&str> for ConnectError {
    fn from(e: &str) -> Self {
        ConnectError::Brain(e.into())
    }
}

/// What Background does about its app before a request, a Live start, a
/// push to talk or on Refresh.
#[derive(Debug, Clone, PartialEq)]
pub enum TargetCheck {
    /// The session is bound to the app's running instance (or there is no
    /// app to check): go ahead.
    Bound,
    /// The app is there but the session is not bound to it (it was closed
    /// and opened again, or it was not open when the session started):
    /// prepare the session again first, then send.
    Rebind,
    /// The app is not there: what to tell the person. Nothing is sent and
    /// the choice is kept.
    Missing(String),
}

/// Background's binding as the app keeps it, shared by the UI (its checks
/// before a request) and the session's `connect`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Binding {
    /// The app and the instance the last session for it bound. Kept across
    /// reconnects, replays and connects in progress: only a session that
    /// binds again (or cannot) changes it.
    pub bound: Option<(String, TargetBinding)>,
    /// A Prepare for this app is queued or running: what is sent now
    /// queues behind it instead of preparing once more.
    pub preparing: Option<String>,
}

fn same_app(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

impl Binding {
    /// The UI sent a Prepare: for Background's `app`, or for no app.
    pub fn prepare(&mut self, app: Option<&str>) {
        self.preparing = app.map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
    }

    /// A Prepare or a connect for `app` ended, however it went.
    pub fn settled(&mut self, app: &str) {
        if self.preparing.as_deref().is_some_and(|p| same_app(p, app)) {
            self.preparing = None;
        }
    }

    /// The person picked the app again: the next session binds the
    /// instance `find_target` finds, not the one bound before.
    pub fn forget(&mut self) {
        self.bound = None;
    }

    /// The instance a new session for `app` binds: the one bound before
    /// while that same process still runs (`alive`: same pid and start
    /// time), so a reconnect, a replay or a mode switch never moves to
    /// another instance of the app; else the one `find` binds now.
    pub fn choose(
        &self,
        app: &str,
        alive: impl FnOnce(TargetBinding) -> bool,
        find: impl FnOnce(&str) -> Result<TargetBinding, String>,
    ) -> Result<TargetBinding, String> {
        match self.bound_for(app) {
            Some(b) if alive(b) => Ok(b),
            _ => find(app.trim()),
        }
    }

    fn bound_for(&self, app: &str) -> Option<TargetBinding> {
        self.bound.as_ref().filter(|(a, _)| same_app(a, app)).map(|(_, b)| *b)
    }

    /// The instance bound for `app` when it no longer runs (`alive`): the
    /// app was closed under the session. None: it still runs, or none is
    /// bound (unknown, so not gone).
    pub fn closed(&self, app: &str, alive: impl FnOnce(TargetBinding) -> bool) -> Option<TargetBinding> {
        self.bound_for(app).filter(|b| !alive(*b))
    }

    /// What a session for `app` bound (or why it could not).
    pub fn record(&mut self, app: &str, r: &Result<TargetBinding, String>) {
        match r {
            Ok(b) => self.bound = Some((app.trim().to_string(), *b)),
            Err(_) => {
                if self.bound.as_ref().is_some_and(|(a, _)| same_app(a, app)) {
                    self.bound = None;
                }
            }
        }
    }
}

/// Background's app `app` against the instance the session bound
/// (`binding`). `running`: the running apps' exe names and descriptions,
/// asked only when the app is not found (it opens every process); `alive`: that process still runs (same pid and start time); `find` binds
/// the app's instance now (`win::find_target`, the topmost window of any
/// instance).
pub fn check_target(
    app: &str,
    running: impl FnOnce() -> Vec<String>,
    binding: &Binding,
    alive: impl FnOnce(TargetBinding) -> bool,
    find: impl FnOnce(&str) -> Result<TargetBinding, String>,
) -> TargetCheck {
    let app = app.trim();
    if app.is_empty() {
        return TargetCheck::Bound; // `Settings::mode_problem` says so first
    }
    // The instance the session bound still runs: stay with it, whatever
    // other instance of the app is on top (the person may be working in it).
    if binding.bound_for(app).is_some_and(alive) {
        return TargetCheck::Bound;
    }
    // A session for this app is being prepared: what is sent now queues
    // behind it (the session says so if the app is not there).
    if binding.preparing.as_deref().is_some_and(|p| same_app(p, app)) {
        return TargetCheck::Bound;
    }
    match find(app) {
        Ok(_) => TargetCheck::Rebind,
        // Not running: "open it first"; running without a window to bind
        // (another virtual desktop, say): the binder's reason.
        Err(why) => TargetCheck::Missing(
            crate::explain::target_missing(app, &running())
                .unwrap_or_else(|| crate::explain::target_unavailable(app, &why)),
        ),
    }
}

/// How long a finished replay's dry-run session stays, for the last clock
/// reports, before the user's own mode comes back.
pub const REPLAY_SETTLE: Duration = Duration::from_secs(1);

/// What "Replay in Dry-run" does with the session: refused while a task
/// runs; sent on this session when it already is a connected dry run; else
/// the dry-run session to open first (the same app scope, so a Private-mode
/// user shares no more than before).
pub fn replay_start(busy: bool, target: Option<&Target>, connected: bool) -> Result<Option<Target>, String> {
    if busy {
        return Err("SkyNet is working on a task. Wait for it or press Stop, then replay.".into());
    }
    let t = target.ok_or("SkyNet is not connected to its brain yet.")?;
    if connected && t.mode == Mode::DryRun {
        return Ok(None);
    }
    Ok(Some(Target { mode: Mode::DryRun, ..t.clone() }))
}

/// The replayed request has run: it was seen, and nothing is active or queued.
pub fn replay_over(tasks: &BTreeMap<String, TaskRow>) -> bool {
    !tasks.is_empty() && tasks.values().all(|r| matches!(r.state.as_str(), "done" | "stopped"))
}

/// A command's time as the Mac adds it up: see, send, think, act, app and
/// check (not the line clock, as on the Mac).
pub fn clock_ms(c: &ClockReport) -> f64 {
    [c.obs, c.net, c.inf, c.disp, c.app, c.fb].into_iter().flatten().sum()
}

/// What a connection needs: the transport, the OS backends, the user-input
/// monitor and the Private-mode binding.
pub struct Parts<T: Transport> {
    pub transport: T,
    pub backends: Backends,
    pub monitor: Option<UserMonitor>,
    pub binding: Option<TargetBinding>,
    /// Drawings and the companion; with one, the session offers `draw`.
    pub overlay: Option<Box<dyn skynet_client_core::draw::Overlay>>,
    /// Where `copy` puts its picture.
    pub clipboard: Option<Box<dyn skynet_client_core::clip::Clipboard>>,
}

pub type Notify = Arc<dyn Fn(Event) + Send + Sync>;

/// So many connections in a row that the brain did not answer: it hangs
/// (`Event::BrainSilent`).
const SILENT_TRIES: u32 = 3;

/// A talk without a sound.
const NOTHING_HEARD: &str = "Nothing was heard. Check the microphone and try again.";
/// A talk of which some audio did not reach the brain is not sent.
pub const TALK_CUT: &str = "Talking was cut off, try again.";

/// Said when the session's thread failed and was started again.
pub const PROBLEM: &str = "SkyNet had a problem and stopped what it was doing. Nothing you asked for goes on by itself; ask again.";

/// Said when Stop or Esc twice came before a request had gone out.
const DROPPED: &str = "Stopped before your last request was sent.";

/// Whether this asks SkyNet to do something: what a stop drops.
fn is_request(c: &Cmd) -> bool {
    match c {
        Cmd::Ask(_)
        | Cmd::Replay(_)
        | Cmd::Talk(_)
        | Cmd::Said(..)
        | Cmd::AudioEnd(_)
        | Cmd::Unsaid(_)
        | Cmd::Audio(_)
        | Cmd::Live { on: true, .. } => true,
        Cmd::Prepare(_) | Cmd::Connect(_) | Cmd::Stop | Cmd::Live { on: false, .. } | Cmd::Memory(_) | Cmd::Quit => false,
        Cmd::At(_, c) | Cmd::Pointing(_, c) => is_request(c),
    }
}

/// Whether this is what sends a request off: the person is told when a stop
/// drops it.
fn sends_request(c: &Cmd) -> bool {
    match c {
        Cmd::At(_, c) | Cmd::Pointing(_, c) => sends_request(c),
        c => matches!(c, Cmd::Ask(_) | Cmd::Replay(_) | Cmd::AudioEnd(_)),
    }
}

/// What the UI asked for, in order, each with the count of Esc twice at that
/// time (`run_with`). A Stop that has come is known before anything asked for
/// earlier is begun.
struct Queue {
    rx: Receiver<(u64, Cmd)>,
    waiting: VecDeque<(u64, Cmd)>,
    /// The UI is gone: nothing more comes.
    ended: bool,
    /// A request that would have been sent was dropped, not told yet.
    dropped: bool,
}

impl Queue {
    /// How long `settle` waits for what `pass_on` is just passing on.
    const SETTLE: Duration = Duration::from_millis(50);

    fn new(rx: Receiver<(u64, Cmd)>) -> Queue {
        Queue { rx, waiting: VecDeque::new(), ended: false, dropped: false }
    }

    fn next(&mut self, wait: Duration) -> Result<(u64, Cmd), RecvTimeoutError> {
        self.take(Duration::ZERO);
        if self.waiting.is_empty() && !wait.is_zero() {
            self.take(wait);
        }
        if let Some(stop) = self.waiting.iter().rposition(|(_, c)| matches!(c, Cmd::Stop)) {
            let after = self.waiting.split_off(stop);
            self.drop_requests(u64::MAX);
            self.waiting.extend(after);
        }
        self.waiting.pop_front().ok_or(if self.ended { RecvTimeoutError::Disconnected } else { RecvTimeoutError::Timeout })
    }

    /// All that has come; the first one is waited for.
    fn take(&mut self, mut wait: Duration) {
        while !self.ended {
            match self.rx.recv_timeout(wait) {
                Ok(c) => self.waiting.push_back(c),
                Err(RecvTimeoutError::Timeout) => return,
                Err(RecvTimeoutError::Disconnected) => self.ended = true,
            }
            wait = Duration::ZERO;
        }
    }

    /// The requests with a count under `before`.
    fn drop_requests(&mut self, before: u64) {
        let old = |(at, c): &(u64, Cmd)| *at < before && is_request(c);
        self.dropped |= self.waiting.iter().any(|w| old(w) && sends_request(&w.1));
        self.waiting.retain(|w| !old(w));
    }

    /// What is just being passed on has come.
    fn settle(&mut self) {
        let end = Instant::now() + Queue::SETTLE;
        while !self.ended {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            self.take(left);
        }
    }

    /// Everything is stopped (Esc twice, a panic): of what was asked for with
    /// a count under `before` only the settings, the memory and Quit stay, and
    /// of what came since all but Live.
    fn stop(&mut self, before: u64) {
        self.drop_requests(before);
        self.waiting.retain(|(at, c)| {
            let settings = matches!(c, Cmd::Prepare(_) | Cmd::Connect(_) | Cmd::Memory(_) | Cmd::Quit);
            // (A stop turns Live off in the UI and closes its microphone.)
            settings || *at >= before && !matches!(c, Cmd::Live { .. } | Cmd::Audio(_))
        });
    }

    /// A push to talk waits that began after the stop.
    fn talk_waits(&self) -> bool {
        self.waiting.iter().any(|(_, c)| matches!(c, Cmd::Talk(_)))
    }

    /// Whether a request was dropped since this was asked last.
    fn told_dropped(&mut self) -> bool {
        std::mem::take(&mut self.dropped)
    }
}

/// The push to talk whose audio comes in. Only a whole one is a request: a
/// tail of it ("... the old files" of "do not delete the old files") may say
/// the opposite.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Talk {
    /// None yet, or one begins.
    New,
    /// All of it so far went to this session.
    Whole(Option<String>),
    /// Some of it did not reach the brain that would hear the end.
    Cut,
}

/// The pushes to talk that are open, the oldest first: a new one can begin
/// while the last words of the one before are still on their way. A stop
/// empties it, and what still comes of those is dropped without a word.
#[derive(Default)]
struct Talks(VecDeque<(u64, Talk)>);

impl Talks {
    fn begin(&mut self, id: u64) {
        self.0.push_back((id, Talk::New));
    }

    fn get(&mut self, id: u64) -> Option<&mut Talk> {
        self.0.iter_mut().find(|t| t.0 == id).map(|t| &mut t.1)
    }

    /// Whether the brain gets the words of `id` now: it is open and whole, and
    /// the one before it is over.
    fn hears(&self, id: u64) -> bool {
        self.0.front().is_some_and(|(first, t)| *first == id && *t != Talk::Cut)
    }

    /// `id` is over, and so is any before it that never came to its end:
    /// what became of it, and of those the session that still holds words.
    fn end(&mut self, id: u64) -> Option<(Talk, Option<String>)> {
        let i = self.0.iter().position(|t| t.0 == id)?;
        let talk = self.0.remove(i)?.1;
        let held = self.0.drain(..i).filter_map(|(_, t)| if let Talk::Whole(s) = t { s } else { None }).next_back();
        Some((talk, held))
    }

    /// All of them are over: the session that still holds words of one.
    fn stop(&mut self) -> Option<String> {
        self.0.drain(..).filter_map(|(_, t)| if let Talk::Whole(s) = t { s } else { None }).next_back()
    }
}

/// Whether the person pressed Esc twice, as this client was told (it is about
/// to be dropped, and what it was told with it).
fn escaped<T: Transport>(client: &mut Option<Client<T>>) -> bool {
    client.as_mut().is_some_and(|c| {
        let _ = c.poll_user();
        c.stopped()
    })
}

/// What of the session outlives a panic of its thread.
struct Standing {
    /// The last Prepare's resolver: a reconnect asks it again for the brain's
    /// port, so a brain that died is started again. None after a bare Connect.
    prepared: Option<Prepare>,
    /// Background's app is not there: (app, why). No retries until a new
    /// Prepare or Connect.
    missing: Option<(String, String)>,
    target: Option<Target>,
    /// During a History replay: the user's own target.
    restore: Option<Target>,
    memory: String,
    /// Without a session but with a target: when to connect again, and the
    /// wait after that one.
    retry_at: Option<Instant>,
    retry_wait: Duration,
    /// How many connections in a row the brain did not answer.
    silent: u32,
    /// The brain they went to: one started since then begins at none.
    silent_url: String,
    /// The count of Esc twice (`run_with`) up to which the session has
    /// stopped. A higher one was pressed since, whoever saw it.
    escapes: u64,
    /// What the session learned of password entries (`Secrets`).
    known: Known,
}

impl Default for Standing {
    fn default() -> Standing {
        Standing {
            prepared: None,
            missing: None,
            target: None,
            restore: None,
            memory: String::new(),
            retry_at: None,
            retry_wait: RETRY_FIRST,
            silent: 0,
            silent_url: String::new(),
            escapes: 0,
            known: Known::default(),
        }
    }
}

/// `run_with`, where only the session itself sees Esc twice.
pub fn run<T: Transport>(
    cmds: Receiver<Cmd>,
    notify: Notify,
    pill: Pill,
    connect: impl FnMut(&Target) -> Result<Parts<T>, ConnectError>,
) {
    run_with(cmds, notify, pill, |_| 0, connect);
}

/// Run until `Quit` (or the UI goes away). `connect` opens a connection for
/// a target (real: WebSocket and Windows backends; tests: fakes). A panic on
/// the way ends the session, not the app: what is held is let go of, nothing
/// that was asked for before it runs any more, and a fresh session follows.
/// `escapes`: how often Esc was pressed twice since the app started
/// (`hotkey::escapes`), so that it also counts while no session is there to
/// see it: one session takes the place of another, or the brain starts.
pub fn run_with<T: Transport>(
    cmds: Receiver<Cmd>,
    notify: Notify,
    pill: Pill,
    escapes: impl Fn(Duration) -> u64 + Clone + Send + 'static,
    mut connect: impl FnMut(&Target) -> Result<Parts<T>, ConnectError>,
) {
    // A request that comes while the session waits for the brain ends that wait.
    let waker: Arc<Mutex<Option<Waker>>> = Arc::default();
    let mut cmds = Queue::new(pass_on(cmds, waker.clone(), escapes.clone()));
    let mut connect = |t: &Target| {
        connect(t).inspect(|p| *waker.lock().unwrap_or_else(|e| e.into_inner()) = p.transport.waker())
    };
    let mut st = Standing { escapes: escapes(Duration::ZERO), ..Standing::default() };
    let mut crashes = Watchdog::default();
    // (Dropping the client, as the panic unwinds, lets go of what it holds.)
    while catch_unwind(AssertUnwindSafe(|| session(&mut cmds, &notify, &pill, &escapes, &mut connect, &mut st))).is_err() {
        crate::applog::line("the session had a problem and starts again");
        pill.dismiss();
        cmds.settle();
        cmds.stop(u64::MAX);
        st.escapes = escapes(Duration::ZERO);
        cmds.told_dropped(); // `PROBLEM` says it
        pill.stop_flag().clear();
        if let Some(user) = st.restore.take() {
            st.target = Some(user);
        }
        // Not at once again and again when it keeps happening.
        st.retry_wait = crashes.died(Instant::now()).max(RETRY_FIRST);
        st.retry_at = Some(Instant::now() + st.retry_wait);
        for e in [
            Event::Live { on: false, error: None },
            Event::Stopped,
            Event::EndTalk,
            Event::Tasks(vec![]),
            Event::Note(PROBLEM.into()),
            Event::Disconnected(PROBLEM.into()),
        ] {
            // Whoever is told may be what failed.
            let _ = catch_unwind(AssertUnwindSafe(|| notify(e)));
        }
    }
}

/// One run of the session's loop, until `Quit`: it begins without a connection.
fn session<T: Transport>(
    cmds: &mut Queue,
    notify: &Notify,
    pill: &Pill,
    escapes: &impl Fn(Duration) -> u64,
    connect: &mut impl FnMut(&Target) -> Result<Parts<T>, ConnectError>,
    st: &mut Standing,
) {
    let mut client: Option<Client<T>> = None;
    let mut tasks: BTreeMap<String, TaskRow> = BTreeMap::new();
    let mut busy = false;
    let mut live = crate::live::Link::default();
    // When to look at the screen while something runs, by this clock.
    let begun = Instant::now();
    let mut looks = Looks::default();
    let mut talks = Talks::default();
    // Esc twice was the last thing a client saw that is gone now.
    let mut late = false;
    // Command lines by id (with the brain's `secure_ok`), and how many of
    // the client's results were reported.
    let mut lines: Lines = BTreeMap::new();
    let mut reported = 0usize;
    // The texts of this session's password entries (`Secrets`).
    let mut secrets = Secrets { known: st.known.clone(), ..Secrets::default() };
    secrets.publish(); // none yet, also after a panic
    // During a History replay: when to go back to the user's own target.
    let mut restore_at: Option<Instant> = None;
    // Why the safety gate refused the last step (the brain stops the task
    // without saying), until the next request; the person's own no is the
    // pill's (`Pill::take_refusal`).
    let mut blocked: Option<String> = None;
    // The session and error of the step that failed last, in its client's
    // words, until a step works again or the next request: the brain stops the
    // task on it without saying which (and the words may repeat what was
    // typed, so they are only used when the brain's own show no password entry).
    let mut failed: Option<(String, String)> = None;
    // Why the last periodic capture failed: told once, not 4 times a second.
    let mut unseen: Option<String> = None;
    // The session whose brain still holds the audio of a talk that was cut off.
    let mut unsaid: Option<String> = None;
    loop {
        if std::mem::take(&mut late) || client.as_ref().is_some_and(Client::stopped) || escapes(Duration::ZERO) != st.escapes {
            // Esc twice ends this session for good (and Live with it, at the
            // brain too): start a fresh one. With nothing asked of this one yet
            // (it was still opening, say) it can stay.
            let stays = !escaped(&mut client) && client.is_some() && !busy && !live.on() && st.restore.is_none();
            if live.end() {
                notify(Event::Live { on: false, error: None });
            }
            notify(Event::Stopped);
            if client.is_some() {
                notify(Event::Label("Stopped".into()));
            }
            // What was asked for before the stop never runs after it, and what
            // was asked for since does. (A Stop pressed as well is done with
            // this.) Only the session saw it: all that waits came before it.
            cmds.settle();
            let count = escapes(Duration::ZERO);
            cmds.stop(if count == st.escapes { u64::MAX } else { count });
            st.escapes = count;
            if !cmds.talk_waits() {
                notify(Event::EndTalk);
            }
            pill.stop_flag().clear();
            let held = talks.stop();
            looks.start(begun.elapsed());
            // (Not when a newer request goes on: that is the last one then.)
            let newer = cmds.waiting.iter().any(|(_, c)| is_request(c));
            if cmds.told_dropped() && !newer {
                // (A note stays until the next connection has been told.)
                let connects = !stays && (st.target.is_some() || st.prepared.is_some());
                notify(if connects { Event::Note(DROPPED.into()) } else { Event::Error(DROPPED.into()) });
            }
            (busy, unsaid) = (false, if stays { held.or(unsaid) } else { None });
            tasks.clear();
            notify(Event::Tasks(vec![]));
            if let Some(user) = st.restore.take() {
                // Stopped during a replay: the fresh session is the user's own.
                (st.target, restore_at) = (Some(user), None);
            }
            if stays {
                notify(Event::Label("Listening".into()));
            } else if client.take().is_some()
                && let Some(t) = st.target.clone()
            {
                client = open(&t, st, notify, pill, connect);
                send_memory(&mut client, &st.memory, notify);
                (lines, reported) = (BTreeMap::new(), 0);
            }
            continue;
        }
        // The UI's requests first; wait a little when there is no session.
        let wait = if client.is_some() { Duration::ZERO } else { Duration::from_millis(200) };
        let (mut asked_at, mut pointer) = (0, None);
        let cmd = match cmds.next(wait) {
            Ok((at, c)) => {
                let (p, c) = pointed(c);
                (asked_at, pointer) = (at, p);
                Some(c)
            }
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // Mode changes must retire the previous connection, including a
        // pending replay or retry, before a new Live request can reach it.
        let cmd = match cmd {
            Some(Cmd::Prepare(prepare)) => {
                pill.dismiss();
                late |= escaped(&mut client);
                if live.end() {
                    if let Some(c) = client.as_mut() {
                        let _ = c.live_stop();
                    }
                    notify(Event::Live { on: false, error: None });
                }
                drop(client.take());
                // The stop that ended the old session's task (`Step::end_task`)
                // is not one for the new session.
                pill.stop_flag().clear();
                (st.target, st.restore, restore_at, st.retry_at) = (None, None, None, None);
                (busy, lines, reported) = (false, BTreeMap::new(), 0);
                (st.missing, st.silent) = (None, 0);
                tasks.clear();
                match st.prepared.insert(prepare)() {
                    Ok(Some(t)) => Some(Cmd::Connect(t)),
                    Ok(None) => {
                        st.prepared = None;
                        notify(Event::Tasks(vec![]));
                        notify(Event::Label("Choose app".into()));
                        continue;
                    }
                    Err(e) => {
                        // The brain did not start (a slow PC, say): tried
                        // again below, as after a lost connection.
                        st.retry_wait = RETRY_FIRST;
                        notify(Event::Tasks(vec![]));
                        notify(Event::Disconnected(e));
                        continue;
                    }
                }
            }
            Some(Cmd::Connect(t)) => {
                st.prepared = None;
                Some(Cmd::Connect(t))
            }
            other => other,
        };
        // More requests may be queued: take them all before waiting.
        let more = cmd.is_some();
        // Asked, talked or Live during a replay: that is for the user's own
        // mode, which comes back first.
        if (matches!(cmd, Some(Cmd::Ask(_) | Cmd::Live { on: true, .. }))
            || matches!(cmd, Some(Cmd::Said(id, _)) if talks.hears(id)))
            && let Some(user) = st.restore.take()
        {
            st.target = Some(user.clone()); // first: opening it may panic
            late |= escaped(&mut client);
            reopen(&user, &mut client, st, notify, pill, connect, &mut live);
            (busy, lines, reported, restore_at) = (false, BTreeMap::new(), 0, None);
            tasks.clear();
        }
        // Esc twice meanwhile (that session took a while to open): the stop
        // first, which knows whether this was asked for before it.
        let cmd = match cmd {
            Some(c) if (late || escapes(Duration::ZERO) != st.escapes) && is_request(&c) => {
                cmds.waiting.push_front((asked_at, pointing(pointer, c)));
                continue;
            }
            c => c,
        };
        // A new request: what stopped the last one is not why this one stops.
        if matches!(cmd, Some(Cmd::Ask(_) | Cmd::AudioEnd(_) | Cmd::Live { on: true, .. })) {
            pill.take_refusal();
            (blocked, failed) = (None, None);
        }
        // A capture found Background's app closed under this session.
        let mut gone = false;
        match cmd {
            Some(Cmd::Prepare(_) | Cmd::At(..) | Cmd::Pointing(..)) => unreachable!("resolved before dispatch"),
            Some(Cmd::Quit) => {
                if live.end()
                    && let Some(c) = client.as_mut()
                {
                    let _ = c.live_stop();
                }
                return;
            }
            Some(Cmd::Connect(t)) => {
                (st.retry_at, st.retry_wait) = (None, RETRY_FIRST);
                (st.missing, st.silent) = (None, 0);
                late |= escaped(&mut client);
                reopen(&t, &mut client, st, notify, pill, connect, &mut live);
                (busy, lines, reported) = (false, BTreeMap::new(), 0);
                tasks.clear();
                st.target = Some(t);
                (st.restore, restore_at) = (None, None); // the user's choice wins over a replay
            }
            Some(Cmd::Replay(text)) => match replay_start(busy, st.target.as_ref(), client.is_some()) {
                Err(e) => notify(Event::Error(e)),
                Ok(dry) => {
                    if let Some(dry) = dry {
                        late |= escaped(&mut client);
                        reopen(&dry, &mut client, st, notify, pill, connect, &mut live);
                        (lines, reported) = (BTreeMap::new(), 0);
                        tasks.clear();
                        if let Some(user) = st.target.replace(dry).filter(|u| u.mode != Mode::DryRun) {
                            st.restore = Some(user);
                        }
                        if late || escapes(Duration::ZERO) != st.escapes {
                            cmds.waiting.push_front((asked_at, Cmd::Replay(text)));
                            continue; // stopped while that session opened: as above
                        }
                    }
                    let sent = match client.as_mut() {
                        None => Err(None), // `open` said why
                        Some(c) => {
                            let frame = c.capture_for_request();
                            gone = c.target_gone(); // as for a request: it would run blind
                            if gone { Ok(()) } else { frame.and_then(|_| c.send_replay(&text)).map_err(unless_stopped) }
                        }
                    };
                    match sent {
                        Ok(()) => {
                            busy = true;
                            looks.start(begun.elapsed());
                            restore_at = None; // back once this one has run
                        }
                        Err(e) => {
                            if let Some(e) = e {
                                notify(Event::Error(e));
                            }
                            if st.restore.is_some() {
                                restore_at = Some(Instant::now()); // nothing runs: back now
                            }
                        }
                    }
                }
            },
            Some(Cmd::Ask(text)) => match client.as_mut() {
                // Asked while a session was still on its way, which then failed.
                None => {
                    notify(Event::NotSent(text));
                    notify(Event::Error(no_session(&st.missing, st.target.is_some() || st.prepared.is_some())));
                }
                Some(c) => {
                    // The monitor the user works on now (or the app's).
                    let from = c.log_mark();
                    c.set_request_pointer(pointer);
                    let frame = c.capture_for_request();
                    crate::applog::line(&format!("asked: frame {frame:?}, client log {:?}", c.log_since(from)));
                    // The app is gone: a request would run blind.
                    gone = c.target_gone();
                    let sent = if gone { Ok(()) } else { frame.and_then(|_| c.send_text(&text)) };
                    if gone || sent.as_ref().is_err_and(|e| e != STOPPED_BY_USER) {
                        notify(Event::NotSent(text));
                    }
                    match sent {
                        Ok(()) => {
                            busy = true;
                            looks.start(begun.elapsed());
                            if !gone && c.page_covered() {
                                notify(Event::Error(crate::explain::page_covered(app_name(&st.target))));
                            }
                        }
                        Err(e) => {
                            if let Some(e) = unless_stopped(e) {
                                notify(Event::Error(e));
                            }
                        }
                    }
                }
            },
            Some(Cmd::Talk(id)) => talks.begin(id),
            // A failed chunk is not reported 25 times a second: a broken
            // connection shows up on the next pump.
            Some(Cmd::Audio(pcm)) => {
                // (Off: the end of Live's, still on its way.)
                if live.on()
                    && let Some(c) = client.as_mut()
                {
                    let _ = c.send_audio(&pcm);
                }
            }
            // The one before has not come to its end: the brain would take
            // both for one.
            Some(Cmd::Said(id, _)) if !talks.hears(id) => {
                if let Some(t) = talks.get(id) {
                    *t = Talk::Cut;
                }
            }
            Some(Cmd::Said(id, pcm)) => match (talks.get(id), client.as_mut()) {
                (Some(talk @ Talk::New), Some(c)) => {
                    if unsaid.take().is_some_and(|s| c.session.as_ref() == Some(&s)) {
                        // A new talk must not begin with the old one's words.
                        let _ = if busy { c.cancel() } else { c.forget_audio() };
                    }
                    *talk = if c.send_audio(&pcm).is_ok() { Talk::Whole(c.session.clone()) } else { Talk::Cut };
                }
                (Some(talk), Some(c)) if *talk == Talk::Whole(c.session.clone()) => {
                    if c.send_audio(&pcm).is_err() {
                        *talk = Talk::Cut;
                    }
                }
                (Some(talk), _) => *talk = Talk::Cut,
                (None, _) => {}
            },
            Some(Cmd::Unsaid(id)) => {
                if let Some((talk, held)) = talks.end(id) {
                    let whole = if let Talk::Whole(session) = talk { session } else { None };
                    unsaid = whole.or(held).or(unsaid);
                }
            }
            Some(Cmd::AudioEnd(id)) => match (
                talks.end(id).map(|(talk, held)| {
                    unsaid = held.or(unsaid.take());
                    talk
                }),
                client.as_mut(),
            ) {
                (None, _) => {} // stopped
                (_, None) => {
                    let why = no_session(&st.missing, st.target.is_some() || st.prepared.is_some());
                    // The connection that comes must not wipe it: this talk
                    // is not said again by itself.
                    if st.target.is_some() || st.prepared.is_some() {
                        notify(Event::Note(TALK_CUT.into()));
                    }
                    notify(Event::Error(why));
                }
                (Some(Talk::Cut), Some(_)) => notify(Event::Error(TALK_CUT.into())),
                (Some(Talk::Whole(session)), Some(c)) if session != c.session => notify(Event::Error(TALK_CUT.into())),
                // Not a sound in this one, and the brain still holds the words
                // of one that was cut off: its end would run those.
                (Some(Talk::New), Some(c)) if unsaid.is_some() && unsaid == c.session => {
                    notify(Event::Error(NOTHING_HEARD.into()));
                }
                (_, Some(c)) => {
                    // The monitor the user works on now (or the app's), then
                    // the frame the brain plans on, before the words.
                    let from = c.log_mark();
                    c.set_request_pointer(pointer);
                    let frame = c.capture_for_request();
                    crate::applog::line(&format!("talk ended: frame {frame:?}, client log {:?}", c.log_since(from)));
                    gone = c.target_gone();
                    let sent = if gone { Ok(()) } else { frame.and_then(|_| c.audio_end()) };
                    match sent {
                        Ok(()) => {
                            busy = true;
                            looks.start(begun.elapsed());
                            if !gone && c.page_covered() {
                                notify(Event::Error(crate::explain::page_covered(app_name(&st.target))));
                            }
                        }
                        Err(e) => {
                            unsaid = c.session.clone(); // it has the words, and never the end
                            if let Some(e) = unless_stopped(e) {
                                notify(Event::Error(e));
                            }
                        }
                    }
                }
            },
            Some(Cmd::Live { on, speak }) => match client.as_mut() {
                None if on => {
                    let why = no_session(&st.missing, st.target.is_some() || st.prepared.is_some());
                    notify(Event::Live { on: false, error: Some(why) });
                }
                None => {}
                Some(c) if live.ask(on) => {
                    if on {
                        unsaid = talks.stop().or(unsaid); // Live takes the microphone over
                    }
                    // The brain's own Live model (Settings > Live model).
                    let r = if on {
                        let frame = c.capture_for_request();
                        gone = c.target_gone();
                        if gone { Ok(()) } else { frame.and_then(|_| c.live_start(None, speak)) }
                    } else {
                        c.live_stop()
                    };
                    looks.start(begun.elapsed());
                    if let Err(e) = r {
                        live.end();
                        notify(Event::Live { on: false, error: unless_stopped(e) });
                    }
                }
                Some(_) => {}
            },
            Some(Cmd::Memory(text)) => {
                st.memory = text;
                if let Some(c) = client.as_mut()
                    && let Err(e) = c.set_memory(&st.memory)
                {
                    notify(Event::Error(e));
                }
            }
            Some(Cmd::Stop) => {
                pill.dismiss();
                notify(Event::Stopped);
                if let Some(c) = client.as_mut() {
                    // Stop ends Live too; the brain's answer is then an echo.
                    let stopped = if live.end() { c.live_stop() } else { Ok(()) };
                    if let Err(e) = stopped.and_then(|_| c.cancel()) {
                        notify(Event::Error(e));
                    }
                }
                // Nothing runs now. Stopped while the brain still wrote down
                // what was said, no task ever says so.
                busy = false;
                looks.start(begun.elapsed());
                // (The brain forgets what it heard on a stop.)
                talks.stop();
                unsaid = None;
                pill.stop_flag().clear();
                if cmds.told_dropped() {
                    notify(Event::Error(DROPPED.into()));
                }
            }
            None => {}
        }
        if gone {
            park(&mut client, st, notify, &mut live);
            (busy, restore_at) = (false, None);
            continue;
        }
        // A replay has run: the user's own mode again.
        if restore_at.is_some_and(|at| Instant::now() >= at)
            && let Some(user) = st.restore.take()
        {
            st.target = Some(user.clone()); // first: opening it may panic
            late |= escaped(&mut client);
            reopen(&user, &mut client, st, notify, pill, connect, &mut live);
            (busy, lines, reported, restore_at) = (false, BTreeMap::new(), 0, None);
            tasks.clear();
        }
        // The connection was lost (or never made): try again, with a
        // growing wait, as long as there is a target, or one to resolve (the
        // brain never started yet). A new target resets it.
        // Each try resolves the brain again (`Prepare`), so a brain that died
        // is started again and its new port used. Background's app missing
        // is not the brain's fault: nothing is tried until the person acts.
        if client.is_none()
            && st.missing.is_none()
            && (st.target.is_some() || st.prepared.is_some())
        {
            let now = Instant::now();
            match st.retry_at {
                None => st.retry_at = Some(now + st.retry_wait),
                Some(at) if now >= at => {
                    let fresh = match (st.prepared.as_ref().map(|p| p()), st.target.clone()) {
                        (None | Some(Ok(None)), t) => Ok(t),
                        (Some(Ok(Some(new))), Some(t)) => Ok(Some(Target { url: new.url, ..t })),
                        (Some(Ok(new)), None) => Ok(new),
                        (Some(Err(e)), _) => Err(e),
                    };
                    client = match fresh {
                        Ok(None) => {
                            // The brain runs now, and there is no app to work in.
                            (st.prepared, st.retry_at) = (None, None);
                            notify(Event::Label("Choose app".into()));
                            continue;
                        }
                        Ok(Some(t)) => {
                            let c = open(&t, st, notify, pill, connect);
                            st.target = Some(t);
                            c
                        }
                        Err(e) => {
                            notify(Event::Disconnected(e));
                            None
                        }
                    };
                    if client.is_some() {
                        send_memory(&mut client, &st.memory, notify);
                        (busy, lines, reported) = (false, BTreeMap::new(), 0);
                        tasks.clear();
                        notify(Event::Tasks(vec![]));
                        (st.retry_at, st.retry_wait) = (None, RETRY_FIRST);
                    } else {
                        // From now, not from before the try: a try that took long
                        // to fail is waited after as well.
                        st.retry_wait = next_retry(st.retry_wait);
                        st.retry_at = Some(Instant::now() + st.retry_wait);
                    }
                }
                Some(_) => {}
            }
        }
        let Some(c) = client.as_mut() else { continue };
        // The brain forgets a recording on a stop. While a task runs that
        // would end it too, so it waits for the task, or for the next talk.
        if !busy && !live.on() && unsaid.take().is_some_and(|s| c.session.as_ref() == Some(&s)) {
            let _ = c.forget_audio();
        }
        // What a password entry taught holds for its own session only.
        secrets.follow(c.session.as_deref());
        let frame_in = (busy || live.on()).then(|| looks.due().saturating_sub(begun.elapsed()));
        let wait = pump_wait(more, live.on(), frame_in);
        let ran = c.results_mark();
        let step = (|| -> Result<Option<BrainEvent>, String> {
            c.poll_user()?;
            c.pump(wait)
        })();
        let told = matches!(step, Ok(Some(_)));
        match step {
            Ok(Some(ev)) => match ev {
                BrainEvent::Label(l) => {
                    if l.label == "Paused" {
                        // Said "stop": nothing runs, and with no task no
                        // update says so. (A task still active says it next.)
                        busy = false;
                    }
                    notify(Event::Label(l.label));
                    // What it is doing, when it says (the next label replaces it).
                    if let Some(detail) = l.detail.filter(|d| !d.trim().is_empty()) {
                        notify(Event::Detail(detail));
                    }
                }
                BrainEvent::Say(s) => notify(Event::Said(secrets.scrub(&s.text))),
                BrainEvent::Error(mut e) => {
                    // The brain's stop may name a line that never ran, or a
                    // password this session learned: not in the log, not shown.
                    e.message = secrets.scrub_out(&e.message, &lines);
                    crate::applog::line(&format!("brain error {}: {}", e.code, e.message));
                    // Nothing heard, nothing to do: frames stop with the request.
                    busy = tasks.values().any(|r| r.state == "active");
                    // The brain stops a task whose step was refused or failed
                    // with only "command failed or denied": say which, and why.
                    let declined = pill.take_refusal();
                    let why = blocked.take();
                    // This session's: another one's failure is not why this stopped.
                    let step_error = failed.take().filter(|(s, _)| c.session.as_deref() == Some(s.as_str())).map(|(_, e)| e);
                    let seen = crate::explain::Seen {
                        declined: declined.as_deref(),
                        blocked: why.as_deref(),
                        failed: step_error.as_deref(),
                        app: st.target.as_ref().and_then(|t| t.app.as_deref()).unwrap_or_default(),
                    };
                    if e.code == "dry_run_only" {
                        // The Demo refused to act: name a key that is saved,
                        // and offer Settings > Models.
                        notify(Event::Error(crate::explain::demo_only(e.detail.as_deref(), &e.message)));
                        notify(Event::Fix(crate::live::Fix::Models));
                    } else if c.target_hidden() && crate::explain::no_picture(&e.message) {
                        notify(Event::Error(crate::explain::target_hidden(app_name(&st.target))));
                    } else {
                        let mut why = crate::explain::brain_error(&e.code, &e.message, seen);
                        if matches!(e.code.as_str(), "max_turns" | "stuck") && c.page_covered() {
                            why = format!("{why}\n{}", crate::explain::page_covered(app_name(&st.target)));
                        }
                        notify(Event::Error(why))
                    }
                }
                BrainEvent::Commands(batch) => {
                    // The client ran the batch as it arrived, up to a `wait`:
                    // those lines' results are known (not reported yet). A
                    // line that types is shown only once it ran (`masked`):
                    // a password field refuses it before anything is typed.
                    let fresh = c.results_since(reported);
                    let result = |id: &str| fresh.iter().rev().find(|r| r.cmd_id == id);
                    let dry = st.target.as_ref().is_some_and(|t| t.mode == Mode::DryRun);
                    let shown = batch.cmds.iter().map(|w| {
                        let hide = masked(&w.line, w.secure_ok, result(&w.cmd_id), dry);
                        if hide { shown_line(&w.line, true) } else { secrets.scrub_line(&w.line) }
                    });
                    notify(Event::Planned(shown.collect()));
                    lines.extend(batch.cmds.into_iter().map(|w| (w.cmd_id, (w.line, w.secure_ok))));
                }
                BrainEvent::TaskUpdated(t) => {
                    let id = match &t.task_id {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    // The person's words may hold a password this session
                    // entered; the notes (the brain's stop among them) may
                    // also name a line that never ran.
                    let mut t = t;
                    t.title = secrets.scrub(&t.title);
                    let notes = task_notes(t.notes.as_ref()).map(|n| n.iter().map(|n| secrets.scrub_out(n, &lines)).collect());
                    notify(Event::Task(TaskUpdate {
                        session: c.session.clone().unwrap_or_default(),
                        task_id: id.clone(),
                        title: t.title.clone(),
                        state: t.state.clone(),
                        origin: t.origin.clone(),
                        notes,
                        mode: st.target.as_ref().map(|t| t.mode.as_str().to_string()).unwrap_or_default(),
                    }));
                    tasks.insert(id.clone(), TaskRow { id, title: t.title, state: t.state });
                    busy = tasks.values().any(|r| r.state == "active");
                    notify(Event::Tasks(newest_first(&tasks)));
                    if st.restore.is_some() {
                        restore_at = replay_over(&tasks).then(|| restore_at.unwrap_or(Instant::now() + REPLAY_SETTLE));
                    }
                }
                BrainEvent::Clock(k) => notify(Event::Clock {
                    session: c.session.clone().unwrap_or_default(),
                    cmd_id: k.cmd_id.clone(),
                    ms: clock_ms(&k),
                }),
                _ => {}
            },
            Ok(None) => {}
            Err(e) => {
                late |= c.stopped();
                report_steps(c, &mut lines, &mut reported, &mut failed, &mut secrets, &mut tasks, &target_mode(&st.target), notify);
                client = None;
                busy = false;
                if live.end() {
                    notify(Event::Live { on: false, error: None });
                }
                // The brain is gone, and its tasks with it: none is "Working".
                tasks.clear();
                notify(Event::Tasks(vec![]));
                notify(Event::Disconnected(format!("Lost the connection to the brain ({e}). Reconnecting…")));
                if st.restore.is_some() {
                    restore_at = Some(Instant::now()); // a lost replay: the user's mode again
                }
                continue;
            }
        }
        report_steps(c, &mut lines, &mut reported, &mut failed, &mut secrets, &mut tasks, &target_mode(&st.target), notify);
        while let Some(pcm) = c.voice.pop_front() {
            notify(Event::Voice(pcm));
        }
        while let Some((kind, data)) = c.events.pop_front() {
            match kind.as_str() {
                "live.state" => {
                    // On at the brain though nobody wants it any more (an
                    // earlier start's refusal turned it off here): off.
                    if data["on"] == true && !live.on() {
                        let _ = c.live_stop();
                    }
                    // A refusal with a code says what to do (`live::refused`).
                    let said = data["error"].as_str().map(|e| crate::live::refused(data["code"].as_str(), data["detail"].as_str(), e));
                    let (error, fix) = said.map_or((None, None), |(t, f)| (Some(t), f));
                    if let Some((on, error)) = live.state(data["on"].as_bool().unwrap_or(false), error) {
                        notify(Event::Live { on, error });
                        if let (false, Some(fix)) = (on, fix) {
                            notify(Event::Fix(fix));
                        }
                    }
                }
                "live.transcript" => notify(Event::Transcript {
                    role: data["role"].as_str().unwrap_or_default().to_string(),
                    text: data["text"].as_str().unwrap_or_default().to_string(),
                    last: data["final"].as_bool().unwrap_or(false),
                }),
                "live.activity" => notify(Event::Activity {
                    who: data["who"].as_str().unwrap_or_default().to_string(),
                    active: data["active"].as_bool().unwrap_or(false),
                    interrupted: data["interrupted"].as_bool().unwrap_or(false),
                }),
                skynet_client_core::protocol::ev::SAFETY_FINISHED if data["outcome"] == "block" => {
                    blocked = data["reason"].as_str().map(str::to_string);
                }
                _ => {}
            }
        }
        if c.results_mark() > ran {
            looks.command_ran(begun.elapsed()); // the brain waits to see what it did
        }
        if c.stopped() || escapes(Duration::ZERO) != st.escapes {
            continue; // told above, before anything else is begun
        }
        let now = begun.elapsed();
        // An extra look, after a command, waits for what the brain and the
        // person have already sent.
        if (busy || live.on()) && now >= looks.due() && !(looks.extra(now) && (told || more)) {
            let from = c.log_mark();
            // (Live sends its model frames at a pace of its own: it is told nothing.)
            let looked = c.capture_after(busy && !live.on() && looks.tells_rest(now));
            let for_file = |l: &&String| l.starts_with(ELEMENTS_NOT_READ) || l.starts_with(CAPTURE_NOTE);
            for line in c.log_since(from).iter().filter(for_file) {
                crate::applog::line(line);
            }
            match looked {
                Ok(_) => unseen = None,
                Err(e) if unseen.as_ref() == Some(&e) => {}
                Err(e) => {
                    notify(Event::Error(e.clone()));
                    unseen = Some(e);
                }
            }
            // Minimized while it works in the app: shown again, for the next frame.
            if c.target_hidden() && c.show_target() {
                crate::applog::line("the app was minimized during the task: shown again");
            }
            looks.looked(now, begun.elapsed(), c.last_look());
            if c.target_gone() {
                report_steps(c, &mut lines, &mut reported, &mut failed, &mut secrets, &mut tasks, &target_mode(&st.target), notify);
                park(&mut client, st, notify, &mut live);
                (busy, restore_at) = (false, None);
            }
        }
    }
}

/// What to say of a request that was not sent: nothing when the person's own
/// stop ended it (that is told as the stop, `Event::Stopped`).
fn unless_stopped(why: String) -> Option<String> {
    (why != STOPPED_BY_USER).then_some(why)
}

/// What is asked this soon after Esc twice was asked before it: on a busy PC the
/// UI's turn (or `pass_on`'s) comes late, and nobody asks for something that fast.
pub const JUST_SENT: Duration = Duration::from_millis(100);

/// The requests from `from`, in order, on a channel of the session's own; after
/// each one (and after the last, when the UI goes away) the session is woken.
/// With each goes the count of Esc twice when it was asked (`Queue`).
fn pass_on(
    from: Receiver<Cmd>,
    waker: Arc<Mutex<Option<Waker>>>,
    escapes: impl Fn(Duration) -> u64 + Send + 'static,
) -> Receiver<(u64, Cmd)> {
    let (tx, rx) = channel();
    let wake = move || {
        if let Some(w) = waker.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            w.wake();
        }
    };
    std::thread::spawn(move || {
        for cmd in from {
            let (at, cmd) = match cmd {
                Cmd::At(at, c) => (at, *c),
                c => (escapes(JUST_SENT), c),
            };
            let quit = matches!(cmd, Cmd::Quit);
            if tx.send((at, cmd)).is_err() {
                return; // the session ended
            }
            wake();
            if quit {
                return;
            }
        }
        drop(tx);
        wake();
    });
    rx
}

/// How long one pump may wait for the brain. `frame_in`: the time until the
/// next look at the screen (zero: due now), None while nothing runs.
fn pump_wait(more: bool, live: bool, frame_in: Option<Duration>) -> Duration {
    // Live streams the microphone: never sit on its chunks for long.
    let slice = if more { Duration::ZERO } else if live { Duration::from_millis(20) } else { Duration::from_millis(100) };
    frame_in.map_or(slice, |d| d.min(slice))
}

/// The popover's tasks: the last 20, newest first. The brain numbers them, so
/// task 10 is newer than task 9.
fn newest_first(tasks: &BTreeMap<String, TaskRow>) -> Vec<TaskRow> {
    let mut rows: Vec<TaskRow> = tasks.values().cloned().collect();
    rows.sort_by(|a, b| (b.id.parse::<u64>().ok(), &b.id).cmp(&(a.id.parse::<u64>().ok(), &a.id)));
    rows.truncate(20);
    rows
}

/// The session's mode as History keeps it ("" without a target).
fn target_mode(target: &Option<Target>) -> String {
    target.as_ref().map(|t| t.mode.as_str().to_string()).unwrap_or_default()
}

/// Background's app as the settings name it ("" without one).
fn app_name(target: &Option<Target>) -> &str {
    target.as_ref().and_then(|t| t.app.as_deref()).unwrap_or_default()
}

/// What a request without a session is told: why Background's app is
/// missing, else that the brain is not connected.
fn no_session(missing: &Option<(String, String)>, reconnecting: bool) -> String {
    match missing {
        Some((app, why)) => crate::explain::target_unavailable(app, why),
        None => offline_note(reconnecting),
    }
}

/// Background's app closed under the session (`Client::target_gone`): the
/// session ends (it captures nothing more) and waits, without retrying, for the
/// person to open the app again; the next Prepare binds the new instance.
/// The app of a replay's dry run is the user's own session's too.
fn park<T: Transport>(
    client: &mut Option<Client<T>>,
    st: &mut Standing,
    notify: &Notify,
    live: &mut crate::live::Link,
) {
    if live.end() {
        if let Some(c) = client.as_mut() {
            let _ = c.live_stop();
        }
        notify(Event::Live { on: false, error: None });
    }
    drop(client.take());
    if let Some(user) = st.restore.take() {
        st.target = Some(user);
    }
    let app = st.target.as_ref().and_then(|t| t.app.clone()).unwrap_or_default();
    let why = "it was closed".to_string();
    st.missing = Some((app.clone(), why.clone()));
    notify(Event::Tasks(vec![]));
    notify(Event::TargetMissing { app, why });
}

/// A new session gets the memory first, before any request.
fn send_memory<T: Transport>(client: &mut Option<Client<T>>, memory: &str, notify: &Notify) {
    if let Some(c) = client.as_mut()
        && !memory.is_empty()
        && let Err(e) = c.set_memory(memory)
    {
        notify(Event::Error(e));
    }
}

/// A new session on `t` in place of the old one, which ends first (and
/// Live with it); the popover's tasks clear and the memory goes out before
/// any request.
fn reopen<T: Transport>(
    t: &Target,
    client: &mut Option<Client<T>>,
    st: &mut Standing,
    notify: &Notify,
    pill: &Pill,
    connect: &mut impl FnMut(&Target) -> Result<Parts<T>, ConnectError>,
    live: &mut crate::live::Link,
) {
    if live.end() {
        notify(Event::Live { on: false, error: None }); // a new session starts without it
    }
    drop(client.take());
    notify(Event::Tasks(vec![]));
    *client = open(t, st, notify, pill, connect);
    send_memory(client, &st.memory, notify);
}

/// The batch's command lines by id, as the brain sent them, with its `secure_ok`.
type Lines = BTreeMap<String, (String, Option<bool>)>;

/// What this session learned of password entries: their texts (each at
/// least `MIN_SECRET_CHARS`), so whatever this app shows or keeps that holds
/// one (a task title in the person's own words, a note, a reply) is masked.
/// Also the texts of key lines that failed before they ran (`held`): the
/// brain's stop may name them, so its message and notes are masked too.
/// Only in memory, only the last few, and only for the session it learned
/// them in (`follow`); History and Memory are rewritten once (`Event::Secret`).
/// Also the texts typed with a yes to "could not check" (`unsure`): not
/// known to be passwords, so masked in what this session shows and keeps
/// from then on, but no other record is rewritten for them.
#[derive(Default)]
struct Secrets {
    session: Option<String>,
    texts: Vec<String>,
    unsure: Vec<String>,
    held: Vec<String>,
    /// The known passwords (`texts`), for the confirm pill (`Known`).
    known: Known,
}

/// The passwords a session learned (`Secrets::texts`), as its confirm pill,
/// which is asked from inside the client, sees them. Not the texts that only may
/// be one (`unsure`): the person must see what they approve.
type Known = Arc<Mutex<Vec<String>>>;

impl Secrets {
    const KEEP: usize = 16;

    /// A new session starts with nothing learned.
    fn follow(&mut self, session: Option<&str>) {
        if self.session.as_deref() != session {
            let known = std::mem::take(&mut self.known);
            *self = Secrets { session: session.map(str::to_string), known, ..Secrets::default() };
            self.publish();
        }
    }

    fn publish(&self) {
        *self.known.lock().unwrap_or_else(|e| e.into_inner()) = self.texts.clone();
    }

    /// Learn the text `line` types, when it is known to be a password entry
    /// (`secure_entry`; `reason`: what the brain asked about the line), and
    /// the part of it the client did not type yet (`observed.typed`). The
    /// texts that are new.
    fn learn(&mut self, line: &str, secure_ok: Option<bool>, result: Option<&CommandResult>, reason: Option<&str>) -> Vec<String> {
        let Some(text) = typed_text(line).filter(|_| secure_entry(secure_ok, result, reason)) else { return vec![] };
        let rest = typed_count(result).filter(|n| *n > 0).map(|n| text.chars().skip(n).collect::<String>());
        let mut new: Vec<String> = vec![];
        for t in std::iter::once(text).chain(rest) {
            if t.chars().count() >= MIN_SECRET_CHARS && !self.texts.contains(&t) && !new.contains(&t) {
                new.push(t);
            }
        }
        for t in &new {
            keep(&mut self.texts, t.clone());
        }
        self.publish();
        new
    }

    /// Learn the text `line` typed with a yes to "could not check"
    /// (`reason`), when the client reports it typed (ok, not a dry run): the
    /// field may have been a password field. Whether it is new.
    fn learn_unsure(&mut self, line: &str, secure_ok: Option<bool>, result: Option<&CommandResult>, reason: Option<&str>) -> bool {
        let typed = result.is_some_and(|r| r.ok && !planned_only(r));
        let asked = secure_ok == Some(true) && reason.is_some_and(|r| r.starts_with(CONFIRM_SECURE_UNCHECKED));
        let Some(t) = typed_text(line).filter(|_| typed && asked) else { return false };
        if t.chars().count() < MIN_SECRET_CHARS || self.texts.contains(&t) || self.unsure.contains(&t) {
            return false;
        }
        keep(&mut self.unsure, t);
        true
    }

    /// A key line that failed without running: its text is not known to be
    /// a password, but nothing may repeat it.
    fn hold(&mut self, line: &str) {
        if let Some(t) = typed_text(line).filter(|t| t.chars().count() >= MIN_SECRET_CHARS && !self.held.contains(t)) {
            keep(&mut self.held, t);
        }
    }

    /// A key line that ran into an ordinary field: its text is no longer held.
    fn release(&mut self, line: &str) {
        if let Some(t) = typed_text(line) {
            self.held.retain(|h| *h != t);
        }
    }

    /// `text` with what was learned masked (titles, replies, step lines).
    fn scrub(&self, text: &str) -> String {
        scrubbed(text, &self.learned())
    }

    /// A command line with what was learned masked, also when it spells it in
    /// a way of its own: then all it types is masked.
    fn scrub_line(&self, line: &str) -> String {
        let out = self.scrub(line);
        let left = typed_text(&out).is_some_and(|t| self.scrub(&t) != t);
        if left { shown_line(&out, true) } else { out }
    }

    /// `text` with only the texts known to be passwords masked.
    fn scrub_known(&self, text: &str) -> String {
        scrubbed(text, &self.texts)
    }

    /// Every text learned: known passwords, and those typed after "could not check".
    fn learned(&self) -> Vec<String> {
        self.texts.iter().chain(&self.unsure).cloned().collect()
    }

    /// `text` with what was learned, what was held and the text of every key
    /// line still waiting for its result (`pending`) masked: the brain's
    /// error and notes may name a line that never ran.
    /// A held or waiting text shorter than `SHORT_HELD` (not known to be a
    /// password) is masked only where the words name it, a word of its own
    /// or quoted (`protocol::replace_token`), so the brain's own words around
    /// it stay whole.
    fn scrub_out(&self, text: &str, pending: &Lines) -> String {
        let waiting = pending.values().filter(|(l, _)| line_enters_keys(l)).filter_map(|(l, _)| typed_text(l));
        let maybe: Vec<String> = self.held.iter().cloned().chain(waiting).collect();
        // (Without the Enter after it, which `spellings` leaves out too.)
        let (short, long): (Vec<String>, Vec<String>) =
            maybe.into_iter().partition(|t| t.trim_end_matches(TYPED_AFTER).chars().count() < SHORT_HELD);
        let all: Vec<String> = self.learned().into_iter().chain(long).collect();
        let mut out = scrubbed(text, &all);
        for t in short.iter().filter(|t| t.chars().count() >= MIN_SECRET_CHARS) {
            let mut all = spellings(t);
            all.sort_by_key(|s| std::cmp::Reverse(s.chars().count()));
            for spelled in all {
                out = replace_token(&out, &spelled, PASSWORD_MASK);
            }
        }
        out
    }
}

/// Held texts shorter than this are masked in the brain's words only where
/// the words name them (`Secrets::scrub_out`).
const SHORT_HELD: usize = 6;

/// `t` at the end of `list`, the oldest dropped past `Secrets::KEEP`.
fn keep(list: &mut Vec<String>, t: String) {
    list.push(t);
    if list.len() > Secrets::KEEP {
        list.remove(0);
    }
}

/// How many characters of its text the client typed before it stopped a
/// line (`observed.typed`).
fn typed_count(result: Option<&CommandResult>) -> Option<usize> {
    result?.observed.as_ref()?.get("typed")?.as_u64().map(|n| n as usize)
}

/// A text that learned something is a password: the History and Memory of
/// every session are rewritten without it (`Journal`). Its debug output
/// never shows it.
#[derive(Clone, PartialEq)]
pub struct SecretText(String);

impl SecretText {
    pub fn text(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretText({PASSWORD_MASK})")
    }
}

/// The client's results not reported yet, as History steps, each line and
/// error as `masked` allows. `failed`: the session and error of the step
/// that failed last, None once one worked. A password entry's text is
/// learned (`secrets`, and History told with `Event::Secret`), and the
/// session's task titles that hold it are told again, masked (`retitle`).
#[allow(clippy::too_many_arguments)]
fn report_steps<T: Transport>(
    c: &Client<T>,
    lines: &mut Lines,
    reported: &mut usize,
    failed: &mut Option<(String, String)>,
    secrets: &mut Secrets,
    tasks: &mut BTreeMap<String, TaskRow>,
    mode: &str,
    notify: &Notify,
) {
    let session = c.session.clone().unwrap_or_default();
    secrets.follow(c.session.as_deref());
    let dry = mode == Mode::DryRun.as_str();
    let (mut learned, mut unsure) = (false, false);
    for r in c.results_since(*reported) {
        // History keeps the line and its error as they may be shown.
        let (raw, secure_ok) = lines.remove(&r.cmd_id).unwrap_or_default();
        for text in secrets.learn(&raw, secure_ok, Some(r), c.confirm_reason(&r.cmd_id)) {
            learned = true;
            notify(Event::Secret(SecretText(text)));
        }
        // Typed with a yes to "could not check": this session's own records only, never `Event::Secret`.
        unsure |= secrets.learn_unsure(&raw, secure_ok, Some(r), c.confirm_reason(&r.cmd_id));
        let hide = masked(&raw, secure_ok, Some(r), dry);
        if hide && !r.ok {
            secrets.hold(&raw);
        } else if !hide && r.ok {
            // Typed into an ordinary field: no longer held back.
            secrets.release(&raw);
        }
        // The client's fixed words stay whole; anything else is scrubbed.
        let error = r.error.as_deref().map(|e| shown_error(e, hide)).map(|e| {
            if SAFE_BAD_COMMANDS.contains(&e.as_str()) { e } else { secrets.scrub_out(&e, lines) }
        });
        *failed = error.clone().filter(|_| !r.ok).map(|e| (session.clone(), e));
        let line = if hide { shown_line(&raw, true) } else { secrets.scrub_line(&raw) };
        let step = Step { cmd_id: r.cmd_id.clone(), line, ok: r.ok, error, ms: None };
        notify(Event::Step { session: session.clone(), step });
    }
    *reported = c.results_mark();
    if learned {
        retitle(tasks, |t: &str| secrets.scrub_known(t), |_| true, &session, mode, notify);
    }
    if unsure {
        // Only the task the line ran for (the active one): no other record is rewritten.
        retitle(tasks, |t: &str| secrets.scrub(t), |row| row.state == "active", &session, mode, notify);
    }
}

/// The session's tasks (those `which` takes) whose title holds a text
/// `scrub` masks, told again with it masked: History and history.json,
/// Memory, and the popover take the new title in place of the old one.
fn retitle(
    tasks: &mut BTreeMap<String, TaskRow>,
    scrub: impl Fn(&str) -> String,
    which: impl Fn(&TaskRow) -> bool,
    session: &str,
    mode: &str,
    notify: &Notify,
) {
    let mut changed = false;
    for row in tasks.values_mut().filter(|r| which(r)) {
        let title = scrub(&row.title);
        if title == row.title {
            continue;
        }
        row.title = title.clone();
        changed = true;
        notify(Event::Task(TaskUpdate {
            session: session.to_string(),
            task_id: row.id.clone(),
            title,
            state: row.state.clone(),
            origin: None,
            notes: None,
            mode: mode.to_string(),
        }));
    }
    if changed {
        notify(Event::Tasks(newest_first(tasks)));
    }
}

/// How the brain shows text typed into a password field
/// (`protocol::PASSWORD_MASK`): seven dots.
pub const PASSWORD_MASK: &str = skynet_client_core::protocol::PASSWORD_MASK;

/// Whether a command line is masked wherever this app shows or keeps it
/// (the popover, setup's Try it, History, history.json), from what is known
/// of it: `result`, once the client ran it, and whether the session is a
/// Dry-run (`dry`). A line the person confirmed for a password field
/// (`secure_ok`) always is. A line that sends keys or text to whatever has
/// the focus (`safety::line_enters_keys`: `type`, `type #N`, `press`,
/// `hold`, chords) may be going into a password field the planner did not
/// know of; the client tells before it types anything (it refuses with
/// `SECURE_FIELD_KEYS`), so such a line is shown as it came only once it
/// ran: until its result, and when it failed for any reason, it is masked.
/// A dry run checks no field, so its "ok" proves nothing: in a Dry-run
/// session, or with a result the client planned only (`observed.via` is
/// "dry-run"), such a line stays masked. Every other line, and a key line
/// that ran into an ordinary field, is kept as it came.
pub fn masked(line: &str, secure_ok: Option<bool>, result: Option<&CommandResult>, dry: bool) -> bool {
    secure_ok == Some(true) || (line_enters_keys(line) && (dry || !result.is_some_and(|r| r.ok && !planned_only(r))))
}

/// The client only planned this line (a dry run): nothing was posted.
fn planned_only(r: &CommandResult) -> bool {
    r.observed.as_ref().and_then(|o| o.get("via")).and_then(serde_json::Value::as_str) == Some("dry-run")
}

/// The text a line types, when it is a `type` line (`type "..."`, `type #N "..."`).
pub fn typed_text(line: &str) -> Option<String> {
    match skynet_client_core::lines::parse(line) {
        Ok(Line::Type { text }) | Ok(Line::TypeElement { text, .. }) => Some(text).filter(|t| !t.is_empty()),
        _ => None,
    }
}

/// This line's text is known to be a password: the client refused it for a
/// password field (`protocol::password_refusal`), or the person confirmed it
/// (`secure_ok`) when the brain asked "a password field" (`reason`). Not a
/// yes to "could not check", nor a line the client found going into an
/// ordinary field (`NOT_SECURE_FIELD`): masked in its own records only.
fn secure_entry(secure_ok: Option<bool>, result: Option<&CommandResult>, reason: Option<&str>) -> bool {
    let error = result.and_then(|r| r.error.as_deref());
    if error.is_some_and(|e| e.starts_with(NOT_SECURE_FIELD)) {
        return false;
    }
    error.is_some_and(password_refusal) || (secure_ok == Some(true) && reason.is_some_and(|r| r.starts_with(CONFIRM_SECURE_ENTRY)))
}

/// Enter and Tab, as a text to type ends with them.
const TYPED_AFTER: [char; 3] = ['\r', '\n', '\t'];

/// How `secret` may be written: as it is, and in a command line, which escapes
/// quotes and backslashes (`userfile::in_line`: `type "hun\"ter"`), line
/// breaks and tabs, and perhaps the other quote. Also without the Enter or Tab
/// typed after it. None under `MIN_SECRET_CHARS`.
pub(crate) fn spellings(secret: &str) -> Vec<String> {
    let mut out = vec![];
    for s in [secret, secret.trim_end_matches(TYPED_AFTER)] {
        if s.chars().count() < MIN_SECRET_CHARS {
            continue;
        }
        let double = crate::userfile::in_line(s);
        let single = s.replace('\\', "\\\\").replace('\'', "\\'");
        let both = double.replace('\'', "\\'");
        out.extend([double.clone(), s.to_string()]);
        out.extend([double, single, both].map(|t| t.replace('\n', "\\n").replace('\t', "\\t")));
    }
    out.sort();
    out.dedup();
    out
}

/// `text` as this app may show and keep it: each of `secrets` (a password
/// entry's text, at least `MIN_SECRET_CHARS` long) replaced by the mask,
/// the longest first, so one inside another never leaves part of it. Also as
/// a command line spells it (`spellings`).
pub fn scrubbed(text: &str, secrets: &[String]) -> String {
    let mut all: Vec<String> = secrets.iter().flat_map(|s| spellings(s)).collect();
    all.sort_by_key(|s| std::cmp::Reverse(s.chars().count()));
    all.iter().fold(text.to_string(), |t, s| t.replace(s.as_str(), PASSWORD_MASK))
}

/// A command line as this app may show or keep it: masked (`masked`) the
/// way the brain masks it, `type "•••••••"`, `type #N "•••••••"`, each
/// character key pressed or held `•`; a named key or a shortcut stays. Read
/// as the client reads it (`lines::parse`), so no key it would press stays
/// visible; a line it cannot read shows only its verb. The executor alone
/// gets the line itself. Otherwise the line as it came.
pub fn shown_line(line: &str, masked: bool) -> String {
    if !masked {
        return line.to_string();
    }
    const SHORTCUT_KEYS: &[&str] = &["ctrl", "control", "alt", "option", "cmd", "command", "win", "super", "meta"];
    const DOT: &str = "\u{2022}";
    // By the key itself: `comma` and `plus` are characters too.
    let text_key = |k: &str| skynet_client_core::lines::key_name(k).chars().count() == 1;
    match skynet_client_core::lines::parse(line) {
        Ok(Line::Type { .. }) => format!("type \"{PASSWORD_MASK}\""),
        // `type #N "..."`: the element's number stays.
        Ok(Line::TypeElement { n, .. }) => format!("type #{n} \"{PASSWORD_MASK}\""),
        // One character is text; a named key or a shortcut is not.
        Ok(Line::Press { keys }) => {
            let shortcut = keys.iter().any(|k| SHORTCUT_KEYS.contains(&k.as_str()));
            let shown: Vec<&str> = keys.iter().map(|k| if !shortcut && text_key(k) { DOT } else { k.as_str() }).collect();
            format!("press {}", shown.join("+"))
        }
        Ok(Line::Hold { key }) => format!("hold {}", if text_key(&key) { DOT } else { key.as_str() }),
        Ok(_) => line.to_string(),
        Err(_) => {
            // Not a line the client runs: its verb only.
            let raw = line.trim();
            let end = raw.find(|c: char| !(c.is_ascii_alphabetic() || c == '_')).unwrap_or(raw.len());
            match raw[..end].to_ascii_lowercase().as_str() {
                "type" | "write" => format!("type \"{PASSWORD_MASK}\""),
                "press" | "key" | "hotkey" | "keypress" => format!("press {DOT}"),
                "hold" => format!("hold {DOT}"),
                _ => PASSWORD_MASK.to_string(),
            }
        }
    }
}

/// A masked line's step error as this app may keep it: the client's fixed
/// words or its error code only (`protocol::safe_key_error`), never with
/// anything substituted into it.
pub fn shown_error(error: &str, masked: bool) -> String {
    if masked { safe_key_error(error) } else { error.to_string() }
}

/// A task's notes: a list, or one string from older brains.
fn task_notes(v: Option<&serde_json::Value>) -> Option<Vec<String>> {
    match v? {
        serde_json::Value::Array(a) => Some(a.iter().filter_map(|n| n.as_str().map(String::from)).collect()),
        serde_json::Value::String(s) if s.trim().is_empty() => Some(vec![]),
        serde_json::Value::String(s) => Some(vec![s.clone()]),
        _ => None,
    }
}

fn open<T: Transport>(
    t: &Target,
    st: &mut Standing,
    notify: &Notify,
    pill: &Pill,
    connect: &mut impl FnMut(&Target) -> Result<Parts<T>, ConnectError>,
) -> Option<Client<T>> {
    let parts = match connect(t) {
        Ok(p) => p,
        Err(ConnectError::Brain(e)) => {
            st.silent = 0;
            notify(Event::Disconnected(e));
            return None;
        }
        Err(ConnectError::Silent(e)) => {
            no_answer(t, st, notify, e);
            return None;
        }
        Err(ConnectError::Target(why)) => {
            let app = t.app.clone().unwrap_or_default();
            st.missing = Some((app.clone(), why.clone()));
            notify(Event::TargetMissing { app, why });
            return None;
        }
    };
    st.missing = None;
    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.platform = Some(if cfg!(windows) { "windows" } else { "linux" }.into());
    cfg.mode = t.mode;
    cfg.drive_consent = t.mode == Mode::Drive && t.drive_consent;
    cfg.confirm = ConfirmPolicy::Ask;
    // Every session goes to the brain this app started with its token
    // (`supervisor::owner_token`): it is the owner, so Drive may open.
    cfg.owner_token = Some(crate::supervisor::owner_token().to_string()).filter(|t| !t.is_empty());
    // Display 1 (the primary) until `start` applies the rule.
    cfg.display_rule = t.display.clone();
    if let (Some(name), Some(binding)) = (&t.app, parts.binding) {
        cfg.scope = CaptureScope::Private { display: 1, binding, name: name.clone() };
    }
    let mut c = Client::new(cfg, parts.transport, parts.backends);
    if let Some(m) = parts.monitor {
        c.set_user_monitor(m);
    }
    if let Some(o) = parts.overlay {
        c.set_overlay(o);
    }
    if let Some(cb) = parts.clipboard {
        c.set_clipboard(cb);
    }
    c.set_stop_flag(pill.stop_flag().clone());
    let (p, n, limit, app, known) = (pill.clone(), notify.clone(), t.countdown_s, t.app.clone(), st.known.clone());
    c.set_confirmer(Box::new(move |r, stopped| {
        // Plain words for what, where and why; the line only when nothing better exists.
        let secrets = known.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let said = crate::confirm_text::describe_without(&r.summary, r.reason.as_deref(), app.as_deref(), &secrets);
        p.ask_unless(&said, wait_s(r.countdown_s, limit), || n(Event::Confirm), stopped)
    }));
    match c.start(Duration::from_secs(5)) {
        Ok(created) => {
            st.silent = 0;
            notify(Event::Connected { brain: created.brain });
            Some(c)
        }
        Err(e) if e == NOT_CREATED => {
            no_answer(t, st, notify, e);
            None
        }
        Err(e) => {
            st.silent = 0; // it said something, or closed the connection
            notify(Event::Disconnected(e));
            None
        }
    }
}

/// The brain did not answer (`why`): once too often, and it is taken to hang.
fn no_answer(t: &Target, st: &mut Standing, notify: &Notify, why: String) {
    if st.silent_url != t.url {
        (st.silent, st.silent_url) = (0, t.url.clone());
    }
    st.silent += 1;
    if st.silent < SILENT_TRIES {
        notify(Event::Disconnected(why));
        return;
    }
    st.silent = 0;
    notify(Event::Disconnected("The brain stopped answering. SkyNet starts it again.".into()));
    notify(Event::BrainSilent(t.url.clone()));
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::mpsc::{Sender, channel};

    use skynet_client_core::backend::Input;
    use skynet_client_core::fakes;
    use skynet_client_core::plan::{Held, PlannedEvent};
    use skynet_client_core::protocol::{encode, ev};
    use skynet_client_core::safety::{UserEvent, UserEventKind};
    use skynet_client_core::transport::{MemTransport, Waker, mem_pair};
    use serde_json::{Value, json};

    use super::*;

    fn target() -> Target {
        Target {
            url: "mem".into(),
            mode: Mode::DryRun,
            app: None,
            countdown_s: 3.0,
            drive_consent: false,
            display: DisplayRule::Fixed,
        }
    }

    /// The scripted brain's side: read what the client sent, by type.
    fn recv(brain: &mut MemTransport, kind: &str) -> Value {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Ok(Some(skynet_client_core::transport::Incoming::Text(t))) = brain.recv(Duration::from_millis(50)) {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == kind {
                    return v;
                }
            }
        }
        panic!("no {kind}");
    }

    /// The next frame is taken when it is due, not when a whole pump slice
    /// that began before it is over.
    #[test]
    fn a_pump_never_waits_past_the_next_frame() {
        let ms = Duration::from_millis;
        let slice = ms(100);
        assert_eq!(pump_wait(false, false, None), slice, "nothing runs: no frame is due, no extra wake-ups");
        assert_eq!(pump_wait(false, false, Some(ms(250))), slice);
        assert_eq!(pump_wait(false, false, Some(ms(40))), ms(40));
        assert_eq!(pump_wait(false, false, Some(Duration::ZERO)), Duration::ZERO, "overdue: taken now");
        assert_eq!(pump_wait(false, true, Some(ms(250))), ms(20), "Live's own slice");
        assert_eq!(pump_wait(false, true, Some(ms(5))), ms(5));
        assert_eq!(pump_wait(true, true, Some(ms(250))), Duration::ZERO, "more requests may be queued");
        // One second of a task, on a clock that only the waits move: a frame every 250 ms.
        let (mut now, mut last, mut frames, mut pumps) = (ms(0), ms(0), vec![], 0);
        while now < ms(1000) {
            now += pump_wait(false, false, Some(skynet_client_core::looks::FRAME_EVERY.saturating_sub(now - last)));
            pumps += 1;
            if now - last >= skynet_client_core::looks::FRAME_EVERY {
                frames.push(now.as_millis());
                last = now;
            }
        }
        assert_eq!((frames, pumps), (vec![250, 500, 750, 1000], 12), "and it never spins");
    }

    /// A transport whose waits only a message or a waker ends (30 s otherwise).
    struct Patient(MemTransport);
    impl Transport for Patient {
        fn send_text(&mut self, text: String) -> Result<(), String> {
            self.0.send_text(text)
        }
        fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
            self.0.send_binary(bytes)
        }
        fn recv(&mut self, timeout: Duration) -> Result<Option<skynet_client_core::transport::Incoming>, String> {
            self.0.recv(if timeout.is_zero() { timeout } else { Duration::from_secs(30) })
        }
        fn waker(&self) -> Option<Waker> {
            self.0.waker()
        }
    }

    /// A request ends the session's wait for the brain: it does not sit out
    /// the pump. Several at once are each taken once, in order.
    #[test]
    fn a_request_is_taken_when_it_comes_not_after_the_pump() {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(Patient(transport));
        let (tx, rx) = channel();
        let session = std::thread::spawn(move || {
            run(rx, Arc::new(|_| {}), Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brain, "session.create");
        let ask = |t: &str| tx.send(Cmd::Ask(t.into())).unwrap();
        ask("one");
        assert_eq!(recv(&mut brain, "input.text.append")["data"]["text"], "one"); // within 5 s
        for t in ["two", "three", "four"] {
            ask(t);
        }
        for t in ["two", "three", "four"] {
            assert_eq!(recv(&mut brain, "input.text.append")["data"]["text"], t);
        }
        tx.send(Cmd::Stop).unwrap();
        recv(&mut brain, "computer.input.nack");
        drop(tx); // the UI went away: the session ends too
        session.join().unwrap();
    }

    #[test]
    fn ask_tasks_confirm_and_stop() {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let pill = Pill::default();
        let p2 = pill.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, p2, move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(target())).unwrap();
        let create = recv(&mut brain, "session.create");
        assert_eq!(create["data"]["mode"], "dry-run");
        assert_eq!(create["data"]["platform"], if cfg!(windows) { "windows" } else { "linux" });

        tx.send(Cmd::Ask("open the settings".into())).unwrap();
        let ask = recv(&mut brain, "input.text.append");
        assert_eq!(ask["data"]["text"], "open the settings");

        let task = json!({"task_id": 1, "state": "active", "title": "open the settings"});
        brain.send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task)).unwrap();
        // A batch: its lines are shown as planned (dry-run clicks nothing).
        let batch = json!({"cmds": [{"cmd_id": "c_1", "line": "click 10 20"}]});
        brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 3, &batch)).unwrap();
        recv(&mut brain, ev::COMMAND_RESULTS);
        // A confirmation: the pill shows it; Allow answers yes.
        let req = json!({"confirm_id": "k_1", "summary": "Send the email", "countdown_s": 30.0});
        brain.send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 1.0, 4, &req)).unwrap();
        let shown = loop {
            if let Some(s) = pill.shown() {
                break s;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!((shown.summary.as_str(), shown.total_s), ("Send the email", 3.0), "the shorter countdown");
        pill.answer(shown.id, true);
        let reply = recv(&mut brain, "confirm.reply");
        assert_eq!(reply["data"], json!({"confirm_id": "k_1", "approved": true}));

        tx.send(Cmd::Stop).unwrap();
        let nack = recv(&mut brain, "computer.input.nack");
        assert!(seen.lock().unwrap().contains(&Event::Stopped), "Stop hushes SkyNet's voice");
        assert_eq!(nack["data"]["scope"], "user-input");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen.contains(&Event::Connected { brain: "skynet/0.2".into() }));
        assert!(seen.contains(&Event::Confirm));
        assert!(seen.contains(&Event::Planned(vec!["click 10 20".into()])));
        assert!(seen.iter().any(|e| matches!(e, Event::Tasks(t) if t.len() == 1 && t[0].state == "active")));
    }

    #[test]
    fn the_confirm_pill_says_what_where_and_why() {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let pill = Pill::default();
        let p2 = pill.clone();
        let session = std::thread::spawn(move || {
            run(rx, Arc::new(|_| {}), p2, move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(Target { mode: Mode::Background, app: Some("Notepad".into()), ..target() })).unwrap();
        recv(&mut brain, "session.create");
        // The gate's verdict comes first, then the question.
        let verdict = json!({"cmd_id": "c_7", "outcome": "confirm", "reason": "deletes: control+backspace"});
        brain.send_text(encode(ev::SAFETY_FINISHED, Some("s_1"), 1.0, 2, &verdict)).unwrap();
        let req = json!({"confirm_id": "k_1", "cmd_id": "c_7", "summary": "click 380 300", "countdown_s": 60.0});
        brain.send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 1.0, 3, &req)).unwrap();
        let shown = loop {
            if let Some(s) = pill.shown() {
                break s;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(shown.summary, "Click in Notepad — this deletes text");
        pill.answer(shown.id, false);
        assert_eq!(recv(&mut brain, "confirm.reply")["data"]["approved"], json!(false));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// The brain stops a task whose step was refused with only "command
    /// failed or denied" (the Demo in Background ended every request that
    /// way): the popover says what was refused.
    #[test]
    fn a_stop_after_a_refused_step_says_what_was_refused() {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let pill = Pill::default();
        let p2 = pill.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, p2, move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(Target { mode: Mode::Background, app: Some("Notepad".into()), ..target() })).unwrap();
        recv(&mut brain, "session.create");
        let errors = |n: usize| -> Vec<String> {
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                let all: Vec<String> =
                    seen.lock().unwrap().iter().filter_map(|e| if let Event::Error(m) = e { Some(m.clone()) } else { None }).collect();
                if all.len() >= n || Instant::now() >= end {
                    return all;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let stopped = json!({"code": "stopped", "message": "Task stopped: command failed or denied"});

        // The gate asked about the typed line and the countdown ran out (a no).
        let req = json!({"confirm_id": "k_1", "cmd_id": "c_7", "summary": "type \"hello from SkyNet\"", "countdown_s": 60.0});
        brain.send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 1.0, 2, &req)).unwrap();
        let shown = loop {
            if let Some(s) = pill.shown() {
                break s;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        pill.answer(shown.id, false);
        assert_eq!(recv(&mut brain, "confirm.reply")["data"]["approved"], json!(false));
        brain.send_text(encode(ev::ERROR, Some("s_1"), 2.0, 3, &stopped)).unwrap();
        let said = errors(1).remove(0);
        assert!(
            said.starts_with("Stopped:") && said.contains("you said no") && said.contains("Type “hello from SkyNet” in Notepad"),
            "{said}"
        );

        // The gate refused a step: its reason, then the same generic stop.
        let verdict = json!({"cmd_id": "c_8", "outcome": "block", "reason": "enters a password"});
        brain.send_text(encode(ev::SAFETY_FINISHED, Some("s_1"), 3.0, 4, &verdict)).unwrap();
        brain.send_text(encode(ev::ERROR, Some("s_1"), 4.0, 5, &stopped)).unwrap();
        let said = errors(2).remove(1);
        assert!(said.starts_with("Stopped:") && said.contains("safety check") && said.contains("enters a password"), "{said}");

        // Nothing was refused (a failed step has its own error), or the
        // brain gave a reason of its own: its words as they are.
        brain.send_text(encode(ev::ERROR, Some("s_1"), 5.0, 6, &stopped)).unwrap();
        let own = json!({"code": "stopped", "message": "Task stopped: the file is read-only"});
        brain.send_text(encode(ev::ERROR, Some("s_1"), 6.0, 7, &own)).unwrap();
        let all = errors(4);
        assert_eq!(all[2], "Task stopped: command failed or denied", "told once, not again");
        assert_eq!(all[3], "Task stopped: the file is read-only");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// A session on one in-memory connection (the brain's side is `brain`),
    /// and what it told the popover.
    struct Harness {
        tx: std::sync::mpsc::Sender<Cmd>,
        brain: MemTransport,
        seen: Arc<Mutex<Vec<Event>>>,
        session: std::thread::JoinHandle<()>,
        seq: u64,
    }

    impl Harness {
        fn start(target: Target) -> Harness {
            let (transport, mut brain) = mem_pair();
            let mut transport = Some(transport);
            let (tx, rx) = channel();
            let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
            let s2 = seen.clone();
            let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
            let session = std::thread::spawn(move || {
                run(rx, notify, Pill::default(), move |_t| {
                    let t = transport.take().ok_or("one connection in this test")?;
                    Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
                })
            });
            let created = json!({"session": "s_1", "brain": "skynet/0.2"});
            brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
            tx.send(Cmd::Connect(target)).unwrap();
            recv(&mut brain, "session.create");
            Harness { tx, brain, seen, session, seq: 1 }
        }

        /// The brain sends `data` as `kind`.
        fn send(&mut self, kind: &str, data: Value) {
            self.seq += 1;
            self.brain.send_text(encode(kind, Some("s_1"), self.seq as f64, self.seq, &data)).unwrap();
        }

        /// What the popover was told, once `done` holds (five seconds at most).
        fn seen_until(&self, done: impl Fn(&[Event]) -> bool) -> Vec<Event> {
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                let all = self.seen.lock().unwrap().clone();
                if done(&all) || Instant::now() >= end {
                    return all;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// The `Event::Error`s told so far, once there are `n` of them.
        fn errors(&self, n: usize) -> Vec<String> {
            let errors = |all: &[Event]| -> Vec<String> {
                all.iter().filter_map(|e| if let Event::Error(m) = e { Some(m.clone()) } else { None }).collect()
            };
            errors(&self.seen_until(|all| errors(all).len() >= n))
        }

        fn quit(self) {
            self.tx.send(Cmd::Quit).unwrap();
            self.session.join().unwrap();
        }
    }

    const GENERIC_STOP: &str = "Task stopped: command failed or denied";

    /// The brain's `LabelUpdated.detail` ("Typing in Search") reaches the
    /// popover, in the brain's words, right after its label; a label without
    /// one (or with a blank one) says nothing more, and so takes it away.
    #[test]
    fn a_labels_detail_comes_after_the_label() {
        let mask = "\u{2022}".repeat(7);
        let masked = format!("Typing type \"{mask}\" in Sign in");
        let mut h = Harness::start(target());
        h.send(ev::LABEL_UPDATED, json!({"label": "Working", "detail": "Typing in Search"}));
        h.send(ev::LABEL_UPDATED, json!({"label": "Thinking"}));
        h.send(ev::LABEL_UPDATED, json!({"label": "Working", "detail": "  "}));
        h.send(ev::LABEL_UPDATED, json!({"label": "Listening", "detail": null}));
        h.send(ev::LABEL_UPDATED, json!({"label": "Working", "detail": masked}));
        h.send(ev::LABEL_UPDATED, json!({"label": "Listening"}));
        let told = |all: &[Event]| -> Vec<String> {
            all.iter()
                .filter_map(|e| match e {
                    Event::Label(l) => Some(format!("label {l}")),
                    Event::Detail(d) => Some(format!("detail {d}")),
                    _ => None,
                })
                .collect()
        };
        let all = h.seen_until(|all| told(all).len() >= 8);
        assert_eq!(
            told(&all),
            [
                "label Working",
                "detail Typing in Search",
                "label Thinking",
                "label Working",
                "label Listening",
                "label Working",
                &format!("detail {masked}"),
                "label Listening",
            ],
            "a masked password entry is passed on as the brain masked it"
        );
        h.quit();
    }

    /// The brain stops a task on a step that failed with only "command failed
    /// or denied": this app saw the step's own error, and says it. A step
    /// that worked since is not why it stopped.
    #[test]
    fn a_stop_on_a_step_that_failed_says_why() {
        let mut h = Harness::start(Target { mode: Mode::Background, app: Some("Notepad".into()), ..target() });
        h.send(ev::TASK_UPDATED, json!({"task_id": 1, "state": "active", "title": "do it"}));
        h.send(ev::COMMANDS, json!({"cmds": [{"cmd_id": "c_1", "line": "frobnicate 1 2"}]}));
        let results = recv(&mut h.brain, ev::COMMAND_RESULTS);
        assert_eq!(results["data"]["results"][0]["ok"], json!(false), "{results}");
        h.send(ev::ERROR, json!({"code": "stopped", "message": GENERIC_STOP}));
        assert_eq!(h.errors(1)[0], "Stopped: unknown verb frobnicate");

        // Another step failed, a later one worked, and then the brain stopped: not that one's error.
        h.send(ev::COMMANDS, json!({"cmds": [{"cmd_id": "c_2", "line": "frobnicate 3 4"}]}));
        recv(&mut h.brain, ev::COMMAND_RESULTS);
        h.send(ev::COMMANDS, json!({"cmds": [{"cmd_id": "c_3", "line": "wait 10"}]}));
        let results = recv(&mut h.brain, ev::COMMAND_RESULTS);
        assert_eq!(results["data"]["results"].as_array().unwrap().last().unwrap()["ok"], json!(true), "{results}");
        h.send(ev::ERROR, json!({"code": "stopped", "message": GENERIC_STOP}));
        assert_eq!(h.errors(2)[1], GENERIC_STOP, "its own words, nothing to add");

        // Only a stop is explained: another code keeps the brain's words.
        h.send(ev::COMMANDS, json!({"cmds": [{"cmd_id": "c_4", "line": "frobnicate 5 6"}]}));
        recv(&mut h.brain, ev::COMMAND_RESULTS);
        let words = format!("Task failed: the answer said {}", GENERIC_STOP.to_lowercase());
        h.send(ev::ERROR, json!({"code": "error", "message": words}));
        assert_eq!(h.errors(3)[2], words);
        h.quit();
    }

    /// Text typed into a password field is never shown. The brain masks it in
    /// what it says (`type "•••••••"`); the failed step's own error comes
    /// from the client, and can repeat the text. The stop shows the brain's
    /// words as they came.
    #[test]
    fn a_stop_on_a_password_entry_is_shown_as_the_brain_masked_it() {
        let mask = "\u{2022}".repeat(7);
        let mut h = Harness::start(Target { mode: Mode::Background, app: Some("Notepad".into()), ..target() });
        h.send(ev::TASK_UPDATED, json!({"task_id": 1, "state": "active", "title": "log in"}));
        // The client's error repeats the text it was given.
        h.send(ev::COMMANDS, json!({"cmds": [{"cmd_id": "c_1", "line": "click 1 2 hunter2-secret"}]}));
        let results = recv(&mut h.brain, ev::COMMAND_RESULTS);
        let error = results["data"]["results"][0]["error"].as_str().unwrap().to_string();
        assert!(error.contains("hunter2-secret"), "the client's error has the text: {error}");
        let masked = format!("{GENERIC_STOP}: type \"{mask}\": bad_command: unknown click option {mask}");
        h.send(ev::ERROR, json!({"code": "stopped", "message": masked}));
        let said = h.errors(1).remove(0);
        assert_eq!(said, masked);
        let all = h.seen_until(|_| true);
        for e in &all {
            let shown = match e {
                Event::Error(m) | Event::Label(m) | Event::Detail(m) | Event::Said(m) => m.as_str(),
                _ => continue,
            };
            assert!(!shown.contains("hunter2"), "{e:?}");
        }
        h.quit();
    }

    /// A recording input backend the test thread can read (the core's
    /// fakes are single-threaded). Posts nothing anywhere.
    #[derive(Clone, Default)]
    struct SharedInput {
        posted: Arc<Mutex<Vec<String>>>,
        held: Arc<Mutex<Held>>,
        /// The text of each Unicode event (`posted` says only its length).
        typed: Arc<Mutex<Vec<String>>>,
    }

    impl Input for SharedInput {
        fn name(&self) -> &'static str {
            "shared-fake"
        }
        fn post(&mut self, events: &[PlannedEvent], mode: Mode, _t: Option<TargetBinding>) -> Result<&'static str, String> {
            assert_eq!(mode, Mode::Drive, "only drive reaches the input backend in these tests");
            for e in events {
                if let PlannedEvent::Unicode { text } = e {
                    self.typed.lock().unwrap().push(text.clone());
                }
                self.posted.lock().unwrap().push(e.to_string());
                self.held.lock().unwrap().apply(e);
            }
            Ok("hid-events")
        }
        fn held(&self) -> Vec<String> {
            self.held.lock().unwrap().names()
        }
        fn release_all(&mut self) -> Result<Vec<String>, String> {
            let mut held = self.held.lock().unwrap();
            let names = held.names();
            self.posted.lock().unwrap().extend(held.let_go_events().iter().map(ToString::to_string));
            held.clear();
            Ok(names)
        }
    }

    /// A session thread on one in-memory connection with `input` and a
    /// user-input monitor fed from `user`.
    fn drive_run(
        target: Target,
        input: SharedInput,
        user: Arc<Mutex<Vec<UserEvent>>>,
    ) -> (std::sync::mpsc::Sender<Cmd>, MemTransport, std::thread::JoinHandle<()>) {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let notify: Notify = Arc::new(|_| {});
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                let (mut backends, _) = fakes::backends(None);
                backends.input = Box::new(input.clone());
                let user = user.clone();
                let monitor: UserMonitor = Box::new(move || std::mem::take(&mut *user.lock().unwrap()));
                Ok(Parts { transport: t, backends, monitor: Some(monitor), binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(target)).unwrap();
        (tx, brain, session)
    }

    fn drive_cmd(brain: &mut MemTransport, n: u64, id: &str, line: &str) -> Value {
        let cmds = json!({"cmds": [{"cmd_id": id, "line": line, "frame_seq": 1, "mode": "drive"}]});
        brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, n, &cmds)).unwrap();
        recv(brain, "computer.command.results")["data"]["results"][0].clone()
    }

    fn drive_target(consent: bool) -> Target {
        Target { mode: Mode::Drive, drive_consent: consent, ..target() }
    }

    #[test]
    fn the_session_follows_the_settings_and_drive_needs_consent() {
        let mut s = crate::Settings { mode: "drive".into(), ..crate::Settings::default() };
        let t = Target::for_settings(&s, "ws://x".into());
        assert_eq!((t.mode, t.drive_consent), (Mode::DryRun, false), "no consent: dry-run");
        s.allow_drive(true);
        let t = Target::for_settings(&s, "ws://x".into());
        assert_eq!((t.mode, t.drive_consent, t.app), (Mode::Drive, true, None));
        s.app = " Notepad ".into();
        assert_eq!(Target::for_settings(&s, "u".into()).app, None, "drive shares the full screen");
        s.mode = "background".into();
        let t = Target::for_settings(&s, "u".into());
        assert_eq!((t.mode, t.app.as_deref()), (Mode::Background, Some("Notepad")));
    }

    #[test]
    fn drive_with_consent_acts_and_the_user_takes_over() {
        let input = SharedInput::default();
        let user: Arc<Mutex<Vec<UserEvent>>> = Arc::default();
        let (tx, mut brain, session) = drive_run(drive_target(true), input.clone(), user.clone());
        let create = recv(&mut brain, "session.create");
        assert_eq!((create["data"]["mode"].clone(), create["data"]["drive_consent"].clone()), (json!("drive"), json!(true)));
        // The brain this app started knows it by its token: Drive opens
        // without SKYNET_DRIVE_ALLOWED (the brain's owner rule).
        assert_eq!(create["data"]["owner_token"], json!(crate::supervisor::owner_token()), "{create}");
        tx.send(Cmd::Ask("type in the editor".into())).unwrap();
        recv(&mut brain, "input.text.append"); // a frame went out first
        let r = drive_cmd(&mut brain, 2, "c1", "hold control");
        assert_eq!(r["ok"], json!(true), "{r}");
        assert_eq!(input.held.lock().unwrap().names(), ["control"]);

        // The person moves the mouse: the agent stops and lets go.
        let mv = |t| UserEvent { kind: UserEventKind::MouseMove, tag: 0, t };
        user.lock().unwrap().extend([mv(5.0), mv(5.05), mv(5.1)]);
        let nack = recv(&mut brain, "computer.input.nack");
        assert_eq!((nack["data"]["scope"].clone(), nack["data"]["released"].clone()), (json!("user-input"), json!(["control"])));
        assert!(input.held.lock().unwrap().is_empty());

        // The brain has read it. Quitting with a key down lets go of it too.
        let paused = json!({"label": "Paused"});
        brain.send_text(encode(ev::LABEL_UPDATED, Some("s_1"), 0.0, 9, &paused)).unwrap();
        assert_eq!(drive_cmd(&mut brain, 3, "c2", "hold shift")["ok"], json!(true));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert!(input.held.lock().unwrap().is_empty());
        assert_eq!(input.posted.lock().unwrap().last().map(String::as_str), Some("key_up shift"));
    }

    #[test]
    fn drive_without_consent_posts_nothing() {
        let input = SharedInput::default();
        let (tx, mut brain, session) = drive_run(drive_target(false), input.clone(), Arc::default());
        assert_eq!(recv(&mut brain, "session.create")["data"]["drive_consent"], json!(false));
        tx.send(Cmd::Ask("click OK".into())).unwrap();
        recv(&mut brain, "input.text.append");
        let r = drive_cmd(&mut brain, 2, "c1", "click 10 10");
        assert_eq!(r["error"], json!("bad_command: drive needs consent"));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert!(input.posted.lock().unwrap().is_empty());
    }

    #[test]
    fn push_to_talk_reaches_the_brain() {
        use skynet_client_core::media::{self, MediaKind};
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brain, "session.create");
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Said(1, vec![1, 0, 2, 0])).unwrap();
        tx.send(Cmd::AudioEnd(1)).unwrap();
        // The audio, a frame to plan on, then the end of the request.
        let (mut audio, mut order) = (vec![], vec![]);
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !order.contains(&"input.audio.end".to_string()) {
            match brain.recv(Duration::from_millis(50)) {
                Ok(Some(skynet_client_core::transport::Incoming::Binary(b))) => {
                    let (kind, _, _, pcm) = media::decode(&b).unwrap();
                    if kind == MediaKind::AudioIn {
                        audio.extend_from_slice(pcm);
                        order.push("audio".into());
                    } else {
                        order.push("frame".into());
                    }
                }
                Ok(Some(skynet_client_core::transport::Incoming::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    order.push(v["type"].as_str().unwrap_or_default().to_string());
                }
                _ => {}
            }
        }
        assert_eq!(audio, vec![1, 0, 2, 0]);
        let at = |k: &str| order.iter().position(|o| o == k);
        assert!(at("audio") < at("input.audio.end"), "{order:?}");
        assert_eq!(order.last().map(String::as_str), Some("input.audio.end"), "{order:?}");
        // The brain's voice comes back as sound to play.
        brain.send_binary(media::encode(MediaKind::VoiceOut, 1.0, 1, &[5, 0])).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !seen.lock().unwrap().contains(&Event::Voice(vec![5, 0])) {
            std::thread::sleep(Duration::from_millis(10));
        }
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert!(seen.lock().unwrap().contains(&Event::Voice(vec![5, 0])));
    }

    /// A session against a scripted brain, connected: its commands, what it
    /// told the app, the brain's side and the thread.
    #[allow(clippy::type_complexity)]
    fn connected() -> (std::sync::mpsc::Sender<Cmd>, Arc<Mutex<Vec<Event>>>, MemTransport, std::thread::JoinHandle<()>) {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brain, "session.create");
        (tx, seen, brain, session)
    }

    fn live_state(brain: &mut MemTransport, data: Value) {
        brain.send_text(encode("live.state", Some("s_1"), 1.0, 9, &data)).unwrap();
    }

    /// Wait until the app was told `e`.
    fn told(seen: &Arc<Mutex<Vec<Event>>>, e: &Event) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if seen.lock().unwrap().contains(e) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn lives(seen: &Arc<Mutex<Vec<Event>>>) -> Vec<Event> {
        seen.lock().unwrap().iter().filter(|e| matches!(e, Event::Live { .. })).cloned().collect()
    }

    /// The brain's refusal codes reach the popover as what to do, with the
    /// part of Settings that fixes it; an unknown one as the brain said it.
    #[test]
    fn live_refusals_say_what_to_do_and_where() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        let consent = json!({"on": false, "provider": "openai-realtime:gpt-realtime-2.1", "error": "Local speech blocks OpenAI Realtime until you allow it: Settings > Voice > Allow OpenAI Realtime with local push-to-talk.", "code": "live_needs_consent", "detail": "openai"});
        live_state(&mut brain, consent.clone());
        let (text, _) = crate::live::refused(Some("live_needs_consent"), Some("openai"), consent["error"].as_str().unwrap());
        assert!(told(&seen, &Event::Live { on: false, error: Some(text) }));
        assert!(told(&seen, &Event::Fix(crate::live::Fix::Voice)));
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        let key = json!({"on": false, "provider": "gemini-live:gemini-4-live", "error": "ProviderError: no Gemini API key", "code": "missing_key", "detail": "GEMINI_API_KEY"});
        live_state(&mut brain, key);
        let gemini = "Live needs a Gemini API key from Google AI Studio. Add it in Settings > Models, then turn Live on again.";
        assert!(told(&seen, &Event::Live { on: false, error: Some(gemini.into()) }));
        assert!(told(&seen, &Event::Fix(crate::live::Fix::Models)));
        // The Demo's refusal names a saved key.
        let demo = json!({"code": "dry_run_only", "message": "The Demo model only shows a plan. Pick a model in Settings to act.", "detail": "openai,gemini"});
        brain.send_text(encode(ev::ERROR, Some("s_1"), 1.0, 20, &demo)).unwrap();
        assert!(told(&seen, &Event::Error("You have an OpenAI key saved. Choose OpenAI in Settings > Models.".into())));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        let fixes = seen.iter().filter(|e| matches!(e, Event::Fix(_))).count();
        assert_eq!(fixes, 3, "one per refusal: {seen:?}");
        // Each Fix comes right after the message it belongs to.
        for (i, e) in seen.iter().enumerate().filter(|(_, e)| matches!(e, Event::Fix(_))) {
            assert!(matches!(seen[i - 1], Event::Live { on: false, error: Some(_) } | Event::Error(_)), "{e:?} after {:?}", seen[i - 1]);
        }
    }

    #[test]
    fn choosing_background_retires_dry_run_before_live() {
        let (tx, seen, mut dry, session) = connected();
        tx.send(Cmd::Prepare(Box::new(|| Ok(None)))).unwrap();
        tx.send(Cmd::Live { on: true, speak: true }).unwrap();
        assert!(told(&seen, &Event::Label("Choose app".into())));
        assert!(told(&seen, &Event::Live { on: false, error: Some(offline_note(false)) }));
        assert!(matches!(
            dry.recv(Duration::from_millis(500)),
            Ok(Some(skynet_client_core::transport::Incoming::Closed))
        ));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    #[test]
    fn background_live_uses_the_bound_window_even_when_queued_immediately() {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let session = std::thread::spawn(move || {
            run(rx, Arc::new(|_| {}), Pill::default(), move |t| {
                assert_eq!(t.mode, Mode::Background);
                let binding = Some(TargetBinding { pid: 42, start_time: 1 });
                Ok(Parts {
                    transport: transport.take().ok_or("unexpected reconnect")?,
                    backends: fakes::backends(binding).0,
                    monitor: None, binding, overlay: None, clipboard: None,
                })
            })
        });
        let s = crate::Settings { mode: "background".into(), app: "Notepad".into(), ..Default::default() };
        tx.send(Cmd::Prepare(Box::new(move || Ok(Some(Target::for_settings(&s, "mem".into())))))).unwrap();
        tx.send(Cmd::Live { on: true, speak: true }).unwrap();
        let create = recv(&mut brain, "session.create");
        assert_eq!(create["data"]["mode"], "background");
        assert_eq!(create["data"]["target_app"], "Notepad");
        assert_ne!(create["data"]["input_backend"], "dry-run");
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        recv(&mut brain, "live.start");
        tx.send(Cmd::Prepare(Box::new(|| Ok(None)))).unwrap();
        recv(&mut brain, "live.stop");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    #[test]
    fn live_starts_talks_and_stops() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Live { on: true, speak: true }).unwrap();
        let start = recv(&mut brain, "live.start");
        assert_eq!(start["data"], json!({"speak": true}), "the brain's own Live model (Settings)");
        live_state(&mut brain, json!({"on": true, "provider": "fake-live", "fps": 1, "audio_rate": 24000}));
        assert!(told(&seen, &Event::Live { on: true, error: None }));
        // Audio flows while Live is on, chunk after chunk without a wait.
        for i in 0..20u8 {
            tx.send(Cmd::Audio(vec![i, 0])).unwrap();
        }
        let t0 = Instant::now();
        let mut chunks = 0;
        while chunks < 20 && t0.elapsed() < Duration::from_secs(5) {
            if let Ok(Some(skynet_client_core::transport::Incoming::Binary(b))) = brain.recv(Duration::from_millis(50))
                && skynet_client_core::media::decode(&b).is_ok_and(|(k, ..)| k == skynet_client_core::media::MediaKind::AudioIn)
            {
                chunks += 1;
            }
        }
        assert_eq!(chunks, 20);
        assert!(t0.elapsed() < Duration::from_millis(1500), "no backlog: {:?}", t0.elapsed());
        // What was said, and SkyNet talked over.
        let heard = json!({"role": "user", "text": "open notepad", "final": true});
        brain.send_text(encode("live.transcript", Some("s_1"), 1.0, 10, &heard)).unwrap();
        let cut = json!({"who": "agent", "active": false, "interrupted": true});
        brain.send_text(encode("live.activity", Some("s_1"), 1.0, 11, &cut)).unwrap();
        assert!(told(&seen, &Event::Transcript { role: "user".into(), text: "open notepad".into(), last: true }));
        assert!(told(&seen, &Event::Activity { who: "agent".into(), active: false, interrupted: true }));
        // Off: the brain's echo shows nothing more.
        tx.send(Cmd::Live { on: false, speak: true }).unwrap();
        recv(&mut brain, "live.stop");
        live_state(&mut brain, json!({"on": false, "provider": "fake-live"}));
        tx.send(Cmd::Live { on: false, speak: true }).unwrap();
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert_eq!(lives(&seen), [Event::Live { on: true, error: None }]);
    }

    #[test]
    fn live_audio_after_a_refusal_is_dropped() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        live_state(&mut brain, json!({"on": false, "error": "live session closed"}));
        assert!(told(&seen, &Event::Live { on: false, error: Some("live session closed".into()) }));
        tx.send(Cmd::Audio(vec![9, 0])).unwrap(); // still on its way from the microphone
        tx.send(Cmd::Ask("hi".into())).unwrap();
        let mut got = vec![];
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !got.contains(&"input.text.append".to_string()) {
            match brain.recv(Duration::from_millis(50)) {
                Ok(Some(skynet_client_core::transport::Incoming::Binary(b))) => {
                    if let Ok((k, ..)) = skynet_client_core::media::decode(&b) {
                        got.push(format!("{k:?}"));
                    }
                }
                Ok(Some(skynet_client_core::transport::Incoming::Text(t))) => {
                    got.push(serde_json::from_str::<Value>(&t).unwrap()["type"].as_str().unwrap_or_default().to_string());
                }
                _ => {}
            }
        }
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert!(got.contains(&"input.text.append".to_string()), "{got:?}");
        assert!(!got.iter().any(|k| k == "AudioIn"), "it never becomes a push to talk: {got:?}");
    }

    /// Off and on again quickly while the first start is refused: the
    /// refusal turns Live off here, so the second start must not stay on.
    #[test]
    fn a_live_nobody_wants_any_more_is_stopped() {
        let (tx, seen, mut brain, session) = connected();
        for on in [true, false, true] {
            tx.send(Cmd::Live { on, speak: false }).unwrap();
        }
        for kind in ["live.start", "live.stop", "live.start"] {
            recv(&mut brain, kind);
        }
        live_state(&mut brain, json!({"on": false, "error": "refused"}));
        live_state(&mut brain, json!({"on": true, "provider": "fake-live"}));
        recv(&mut brain, "live.stop");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert_eq!(lives(&seen), [Event::Live { on: false, error: Some("refused".into()) }]);
    }

    #[test]
    fn a_refused_live_says_why_and_turns_off() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        assert_eq!(recv(&mut brain, "live.start")["data"], json!({"speak": false}));
        let why = "ProviderError: missing GEMINI_API_KEY";
        live_state(&mut brain, json!({"on": false, "provider": "gemini-live:gemini-4-live", "error": why}));
        assert!(told(&seen, &Event::Live { on: false, error: Some(why.into()) }));
        // It may be tried again.
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        tx.send(Cmd::Quit).unwrap();
        recv(&mut brain, "live.stop"); // quitting ends Live at the brain too
        session.join().unwrap();
    }

    #[test]
    fn stop_ends_live() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        live_state(&mut brain, json!({"on": true}));
        assert!(told(&seen, &Event::Live { on: true, error: None }));
        tx.send(Cmd::Stop).unwrap();
        recv(&mut brain, "live.stop");
        recv(&mut brain, "computer.input.nack");
        live_state(&mut brain, json!({"on": false}));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert!(seen.lock().unwrap().contains(&Event::Stopped), "the popover turns Live off");
        assert_eq!(lives(&seen).len(), 1, "the brain's echo of the stop shows nothing");
    }

    #[test]
    fn a_lost_brain_ends_live() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        drop(brain);
        assert!(told(&seen, &Event::Live { on: false, error: None }));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        let at = |f: &dyn Fn(&Event) -> bool| seen.iter().position(f);
        assert!(at(&|e| matches!(e, Event::Live { on: false, .. })) < at(&|e| matches!(e, Event::Disconnected(_))));
    }

    #[test]
    fn esc_twice_ends_live() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use skynet_client_core::safety::{UserEvent, UserEventKind};
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let esc = Arc::new(AtomicBool::new(false));
        let e2 = esc.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                let e3 = e2.clone();
                let monitor: UserMonitor = Box::new(move || {
                    let key = |t| UserEvent { kind: UserEventKind::KeyDown { escape: true }, tag: 0, t };
                    if e3.swap(false, Ordering::SeqCst) { vec![key(10.0), key(10.3)] } else { vec![] }
                });
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: Some(monitor), binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brain, "session.create");
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        esc.store(true, Ordering::SeqCst);
        assert_eq!(recv(&mut brain, "computer.input.nack")["data"]["scope"], "escape", "the brain ends Live too");
        assert!(told(&seen, &Event::Stopped));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert_eq!(lives(&seen), [Event::Live { on: false, error: None }]);
    }

    /// How many frames the client sends in 700 ms (one every `FRAME_EVERY`
    /// while it works, none while nothing runs).
    fn frames(brain: &mut MemTransport) -> usize {
        // What was sent before is not counted.
        while let Ok(Some(_)) = brain.recv(Duration::from_millis(1)) {}
        let end = Instant::now() + Duration::from_millis(700);
        let mut n = 0;
        while Instant::now() < end {
            if let Ok(Some(skynet_client_core::transport::Incoming::Text(t))) = brain.recv(Duration::from_millis(20)) {
                n += usize::from(serde_json::from_str::<Value>(&t).unwrap()["type"] == ev::FRAME_META);
            }
        }
        n
    }

    /// Stop, or a spoken "stop", while the brain still writes down what was
    /// said: no task ever says it is over, and the screen must not be sent on.
    #[test]
    fn no_screen_is_sent_after_a_stop_without_a_task() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::AudioEnd(1)).unwrap();
        recv(&mut brain, "input.audio.end");
        assert!(frames(&mut brain) >= 1, "the brain is listening: frames flow");
        tx.send(Cmd::Stop).unwrap();
        recv(&mut brain, "computer.input.nack");
        assert_eq!(frames(&mut brain), 0, "after Stop");

        tx.send(Cmd::Talk(2)).unwrap();
        tx.send(Cmd::AudioEnd(2)).unwrap();
        recv(&mut brain, "input.audio.end");
        assert!(frames(&mut brain) >= 1);
        brain.send_text(encode(ev::LABEL_UPDATED, Some("s_1"), 1.0, 90, &json!({"label": "Paused"}))).unwrap();
        assert!(told(&seen, &Event::Label("Paused".into())));
        assert_eq!(frames(&mut brain), 0, "after \"stop\" was said");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// A talk cut off by the lock screen: the brain forgets what it got of
    /// it, without ending a task that runs.
    #[test]
    fn a_talk_that_was_cut_off_is_forgotten() {
        let (tx, _seen, mut brain, session) = connected();
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Said(1, vec![0; 960])).unwrap();
        tx.send(Cmd::Unsaid(1)).unwrap();
        recv(&mut brain, "computer.input.nack");

        tx.send(Cmd::Ask("open the settings".into())).unwrap();
        recv(&mut brain, "input.text.append");
        tx.send(Cmd::Talk(2)).unwrap();
        tx.send(Cmd::Said(2, vec![0; 960])).unwrap();
        tx.send(Cmd::Unsaid(2)).unwrap();
        let stops = |brain: &mut MemTransport| {
            let end = Instant::now() + Duration::from_millis(400);
            let mut n = 0;
            while Instant::now() < end {
                if let Ok(Some(skynet_client_core::transport::Incoming::Text(t))) = brain.recv(Duration::from_millis(20)) {
                    n += usize::from(serde_json::from_str::<Value>(&t).unwrap()["type"] == "computer.input.nack");
                }
            }
            n
        };
        assert_eq!(stops(&mut brain), 0, "the task goes on");
        // The next talk never starts with the old words.
        tx.send(Cmd::Talk(3)).unwrap();
        tx.send(Cmd::Said(3, vec![0; 960])).unwrap();
        assert_eq!(stops(&mut brain), 1);
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// Esc twice while a task runs: the popover's list is empty, and the
    /// fresh session sends no screen for the old task.
    #[test]
    fn esc_twice_clears_the_tasks_and_sends_no_more_screens() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut transports, mut brains): (Vec<_>, Vec<_>) = (0..2).map(|_| mem_pair()).unzip();
        transports.reverse();
        for b in brains.iter_mut() {
            b.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &json!({"session": "s_1", "brain": "skynet/0.2"}))).unwrap();
        }
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let esc = Arc::new(AtomicBool::new(false));
        let e2 = esc.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transports.pop().ok_or("two connections in this test")?;
                let e3 = e2.clone();
                let monitor: UserMonitor = Box::new(move || {
                    let key = |t| UserEvent { kind: UserEventKind::KeyDown { escape: true }, tag: 0, t };
                    if e3.swap(false, Ordering::SeqCst) { vec![key(10.0), key(10.3)] } else { vec![] }
                });
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: Some(monitor), binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Ask("open the settings".into())).unwrap();
        recv(&mut brains[0], "input.text.append");
        let task = |state| json!({"task_id": 1, "state": state, "title": "open the settings"});
        brains[0].send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task("active"))).unwrap();
        let active = Event::Tasks(vec![TaskRow { id: "1".into(), title: "open the settings".into(), state: "active".into() }]);
        assert!(told(&seen, &active));
        esc.store(true, Ordering::SeqCst);
        recv(&mut brains[1], "session.create");
        let last = |seen: &Mutex<Vec<Event>>| {
            seen.lock().unwrap().iter().rev().find(|e| matches!(e, Event::Tasks(_))).cloned()
        };
        assert_eq!(last(&seen), Some(Event::Tasks(vec![])), "nothing is \"Working\"");
        // The new brain says something: the old task must not count as running.
        brains[1].send_text(encode(ev::ERROR, Some("s_1"), 1.0, 2, &json!({"code": "audio", "message": "No speech heard"}))).unwrap();
        assert!(told(&seen, &Event::Error("No speech heard".into())));
        assert_eq!(frames(&mut brains[1]), 0);
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    #[test]
    fn a_lost_brain_leaves_no_task_working() {
        let (tx, seen, mut brain, session) = connected();
        let task = json!({"task_id": 1, "state": "active", "title": "open the settings"});
        brain.send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task)).unwrap();
        let active = Event::Tasks(vec![TaskRow { id: "1".into(), title: "open the settings".into(), state: "active".into() }]);
        assert!(told(&seen, &active));
        drop(brain);
        assert!(until(|| seen.lock().unwrap().iter().any(|e| matches!(e, Event::Disconnected(_)))));
        let last = seen.lock().unwrap().iter().rev().find(|e| matches!(e, Event::Tasks(_))).cloned();
        assert_eq!(last, Some(Event::Tasks(vec![])));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// By then `pass_on` has taken what was sent, on a slow PC too.
    const PASSED_ON: Duration = Duration::from_millis(400);

    fn until(done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// The first start of the brain fails (it did not answer in time): it is
    /// tried again, as after a lost connection.
    #[test]
    fn a_brain_that_did_not_start_is_tried_again() {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &json!({"session": "s_1", "brain": "skynet/0.2"}))).unwrap();
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let starts = Mutex::new(0);
        tx.send(Cmd::Prepare(Box::new(move || {
            let mut n = starts.lock().unwrap();
            *n += 1;
            if *n < 3 { Err("the brain did not start within 20 s".into()) } else { Ok(Some(target())) }
        })))
        .unwrap();
        tx.send(Cmd::Ask("save it".into())).unwrap();
        recv(&mut brain, "session.create");
        assert!(told(&seen, &Event::Connected { brain: "skynet/0.2".into() }));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen.contains(&Event::Disconnected("the brain did not start within 20 s".into())));
        assert!(seen.contains(&Event::NotSent("save it".into())), "the words are not lost: {seen:?}");
        assert!(seen.contains(&Event::Error(offline_note(true))), "a request meanwhile hears it is on its way: {seen:?}");
    }

    /// A try that takes long to fail (a brain that never says it is up) is
    /// followed by the whole wait, like one that failed at once.
    #[test]
    fn the_wait_before_the_next_try_starts_when_the_last_one_failed() {
        let (tx, rx) = channel();
        let session = std::thread::spawn(move || {
            run::<MemTransport>(rx, Arc::new(|_| {}), Pill::default(), |_t| Err("unused".into()))
        });
        let slow = Duration::from_millis(1200); // longer than the wait after the second try
        let tries: Arc<Mutex<Vec<(Instant, Instant)>>> = Arc::default();
        let t2 = tries.clone();
        tx.send(Cmd::Prepare(Box::new(move || {
            let began = Instant::now();
            std::thread::sleep(slow);
            t2.lock().unwrap().push((began, Instant::now()));
            Err("the brain did not start".into())
        })))
        .unwrap();
        let end = Instant::now() + Duration::from_secs(15);
        while tries.lock().unwrap().len() < 3 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let tries = tries.lock().unwrap();
        let waited = tries[2].0 - tries[1].1;
        assert!(waited >= next_retry(RETRY_FIRST), "only {waited:?} after the second try");
    }

    /// An input backend whose every line takes a moment, so a batch runs long
    /// enough to be stopped in the middle. Posts nothing anywhere.
    struct SlowInput(Arc<Mutex<usize>>);

    impl Input for SlowInput {
        fn name(&self) -> &'static str {
            "slow-fake"
        }
        fn post(&mut self, _: &[PlannedEvent], _: Mode, _: Option<TargetBinding>) -> Result<&'static str, String> {
            *self.0.lock().unwrap() += 1;
            std::thread::sleep(Duration::from_millis(40));
            Ok("pid-events")
        }
    }

    /// The person turns confirmations on, or picks a safer mode, while a
    /// Background task works through a batch: the rest of the batch never
    /// runs, a question asked meanwhile is a no, and the session under the new
    /// settings is not a stopped one.
    #[test]
    fn a_safer_setting_ends_the_running_batch_and_not_the_new_session() {
        use crate::changes::{Changes, Step, Why};
        let was = crate::Settings {
            disclosure: crate::disclosure::VERSION,
            mode: "background".into(),
            app: "Notepad".into(),
            confirmations: false,
            ..Default::default()
        };
        for now in [
            crate::Settings { confirmations: true, ..was.clone() },
            crate::Settings { mode: "guide".into(), ..was.clone() },
            crate::Settings { mode: "dry-run".into(), ..was.clone() },
        ] {
            let what = format!("{} with confirmations {}", now.mode, now.confirmations);
            let (mut transports, mut brains): (Vec<_>, Vec<_>) = (0..2).map(|_| mem_pair()).unzip();
            transports.reverse();
            for (b, id) in brains.iter_mut().zip(["s_1", "s_2"]) {
                b.send_text(encode(ev::SESSION_CREATED, Some(id), 0.0, 1, &json!({"session": id, "brain": "b"}))).unwrap();
            }
            let posts: Arc<Mutex<Vec<Arc<Mutex<usize>>>>> = Arc::default();
            let (p2, pill) = (posts.clone(), Pill::default());
            let (tx, rx) = channel();
            let session_pill = pill.clone();
            let session = std::thread::spawn(move || {
                run(rx, Arc::new(|_| {}), session_pill, move |_t| {
                    let binding = Some(TargetBinding { pid: 42, start_time: 1 });
                    let mut backends = fakes::backends(binding).0;
                    let count: Arc<Mutex<usize>> = Arc::default();
                    p2.lock().unwrap().push(count.clone());
                    backends.input = Box::new(SlowInput(count));
                    let transport = transports.pop().ok_or("two connections in this test")?;
                    Ok(Parts { transport, backends, monitor: None, binding, overlay: None, clipboard: None })
                })
            });
            let prepare = |s: &crate::Settings| {
                let t = Target::for_settings(s, "mem".into());
                tx.send(Cmd::Prepare(Box::new(move || Ok(Some(t.clone()))))).unwrap();
            };
            // `frame_seq` 1: the frame that goes out with the request.
            let batch = |mode: &str, lines: usize| -> Value {
                let cmd = |i| json!({"cmd_id": format!("c_{i}"), "line": "click 150 150", "frame_seq": 1, "mode": mode});
                json!({"cmds": (0..lines).map(cmd).collect::<Vec<_>>()})
            };
            let start = Instant::now();
            let mut changes = Changes::default();
            assert_eq!(changes.change(&was, Why::Saved, false, start), Step::Now { stopped: None });
            changes.started(&was);
            prepare(&was);
            tx.send(Cmd::Ask("fill in the form".into())).unwrap();
            recv(&mut brains[0], "input.text.append");
            changes.asked(Instant::now());
            // The batch, and a question right behind it.
            brains[0].send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 2, &batch("background", 100))).unwrap();
            let ask = json!({"confirm_id": "k_1", "summary": "Send the form", "countdown_s": 30.0});
            brains[0].send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 1.0, 3, &ask)).unwrap();
            let first = loop {
                if let Some(p) = posts.lock().unwrap().first().filter(|p| *p.lock().unwrap() >= 2) {
                    break p.clone();
                }
                assert!(start.elapsed() < Duration::from_secs(10), "{what}: the batch never ran");
                std::thread::sleep(Duration::from_millis(5));
            };

            let step = changes.change(&now, Why::Saved, false, Instant::now());
            assert!(matches!(step, Step::Now { stopped: Some(_) }), "{what}: {step:?}");
            step.end_task(&pill);
            let (changed, before) = (Instant::now(), *first.lock().unwrap());
            prepare(&now);
            tx.send(Cmd::Ask("go on".into())).unwrap();
            // The new session is there at once, nothing was asked, and it works.
            recv(&mut brains[1], "input.text.append");
            assert!(changed.elapsed() < Duration::from_secs(2), "{what}: {:?}", changed.elapsed());
            assert!(pill.shown().is_none(), "{what}: the old session's question is a no");
            assert!(*first.lock().unwrap() <= before + 1, "{what}: only the line in progress ended");
            assert!(!pill.stop_flag().raised(), "{what}: the new session is not a stopped one");
            brains[1].send_text(encode(ev::COMMANDS, Some("s_2"), 1.0, 2, &batch(&now.mode, 3))).unwrap();
            let r = recv(&mut brains[1], ev::COMMAND_RESULTS)["data"]["results"].clone();
            let all: Vec<&Value> = r.as_array().unwrap().iter().collect();
            if now.mode == "guide" {
                assert!(all.iter().all(|r| r["ok"] == false), "Guide never acts: {r}");
            } else {
                assert!(all.len() == 3 && all.iter().all(|r| r["ok"] == true), "{what}: {r}");
            }
            let second = *posts.lock().unwrap()[1].lock().unwrap();
            assert_eq!(second, if now.mode == "background" { 3 } else { 0 }, "{what}");
            tx.send(Cmd::Quit).unwrap();
            session.join().unwrap();
        }
    }

    #[test]
    fn a_capture_that_keeps_failing_is_told_once() {
        use skynet_client_core::backend::{Capture, Frame};
        use skynet_client_core::privacy::{CapturePlan, WindowInfo};
        use skynet_client_core::protocol::DisplayInfo;
        use std::sync::atomic::{AtomicUsize, Ordering};
        /// The first frame works, then the graphics device is gone.
        struct Broken(fakes::FakeCapture, Arc<AtomicUsize>);
        impl Capture for Broken {
            fn displays(&self) -> Vec<DisplayInfo> {
                self.0.displays()
            }
            fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
                self.0.display_bounds(display)
            }
            fn windows(&self) -> Vec<WindowInfo> {
                self.0.windows()
            }
            fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
                match self.1.fetch_add(1, Ordering::SeqCst) {
                    0 => self.0.grab(display, plan),
                    _ => Err("capture: device".into()),
                }
            }
        }
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &json!({"session": "s_1", "brain": "skynet/0.2"}))).unwrap();
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let grabs = Arc::new(AtomicUsize::new(0));
        let g2 = grabs.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                let mut backends = fakes::backends(None).0;
                backends.capture = Box::new(Broken(fakes::FakeCapture::new(), g2.clone()));
                Ok(Parts { transport: t, backends, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(target())).unwrap();
        tx.send(Cmd::Ask("save it".into())).unwrap();
        assert!(until(|| grabs.load(Ordering::SeqCst) >= 4), "it keeps trying");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let errors = seen.lock().unwrap().iter().filter(|e| matches!(e, Event::Error(_))).count();
        assert_eq!(errors, 1, "{:?}", seen.lock().unwrap());
    }

    #[test]
    fn task_10_is_newer_than_task_9() {
        let row = |id: &str| (id.to_string(), TaskRow { id: id.into(), title: String::new(), state: "done".into() });
        let ids = |t: &BTreeMap<String, TaskRow>| newest_first(t).into_iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(ids(&["1", "2", "9", "10", "11"].map(row).into()), ["11", "10", "9", "2", "1"]);
        let many: BTreeMap<_, _> = (1..=30).map(|n| row(&n.to_string())).collect();
        assert_eq!(ids(&many), (11..=30).rev().map(|n| n.to_string()).collect::<Vec<_>>(), "the newest 20");
    }

    #[test]
    fn a_new_session_starts_without_live() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        tx.send(Cmd::Connect(target())).unwrap(); // new settings: a new brain
        assert!(told(&seen, &Event::Live { on: false, error: None }));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    #[test]
    fn live_without_a_brain_turns_back_off() {
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || run::<MemTransport>(rx, notify, Pill::default(), |_t| Err("no brain".into())));
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        tx.send(Cmd::Live { on: false, speak: false }).unwrap();
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(matches!(&seen[0], Event::Live { on: false, error: Some(m) } if m.contains("not connected")));
    }

    #[test]
    fn talking_without_a_brain_says_so() {
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || run::<MemTransport>(rx, notify, Pill::default(), |_t| Err("no brain".into())));
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Said(1, vec![0; 960])).unwrap();
        tx.send(Cmd::AudioEnd(1)).unwrap();
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "one note, not one per chunk: {seen:?}");
        assert!(matches!(&seen[0], Event::Error(m) if m.contains("not connected")));
    }

    #[test]
    fn memory_tasks_and_steps_for_history() {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        // Memory set before the session starts goes out right after session.create.
        tx.send(Cmd::Memory("Recent tasks (newest first): open notepad".into())).unwrap();
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brain, "session.create");
        assert_eq!(recv(&mut brain, "memory.set")["data"]["text"], "Recent tasks (newest first): open notepad");
        tx.send(Cmd::Memory(String::new())).unwrap();
        assert_eq!(recv(&mut brain, "memory.set")["data"], json!({"text": ""}), "cleared at once");

        let task = json!({"task_id": 1, "state": "active", "title": "save it", "origin": "user", "notes": "one note"});
        brain.send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task)).unwrap();
        let cmds = json!({"cmds": [{"cmd_id": "c_1", "line": "press ctrl+s"}]});
        brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 3, &cmds)).unwrap();
        let results = recv(&mut brain, "computer.command.results");
        let sent_ok = results["data"]["results"][0]["ok"].as_bool().unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while !seen.lock().unwrap().iter().any(|e| matches!(e, Event::Step { .. })) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        let t = seen.iter().find_map(|e| if let Event::Task(t) = e { Some(t.clone()) } else { None }).unwrap();
        assert_eq!(
            t,
            TaskUpdate {
                session: "s_1".into(),
                task_id: "1".into(),
                title: "save it".into(),
                state: "active".into(),
                origin: Some("user".into()),
                notes: Some(vec!["one note".into()]),
                mode: "dry-run".into(),
            }
        );
        let (s, step) = seen
            .iter()
            .find_map(|e| match e {
                Event::Step { session, step } => Some((session.clone(), step.clone())),
                _ => None,
            })
            .unwrap();
        assert_eq!(s, "s_1");
        assert_eq!((step.cmd_id.as_str(), step.line.as_str(), step.ok), ("c_1", "press ctrl+s", sent_ok));
    }

    #[test]
    fn replay_decisions() {
        let user = Target { mode: Mode::Background, app: Some("notepad".into()), ..target() };
        assert!(replay_start(true, Some(&user), true).unwrap_err().contains("working on a task"));
        assert!(replay_start(false, None, false).unwrap_err().contains("not connected"));
        let dry = replay_start(false, Some(&user), true).unwrap().unwrap();
        assert_eq!(dry, Target { mode: Mode::DryRun, ..user.clone() }, "the same app scope, in dry-run");
        assert_eq!(replay_start(false, Some(&target()), true), Ok(None), "already a dry run: this session");
        assert_eq!(replay_start(false, Some(&target()), false), Ok(Some(target())), "a dry run to reopen");

        let row =
            |id: &str, state: &str| (id.to_string(), TaskRow { id: id.into(), title: "t".into(), state: state.into() });
        assert!(!replay_over(&BTreeMap::new()), "not started yet");
        assert!(!replay_over(&BTreeMap::from([row("1", "active")])));
        assert!(!replay_over(&BTreeMap::from([row("1", "done"), row("2", "queued")])));
        assert!(replay_over(&BTreeMap::from([row("1", "done"), row("2", "stopped")])));

        let k = ClockReport {
            cmd_id: "c".into(),
            obs: Some(10.0),
            inf: Some(300.0),
            line: Some(20.0),
            fb: Some(5.5),
            ..Default::default()
        };
        assert_eq!(clock_ms(&k), 315.5, "the line clock is not added, as on the Mac");
    }

    #[test]
    fn replay_runs_in_dry_run_then_the_users_mode_comes_back() {
        // Three connections: the user's, the replay's dry run, the user's again.
        let (mut transports, mut brains): (Vec<_>, Vec<_>) = (0..3).map(|_| mem_pair()).unzip();
        transports.reverse();
        for (i, b) in brains.iter_mut().enumerate() {
            let created = json!({"session": format!("s_{}", i + 1), "brain": "skynet/0.2"});
            b.send_text(encode(ev::SESSION_CREATED, Some(&format!("s_{}", i + 1)), 0.0, 1, &created)).unwrap();
        }
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let opened: Arc<Mutex<Vec<Target>>> = Arc::default();
        let o2 = opened.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |t| {
                o2.lock().unwrap().push(t.clone());
                let t = transports.pop().ok_or("no more connections in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let user = Target { mode: Mode::Background, ..target() };
        tx.send(Cmd::Connect(user.clone())).unwrap();
        assert_eq!(recv(&mut brains[0], "session.create")["data"]["mode"], "background");

        // Refused while the user's own task runs.
        let task = json!({"task_id": 1, "state": "active", "title": "rename it", "origin": "user"});
        brains[0].send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task)).unwrap();
        let wait_for = |what: &dyn Fn(&Event) -> bool| {
            let end = Instant::now() + Duration::from_secs(5);
            while !seen.lock().unwrap().iter().any(what) {
                assert!(Instant::now() < end, "timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for(&|e| matches!(e, Event::Tasks(t) if t.iter().any(|r| r.state == "active")));
        tx.send(Cmd::Replay("open the report".into())).unwrap();
        wait_for(&|e| matches!(e, Event::Error(m) if m.contains("working on a task")));
        assert_eq!(opened.lock().unwrap().len(), 1, "no new session");

        let task = json!({"task_id": 1, "state": "done", "title": "rename it", "origin": "user"});
        brains[0].send_text(encode(ev::TASK_UPDATED, Some("s_1"), 2.0, 3, &task)).unwrap();
        wait_for(&|e| matches!(e, Event::Tasks(t) if t.len() == 1 && t[0].state == "done"));

        // The replay: a dry-run session, the request marked as a replay.
        tx.send(Cmd::Replay("open the report".into())).unwrap();
        assert_eq!(recv(&mut brains[1], "session.create")["data"]["mode"], "dry-run");
        let ask = recv(&mut brains[1], "input.text.append");
        assert_eq!(ask["data"], json!({"text": "open the report", "replay": true}));
        let task = json!({"task_id": 1, "state": "active", "title": "open the report", "origin": "model"});
        brains[1].send_text(encode(ev::TASK_UPDATED, Some("s_2"), 1.0, 2, &task)).unwrap();
        let clock = json!({"cmd_id": "c_1", "obs": 10.0, "inf": 200.0, "disp": 2.5});
        brains[1].send_text(encode(ev::CLOCK_REPORT, Some("s_2"), 1.0, 3, &clock)).unwrap();
        let task = json!({"task_id": 1, "state": "done", "title": "open the report", "origin": "model"});
        brains[1].send_text(encode(ev::TASK_UPDATED, Some("s_2"), 2.0, 4, &task)).unwrap();

        // Then the user's own mode again.
        assert_eq!(recv(&mut brains[2], "session.create")["data"]["mode"], "background");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let modes: Vec<Mode> = opened.lock().unwrap().iter().map(|t| t.mode).collect();
        assert_eq!(modes, [Mode::Background, Mode::DryRun, Mode::Background]);
        let seen = seen.lock().unwrap();
        let replayed = seen
            .iter()
            .find_map(|e| match e {
                Event::Task(t) if t.title == "open the report" => Some(t.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!((replayed.mode.as_str(), replayed.origin.as_deref()), ("dry-run", Some("model")));
        assert!(seen.contains(&Event::Clock { session: "s_2".into(), cmd_id: "c_1".into(), ms: 212.5 }));
    }

    #[test]
    fn asking_during_a_replay_goes_back_to_the_users_mode_first() {
        let (mut transports, mut brains): (Vec<_>, Vec<_>) = (0..3).map(|_| mem_pair()).unzip();
        transports.reverse();
        for (i, b) in brains.iter_mut().enumerate() {
            let created = json!({"session": format!("s_{}", i + 1), "brain": "skynet/0.2"});
            b.send_text(encode(ev::SESSION_CREATED, Some(&format!("s_{}", i + 1)), 0.0, 1, &created)).unwrap();
        }
        let (tx, rx) = channel();
        let session = std::thread::spawn(move || {
            run(rx, Arc::new(|_| {}), Pill::default(), move |_t| {
                let t = transports.pop().ok_or("no more connections in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(Target { mode: Mode::Guide, ..target() })).unwrap();
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Replay("open the report".into())).unwrap();
        recv(&mut brains[1], "input.text.append");
        tx.send(Cmd::Ask("save it".into())).unwrap();
        assert_eq!(recv(&mut brains[2], "session.create")["data"]["mode"], "guide");
        assert_eq!(recv(&mut brains[2], "input.text.append")["data"], json!({"text": "save it"}));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// Push to talk with nothing heard (or no speech model): the brain says
    /// so with an `error` and keeps the socket open; so does the app.
    #[test]
    fn a_push_to_talk_the_brain_refuses_keeps_the_session() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Talk(1)).unwrap();
        for i in 0..30u8 {
            tx.send(Cmd::Said(1, vec![i, 0, i, 0])).unwrap();
        }
        // While the audio streams: the label, and an event this app does not know.
        brain.send_text(encode(ev::LABEL_UPDATED, Some("s_1"), 1.0, 2, &json!({"label": "Listening"}))).unwrap();
        brain.send_text(encode("speech.model.progress", Some("s_1"), 1.0, 3, &json!({"percent": 5}))).unwrap();
        tx.send(Cmd::AudioEnd(1)).unwrap();
        recv(&mut brain, "input.audio.end");
        let missing = "The speech model parakeet:v3 is not downloaded. Download it in Settings > Voice.";
        brain.send_text(encode(ev::ERROR, Some("s_1"), 2.0, 4, &json!({"code": "audio", "message": missing}))).unwrap();
        assert!(told(&seen, &Event::Error(missing.into())));
        // Again, with nothing heard.
        tx.send(Cmd::Talk(2)).unwrap();
        tx.send(Cmd::Said(2, vec![0; 960])).unwrap();
        tx.send(Cmd::AudioEnd(2)).unwrap();
        recv(&mut brain, "input.audio.end");
        let nothing = json!({"code": "audio", "message": "No speech heard"});
        brain.send_text(encode(ev::ERROR, Some("s_1"), 3.0, 5, &nothing)).unwrap();
        assert!(told(&seen, &Event::Error("No speech heard".into())));
        // The same session still takes a request.
        tx.send(Cmd::Ask("open notepad".into())).unwrap();
        assert_eq!(recv(&mut brain, "input.text.append")["data"]["text"], "open notepad");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        assert!(!seen.iter().any(|e| matches!(e, Event::Disconnected(_))), "{seen:?}");
        assert_eq!(seen.iter().filter(|e| matches!(e, Event::Connected { .. })).count(), 1);
    }

    #[test]
    fn a_lost_connection_reconnects_on_its_own() {
        let (mut transports, mut brains): (Vec<_>, Vec<_>) = (0..2).map(|_| mem_pair()).unzip();
        transports.reverse();
        for (i, b) in brains.iter_mut().enumerate() {
            let created = json!({"session": format!("s_{}", i + 1), "brain": "skynet/0.2"});
            b.send_text(encode(ev::SESSION_CREATED, Some(&format!("s_{}", i + 1)), 0.0, 1, &created)).unwrap();
        }
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transports.pop().ok_or("no more connections in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Memory("Recent tasks: open notepad".into())).unwrap();
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brains[0], "session.create");
        // The socket goes away while the brain lives on.
        let first = brains.remove(0);
        drop(first);
        assert_eq!(recv(&mut brains[0], "session.create")["data"]["mode"], "dry-run", "a new session, same target");
        assert_eq!(recv(&mut brains[0], "memory.set")["data"]["text"], "Recent tasks: open notepad");
        tx.send(Cmd::Ask("save it".into())).unwrap();
        assert_eq!(recv(&mut brains[0], "input.text.append")["data"]["text"], "save it");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        let kinds: Vec<&str> = seen
            .iter()
            .filter_map(|e| match e {
                Event::Connected { .. } => Some("connected"),
                Event::Disconnected(_) => Some("lost"),
                _ => None,
            })
            .collect();
        assert_eq!(kinds, ["connected", "lost", "connected"]);
    }

    #[test]
    fn a_brain_that_is_not_up_yet_is_tried_again_with_a_growing_wait() {
        let (transport, mut brain) = mem_pair();
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        let mut transport = Some(transport);
        let tries: Arc<Mutex<Vec<Instant>>> = Arc::default();
        let t2 = tries.clone();
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let mut tries = t2.lock().unwrap();
                tries.push(Instant::now());
                if tries.len() < 3 {
                    return Err("cannot reach the brain: refused".to_string().into());
                }
                let t = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brain, "session.create");
        assert!(told(&seen, &Event::Connected { brain: "skynet/0.2".into() }));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let tries = tries.lock().unwrap();
        assert_eq!(tries.len(), 3);
        let (a, b) = (tries[1] - tries[0], tries[2] - tries[1]);
        assert!(a >= RETRY_FIRST && b >= next_retry(RETRY_FIRST), "{a:?} {b:?}");
        assert_eq!(next_retry(RETRY_FIRST), Duration::from_secs(1));
        assert_eq!(next_retry(Duration::from_secs(8)), RETRY_MAX);
        assert!(offline_note(true).contains("reconnecting") && !offline_note(false).contains("reconnecting"));
    }

    #[test]
    fn asking_without_a_brain_says_so() {
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || {
            run::<MemTransport>(rx, notify, Pill::default(), |_t| Err("no brain".into()))
        });
        tx.send(Cmd::Connect(target())).unwrap();
        tx.send(Cmd::Ask("hi".into())).unwrap();
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1], Event::Disconnected("no brain".into()));
        assert_eq!(seen[2], Event::NotSent("hi".into()), "the words go back to the field");
        assert!(matches!(&seen[3], Event::Error(m) if m.contains("not connected")));
    }

    fn notepad() -> Target {
        Target { mode: Mode::Background, app: Some("Notepad".into()), ..target() }
    }

    #[test]
    fn background_checks_its_app_before_sending() {
        let (a, b) = (TargetBinding { pid: 42, start_time: 1 }, TargetBinding { pid: 43, start_time: 2 });
        let running = vec!["notepad".to_string(), "Notepad".to_string()];
        let found = |t: TargetBinding| move |_: &str| Ok::<_, String>(t);
        let bound_to = |t: TargetBinding| Binding { bound: Some(("Notepad".into(), t)), preparing: None };
        let (live, dead) = (|_: TargetBinding| true, |_: TargetBinding| false);
        assert_eq!(check_target("Notepad", || running.clone(), &bound_to(a), live, found(a)), TargetCheck::Bound);
        // Another instance is on top (the person works in it) while the
        // bound one still runs, minimized say: the session stays with its own.
        assert_eq!(check_target("Notepad", || running.clone(), &bound_to(a), live, found(b)), TargetCheck::Bound);
        // The bound one was closed and the app opened again: bind again first.
        assert_eq!(check_target("Notepad", || running.clone(), &bound_to(a), dead, found(b)), TargetCheck::Rebind);
        // Not bound yet (it was closed when the session started): bind now.
        assert_eq!(check_target("Notepad", || running.clone(), &Binding::default(), live, found(a)), TargetCheck::Rebind);
        // Bound to another app: this one binds now.
        let paint = Binding { bound: Some(("Paint".into(), a)), preparing: None };
        assert_eq!(check_target("Notepad", || running.clone(), &paint, live, found(a)), TargetCheck::Rebind);
        // Not running: the "open it" guidance, and nothing is bound.
        let closed = check_target("Notepad", Vec::new, &bound_to(a), dead, |_| Err("no open window".into()));
        assert!(matches!(&closed, TargetCheck::Missing(m) if m.starts_with("Notepad isn't open")), "{closed:?}");
        // Running without a window to bind (another desktop): the binder says why.
        let hidden = check_target("Notepad", || running.clone(), &bound_to(a), dead, |_| Err("on another virtual desktop".into()));
        assert!(matches!(&hidden, TargetCheck::Missing(m) if m.contains("another virtual desktop")), "{hidden:?}");
        let none = check_target("", || panic!("no app"), &Binding::default(), |_| panic!("no app"), |_| panic!("no app"));
        assert_eq!(none, TargetCheck::Bound, "mode_problem says it");
    }

    /// An idle session asks nothing of the app, so the popover finds out that
    /// the bound instance is gone from the binding and the process's start time.
    #[test]
    fn a_closed_instance_is_known_from_the_binding() {
        let a = TargetBinding { pid: 42, start_time: 1 };
        let rec = Binding { bound: Some(("Notepad".into(), a)), preparing: None };
        assert_eq!(rec.closed(" notepad ", |_| false), Some(a), "bound, and not running any more");
        assert_eq!(rec.closed("Notepad", |t| t == a), None, "still running");
        assert_eq!(rec.closed("Paint", |_| false), None, "bound to another app");
        assert_eq!(Binding::default().closed("Notepad", |_| false), None, "nothing bound: unknown, not gone");
    }

    #[test]
    fn a_prepare_in_progress_is_not_bound_again() {
        let (a, b) = (TargetBinding { pid: 42, start_time: 1 }, TargetBinding { pid: 43, start_time: 2 });
        let running = vec!["notepad".to_string()];
        let dead = |_: TargetBinding| false;
        let mut rec = Binding::default();
        // Reopened: the first request prepares again ...
        rec.prepare(Some("Notepad"));
        // ... and one sent while that connect runs queues behind it.
        assert_eq!(check_target("Notepad", || running.clone(), &rec, dead, |_| Ok(b)), TargetCheck::Bound);
        // Not for another app.
        assert_eq!(check_target("Paint", || running.clone(), &rec, dead, |_| Ok(b)), TargetCheck::Rebind);
        // The connect bound it: the record holds it and nothing is pending.
        let r = rec.choose("Notepad", dead, |_| Ok(b));
        rec.record("Notepad", &r);
        rec.settled("Notepad");
        assert_eq!(rec, Binding { bound: Some(("Notepad".into(), b)), preparing: None });
        assert_eq!(check_target("Notepad", || running.clone(), &rec, |t| t == b, |_| Ok(b)), TargetCheck::Bound);
        // A Prepare that failed (no brain) does not leave requests queued forever.
        rec.prepare(Some("Notepad"));
        rec.settled("Notepad");
        assert_eq!(check_target("Notepad", || running.clone(), &rec, dead, |_| Ok(a)), TargetCheck::Rebind);
        // A session that could not bind it forgets the dead instance.
        rec.record("Notepad", &Err("no open window".into()));
        assert_eq!(rec.bound, None);
        // Another mode's Prepare clears what Background was waiting for.
        rec.prepare(Some("Notepad"));
        rec.prepare(None);
        assert_eq!(rec.preparing, None);
    }

    #[test]
    fn reconnects_and_replays_keep_the_bound_instance() {
        let (a, b) = (TargetBinding { pid: 42, start_time: 1 }, TargetBinding { pid: 43, start_time: 2 });
        let mut rec = Binding::default();
        let r = rec.choose("Notepad", |_| true, |_| Ok(a));
        rec.record("Notepad", &r);
        assert_eq!(r, Ok(a));
        // The list of what runs takes 30 to 90 ms on the UI's thread: a bound
        // or an open app never costs it.
        let never = || panic!("the running apps were listed for nothing");
        // A replay's dry run (or a reconnect) while `b` is on top: still `a`,
        // and the record is the same afterwards.
        let alive_a = |t: TargetBinding| t == a;
        let r = rec.choose("Notepad", alive_a, |_| Ok(b));
        assert_eq!(r, Ok(a));
        rec.record("Notepad", &r);
        assert_eq!(rec.bound, Some(("Notepad".into(), a)));
        assert_eq!(check_target("Notepad", never, &rec, alive_a, |_| Ok(b)), TargetCheck::Bound, "no Prepare after the replay");
        assert_eq!(check_target("Notepad", never, &rec, |_| false, |_| Ok(b)), TargetCheck::Rebind);
        // `a` was closed: the instance there now.
        assert_eq!(rec.choose("Notepad", |_| false, |_| Ok(b)), Ok(b));
        // Another app: never the old binding.
        assert_eq!(rec.choose("Paint", |_| true, |_| Ok(b)), Ok(b));
        // The person picked the app again: what `find_target` finds.
        rec.forget();
        assert_eq!(rec.choose("Notepad", |_| true, |_| Ok(b)), Ok(b));
    }

    #[test]
    fn a_closed_background_app_is_not_a_lost_brain() {
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let tries = Arc::new(Mutex::new(0));
        let t2 = tries.clone();
        let session = std::thread::spawn(move || {
            run::<MemTransport>(rx, notify, Pill::default(), move |_t| {
                *t2.lock().unwrap() += 1;
                Err(ConnectError::Target("no open window of an app named \"Notepad\"; start it first".into()))
            })
        });
        let t = notepad();
        tx.send(Cmd::Prepare(Box::new(move || Ok(Some(t.clone()))))).unwrap();
        let missing = Event::TargetMissing {
            app: "Notepad".into(),
            why: "no open window of an app named \"Notepad\"; start it first".into(),
        };
        assert!(told(&seen, &missing));
        tx.send(Cmd::Ask("save it".into())).unwrap();
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        // Well past the first retries: none against the brain for a closed app.
        std::thread::sleep(RETRY_FIRST * 3);
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert_eq!(*tries.lock().unwrap(), 1, "no reconnect loop");
        let seen = seen.lock().unwrap();
        assert!(!seen.iter().any(|e| matches!(e, Event::Disconnected(_))), "not Offline: {seen:?}");
        let asked = seen.iter().find_map(|e| if let Event::Error(m) = e { Some(m.clone()) } else { None }).unwrap();
        assert!(asked.starts_with("Notepad isn't available") && !asked.contains("brain"), "{asked}");
        assert!(seen.contains(&Event::Live { on: false, error: Some(asked) }));
    }

    #[test]
    fn a_reconnect_starts_a_dead_brain_again() {
        let (mut transports, mut brains): (Vec<_>, Vec<_>) = (0..2).map(|_| mem_pair()).unzip();
        transports.reverse();
        for (i, b) in brains.iter_mut().enumerate() {
            let created = json!({"session": format!("s_{}", i + 1), "brain": "skynet/0.2"});
            b.send_text(encode(ev::SESSION_CREATED, Some(&format!("s_{}", i + 1)), 0.0, 1, &created)).unwrap();
        }
        let (tx, rx) = channel();
        let urls: Arc<Mutex<Vec<String>>> = Arc::default();
        let u2 = urls.clone();
        let session = std::thread::spawn(move || {
            run(rx, Arc::new(|_| {}), Pill::default(), move |t| {
                u2.lock().unwrap().push(t.url.clone());
                let t = transports.pop().ok_or("no more connections in this test")?;
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        // `Supervisor::ensure` stands in: each call, a brain on a new port.
        let ensured = Arc::new(Mutex::new(0));
        let e2 = ensured.clone();
        tx.send(Cmd::Prepare(Box::new(move || {
            let mut n = e2.lock().unwrap();
            *n += 1;
            Ok(Some(Target { url: format!("ws://127.0.0.1:{}/v1/session", 9000 + *n), ..target() }))
        })))
        .unwrap();
        recv(&mut brains[0], "session.create");
        drop(brains.remove(0)); // the brain process died
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert_eq!(*urls.lock().unwrap(), ["ws://127.0.0.1:9001/v1/session", "ws://127.0.0.1:9002/v1/session"]);
        assert_eq!(*ensured.lock().unwrap(), 2, "the reconnect asked for the brain again");
    }

    #[test]
    fn an_app_closed_under_the_session_waits_and_binds_its_new_instance() {
        let (mut transports, mut brains): (Vec<_>, Vec<_>) = (0..2).map(|_| mem_pair()).unzip();
        transports.reverse();
        for (i, b) in brains.iter_mut().enumerate() {
            let created = json!({"session": format!("s_{}", i + 1), "brain": "skynet/0.2"});
            b.send_text(encode(ev::SESSION_CREATED, Some(&format!("s_{}", i + 1)), 0.0, 1, &created)).unwrap();
        }
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let bound: Arc<Mutex<Vec<TargetBinding>>> = Arc::default();
        let b2 = bound.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let mut bound = b2.lock().unwrap();
                let binding = TargetBinding { pid: 40 + bound.len() as u32, start_time: 1 };
                let (mut backends, handles) = fakes::backends(Some(binding));
                if bound.is_empty() {
                    // The first instance exits under the session, and its
                    // windows go with it.
                    handles.alive.borrow_mut().clear();
                    backends.capture = Box::new(fakes::FakeCapture { owner: Some(binding), ..Default::default() });
                }
                bound.push(binding);
                let transport = transports.pop().ok_or("no more connections in this test")?;
                Ok(Parts { transport, backends, monitor: None, binding: Some(binding), overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Prepare(Box::new(|| Ok(Some(notepad()))))).unwrap();
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Ask("save it".into())).unwrap();
        assert!(told(&seen, &Event::TargetMissing { app: "Notepad".into(), why: "it was closed".into() }));
        // The popover's header follows at once: Open Notepad, no Refresh needed.
        let status = seen.lock().unwrap().iter().filter_map(crate::popover::status_after).next_back();
        assert_eq!(status.as_deref(), Some("Open Notepad"));
        // Nothing went out blind on the dead binding, and nothing reconnects.
        let mut sent = vec![];
        while let Ok(Some(skynet_client_core::transport::Incoming::Text(t))) = brains[0].recv(Duration::from_millis(100)) {
            sent.push(serde_json::from_str::<Value>(&t).unwrap()["type"].as_str().unwrap_or_default().to_string());
        }
        assert!(!sent.iter().any(|k| k == "input.text.append"), "{sent:?}");
        std::thread::sleep(RETRY_FIRST * 2);
        assert_eq!(bound.lock().unwrap().len(), 1, "no retries against a closed app");
        // Opened again: the app prepares again and the queued request follows.
        tx.send(Cmd::Prepare(Box::new(|| Ok(Some(notepad()))))).unwrap();
        tx.send(Cmd::Ask("save it".into())).unwrap();
        recv(&mut brains[1], "session.create");
        assert_eq!(recv(&mut brains[1], "input.text.append")["data"]["text"], "save it");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let bound = bound.lock().unwrap();
        assert_eq!(bound.iter().map(|b| b.pid).collect::<Vec<_>>(), [40, 41], "the new instance");
        assert!(!seen.lock().unwrap().iter().any(|e| matches!(e, Event::Disconnected(_))));
    }

    #[test]
    fn a_hidden_app_that_still_runs_is_not_closed() {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let binding = TargetBinding { pid: 40, start_time: 1 };
                let (mut backends, _) = fakes::backends(Some(binding));
                // Minimized or on another desktop: no window, the same process.
                backends.capture = Box::new(fakes::FakeCapture { owner: Some(binding), ..Default::default() });
                let transport = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport, backends, monitor: None, binding: Some(binding), overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Prepare(Box::new(|| Ok(Some(notepad()))))).unwrap();
        recv(&mut brain, "session.create");
        tx.send(Cmd::Ask("save it".into())).unwrap();
        assert_eq!(recv(&mut brain, "input.text.append")["data"]["text"], "save it");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        assert!(!seen.lock().unwrap().iter().any(|e| matches!(e, Event::TargetMissing { .. })));
    }

    /// An app whose elements cannot be read (it runs as administrator, say):
    /// what the person asks goes out all the same, and is no error.
    #[test]
    fn a_request_goes_out_when_the_elements_cannot_be_read() {
        use skynet_client_core::backend::{Accessibility, AxAction};
        use skynet_client_core::privacy::AxNode;
        use skynet_client_core::protocol::AxElement;
        struct Unreadable;
        impl Accessibility for Unreadable {
            fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
                Err("uia: access denied".into())
            }
            fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
                unreachable!()
            }
        }
        for (ask, sent) in [
            (Cmd::Ask("save it".into()), "input.text.append"),
            (Cmd::AudioEnd(1), ev::INPUT_AUDIO_END),
            (Cmd::Live { on: true, speak: false }, "live.start"),
        ] {
            let (transport, mut brain) = mem_pair();
            let mut transport = Some(transport);
            let (tx, rx) = channel();
            let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
            let s2 = seen.clone();
            let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
            let session = std::thread::spawn(move || {
                run(rx, notify, Pill::default(), move |_t| {
                    let binding = TargetBinding { pid: 40, start_time: 1 };
                    let (mut backends, _) = fakes::backends(Some(binding));
                    backends.ax = Box::new(Unreadable);
                    let transport = transport.take().ok_or("one connection in this test")?;
                    Ok(Parts { transport, backends, monitor: None, binding: Some(binding), overlay: None, clipboard: None })
                })
            });
            let created = json!({"session": "s_1", "brain": "skynet/0.2"});
            brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
            tx.send(Cmd::Prepare(Box::new(|| Ok(Some(notepad()))))).unwrap();
            recv(&mut brain, "session.create");
            tx.send(Cmd::Talk(1)).unwrap(); // (only the end of a talk needs it)
            tx.send(ask).unwrap();
            until_sent(&mut brain, sent);
            // The pictures go on during the task.
            recv(&mut brain, ev::FRAME_META);
            tx.send(Cmd::Quit).unwrap();
            session.join().unwrap();
            let seen = seen.lock().unwrap();
            assert!(!seen.iter().any(|e| matches!(e, Event::Error(_) | Event::Live { error: Some(_), .. })), "{sent}");
        }
    }

    /// Background's app hangs, so the read of its elements for a request
    /// takes 8 s: Stop ends that at once, and the request never goes out.
    #[test]
    fn a_stop_while_the_app_hangs_ends_the_request_at_once() {
        use skynet_client_core::backend::{Accessibility, AxAction};
        use skynet_client_core::privacy::AxNode;
        use skynet_client_core::protocol::AxElement;
        use skynet_client_core::safety::StopFlag;
        struct Hung(StopFlag, Arc<AtomicBool>);
        impl Accessibility for Hung {
            fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
                self.1.store(true, Ordering::SeqCst);
                let end = Instant::now() + Duration::from_secs(8);
                while Instant::now() < end {
                    if self.0.raised() {
                        return Err(STOPPED_BY_USER.into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err("uia: the app did not answer in time".into())
            }
            fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
                unreachable!()
            }
            fn watch_stop(&mut self, stop: StopFlag) {
                self.0 = stop;
            }
        }
        for ask in [Cmd::Ask("save it".into()), Cmd::AudioEnd(1), Cmd::Live { on: true, speak: false }] {
            let (transport, mut brain) = mem_pair();
            let mut transport = Some(transport);
            let (tx, rx) = channel();
            let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
            let s2 = seen.clone();
            let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
            let pill = Pill::default();
            let (p2, reading) = (pill.clone(), Arc::new(AtomicBool::new(false)));
            let r2 = reading.clone();
            let session = std::thread::spawn(move || {
                run(rx, notify, p2, move |_t| {
                    let binding = TargetBinding { pid: 40, start_time: 1 };
                    let (mut backends, _) = fakes::backends(Some(binding));
                    backends.ax = Box::new(Hung(StopFlag::default(), r2.clone()));
                    let transport = transport.take().ok_or("one connection in this test")?;
                    Ok(Parts { transport, backends, monitor: None, binding: Some(binding), overlay: None, clipboard: None })
                })
            });
            let created = json!({"session": "s_1", "brain": "skynet/0.2"});
            brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
            tx.send(Cmd::Prepare(Box::new(|| Ok(Some(notepad()))))).unwrap();
            recv(&mut brain, "session.create");
            tx.send(Cmd::Talk(1)).unwrap(); // (only the end of a talk needs it)
            tx.send(ask).unwrap();
            assert!(until(|| reading.load(Ordering::SeqCst)), "the app's elements are read");
            // As the Stop button does (`main::on_stop`).
            pill.dismiss();
            pill.stop_flag().raise();
            tx.send(Cmd::Stop).unwrap();
            let begun = Instant::now();
            let before = until_sent(&mut brain, ev::INPUT_NACK);
            assert!(begun.elapsed() < Duration::from_secs(4), "the brain heard of it after {:?}", begun.elapsed());
            for request in ["input.text.append", ev::INPUT_AUDIO_END, "live.start"] {
                assert!(!before.iter().any(|k| k == request), "{request} went out after the stop: {before:?}");
            }
            tx.send(Cmd::Quit).unwrap();
            session.join().unwrap();
            let seen = seen.lock().unwrap();
            assert!(seen.iter().any(|e| matches!(e, Event::Stopped)));
            assert!(!seen.iter().any(|e| matches!(e, Event::Error(_) | Event::Live { error: Some(_), .. })), "a stop is no error");
        }
    }

    /// Background's app, whose window can be minimized while the session runs.
    struct Minimizable {
        inner: fakes::FakeCapture,
        minimized: Arc<AtomicBool>,
        /// Windows shows it again when asked (not one on another desktop).
        shows: bool,
        shown: Arc<AtomicUsize>,
    }

    impl skynet_client_core::backend::Capture for Minimizable {
        fn displays(&self) -> Vec<skynet_client_core::protocol::DisplayInfo> {
            self.inner.displays()
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            self.inner.display_bounds(display)
        }
        fn windows(&self) -> Vec<skynet_client_core::privacy::WindowInfo> {
            if self.minimized.load(Ordering::SeqCst) { vec![] } else { self.inner.windows() }
        }
        fn show_again(&mut self, target: TargetBinding) -> bool {
            assert_eq!(target.pid, 40, "only Background's own app");
            let shown = self.shows && self.minimized.swap(false, Ordering::SeqCst);
            self.shown.fetch_add(shown as usize, Ordering::SeqCst);
            shown
        }
        fn page_covered(&self, _target: TargetBinding) -> bool {
            self.shown.load(Ordering::SeqCst) > 0
        }
        fn grab(
            &mut self,
            display: u32,
            plan: &skynet_client_core::privacy::CapturePlan,
        ) -> Result<skynet_client_core::backend::Frame, String> {
            self.inner.grab(display, plan)
        }
    }

    type Minimized = (Sender<Cmd>, Arc<Mutex<Vec<Event>>>, MemTransport, std::thread::JoinHandle<()>, Arc<AtomicBool>, Arc<AtomicUsize>);

    /// A Background session with Notepad, minimized from the start.
    fn minimized_notepad(shows: bool) -> Minimized {
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let (minimized, shown) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
        let (m2, n2) = (minimized.clone(), shown.clone());
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let binding = TargetBinding { pid: 40, start_time: 1 };
                let (mut backends, handles) = fakes::backends(Some(binding));
                let window = skynet_client_core::privacy::WindowInfo {
                    owner: binding,
                    rect: [100.0, 100.0, 800.0, 500.0],
                    on_screen: true,
                };
                backends.capture = Box::new(Minimizable {
                    inner: fakes::FakeCapture {
                        owner: Some(binding),
                        windows: vec![window],
                        grabs: handles.grabs.clone(),
                        ..Default::default()
                    },
                    minimized: m2.clone(),
                    shows,
                    shown: n2.clone(),
                });
                let transport = transport.take().ok_or("one connection in this test")?;
                Ok(Parts { transport, backends, monitor: None, binding: Some(binding), overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Prepare(Box::new(|| Ok(Some(notepad()))))).unwrap();
        recv(&mut brain, "session.create");
        (tx, seen, brain, session, minimized, shown)
    }

    /// "Task failed: no screen picture arrived", with the app open: it was
    /// minimized after SkyNet had connected, and nothing showed it again.
    #[test]
    fn a_minimized_app_is_shown_again_for_the_request_and_during_the_task() {
        // Typed, said and Live: the picture is there before the words.
        for (ask, sent) in [
            (Cmd::Ask("save it".into()), "input.text.append"),
            (Cmd::AudioEnd(1), ev::INPUT_AUDIO_END),
            (Cmd::Live { on: true, speak: false }, "live.start"),
        ] {
            let (tx, _seen, mut brain, session, minimized, shown) = minimized_notepad(true);
            std::thread::sleep(skynet_client_core::looks::FRAME_EVERY * 2);
            assert_eq!(shown.load(Ordering::SeqCst), 0, "left alone while nothing is asked");
            tx.send(Cmd::Talk(1)).unwrap(); // (only the end of a talk needs it)
            tx.send(ask).unwrap();
            let before = until_sent(&mut brain, sent);
            assert!(before.iter().any(|k| k == ev::FRAME_META), "{sent}: no picture first, only {before:?}");
            assert_eq!(shown.load(Ordering::SeqCst), 1);
            // Minimized again while it works: the pictures go on.
            minimized.store(true, Ordering::SeqCst);
            assert!(until(|| shown.load(Ordering::SeqCst) == 2), "{sent}: not shown again during the task");
            recv(&mut brain, ev::FRAME_META);
            tx.send(Cmd::Quit).unwrap();
            session.join().unwrap();
        }
    }

    #[test]
    fn a_covered_browser_is_told_at_the_start_and_when_the_task_gets_nowhere() {
        let (tx, seen, mut brain, session, _, _) = minimized_notepad(true);
        // (`Minimizable` stands in: covered once it was shown again, behind the others.)
        tx.send(Cmd::Ask("save it".into())).unwrap();
        recv(&mut brain, "input.text.append");
        let note = crate::explain::page_covered("Notepad");
        assert!(told(&seen, &Event::Error(note.clone())));
        let e = json!({"code": "max_turns", "message": "Stopped after 6 turns without finishing"});
        brain.send_text(encode(ev::ERROR, Some("s_1"), 1.0, 2, &e)).unwrap();
        let both = |e: &Event| matches!(e, Event::Error(m) if m.contains("6 turns") && m.ends_with(&note));
        assert!(until(|| seen.lock().unwrap().iter().any(both)), "{:?}", seen.lock().unwrap());
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// The kinds of message the client sent before the first `kind`.
    fn until_sent(brain: &mut MemTransport, kind: &str) -> Vec<String> {
        let (end, mut before) = (Instant::now() + Duration::from_secs(5), vec![]);
        while Instant::now() < end {
            if let Ok(Some(skynet_client_core::transport::Incoming::Text(t))) = brain.recv(Duration::from_millis(50)) {
                let v: Value = serde_json::from_str(&t).unwrap();
                match v["type"].as_str().unwrap_or_default() {
                    k if k == kind => return before,
                    k => before.push(k.to_string()),
                }
            }
        }
        panic!("no {kind}, only {before:?}");
    }

    #[test]
    fn an_app_that_cannot_be_shown_is_named_when_no_picture_came() {
        let (tx, seen, mut brain, session, _, _) = minimized_notepad(false);
        tx.send(Cmd::Ask("save it".into())).unwrap();
        // Asked all the same: "open Notepad" needs no picture.
        recv(&mut brain, "input.text.append");
        let e = json!({"code": "error", "message": "Task failed: no screen picture arrived: no app is connected, or the app could not capture the screen. Open SkyNet and try again."});
        brain.send_text(encode(ev::ERROR, Some("s_1"), 1.0, 2, &e)).unwrap();
        assert!(told(&seen, &Event::Error(crate::explain::target_hidden("Notepad"))));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    #[test]
    fn a_confirmed_password_entry_is_masked_as_the_brain_masks_it() {
        let m = PASSWORD_MASK;
        assert_eq!(shown_line("type \"hunter2\"", true), format!("type \"{m}\""));
        assert_eq!(shown_line("  type \"a \\\"quoted\\\" one\"", true), format!("type \"{m}\""));
        assert_eq!(shown_line("type: \"hunter2\"", true), format!("type \"{m}\""));
        assert_eq!(shown_line("write \"hunter2\"", true), format!("type \"{m}\""));
        assert_eq!(shown_line("type #12 \"hunter2\"", true), format!("type #12 \"{m}\""));
        assert_eq!(shown_line("press h", true), "press \u{2022}");
        assert_eq!(shown_line("key h", true), "press \u{2022}");
        assert_eq!(shown_line("press shift+h", true), "press shift+\u{2022}");
        assert_eq!(shown_line("hold 7", true), "hold \u{2022}");
        for name in ["comma", "period", "minus", "slash", "plus", "Quote"] {
            assert_eq!(shown_line(&format!("press {name}"), true), "press \u{2022}", "{name}");
            assert_eq!(shown_line(&format!("hold {name}"), true), "hold \u{2022}", "{name}");
        }
        assert_eq!(shown_line("press return", true), "press return", "a named key is not text");
        assert_eq!(shown_line("press ctrl+v", true), "press ctrl+v", "a shortcut is not text");
        assert_eq!(shown_line("click 10 20", true), "click 10 20");
        assert_eq!(shown_line("type \"hello\"", false), "type \"hello\"");
        // As the client reads the line (`lines::parse`), not split on '+':
        // every character key it would press is masked.
        assert_eq!(shown_line("press a,", true), "press \u{2022}");
        assert_eq!(shown_line("press a b", true), "press \u{2022}");
        assert_eq!(shown_line("hold 7 now", true), "hold \u{2022}");
        assert_eq!(shown_line("press shift++", true), "press shift+\u{2022}");
        assert_eq!(shown_line("press ctrl++", true), "press ctrl++", "a shortcut is not text");
        assert_eq!(shown_line("type #12 'it''s'", true), format!("type #12 \"{m}\""));
        // A masked line the client cannot read: nothing of it.
        for odd in ["press +", "type \"unterminated", "press"] {
            let shown = shown_line(odd, true);
            assert!(!shown.contains('+') && !shown.contains("unterminated"), "{odd}: {shown}");
        }
        // A masked line's error: the client's fixed words or its code only,
        // never substituted into (`protocol::safe_key_error`).
        use skynet_client_core::protocol::{KEY_NEEDS_MODIFIER, SECURE_FIELD_KEYS};
        for e in [SECURE_FIELD_KEYS, KEY_NEEDS_MODIFIER, "off_target_app: the click is outside the app", "input: SendInput failed"] {
            assert_eq!(shown_error(e, true), e, "kept as it is");
        }
        assert_eq!(shown_error("key '!' needs a modifier; use type \"!\"", true), "failed");
        assert_eq!(shown_error("bad_command: cannot type hunter2", true), "bad_command");
        assert_eq!(shown_error("input: could not type hunter2", false), "input: could not type hunter2");
    }

    fn result(id: &str, error: Option<&str>) -> CommandResult {
        CommandResult { cmd_id: id.into(), ok: error.is_none(), at: 1.0, error: error.map(String::from), observed: None }
    }

    /// Which lines are masked: a line that types is shown only once it ran,
    /// since only then is it known not to have gone into a password field.
    #[test]
    fn a_line_that_types_is_masked_until_it_ran() {
        let refused = result("c1", Some(skynet_client_core::safety::SECURE_FIELD_KEYS));
        let typed = result("c1", None);
        let stopped = result("c1", Some("bad_command: stopped by the user"));
        let dry_ok = CommandResult { observed: Some(json!({"via": "dry-run", "planned": []})), ..typed.clone() };
        for line in ["type \"hunter2\"", "type #3 \"hunter2\"", "press h", "hold 7", "press ctrl+v"] {
            assert!(masked(line, None, None, false), "{line}: not run yet");
            assert!(masked(line, None, Some(&refused), false), "{line}: refused for a password field");
            assert!(masked(line, None, Some(&stopped), false), "{line}: it never ran, its field is unknown");
            assert!(masked(line, Some(true), Some(&typed), false), "{line}: confirmed for a password field");
            assert!(!masked(line, None, Some(&typed), false), "{line}: typed into an ordinary field");
            assert!(!masked(line, Some(false), Some(&typed), false), "{line}: typed into an ordinary field");
            // A dry run checks no field: its ok says nothing about where it would go.
            assert!(masked(line, None, Some(&typed), true), "{line}: a Dry-run session");
            assert!(masked(line, None, Some(&dry_ok), false), "{line}: a dry run's result");
        }
        // Lines that type nothing are shown as they came, run or not.
        for line in ["click 10 20", "release shift", "wait 100", "press #4", "open \"notepad\"", "say \"hi\""] {
            assert!(!masked(line, None, None, false), "{line}");
            assert!(!masked(line, None, Some(&refused), false), "{line}");
            assert!(!masked(line, None, Some(&dry_ok), true), "{line}");
        }
        // What is learned for task titles: only a password entry's text.
        use skynet_client_core::protocol::{CONFIRM_SECURE_ENTRY as ENTRY, CONFIRM_SECURE_UNCHECKED, SECURE_FIELD_UNCHECKED};
        let mut s = Secrets::default();
        // Not known to be one: a yes to "could not check", a refusal that
        // could not check, a confirmed line the client found going into an
        // ordinary field, a yes with no reason known.
        let unchecked = result("c1", Some(SECURE_FIELD_UNCHECKED));
        let plain = result("c1", Some(NOT_SECURE_FIELD));
        assert!(s.learn("type \"maybe1\"", Some(true), Some(&typed), Some(CONFIRM_SECURE_UNCHECKED)).is_empty());
        assert!(s.learn("type \"maybe1\"", None, Some(&unchecked), None).is_empty());
        assert!(s.learn("type \"maybe1\"", Some(true), Some(&plain), Some(ENTRY)).is_empty());
        assert!(s.learn("type \"maybe1\"", Some(true), Some(&typed), None).is_empty());
        // A yes to "could not check" that the client typed: held for this session's own
        // records (`learn_unsure`), not a known password. Not when it went to an ordinary
        // field, nor in a dry run.
        let mut u = Secrets::default();
        let dry_typed = CommandResult { observed: Some(json!({"via": "dry-run"})), ..typed.clone() };
        assert!(!u.learn_unsure("type \"maybe1\"", Some(true), Some(&plain), Some(CONFIRM_SECURE_UNCHECKED)));
        assert!(!u.learn_unsure("type \"maybe1\"", Some(true), Some(&dry_typed), Some(CONFIRM_SECURE_UNCHECKED)));
        assert!(!u.learn_unsure("type \"maybe1\"", Some(true), Some(&typed), Some(ENTRY)));
        assert!(!u.learn_unsure("type \"maybe1\"", None, Some(&typed), None));
        assert!(u.learn_unsure("type \"maybe1\"", Some(true), Some(&typed), Some(CONFIRM_SECURE_UNCHECKED)));
        assert!(!u.learn_unsure("type \"maybe1\"", Some(true), Some(&typed), Some(CONFIRM_SECURE_UNCHECKED)), "once");
        assert_eq!(u.scrub("sign in with maybe1"), format!("sign in with {PASSWORD_MASK}"));
        assert_eq!(u.scrub_known("sign in with maybe1"), "sign in with maybe1");
        let element = result("c1", Some(skynet_client_core::protocol::SECURE_FIELD_ELEMENT));
        assert_eq!(s.learn("type #3 \"elem1\"", None, Some(&element), None), ["elem1"], "a password element");
        assert!(s.learn("type \"hello\"", None, Some(&typed), None).is_empty(), "ordinary text is no secret");
        assert!(s.learn("type \"hello\"", None, Some(&stopped), None).is_empty(), "nor text that never ran");
        assert_eq!(s.learn("type \"hunter2\"", None, Some(&refused), None), ["hunter2"]);
        assert!(s.learn("type \"hunter2\"", None, Some(&refused), None).is_empty(), "once");
        assert_eq!(s.learn("type #3 \"pa ss\"", Some(true), Some(&typed), Some(ENTRY)), ["pa ss"]);
        assert!(s.learn("press h", Some(true), Some(&typed), Some(ENTRY)).is_empty(), "a key is not text");
        assert_eq!(s.scrub("log in with hunter2 and pa ss"), format!("log in with {PASSWORD_MASK} and {PASSWORD_MASK}"));
        assert_eq!(s.scrub("open the report"), "open the report");
        // Under MIN_SECRET_CHARS: never learned (it would blank ordinary words).
        assert!(s.learn("type \"7\"", Some(true), Some(&typed), Some(ENTRY)).is_empty());
        assert!(s.learn("type \"ab\"", None, Some(&refused), None).is_empty());
        assert_eq!(s.scrub("open invoice 2037 and the tab"), "open invoice 2037 and the tab");
        // Longest first: a secret inside another never leaves part of the longer one.
        let mut s = Secrets::default();
        s.learn("type \"1234\"", Some(true), Some(&typed), Some(ENTRY));
        s.learn("type \"abc1234xyz\"", Some(true), Some(&typed), Some(ENTRY));
        assert_eq!(s.scrub("pin abc1234xyz"), format!("pin {PASSWORD_MASK}"));
        // The part the client did not type yet (`observed.typed`): its own secret too.
        let mut s = Secrets::default();
        let partial = CommandResult { observed: Some(json!({"typed": 5})), ..refused.clone() };
        assert_eq!(s.learn("type \"user\\tpassword\"", None, Some(&partial), None), ["user\tpassword", "password"]);
        assert_eq!(s.scrub("signed in with password"), format!("signed in with {PASSWORD_MASK}"));
        // A new session starts with none.
        s.follow(Some("s_2"));
        s.follow(Some("s_3"));
        assert_eq!(s.scrub("signed in with password"), "signed in with password");
        // A short text held back (not known to be a password) is masked in the brain's words
        // only where they name it: a word of their own, or quoted. Other words stay whole.
        s.hold("type \"she\"");
        assert_eq!(s.scrub_out("denied: dangerous shell text, she said", &Lines::new()), format!("denied: dangerous shell text, {PASSWORD_MASK} said"));
        assert_eq!(s.scrub_out("type \"she\" failed", &Lines::new()), format!("type \"{PASSWORD_MASK}\" failed"));
        // A longer one goes wherever it is.
        s.hold("type \"hunter2-x\"");
        assert_eq!(s.scrub_out("url?pw=hunter2-x&a", &Lines::new()), format!("url?pw={PASSWORD_MASK}&a"));
    }

    /// How the session test's brain answers a password entry the client
    /// refused: as the real brain does (`planner.rs`), it asks, and on yes
    /// sends the line again, marked as confirmed for the field.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Answer {
        No,
        Timeout,
        Yes,
        /// The app exits between the plan and the result.
        Never,
    }

    /// A recording input whose focus is a password field: keys and text are
    /// refused unless the line was confirmed for it, as the Windows backend
    /// does (`safety::secure_entry`).
    #[derive(Clone, Default)]
    struct PasswordField {
        typed: Arc<Mutex<Vec<String>>>,
        confirmed: bool,
        /// Fails with this before its password-field check (as Drive's
        /// modifier guard does), when set.
        fails_first: Option<&'static str>,
        /// The focus is an ordinary field, not a password field.
        plain: bool,
    }

    impl Input for PasswordField {
        fn name(&self) -> &'static str {
            "password-field"
        }
        fn confirm_secure_entry(&mut self, confirmed: bool) {
            self.confirmed = confirmed;
        }
        fn post(&mut self, events: &[PlannedEvent], _mode: Mode, _t: Option<TargetBinding>) -> Result<&'static str, String> {
            if let Some(e) = self.fails_first {
                return Err(e.to_string());
            }
            if skynet_client_core::safety::enters_keys(events) {
                use skynet_client_core::protocol::FocusKind;
                let kind = if self.plain { FocusKind::Plain } else { FocusKind::Password };
                skynet_client_core::safety::secure_entry(kind, self.confirmed)?;
            }
            for e in events {
                if let PlannedEvent::Unicode { text } = e {
                    self.typed.lock().unwrap().push(text.clone());
                }
            }
            Ok("hid-events")
        }
    }

    /// What one run of the password case left: every event told, the bytes
    /// of history.json and memory.json after each of them, and what was typed.
    struct Left {
        seen: Vec<Event>,
        files: Vec<String>,
        typed: Vec<String>,
    }

    /// The planner sends `type "<secret>"` without `secure_ok` (the Windows
    /// client never tells it the focus is a password field); the client
    /// refuses it; the brain asks; the person answers `answer`. History is
    /// fed live, as the app feeds it, and its files read after every event.
    fn password_run(secret: &str, title: &str, answer: Answer) -> Left {
        password_run_with(secret, title, answer, Opts::default())
    }

    /// How a `password_run_with` differs from the plain case.
    #[derive(Debug, Clone, Copy, Default)]
    struct Opts {
        /// A Dry-run session: the client types nothing and checks no field.
        dry: bool,
        /// history.json and memory.json already hold an earlier session's
        /// task with the text (its title, notes, a step and its error).
        earlier: bool,
        /// The brain's stop message and the task's note name the line as it
        /// came (a brain that does not mask it), not masked as it should.
        raw_stop: bool,
        /// The brain's gate stops the line before it reaches the client: it
        /// asks with "could not check" first.
        gate: bool,
        /// The client fails the line with this before its password-field check.
        fails_first: Option<&'static str>,
        /// With `gate`: the brain asks with "a password field" (it knows),
        /// not "could not check".
        known: bool,
        /// With `gate`: the focus is an ordinary field. The client refuses
        /// the confirmed line (`NOT_SECURE_FIELD`) and the brain sends it
        /// again as an ordinary one.
        plain: bool,
    }

    /// What the brain says when it stops the task on the password line, and
    /// the note it keeps: as it does (masked), or as the line came.
    fn stop_words(secret: &str, raw: bool, why: &str) -> String {
        let shown = if raw { secret.to_string() } else { PASSWORD_MASK.to_string() };
        format!("{GENERIC_STOP}: type \"{shown}\": {why}")
    }

    /// What `path` holds now, empty when it is not there. Windows can refuse a
    /// file for a moment after it was replaced ("Access is denied"): that is
    /// not an empty file, so it is read again.
    fn on_disk(path: &std::path::Path) -> String {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match std::fs::read_to_string(path) {
                Ok(text) => return text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return String::new(),
                Err(e) => assert!(Instant::now() < end, "{}: {e}", path.display()),
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn password_run_with(secret: &str, title: &str, answer: Answer, o: Opts) -> Left {
        // Its own folder: tests started in the same millisecond must not share
        // one, since the first to end removes it.
        static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("skynet-app-password-{}-{answer:?}-{}-{n}", std::process::id(), crate::history::now_ms()));
        if o.earlier {
            // Another session, before this one: a Dry-run of the same request.
            let mut j = crate::journal::Journal::new(
                Some(dir.join("history.json")),
                crate::memory::MemoryStore::open(&dir.join("memory.json")),
                true,
            );
            let up = |state: &str, notes: Option<Vec<String>>| TaskUpdate {
                session: "s_0".into(),
                task_id: "1".into(),
                title: format!("log in with {secret} please"),
                state: state.into(),
                origin: Some("user".into()),
                notes,
                mode: "dry-run".into(),
            };
            j.on_event(&Event::Task(up("active", None)), 1);
            let step = Step { cmd_id: "c1".into(), line: format!("say \"I would type {secret}\""), ok: false, error: Some(format!("failed on {secret}")), ms: None };
            j.on_event(&Event::Step { session: "s_0".into(), step }, 2);
            j.on_event(&Event::Task(up("done", Some(vec![format!("used {secret}")]))), 3);
            let kept = std::fs::read_to_string(dir.join("history.json")).unwrap();
            assert!(kept.contains(secret), "the earlier record holds it: {kept}");
        }
        let journal = Arc::new(Mutex::new(crate::journal::Journal::new(
            Some(dir.join("history.json")),
            crate::memory::MemoryStore::open(&dir.join("memory.json")),
            true,
        )));
        let input = PasswordField { fails_first: o.fails_first, plain: o.plain, ..PasswordField::default() };
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let files: Arc<Mutex<Vec<String>>> = Arc::default();
        let (s2, f2, j2, d2) = (seen.clone(), files.clone(), journal.clone(), dir.clone());
        let notify: Notify = Arc::new(move |e| {
            j2.lock().unwrap().on_event(&e, crate::history::now_ms());
            for f in ["history.json", "memory.json"] {
                f2.lock().unwrap().push(on_disk(&d2.join(f)));
            }
            s2.lock().unwrap().push(e);
        });
        let pill = Pill::default();
        let (p2, rec) = (pill.clone(), input.clone());
        let session = std::thread::spawn(move || {
            run(rx, notify, p2, move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                let (mut backends, _) = fakes::backends(None);
                backends.input = Box::new(rec.clone());
                Ok(Parts { transport: t, backends, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        let target = if o.dry { Target { countdown_s: 1.0, ..target() } } else { Target { countdown_s: 1.0, ..drive_target(true) } };
        let mode = target.mode.as_str();
        tx.send(Cmd::Connect(target.clone())).unwrap();
        recv(&mut brain, "session.create");
        tx.send(Cmd::Ask(title.into())).unwrap();
        recv(&mut brain, "input.text.append");
        let send = |brain: &mut MemTransport, n: u64, kind: &str, data: Value| {
            brain.send_text(encode(kind, Some("s_1"), n as f64, n, &data)).unwrap();
        };
        send(&mut brain, 2, ev::TASK_UPDATED, json!({"task_id": 1, "state": "active", "title": title, "origin": "user"}));
        let line = format!("type \"{secret}\"");
        let entry = |secure_ok: Option<bool>| {
            let mut c = json!({"cmd_id": "c2", "line": line, "frame_seq": 1, "mode": mode});
            if let Some(ok) = secure_ok {
                c["secure_ok"] = json!(ok);
            }
            c
        };
        let wait_until = |done: &dyn Fn(&[Event]) -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end && !done(&seen.lock().unwrap()) {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // The brain stops the task on the line: its error and the note it keeps.
        let stop = |brain: &mut MemTransport, n: u64, why: &str| {
            let words = stop_words(secret, o.raw_stop, why);
            send(brain, n, ev::ERROR, json!({"code": "stopped", "message": format!("Task stopped: {words}")}));
            let task = json!({"task_id": 1, "state": "stopped", "title": title, "origin": "user", "notes": [words]});
            send(brain, n + 1, ev::TASK_UPDATED, task);
        };
        if answer == Answer::Never {
            // The entry waits behind a `wait`; the app quits (or dies) first.
            let wait = json!({"cmd_id": "c1", "line": "wait 10000", "frame_seq": 1, "mode": mode});
            send(&mut brain, 3, ev::COMMANDS, json!({"cmds": [wait, entry(None)]}));
            wait_until(&|all| all.iter().any(|e| matches!(e, Event::Planned(_))));
        } else if o.dry {
            // A dry run: nothing is typed, no field is checked, and it is ok.
            send(&mut brain, 3, ev::COMMANDS, json!({"cmds": [entry(None)]}));
            let r = recv(&mut brain, ev::COMMAND_RESULTS)["data"]["results"][0].clone();
            assert_eq!((r["ok"].clone(), r["observed"]["via"].clone()), (json!(true), json!("dry-run")), "{r}");
            send(&mut brain, 4, ev::TASK_UPDATED, json!({"task_id": 1, "state": "done", "title": title, "origin": "user"}));
            wait_until(&|all| all.iter().any(|e| matches!(e, Event::Task(t) if t.state == "done")));
        } else if let Some(fails) = o.fails_first {
            // The client fails it before its check; Drive stops on it.
            send(&mut brain, 3, ev::COMMANDS, json!({"cmds": [entry(None)]}));
            let r = recv(&mut brain, ev::COMMAND_RESULTS)["data"]["results"][0].clone();
            assert_eq!(r["error"], json!(fails), "{r}");
            stop(&mut brain, 4, fails);
            wait_until(&|all| all.iter().any(|e| matches!(e, Event::Task(t) if t.state == "stopped")));
        } else {
            let reason = if o.gate && o.known {
                // The brain learned the focus is a password field: it asks before sending anything.
                skynet_client_core::protocol::CONFIRM_SECURE_ENTRY
            } else if o.gate {
                // The brain could not learn the focus: it asks before sending anything.
                skynet_client_core::protocol::CONFIRM_SECURE_UNCHECKED
            } else {
                send(&mut brain, 3, ev::COMMANDS, json!({"cmds": [entry(None)]}));
                let r = recv(&mut brain, ev::COMMAND_RESULTS)["data"]["results"][0].clone();
                assert_eq!(r["error"], json!(skynet_client_core::safety::SECURE_FIELD_KEYS), "{r}");
                skynet_client_core::protocol::CONFIRM_SECURE_ENTRY
            };
            // The brain asks, the line masked as it now knows it.
            let verdict = json!({"cmd_id": "c2", "outcome": "confirm", "reason": reason});
            send(&mut brain, 4, ev::SAFETY_FINISHED, verdict);
            let masked_line = format!("type \"{PASSWORD_MASK}\"");
            let req = json!({"confirm_id": "k_1", "cmd_id": "c2", "summary": masked_line, "countdown_s": 30.0});
            send(&mut brain, 5, ev::CONFIRM_REQUEST, req);
            let shown = loop {
                if let Some(s) = pill.shown() {
                    break s;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            match answer {
                Answer::No => pill.answer(shown.id, false),
                Answer::Yes => pill.answer(shown.id, true),
                _ => {} // the countdown runs out
            }
            let approved = recv(&mut brain, "confirm.reply")["data"]["approved"].clone();
            assert_eq!(approved, json!(answer == Answer::Yes));
            if answer == Answer::Yes {
                send(&mut brain, 6, ev::COMMANDS, json!({"cmds": [entry(Some(true))]}));
                let r = recv(&mut brain, ev::COMMAND_RESULTS)["data"]["results"][0].clone();
                if o.plain {
                    // The client finds an ordinary field: the brain sends the line again, unflagged.
                    assert_eq!(r["error"], json!(skynet_client_core::protocol::NOT_SECURE_FIELD), "{r}");
                    send(&mut brain, 7, ev::COMMANDS, json!({"cmds": [entry(None)]}));
                    let r = recv(&mut brain, ev::COMMAND_RESULTS)["data"]["results"][0].clone();
                    assert_eq!(r["ok"], json!(true), "{r}");
                } else {
                    assert_eq!(r["ok"], json!(true), "{r}");
                }
                send(&mut brain, 8, ev::TASK_UPDATED, json!({"task_id": 1, "state": "done", "title": title, "origin": "user"}));
            } else {
                stop(&mut brain, 6, &format!("denied: {reason} (not confirmed)"));
            }
            let end = if answer == Answer::Yes { "done" } else { "stopped" };
            wait_until(&|all| all.iter().any(|e| matches!(e, Event::Task(t) if t.state == end)));
        }
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let left = Left {
            seen: seen.lock().unwrap().clone(),
            files: files.lock().unwrap().clone(),
            typed: input.typed.lock().unwrap().clone(),
        };
        let _ = std::fs::remove_dir_all(&dir);
        left
    }

    /// This crate's unit tests log to their own app.log (`applog::log_path`).
    fn test_log() -> String {
        std::fs::read_to_string(std::env::temp_dir().join("skynet-app-unit-tests").join("app.log")).unwrap_or_default()
    }

    /// The planner did not know the focus was a
    /// password field and sent the text without `secure_ok`. Refused then no,
    /// refused then the countdown, refused then yes, and the app gone before
    /// any result: the text is never told to the popover, History, setup or
    /// the log, and never reaches history.json, memory.json or app.log at any
    /// moment. Only a yes types it, and only into the executor.
    #[test]
    fn a_password_the_planner_did_not_know_of_is_never_shown_or_kept() {
        let m = PASSWORD_MASK;
        for answer in [Answer::No, Answer::Timeout, Answer::Yes, Answer::Never] {
            let secret = format!("hunter2-{}-{answer:?}-{}", std::process::id(), crate::history::now_ms());
            let left = password_run(&secret, "sign me in", answer);
            for e in &left.seen {
                assert!(!format!("{e:?}").contains(&secret), "{answer:?}: told {e:?}");
            }
            for (i, f) in left.files.iter().enumerate() {
                assert!(!f.contains(&secret), "{answer:?}: on disk after event {i}: {f}");
            }
            assert!(!test_log().contains(&secret), "{answer:?}: app.log holds it");
            let planned: Vec<&Vec<String>> = left.seen.iter().filter_map(|e| if let Event::Planned(p) = e { Some(p) } else { None }).collect();
            assert!(planned.iter().all(|p| p.contains(&format!("type \"{m}\""))), "{answer:?}: {planned:?}");
            let steps: Vec<&Step> = left.seen.iter().filter_map(|e| if let Event::Step { step, .. } = e { Some(step) } else { None }).collect();
            match answer {
                Answer::Never => assert!(steps.is_empty(), "no result, no step: {steps:?}"),
                _ => {
                    assert!(!steps.is_empty());
                    assert!(steps.iter().all(|s| s.line == format!("type \"{m}\"")), "{answer:?}: {steps:?}");
                }
            }
            if answer == Answer::Yes {
                assert_eq!(left.typed, std::slice::from_ref(&secret), "the executor gets the text itself");
                assert!(steps.last().is_some_and(|s| s.ok), "the confirmed entry replaced the refused step");
            } else {
                assert!(left.typed.is_empty(), "{answer:?}: nothing typed");
            }
        }
    }

    /// The person's own request held the password ("sign in with <it>"):
    /// the brain titles the task with it before anyone knows it is one. Once
    /// the client refuses it for a password field, the title is told again
    /// masked, History, history.json, Memory and the popover take it in
    /// place of the old one, and every later title from the brain is masked.
    #[test]
    fn a_title_that_holds_a_password_entry_is_masked_once_it_is_known() {
        let m = PASSWORD_MASK;
        for answer in [Answer::No, Answer::Timeout, Answer::Yes] {
            // Short enough for Memory to keep (`memory::looks_secret` drops long key-like words).
            let secret = format!("h2{answer:?}{}", crate::history::now_ms() % 1_000_000);
            let title = format!("sign in with {secret}");
            let left = password_run(&secret, &title, answer);
            let refused = left.seen.iter().position(|e| matches!(e, Event::Step { .. })).unwrap();
            for e in &left.seen[refused..] {
                assert!(!format!("{e:?}").contains(&secret), "{answer:?}: told after the refusal: {e:?}");
            }
            let retitled = format!("sign in with {m}");
            assert!(
                left.seen[refused..].iter().any(|e| matches!(e, Event::Task(t) if t.title == retitled)),
                "{answer:?}: History is told the masked title"
            );
            assert!(
                left.seen[refused..].iter().any(|e| matches!(e, Event::Tasks(r) if r.iter().all(|r| r.title == retitled))),
                "{answer:?}: so is the popover"
            );
            let last = left.files.last().unwrap();
            assert!(!last.contains(&secret), "{answer:?}: history.json and memory.json keep it: {last}");
            let files_end = &left.files[left.files.len() - 2..];
            assert!(files_end[0].contains("sign in with \u{2022}"), "{answer:?}: History lists it masked: {}", files_end[0]);
            assert!(files_end[1].contains("sign in with \u{2022}"), "{answer:?}: Memory keeps it masked: {}", files_end[1]);
            assert!(!test_log().contains(&secret), "{answer:?}: app.log holds it");
        }
    }

    /// Nothing the run told or kept holds `secret`: every event, history.json
    /// and memory.json after each of them (only at the end when `earlier`
    /// put it there first), and app.log.
    fn assert_never_kept(left: &Left, secret: &str, case: &str, earlier: bool) {
        for e in &left.seen {
            assert!(!format!("{e:?}").contains(secret), "{case}: told {e:?}");
        }
        let files = if earlier { &left.files[left.files.len() - 2..] } else { &left.files[..] };
        for (i, f) in files.iter().enumerate() {
            assert!(!f.contains(secret), "{case}: on disk after event {i}: {f}");
        }
        assert!(!test_log().contains(secret), "{case}: app.log holds it");
    }

    fn steps_of(left: &Left) -> Vec<Step> {
        left.seen.iter().filter_map(|e| if let Event::Step { step, .. } = e { Some(step.clone()) } else { None }).collect()
    }

    /// The brain stops the task on the refused line: its stop message and
    /// the note it keeps name the line masked (as it sends them), or as it
    /// came (a brain that does not mask). Neither reaches the popover,
    /// History, history.json or app.log, and the note is kept, masked.
    #[test]
    fn the_brains_stop_message_and_notes_never_keep_the_password() {
        let m = PASSWORD_MASK;
        for raw_stop in [false, true] {
            for answer in [Answer::No, Answer::Timeout] {
                let secret = format!("h2s{raw_stop}{answer:?}{}", crate::history::now_ms() % 1_000_000);
                let left = password_run_with(&secret, "sign me in", answer, Opts { raw_stop, ..Opts::default() });
                let case = format!("{answer:?} raw {raw_stop}");
                assert_never_kept(&left, &secret, &case, false);
                let history = &left.files[left.files.len() - 2];
                assert!(history.contains(&format!("command failed or denied: type \\\"{m}\\\"")), "{case}: the note is kept: {history}");
                let errors: Vec<String> = left.seen.iter().filter_map(|e| if let Event::Error(e) = e { Some(e.clone()) } else { None }).collect();
                assert!(errors.iter().any(|e| e.contains(m)), "{case}: the popover is told, masked: {errors:?}");
            }
        }
    }

    /// The client fails the line before its password-field check (Drive's
    /// modifier guard): nothing tells the app it was a password, and the
    /// brain stops naming the line. The line was held back, so its text is
    /// masked wherever the stop is told or kept.
    #[test]
    fn a_line_the_client_failed_before_its_check_is_never_kept() {
        const GUARD: &str = "bad_command: release Shift, Ctrl, Alt and Win before SkyNet types";
        for raw_stop in [false, true] {
            let secret = format!("h2g{raw_stop}{}", crate::history::now_ms() % 1_000_000);
            let left = password_run_with(&secret, "sign me in", Answer::No, Opts { raw_stop, fails_first: Some(GUARD), ..Opts::default() });
            assert_never_kept(&left, &secret, &format!("raw {raw_stop}"), false);
            let steps = steps_of(&left);
            assert_eq!(steps.len(), 1, "{steps:?}");
            assert_eq!(steps[0].error.as_deref(), Some(GUARD), "the client's fixed words, whole");
            assert!(left.typed.is_empty());
        }
    }

    /// The brain's gate asks first ("could not check"), before the line
    /// reaches the client: no, the countdown, or yes. The pill, the stop
    /// and History never hold the text; only a yes types it.
    #[test]
    fn a_line_the_gate_asks_about_first_is_never_kept() {
        for answer in [Answer::No, Answer::Timeout, Answer::Yes] {
            let secret = format!("h2a{answer:?}{}", crate::history::now_ms() % 1_000_000);
            let left = password_run_with(&secret, "sign me in", answer, Opts { gate: true, ..Opts::default() });
            assert_never_kept(&left, &secret, &format!("{answer:?}"), false);
            let typed: Vec<String> = if answer == Answer::Yes { vec![secret.clone()] } else { vec![] };
            assert_eq!(left.typed, typed);
        }
    }

    /// "Could not check" is not "a password field". A yes to it, whether the
    /// field then turns out to be a password field or an ordinary one, keeps
    /// the line masked in its own records only: nothing is learned as a
    /// secret, and no other record (an earlier session's, Memory) is
    /// rewritten. Once the client finds an ordinary field, the line it types
    /// there is kept as ordinary typed text is. Only a field known to be a
    /// password field ("a password field" asked, or a refusal) rewrites them.
    #[test]
    fn a_yes_to_could_not_check_rewrites_no_other_record() {
        let m = PASSWORD_MASK;
        for plain in [false, true] {
            let secret = format!("h2u{plain}{}", crate::history::now_ms() % 1_000_000);
            let case = format!("plain {plain}");
            let o = Opts { gate: true, earlier: true, plain, ..Opts::default() };
            let title = format!("sign in with {secret}");
            let left = password_run_with(&secret, &title, Answer::Yes, o);
            assert!(!left.seen.iter().any(|e| matches!(e, Event::Secret(_))), "{case}: learned as a password: {:?}", left.seen);
            let (history, memory) = (&left.files[left.files.len() - 2], &left.files[left.files.len() - 1]);
            assert!(history.contains(&format!("log in with {secret} please")), "{case}: an earlier record was rewritten: {history}");
            assert!(history.contains(&format!("used {secret}")), "{case}: {history}");
            assert!(memory.contains(&format!("log in with {secret} please")), "{case}: Memory was rewritten: {memory}");
            assert_eq!(left.typed, std::slice::from_ref(&secret), "{case}");
            // Typed with the yes, into a field nobody could check: this task's own title is
            // masked from then on. Typed into an ordinary field: nothing is learned.
            let masked_title = format!("sign in with {m}");
            let last_title = left.seen.iter().rev().find_map(|e| if let Event::Task(t) = e { Some(t.title.clone()) } else { None });
            if plain {
                assert_eq!(last_title.as_deref(), Some(title.as_str()), "{case}");
                assert!(history.contains(&title), "{case}: {history}");
            } else {
                assert_eq!(last_title.as_deref(), Some(masked_title.as_str()), "{case}");
                assert!(!history.contains(&title), "{case}: this task's record keeps it: {history}");
                assert!(history.contains(&masked_title), "{case}: {history}");
                let typed_at = left.seen.iter().position(|e| matches!(e, Event::Step { step, .. } if step.ok)).unwrap();
                for e in &left.seen[typed_at..] {
                    assert!(!format!("{e:?}").contains(&title), "{case}: told after it was typed: {e:?}");
                }
            }
            let steps = steps_of(&left);
            if plain {
                // The confirmed line, refused: masked. The line typed into the ordinary field: as it came.
                assert_eq!(steps.len(), 2, "{case}: {steps:?}");
                assert_eq!(steps[0].line, format!("type \"{m}\""), "{case}");
                assert_eq!(steps[0].error.as_deref(), Some(skynet_client_core::protocol::NOT_SECURE_FIELD), "{case}");
                assert_eq!((steps[1].line.clone(), steps[1].ok), (format!("type \"{secret}\""), true), "{case}");
            } else {
                assert!(steps.iter().all(|s| s.line == format!("type \"{m}\"")), "{case}: {steps:?}");
            }
        }
        // Asked as "a password field": known, so learned and rewritten everywhere.
        let secret = format!("h2k{}", crate::history::now_ms() % 1_000_000);
        let o = Opts { gate: true, known: true, earlier: true, ..Opts::default() };
        let left = password_run_with(&secret, "sign me in", Answer::Yes, o);
        assert!(left.seen.iter().any(|e| matches!(e, Event::Secret(_))), "known: learned");
        assert_never_kept(&left, &secret, "known", true);
        let history = &left.files[left.files.len() - 2];
        assert!(history.contains(&format!("log in with {m} please")), "known: {history}");
    }

    /// Dry-run checks no field: its "ok" never means the text went into an
    /// ordinary one. The line is masked in the plan, the step and
    /// history.json.
    #[test]
    fn a_dry_run_never_shows_or_keeps_typed_text() {
        let m = PASSWORD_MASK;
        let secret = format!("h2d{}", crate::history::now_ms() % 1_000_000);
        let left = password_run_with(&secret, "sign me in", Answer::No, Opts { dry: true, ..Opts::default() });
        assert_never_kept(&left, &secret, "dry-run", false);
        let steps = steps_of(&left);
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert!(steps[0].ok && steps[0].line == format!("type \"{m}\""), "{steps:?}");
        assert!(left.typed.is_empty());
    }

    /// The same request ran in an earlier session (a Dry-run before the
    /// person switched to Drive): its record names the password in its
    /// title, notes, a step and its error. Once this session learns it is a
    /// password, that record is rewritten on disk too, and Memory with it.
    #[test]
    fn an_earlier_sessions_record_is_rewritten_once_the_password_is_known() {
        let m = PASSWORD_MASK;
        for answer in [Answer::No, Answer::Yes] {
            let secret = format!("h2e{answer:?}{}", crate::history::now_ms() % 1_000_000);
            let left = password_run_with(&secret, "sign me in", answer, Opts { earlier: true, ..Opts::default() });
            assert_never_kept(&left, &secret, &format!("{answer:?}"), true);
            let (history, memory) = (&left.files[left.files.len() - 2], &left.files[left.files.len() - 1]);
            for kept in [format!("log in with {m} please"), format!("used {m}"), format!("I would type {m}"), format!("failed on {m}")] {
                assert!(history.contains(&kept), "{answer:?}: {kept} in {history}");
            }
            assert!(memory.contains(&format!("log in with {m} please")), "{answer:?}: {memory}");
        }
    }

    /// A password that is a word of the client's fixed refusal: the refusal
    /// is kept word for word (never substituted into), the person's title is
    /// masked.
    #[test]
    fn a_fixed_refusal_is_kept_word_for_word() {
        let m = PASSWORD_MASK;
        let left = password_run("secure", "use the secure login", Answer::No);
        let steps = steps_of(&left);
        assert_eq!(steps[0].error.as_deref(), Some(skynet_client_core::safety::SECURE_FIELD_KEYS), "{steps:?}");
        assert_eq!(steps[0].line, format!("type \"{m}\""));
        let history = &left.files[left.files.len() - 2];
        assert!(history.contains(&format!("use the {m} login")), "{history}");
    }

    /// Ordinary text typed into an ordinary field is shown and kept as
    /// before. A line that waits behind a `wait` is masked in the plan until
    /// it ran, then kept as it came.
    #[test]
    fn ordinary_typed_text_is_shown_and_kept() {
        let input = SharedInput::default();
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let rec = input.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                let (mut backends, _) = fakes::backends(None);
                backends.input = Box::new(rec.clone());
                Ok(Parts { transport: t, backends, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(drive_target(true))).unwrap();
        recv(&mut brain, "session.create");
        tx.send(Cmd::Ask("write the greeting".into())).unwrap();
        recv(&mut brain, "input.text.append");
        let task = json!({"task_id": 1, "state": "active", "title": "write the greeting", "origin": "user"});
        brain.send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task)).unwrap();
        let cmds = json!({"cmds": [
            {"cmd_id": "c1", "line": "type \"hello world\"", "frame_seq": 1, "mode": "drive"},
            {"cmd_id": "c2", "line": "press h", "frame_seq": 1, "mode": "drive"},
            {"cmd_id": "c3", "line": "wait 50", "frame_seq": 1, "mode": "drive"},
            {"cmd_id": "c4", "line": "type \"after the wait\"", "frame_seq": 1, "mode": "drive"},
        ]});
        brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 3, &cmds)).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && seen.lock().unwrap().iter().filter(|e| matches!(e, Event::Step { .. })).count() < 4 {
            std::thread::sleep(Duration::from_millis(5));
        }
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap().clone();
        let m = PASSWORD_MASK;
        let planned = seen.iter().find_map(|e| if let Event::Planned(p) = e { Some(p.clone()) } else { None }).unwrap();
        assert_eq!(planned, ["type \"hello world\"", "press h", "wait 50", &format!("type \"{m}\"")], "not run yet: masked");
        let steps: Vec<String> = seen.iter().filter_map(|e| if let Event::Step { step, .. } = e { Some(step.line.clone()) } else { None }).collect();
        assert_eq!(steps, ["type \"hello world\"", "press h", "wait 50", "type \"after the wait\""]);
        let dir = std::env::temp_dir().join(format!("skynet-app-ordinary-history-{}", std::process::id()));
        let file = dir.join("history.json");
        let mut journal = crate::journal::Journal::new(Some(file.clone()), crate::memory::MemoryStore::open(&dir.join("memory.json")), false);
        for e in &seen {
            journal.on_event(e, crate::history::now_ms());
        }
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(kept.contains("hello world") && kept.contains("after the wait"), "{kept}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The person confirmed text for a password field: the executor types
    /// it, but the popover, History, history.json and app.log never hold it.
    #[test]
    fn the_executor_gets_a_confirmed_password_and_nothing_else_keeps_it() {
        let secret = format!("hunter2-{}-{}", std::process::id(), crate::history::now_ms());
        let input = SharedInput::default();
        let (transport, mut brain) = mem_pair();
        let mut transport = Some(transport);
        let (tx, rx) = channel();
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        let notify: Notify = Arc::new(move |e| s2.lock().unwrap().push(e));
        let rec = input.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let t = transport.take().ok_or("one connection in this test")?;
                let (mut backends, _) = fakes::backends(None);
                backends.input = Box::new(rec.clone());
                Ok(Parts { transport: t, backends, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(drive_target(true))).unwrap();
        recv(&mut brain, "session.create");
        tx.send(Cmd::Ask("sign me in".into())).unwrap();
        recv(&mut brain, "input.text.append");
        let task = json!({"task_id": 1, "state": "active", "title": "sign me in", "origin": "user"});
        brain.send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 2, &task)).unwrap();
        let cmds = json!({"cmds": [
            {"cmd_id": "c1", "line": format!("type \"{secret}\""), "frame_seq": 1, "mode": "drive", "secure_ok": true},
            {"cmd_id": "c2", "line": "press q", "frame_seq": 1, "mode": "drive", "secure_ok": true},
            {"cmd_id": "c3", "line": "type \"hello\"", "frame_seq": 1, "mode": "drive"},
        ]});
        brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 3, &cmds)).unwrap();
        let results = recv(&mut brain, "computer.command.results");
        assert!(results["data"]["results"].as_array().unwrap().iter().all(|r| r["ok"] == json!(true)), "{results}");
        let done = json!({"task_id": 1, "state": "done", "title": "sign me in", "origin": "user"});
        brain.send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 4, &done)).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && seen.lock().unwrap().iter().filter(|e| matches!(e, Event::Step { .. })).count() < 3 {
            std::thread::sleep(Duration::from_millis(10));
        }
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();

        // The executor got the text itself.
        assert_eq!(*input.typed.lock().unwrap(), [secret.clone(), "hello".to_string()]);
        assert!(input.posted.lock().unwrap().iter().any(|e| e == "key_down q"), "the confirmed key itself");
        // What the app shows and keeps has the brain's mask.
        let seen = seen.lock().unwrap().clone();
        let m = PASSWORD_MASK;
        assert!(seen.contains(&Event::Planned(vec![format!("type \"{m}\""), "press \u{2022}".into(), "type \"hello\"".into()])), "{seen:?}");
        let steps: Vec<String> =
            seen.iter().filter_map(|e| if let Event::Step { step, .. } = e { Some(step.line.clone()) } else { None }).collect();
        assert_eq!(steps, [format!("type \"{m}\""), "press \u{2022}".into(), "type \"hello\"".into()]);
        assert!(!format!("{seen:?}").contains(&secret), "no event holds it");
        // History, written to its file, and shown in the History window.
        let dir = std::env::temp_dir().join(format!("skynet-app-secure-history-{}", std::process::id()));
        let file = dir.join("history.json");
        let mut journal = crate::journal::Journal::new(Some(file.clone()), crate::memory::MemoryStore::open(&dir.join("memory.json")), false);
        for e in &seen {
            journal.on_event(e, crate::history::now_ms());
        }
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(kept.contains("type \\\"\u{2022}") || kept.contains(&format!("type \\\"{m}")), "the step is kept: {kept}");
        assert!(!kept.contains(&secret), "history.json holds the password");
        // This crate's unit tests log to their own app.log (`applog::log_path`).
        let log = std::fs::read_to_string(std::env::temp_dir().join("skynet-app-unit-tests").join("app.log")).unwrap_or_default();
        assert!(!log.contains(&secret), "app.log holds the password");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the client sent next: a message's type, "audio N" (its first byte)
    /// or "frame".
    fn sent(brain: &mut MemTransport, wait: Duration) -> Vec<String> {
        use skynet_client_core::media::{self, MediaKind};
        use skynet_client_core::transport::Incoming;
        let end = Instant::now() + wait;
        let mut out = vec![];
        while Instant::now() < end {
            match brain.recv(Duration::from_millis(20)) {
                Ok(Some(Incoming::Binary(b))) => {
                    let (kind, _, _, data) = media::decode(&b).unwrap();
                    out.push(if kind == MediaKind::AudioIn { format!("audio {}", data[0]) } else { "frame".into() });
                }
                Ok(Some(Incoming::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    out.push(match v["data"]["text"].as_str() {
                        Some(said) => format!("{}: {said}", v["type"].as_str().unwrap()),
                        None => v["type"].as_str().unwrap().to_string(),
                    });
                }
                _ => {}
            }
        }
        out
    }

    /// Only what asks for something: no frames, nothing a new session begins with.
    fn asked(brain: &mut MemTransport) -> Vec<String> {
        sent(brain, Duration::from_millis(600)).into_iter().filter(|s| s.starts_with("audio") || s.starts_with("input.")).collect()
    }

    /// `n` brains, their sessions named s_1, s_2 ..., to connect to in turn.
    fn brains(n: usize) -> (Vec<MemTransport>, Vec<MemTransport>) {
        let (mut transports, mut brains): (Vec<_>, Vec<_>) = (0..n).map(|_| mem_pair()).unzip();
        transports.reverse();
        for (i, b) in brains.iter_mut().enumerate() {
            let id = format!("s_{}", i + 1);
            b.send_text(encode(ev::SESSION_CREATED, Some(&id), 0.0, 1, &json!({"session": id, "brain": "b"}))).unwrap();
        }
        (transports, brains)
    }

    fn seeing() -> (Arc<Mutex<Vec<Event>>>, Notify) {
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let s2 = seen.clone();
        (seen, Arc::new(move |e| s2.lock().unwrap().push(e)))
    }

    #[test]
    fn a_stop_drops_what_was_asked_before_it_and_keeps_the_settings() {
        let names = |q: &mut Queue| {
            let mut out = vec![];
            while let Ok((_, c)) = q.next(Duration::ZERO) {
                out.push(match c {
                    Cmd::Ask(t) => format!("ask {t}"),
                    Cmd::Memory(t) => format!("memory {t}"),
                    Cmd::Prepare(_) => "prepare".into(),
                    Cmd::Connect(_) => "connect".into(),
                    Cmd::Stop => "stop".into(),
                    Cmd::Quit => "quit".into(),
                    Cmd::Live { on, .. } => format!("live {on}"),
                    _ => "other".into(),
                });
            }
            out
        };
        let asked = || {
            vec![
                Cmd::Ask("one".into()),
                Cmd::Prepare(Box::new(|| Ok(None))),
                Cmd::Replay("two".into()),
                Cmd::Memory("m".into()),
                Cmd::Live { on: true, speak: false },
                Cmd::Talk(1),
                Cmd::Said(1, vec![1, 0]),
                Cmd::AudioEnd(1),
            ]
        };
        // A request with where the pointer was is one as well.
        let (tx, rx) = channel();
        let mut q = Queue::new(rx);
        let at = Some(PointerAt { x: 1.0, y: 2.0, owner: None });
        for c in [pointing(at, Cmd::Ask("click".into())), pointing(at, Cmd::AudioEnd(1)), Cmd::Stop] {
            tx.send((0, c)).unwrap();
        }
        assert_eq!(names(&mut q), ["stop"]);
        assert!(q.told_dropped());
        // Stop: nothing before it is begun, what comes after it is.
        let (tx, rx) = channel();
        let mut q = Queue::new(rx);
        for c in asked().into_iter().chain([Cmd::Stop, Cmd::Ask("three".into())]) {
            tx.send((0, c)).unwrap();
        }
        assert_eq!(names(&mut q), ["prepare", "memory m", "stop", "ask three"]);
        assert!(q.told_dropped() && !q.told_dropped(), "told once");
        // Esc twice: also what is just being passed on.
        for c in asked() {
            tx.send((0, c)).unwrap();
        }
        let late = tx.clone();
        let passing_on = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            late.send((0, Cmd::Ask("late".into()))).unwrap();
            late.send((0, Cmd::Connect(target()))).unwrap();
            late.send((0, Cmd::Stop)).unwrap();
            late.send((0, Cmd::Quit)).unwrap();
        });
        q.settle();
        passing_on.join().unwrap();
        q.stop(u64::MAX);
        assert_eq!(names(&mut q), ["prepare", "memory m", "connect", "quit"]);
        // Asked for after Esc twice (counted 1): it runs.
        tx.send((0, Cmd::Ask("old".into()))).unwrap();
        tx.send((1, Cmd::Ask("four".into()))).unwrap();
        tx.send((1, Cmd::Talk(1))).unwrap();
        q.settle();
        q.stop(1);
        assert!(q.talk_waits() && q.waiting.pop_back().is_some());
        // Live asked for since is off again in the UI: it does not start.
        tx.send((1, Cmd::Live { on: true, speak: false })).unwrap();
        q.settle();
        q.stop(1);
        assert!(!q.waiting.iter().any(|(_, c)| matches!(c, Cmd::Live { .. })));
        assert_eq!(names(&mut q), ["ask four"], "a new request is one");
        drop(tx);
        assert!(matches!(q.next(Duration::ZERO), Err(RecvTimeoutError::Disconnected)));
    }

    /// Esc twice while a request waits in the queue and the person talks: the
    /// fresh session gets neither, and works.
    #[test]
    fn esc_twice_drops_the_queue_and_the_open_talk() {
        let (mut transports, mut brains) = brains(2);
        let (seen, notify) = seeing();
        let (tx, rx) = channel();
        let esc = Arc::new(AtomicBool::new(false));
        let (e2, queue) = (esc.clone(), tx.clone());
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let transport = transports.pop().ok_or("two connections in this test")?;
                let (e3, queue) = (e2.clone(), queue.clone());
                let monitor: UserMonitor = Box::new(move || {
                    if !e3.swap(false, Ordering::SeqCst) {
                        return vec![];
                    }
                    // Asked for just before, and not taken by the session yet.
                    queue.send(Cmd::Ask("delete it".into())).unwrap();
                    queue.send(Cmd::Said(1, vec![2, 0])).unwrap();
                    let key = |t| UserEvent { kind: UserEventKind::KeyDown { escape: true }, tag: 0, t };
                    vec![key(10.0), key(10.3)]
                });
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: Some(monitor), binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Said(1, vec![1, 0])).unwrap();
        assert_eq!(asked(&mut brains[0]), ["audio 1"]);
        esc.store(true, Ordering::SeqCst);
        recv(&mut brains[1], "session.create");
        assert!(!asked(&mut brains[0]).iter().any(|a| a.contains("delete")));
        // The microphone's thread had more on its way, and its end.
        tx.send(Cmd::Said(1, vec![3, 0])).unwrap();
        tx.send(Cmd::AudioEnd(1)).unwrap();
        assert!(asked(&mut brains[1]).is_empty());
        assert!(told(&seen, &Event::EndTalk) && told(&seen, &Event::Note(DROPPED.into())));
        tx.send(Cmd::Ask("open the notes".into())).unwrap();
        assert_eq!(asked(&mut brains[1]), ["input.text.append: open the notes"]);
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// The brain goes away in the middle of "do not delete the old files": the
    /// tail of it never reaches the next one as a request.
    #[test]
    fn a_talk_cut_by_a_reconnect_is_not_sent() {
        let (mut transports, brains) = brains(2);
        let (seen, notify) = seeing();
        let (tx, rx) = channel();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let transport = transports.pop().ok_or("two connections in this test")?;
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let mut brains = brains.into_iter();
        let (mut first, mut second) = (brains.next().unwrap(), brains.next().unwrap());
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut first, "session.create");
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Said(1, vec![1, 0])).unwrap();
        assert_eq!(asked(&mut first), ["audio 1"]);
        drop(first);
        recv(&mut second, "session.create");
        tx.send(Cmd::Said(1, vec![2, 0])).unwrap();
        tx.send(Cmd::AudioEnd(1)).unwrap();
        assert!(asked(&mut second).is_empty());
        assert!(told(&seen, &Event::Error(TALK_CUT.into())));
        // Said again, whole.
        tx.send(Cmd::Talk(3)).unwrap();
        tx.send(Cmd::Said(3, vec![3, 0])).unwrap();
        tx.send(Cmd::AudioEnd(3)).unwrap();
        assert_eq!(asked(&mut second), ["audio 3", "input.audio.end"]);
        // And one that ends while there is no brain is told, and not sent later.
        drop(second);
        assert!(until(|| seen.lock().unwrap().iter().filter(|e| matches!(e, Event::Disconnected(_))).count() >= 2));
        tx.send(Cmd::Talk(4)).unwrap();
        tx.send(Cmd::Said(4, vec![4, 0])).unwrap();
        tx.send(Cmd::AudioEnd(4)).unwrap();
        assert!(told(&seen, &Event::Note(TALK_CUT.into())));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// The session's thread panics in the middle of a Drive task with a key
    /// held and a request in the queue: the key comes up, the request never
    /// runs, the person is told, and a fresh session with the memory follows.
    #[test]
    fn a_panic_ends_the_session_and_not_the_app() {
        let (mut transports, mut brains) = brains(2);
        let (seen, notify) = seeing();
        let (tx, rx) = channel();
        let (input, pill, fail) = (SharedInput::default(), Pill::default(), Arc::new(AtomicBool::new(false)));
        let (i2, p2, f2, queue) = (input.clone(), pill.clone(), fail.clone(), tx.clone());
        let session = std::thread::spawn(move || {
            run(rx, notify, p2, move |_t| {
                let transport = transports.pop().ok_or("two connections in this test")?;
                let mut backends = fakes::backends(None).0;
                backends.input = Box::new(i2.clone());
                let (f3, queue) = (f2.clone(), queue.clone());
                let monitor: UserMonitor = Box::new(move || {
                    if f3.swap(false, Ordering::SeqCst) {
                        queue.send(Cmd::Ask("delete it".into())).unwrap();
                        panic!("a panic this test asked for");
                    }
                    vec![]
                });
                Ok(Parts { transport, backends, monitor: Some(monitor), binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(drive_target(true))).unwrap();
        tx.send(Cmd::Memory("likes tea".into())).unwrap();
        tx.send(Cmd::Ask("select all of it".into())).unwrap();
        recv(&mut brains[0], "input.text.append");
        assert_eq!(drive_cmd(&mut brains[0], 2, "c_1", "hold shift")["ok"], true);
        assert_eq!(input.held(), ["shift"]);
        pill.stop_flag().raise(); // pressed at the same moment
        fail.store(true, Ordering::SeqCst);
        assert_eq!(recv(&mut brains[1], "session.create")["data"]["mode"], "drive", "the same session again");
        assert!(input.held().is_empty(), "let go of");
        assert!(!pill.stop_flag().raised());
        assert_eq!(recv(&mut brains[1], "memory.set")["data"]["text"], "likes tea");
        for e in [Event::Stopped, Event::EndTalk, Event::Note(PROBLEM.into()), Event::Tasks(vec![])] {
            assert!(told(&seen, &e), "{e:?}");
        }
        assert!(asked(&mut brains[1]).is_empty(), "nothing from before the panic runs");
        tx.send(Cmd::Ask("open the notes".into())).unwrap();
        assert_eq!(asked(&mut brains[1]), ["input.text.append: open the notes"]);
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// A brain that hangs is alive, so its port stays the answer: after the
    /// third connection it did not answer the app is told, which starts it
    /// again, and the session finds the new one.
    #[test]
    fn a_brain_that_answers_no_connection_is_started_again() {
        let (mut transports, mut brains) = brains(1);
        let (seen, feed) = seeing();
        let port = Arc::new(AtomicUsize::new(9001));
        let started = port.clone();
        let notify: Notify = Arc::new(move |e| {
            if e == Event::BrainSilent("ws://127.0.0.1:9001/v1/session".into()) {
                started.fetch_add(1, Ordering::SeqCst);
            }
            feed(e);
        });
        let (tx, rx) = channel();
        let tried: Arc<Mutex<Vec<String>>> = Arc::default();
        let t2 = tried.clone();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |t| {
                t2.lock().unwrap().push(t.url.clone());
                if t.url.contains(":9001/") {
                    return Err(ConnectError::Silent("handshake failed".into()));
                }
                let transport = transports.pop().ok_or("one connection in this test")?;
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let url = move || format!("ws://127.0.0.1:{}/v1/session", port.load(Ordering::SeqCst));
        tx.send(Cmd::Prepare(Box::new(move || Ok(Some(Target { url: url(), ..target() }))))).unwrap();
        assert!(until(|| tried.lock().unwrap().len() >= 4));
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let tried: Vec<bool> = tried.lock().unwrap().iter().map(|u| u.contains(":9002/")).collect();
        assert_eq!(tried, [false, false, false, true]);
        assert_eq!(seen.lock().unwrap().iter().filter(|e| matches!(e, Event::BrainSilent(_))).count(), 1);
    }

    /// The app closed before a replay: its dry run is not sent blind, and what
    /// waits for the app is the user's own Background session.
    #[test]
    fn a_replay_for_a_closed_app_is_not_sent() {
        let (mut transports, mut brains) = brains(2);
        let (seen, notify) = seeing();
        let (tx, rx) = channel();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let transport = transports.pop().ok_or("two connections in this test")?;
                let binding = TargetBinding { pid: 42, start_time: 1 };
                let (mut backends, h) = fakes::backends(Some(binding));
                backends.capture = Box::new(fakes::FakeCapture::new()); // no window of it
                h.alive.borrow_mut().clear();
                Ok(Parts { transport, backends, monitor: None, binding: Some(binding), overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(notepad())).unwrap();
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Replay("save it".into())).unwrap();
        assert!(told(&seen, &Event::TargetMissing { app: "Notepad".into(), why: "it was closed".into() }));
        assert!(asked(&mut brains[1]).is_empty());
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// The picture after a command comes soon after its result, not up to 250
    /// ms later: here each command comes right after a picture, the worst case
    /// for the usual rhythm.
    #[test]
    fn a_look_follows_each_command_at_once() {
        let (tx, _seen, mut brain, session) = connected();
        tx.send(Cmd::Ask("click around".into())).unwrap();
        recv(&mut brain, "input.text.append");
        let mut waits = vec![];
        for i in 0..6 {
            recv(&mut brain, ev::FRAME_META);
            let batch = json!({"cmds": [{"cmd_id": format!("c_{i}"), "line": "click 10 20", "frame_seq": 1}]});
            brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 10 + i, &batch)).unwrap();
            recv(&mut brain, ev::COMMAND_RESULTS);
            let acknowledged = Instant::now();
            recv(&mut brain, ev::FRAME_META);
            waits.push(acknowledged.elapsed());
        }
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        println!("from a command's result to the next frame: {waits:?}");
        // The soonest: a busy PC can hold up any one of them.
        assert!(waits.iter().min().unwrap() < &Duration::from_millis(180), "{waits:?}");
    }

    /// A screen that each click changes, and that can be compared.
    struct Page(fakes::FakeCapture, Arc<AtomicU64>);
    impl skynet_client_core::backend::Capture for Page {
        fn displays(&self) -> Vec<skynet_client_core::protocol::DisplayInfo> {
            self.0.displays()
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            self.0.display_bounds(display)
        }
        fn windows(&self) -> Vec<skynet_client_core::privacy::WindowInfo> {
            self.0.windows()
        }
        fn grab(
            &mut self,
            display: u32,
            plan: &skynet_client_core::privacy::CapturePlan,
        ) -> Result<skynet_client_core::backend::Frame, String> {
            use skynet_client_core::frame_gate::{COLS, ROWS};
            let mut frame = self.0.grab(display, plan)?;
            frame.grid = Some(vec![40 * self.1.load(Ordering::SeqCst) as u8; COLS * ROWS]);
            Ok(frame)
        }
    }

    /// The brain is told that the screen is at rest soon after a command, not a
    /// second later, and nothing of the kind while nothing was done or Live is on.
    #[test]
    fn the_brain_hears_that_the_screen_is_at_rest() {
        let (transport, mut brain) = mem_pair();
        let (mut transport, page) = (Some(transport), Arc::new(AtomicU64::new(0)));
        let (shown, (seen, notify)) = (page.clone(), seeing());
        let (tx, rx) = channel();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let transport = transport.take().ok_or("one connection in this test")?;
                let mut backends = fakes::backends(None).0;
                backends.capture = Box::new(Page(fakes::FakeCapture::new(), shown.clone()));
                Ok(Parts { transport, backends, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let created = json!({"session": "s_1", "brain": "skynet/0.2"});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brain, "session.create");
        tx.send(Cmd::Ask("click around".into())).unwrap();
        recv(&mut brain, "input.text.append");
        // From the frame that shows a click to the heartbeat after it.
        let rest_after = |brain: &mut MemTransport, i: u64| {
            page.fetch_add(1, Ordering::SeqCst);
            let batch = json!({"cmds": [{"cmd_id": format!("c_{i}"), "line": "click 10 20", "frame_seq": 1}]});
            brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 10 + i, &batch)).unwrap();
            while recv(brain, ev::FRAME_META)["data"]["changed_rect"] == json!([]) {}
            let changed = Instant::now();
            assert_eq!(recv(brain, ev::FRAME_META)["data"]["changed_rect"], json!([]));
            changed.elapsed()
        };
        let told_after: Vec<Duration> = (0..4).map(|i| rest_after(&mut brain, i)).collect();
        // The soonest: a busy PC can hold up any one of them.
        let least = *told_after.iter().min().unwrap();
        assert!((Duration::from_millis(120)..Duration::from_millis(600)).contains(&least), "{told_after:?}");
        // Then nothing until the usual heartbeat.
        let quiet = Instant::now();
        recv(&mut brain, ev::FRAME_META);
        assert!(quiet.elapsed() > Duration::from_millis(700), "{:?}", quiet.elapsed());
        tx.send(Cmd::Live { on: true, speak: false }).unwrap();
        recv(&mut brain, "live.start");
        live_state(&mut brain, json!({"on": true, "provider": "fake-live", "fps": 1, "audio_rate": 24000}));
        assert!(told(&seen, &Event::Live { on: true, error: None }));
        let live = rest_after(&mut brain, 9);
        assert!(live > Duration::from_millis(700), "{live:?}");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// Words that were cut off while a task ran, then a talk without a sound:
    /// its end must not make the brain run the words it still holds.
    #[test]
    fn a_silent_talk_does_not_run_the_words_that_were_cut_off() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Ask("click around".into())).unwrap();
        recv(&mut brain, "input.text.append");
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Said(1, vec![1, 0])).unwrap();
        tx.send(Cmd::Unsaid(1)).unwrap();
        tx.send(Cmd::Talk(2)).unwrap();
        tx.send(Cmd::AudioEnd(2)).unwrap();
        assert_eq!(asked(&mut brain), ["audio 1"]);
        assert!(told(&seen, &Event::Error(NOTHING_HEARD.into())));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    #[test]
    fn a_brain_started_since_begins_with_no_silent_connection() {
        let (seen, notify) = seeing();
        let mut st = Standing::default();
        let at = |url: &str| Target { url: url.into(), ..target() };
        for url in ["a", "a", "b", "b"] {
            no_answer(&at(url), &mut st, &notify, "handshake failed".into());
        }
        let told = || seen.lock().unwrap().iter().filter(|e| matches!(e, Event::BrainSilent(_))).count();
        assert_eq!(told(), 0, "two each");
        no_answer(&at("b"), &mut st, &notify, "handshake failed".into());
        assert_eq!(seen.lock().unwrap().last(), Some(&Event::BrainSilent("b".into())));
    }

    fn seen_times(seen: &Mutex<Vec<Event>>, e: &Event) -> usize {
        seen.lock().unwrap().iter().filter(|x| *x == e).count()
    }

    /// What took the place of the session while Esc was pressed twice.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Switch {
        Prepare,
        Connect,
        /// Asked during a replay: the user's own session comes back first.
        Replay,
    }

    /// Esc twice while one session takes the place of another, seen by the
    /// app's own hook only (`hook`) or by the session that goes, just before:
    /// the request behind the switch never runs, and the next one does.
    fn esc_twice_during(switch: Switch, hook: bool) {
        let n = if switch == Switch::Replay { 3 } else { 2 };
        let (mut transports, mut brains) = brains(n);
        let (seen, notify) = seeing();
        let (tx, rx) = channel();
        let (escapes, press) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (count, by_hook) = (escapes.clone(), press.clone());
        // Without the hook the session that goes is held in one look at the
        // person's input until the switch is queued; the keys come at the next.
        let (held, queued) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let by_client = (press.clone(), held.clone(), queued.clone());
        let session = std::thread::spawn(move || {
            run_with(rx, notify, Pill::default(), move |_| count.load(Ordering::SeqCst), move |_t| {
                if hook && by_hook.swap(false, Ordering::SeqCst) {
                    escapes.fetch_add(1, Ordering::SeqCst); // while this one opens
                }
                let transport = transports.pop().ok_or("no more connections in this test")?;
                let (press, held, queued) = by_client.clone();
                let monitor: UserMonitor = Box::new(move || {
                    if hook || !press.load(Ordering::SeqCst) {
                        return vec![];
                    }
                    if !held.swap(true, Ordering::SeqCst) {
                        assert!(until(|| queued.load(Ordering::SeqCst)));
                        return vec![];
                    }
                    press.store(false, Ordering::SeqCst);
                    let key = |t| UserEvent { kind: UserEventKind::KeyDown { escape: true }, tag: 0, t };
                    vec![key(10.0), key(10.3)]
                });
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: Some(monitor), binding: None, overlay: None, clipboard: None })
            })
        });
        let guide = || Target { mode: Mode::Guide, ..target() };
        tx.send(Cmd::Connect(guide())).unwrap();
        recv(&mut brains[0], "session.create");
        let last = n - 1;
        if switch == Switch::Replay {
            tx.send(Cmd::Replay("open the notes".into())).unwrap();
            recv(&mut brains[1], "session.create");
            assert!(asked(&mut brains[1]).iter().any(|a| a.contains("open the notes")));
        }
        press.store(true, Ordering::SeqCst);
        assert!(hook || until(|| held.load(Ordering::SeqCst)));
        match switch {
            Switch::Prepare => tx.send(Cmd::Prepare(Box::new(move || Ok(Some(guide()))))).unwrap(),
            Switch::Connect => tx.send(Cmd::Connect(guide())).unwrap(),
            Switch::Replay => {}
        }
        tx.send(Cmd::Ask("delete it".into())).unwrap();
        std::thread::sleep(PASSED_ON);
        queued.store(true, Ordering::SeqCst);
        recv(&mut brains[last], "session.create");
        assert!(told(&seen, &Event::EndTalk), "{switch:?}, hook {hook}");
        let sent = asked(&mut brains[last]);
        assert!(sent.is_empty(), "{switch:?}, hook {hook}: {sent:?}");
        // (Seen by the session that goes, it may be a request asked for since.)
        tx.send(Cmd::Ask("look at the notes".into())).unwrap();
        assert_eq!(asked(&mut brains[last]), ["input.text.append: look at the notes"], "{switch:?}, hook {hook}");
        assert_eq!(seen_times(&seen, &Event::EndTalk), 1, "{switch:?}, hook {hook}: one stop");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    #[test]
    fn esc_twice_while_the_brain_or_a_mode_changes_drops_what_waits_behind_it() {
        esc_twice_during(Switch::Prepare, true);
        esc_twice_during(Switch::Connect, true);
    }

    #[test]
    fn esc_twice_while_the_users_session_comes_back_after_a_replay_drops_the_request() {
        esc_twice_during(Switch::Replay, true);
    }

    /// Without the app's hook (Windows refused it).
    #[test]
    fn esc_twice_just_before_a_switch_is_asked_of_the_session_that_goes() {
        esc_twice_during(Switch::Prepare, false);
        esc_twice_during(Switch::Connect, false);
    }

    /// The connection is made again, the brain takes its time, and a request
    /// waits for it: Esc twice drops it though no session is there.
    #[test]
    fn esc_twice_without_a_session_drops_the_request_that_waits() {
        let (mut transports, mut brains) = brains(1);
        let (seen, notify) = seeing();
        let (tx, rx) = channel();
        let (escapes, count, queue) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicUsize::new(0)), tx.clone());
        let e2 = escapes.clone();
        let session = std::thread::spawn(move || {
            run_with(rx, notify, Pill::default(), move |_| e2.load(Ordering::SeqCst), move |_t| {
                if count.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err("no brain".into());
                }
                queue.send(Cmd::Ask("delete it".into())).unwrap();
                std::thread::sleep(PASSED_ON);
                escapes.fetch_add(1, Ordering::SeqCst);
                let transport = transports.pop().ok_or("one connection in this test")?;
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brains[0], "session.create");
        assert!(told(&seen, &Event::Error(DROPPED.into())), "no connection follows that a note would wait for");
        assert!(asked(&mut brains[0]).is_empty());
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// The microphone does not know yet that a panic ended its talk: what
    /// still comes of it is no talk for the session that follows.
    #[test]
    fn after_a_panic_the_tail_of_a_talk_is_not_a_new_one() {
        let (mut transports, mut brains) = brains(2);
        let (_seen, notify) = seeing();
        let (tx, rx) = channel();
        let fail = Arc::new(AtomicBool::new(false));
        let (f2, queue) = (fail.clone(), tx.clone());
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let transport = transports.pop().ok_or("two connections in this test")?;
                let (f3, queue) = (f2.clone(), queue.clone());
                let monitor: UserMonitor = Box::new(move || {
                    if f3.swap(false, Ordering::SeqCst) {
                        queue.send(Cmd::Connect(target())).unwrap(); // connects at once
                        panic!("a panic this test asked for");
                    }
                    vec![]
                });
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: Some(monitor), binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Said(1, vec![1, 0])).unwrap();
        assert_eq!(asked(&mut brains[0]), ["audio 1"]);
        fail.store(true, Ordering::SeqCst);
        recv(&mut brains[1], "session.create");
        tx.send(Cmd::Said(1, vec![2, 0])).unwrap();
        tx.send(Cmd::AudioEnd(1)).unwrap();
        assert!(asked(&mut brains[1]).is_empty());
        tx.send(Cmd::Talk(2)).unwrap();
        tx.send(Cmd::Said(2, vec![3, 0])).unwrap();
        tx.send(Cmd::AudioEnd(2)).unwrap();
        assert_eq!(asked(&mut brains[1]), ["audio 3", "input.audio.end"]);
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// Stop after the keys came up, before the microphone's thread has handed
    /// over what was said: none of it is a request.
    #[test]
    fn a_stop_ends_a_talk_whose_words_are_still_on_their_way() {
        let (tx, seen, mut brain, session) = connected();
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Stop).unwrap();
        tx.send(Cmd::Said(1, vec![1, 0])).unwrap();
        tx.send(Cmd::AudioEnd(1)).unwrap();
        assert!(!asked(&mut brain).iter().any(|a| a.starts_with("audio") || a == "input.audio.end"));
        assert!(told(&seen, &Event::Stopped));
        // The next talk begins while the one before still hands over its last words.
        tx.send(Cmd::Talk(2)).unwrap();
        tx.send(Cmd::Said(2, vec![2, 0])).unwrap();
        tx.send(Cmd::Talk(3)).unwrap();
        tx.send(Cmd::Said(2, vec![3, 0])).unwrap();
        tx.send(Cmd::AudioEnd(2)).unwrap();
        tx.send(Cmd::Said(3, vec![4, 0])).unwrap();
        tx.send(Cmd::AudioEnd(3)).unwrap();
        assert_eq!(asked(&mut brain), ["audio 2", "audio 3", "input.audio.end", "audio 4", "input.audio.end"]);
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    #[test]
    fn only_words_the_person_typed_go_back_to_the_field() {
        assert_eq!(Event::NotSent("save it".into()).gives_back(), Some("save it"));
        assert_eq!(Event::NotSent(crate::onboarding::TRY_TEXT.into()).gives_back(), None, "setup's own request");
        assert_eq!(Event::Error("no brain".into()).gives_back(), None);
    }

    /// A password with a quote, a backslash or both, learned and then typed
    /// into an ordinary field: a command line spells it with escapes, and the
    /// dots stand for it there as well.
    #[test]
    fn a_learned_password_is_masked_as_a_line_spells_it() {
        for password in ["hun\"ter", "hun\\ter", "h\\\"unter", "hunter2"] {
            let line = format!("type \"{}\"", crate::userfile::in_line(password));
            assert_eq!(typed_text(&line).as_deref(), Some(password));
            let refused = result("c1", Some(skynet_client_core::protocol::SECURE_FIELD_KEYS));
            let mut s = Secrets::default();
            assert_eq!(s.learn(&line, None, Some(&refused), None), [password]);
            let shown = format!("type \"{PASSWORD_MASK}\"");
            assert_eq!(s.scrub_line(&line), shown, "the step line");
            assert_eq!(s.scrub(&format!("log in with {password} now")), format!("log in with {PASSWORD_MASK} now"));
            // (`brain error` in app.log.)
            assert_eq!(s.scrub_out(&format!("denied: {line}"), &Lines::new()), format!("denied: {shown}"));
            assert_eq!(*s.known.lock().unwrap(), [password], "and the pill knows it");
            s.follow(Some("another"));
            assert!(s.known.lock().unwrap().is_empty());
        }
        // Held with its Enter: not inside other words.
        let mut s = Secrets::default();
        s.hold("type \"files\\n\"");
        let words = "could not open the profiles folder";
        assert_eq!(s.scrub_out(words, &Lines::new()), words);
        assert_eq!(s.scrub_out("denied: \"files\"", &Lines::new()), format!("denied: \"{PASSWORD_MASK}\""));
        // Held only, and short: where the words name it.
        let mut s = Secrets::default();
        s.hold("type \"a\\\"b\"");
        assert_eq!(s.scrub_out("denied: type \"a\\\"b\"", &Lines::new()), format!("denied: type \"{PASSWORD_MASK}\""));
    }

    /// `first` typed after a yes to its `reason`, then `second` after a yes to
    /// "this sends a message": the text of both pills, and all the UI was told.
    fn two_pills(reason: &str, first: &str, second: &str) -> (Vec<String>, String) {
        let (mut transports, mut brains) = brains(1);
        let (seen, notify) = seeing();
        let (tx, rx) = channel();
        let pill = Pill::default();
        let (p2, input) = (pill.clone(), SharedInput::default());
        let session = std::thread::spawn(move || {
            run(rx, notify, p2, move |_t| {
                let transport = transports.pop().ok_or("one connection in this test")?;
                let mut backends = fakes::backends(None).0;
                backends.input = Box::new(input.clone());
                Ok(Parts { transport, backends, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(drive_target(true))).unwrap();
        recv(&mut brains[0], "session.create");
        tx.send(Cmd::Ask("log in".into())).unwrap();
        recv(&mut brains[0], "input.text.append");
        let mut n = 1;
        let mut say = |brain: &mut MemTransport, kind: &str, data: Value| {
            n += 1;
            brain.send_text(encode(kind, Some("s_1"), 1.0, n, &data)).unwrap();
        };
        let answered = std::thread::spawn({
            let pill = pill.clone();
            move || {
                let mut shown = vec![];
                let end = Instant::now() + Duration::from_secs(20);
                while shown.len() < 2 && Instant::now() < end {
                    if let Some(s) = pill.shown().filter(|s| shown.last().is_none_or(|(id, _)| *id != s.id)) {
                        std::thread::sleep(Duration::from_millis(700)); // Allow counts from half a second on
                        pill.answer(s.id, true);
                        shown.push((s.id, s.summary.clone()));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                shown.into_iter().map(|(_, text)| text).collect::<Vec<_>>()
            }
        });
        let brain = &mut brains[0];
        for (i, (reason, line)) in [(reason, first), ("this sends a message", second)].into_iter().enumerate() {
            let id = format!("c_{i}");
            say(brain, ev::SAFETY_FINISHED, json!({"cmd_id": id, "outcome": "confirm", "reason": reason}));
            say(brain, "confirm.request", json!({"confirm_id": format!("k_{i}"), "cmd_id": id, "summary": line, "countdown_s": 60}));
            assert_eq!(recv(brain, "confirm.reply")["data"]["approved"], true);
            say(brain, ev::COMMANDS, json!({"cmds": [{"cmd_id": id, "line": line, "frame_seq": 1, "secure_ok": i == 0}]}));
            assert_eq!(recv(brain, ev::COMMAND_RESULTS)["data"]["results"][0]["ok"], true);
        }
        let shown = answered.join().unwrap();
        assert_eq!(shown.len(), 2);
        let ran = |s: &Event| matches!(s, Event::Step { .. });
        assert!(until(|| seen.lock().unwrap().iter().filter(|e| ran(e)).count() == 2));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let told = format!("{:?}", seen.lock().unwrap());
        (shown, told)
    }

    /// The same in a session: the pill, the planned line and the step.
    #[test]
    fn the_pill_and_the_step_never_show_a_learned_password() {
        let password = "a \\long\" password that the pill would shorten, at 60 characters or so";
        let line = format!("type \"{}\"", crate::userfile::in_line(password));
        let (shown, told) = two_pills(skynet_client_core::protocol::CONFIRM_SECURE_ENTRY, &line, &line);
        assert!(shown[1].contains(PASSWORD_MASK), "{shown:?}");
        let told = format!("{shown:?} {told}");
        assert!(!told.contains("long") && !told.contains("shorten"), "{told}");
    }

    /// Typed after "could not check", it is not known to be a password: the
    /// person sees what they approve next in full. The records stay masked.
    #[test]
    fn a_pill_shows_a_text_that_only_may_be_a_password() {
        let (shown, told) = two_pills(CONFIRM_SECURE_UNCHECKED, "type \"100\"", "type \"pay 100 to Sam\"");
        assert!(shown[1].contains("pay 100 to Sam"), "{shown:?}");
        assert!(!told.contains("pay 100") && told.contains(&format!("pay {PASSWORD_MASK} to Sam")), "{told}");
    }

    /// The Enter typed with it, and the other quote.
    #[test]
    fn a_learned_password_is_masked_however_a_line_spells_it() {
        let refused = result("c1", Some(skynet_client_core::protocol::SECURE_FIELD_KEYS));
        let shown = format!("type \"{PASSWORD_MASK}\"");
        let mut s = Secrets::default();
        assert_eq!(s.learn("type \"hunter2\\n\"", None, Some(&refused), None), ["hunter2\n"]);
        assert_eq!(s.scrub_line("type \"hunter2\\n\""), shown);
        assert_eq!(s.scrub_line("type \"hunter2\""), shown, "without the Enter");
        assert_eq!(s.scrub("log in with hunter2"), format!("log in with {PASSWORD_MASK}"));
        let mut s = Secrets::default();
        assert_eq!(s.learn("type \"it's\\\"me\"", None, Some(&refused), None), ["it's\"me"]);
        for line in ["type 'it\\'s\"me'", "type \"it\\'s\\\"me\"", "type 'it\\'s\\\"me'", "type \"it's\\\"me\""] {
            let out = s.scrub_line(line);
            assert!(out.contains(PASSWORD_MASK) && !out.contains("it"), "{line}: {out}");
        }
        assert_eq!(s.scrub_line("type \"it is me\""), "type \"it is me\"");
    }

    /// The pointer goes to the brain with the request it was sampled for, and
    /// with no other.
    #[test]
    fn a_request_goes_with_where_the_pointer_was_when_it_was_asked() {
        let (mut transports, mut brains) = (vec![], vec![]);
        let (transport, mut brain) = mem_pair();
        let created = json!({"session": "s_1", "brain": "b", "request_pointer": true});
        brain.send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created)).unwrap();
        transports.push(transport);
        brains.push(brain);
        let (_seen, notify) = seeing();
        let (tx, rx) = channel();
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                let transport = transports.pop().ok_or("one connection in this test")?;
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        let at = PointerAt { x: 30.0, y: 40.0, owner: None };
        tx.send(Cmd::Connect(target())).unwrap();
        tx.send(asked_now(pointing(Some(at), Cmd::Ask("click".into())))).unwrap();
        assert_eq!(recv(&mut brains[0], ev::INPUT_TEXT_APPEND)["data"]["pointer"], json!({"x": 30.0, "y": 40.0}));
        tx.send(Cmd::Ask("go back".into())).unwrap();
        assert_eq!(recv(&mut brains[0], ev::INPUT_TEXT_APPEND)["data"], json!({"text": "go back"}));
        tx.send(Cmd::Talk(1)).unwrap();
        tx.send(Cmd::Said(1, vec![1, 0])).unwrap();
        tx.send(pointing(Some(at), Cmd::AudioEnd(1))).unwrap();
        assert_eq!(recv(&mut brains[0], ev::INPUT_AUDIO_END)["data"], json!({"pointer": {"x": 30.0, "y": 40.0}}));
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// Esc twice while the mode changes, and then a new request, all before the
    /// session is open: the one from before is dropped, the new one runs.
    #[test]
    fn a_request_made_after_esc_twice_runs_though_the_session_is_still_opening() {
        let (mut transports, mut brains) = brains(1);
        let (seen, notify) = seeing();
        let (tx, rx) = channel();
        let (escapes, queue) = (Arc::new(AtomicU64::new(0)), tx.clone());
        let count = escapes.clone();
        let session = std::thread::spawn(move || {
            run_with(rx, notify, Pill::default(), move |_| count.load(Ordering::SeqCst), move |_t| {
                queue.send(Cmd::Ask("delete it".into())).unwrap();
                std::thread::sleep(PASSED_ON);
                escapes.fetch_add(1, Ordering::SeqCst);
                // Sent before the keys, passed on after them.
                queue.send(Cmd::At(0, Box::new(Cmd::Ask("delete it too".into())))).unwrap();
                queue.send(Cmd::Ask("open the calendar".into())).unwrap();
                queue.send(Cmd::Talk(1)).unwrap();
                std::thread::sleep(PASSED_ON);
                let transport = transports.pop().ok_or("one connection in this test")?;
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(target())).unwrap();
        recv(&mut brains[0], "session.create");
        assert_eq!(asked(&mut brains[0]), ["input.text.append: open the calendar"]);
        assert_eq!(seen_times(&seen, &Event::Error(DROPPED.into())), 0, "the last request does run");
        assert_eq!(seen_times(&seen, &Event::EndTalk), 0, "the talk that began since goes on");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }

    /// The user's own session panics as it comes back after a replay: the
    /// one that follows is still theirs, not the replay's dry run.
    #[test]
    fn a_panic_after_a_replay_keeps_the_users_mode() {
        let (mut transports, mut brains) = brains(3);
        let (_seen, notify) = seeing();
        let (tx, rx) = channel();
        let tries = AtomicUsize::new(0);
        let session = std::thread::spawn(move || {
            run(rx, notify, Pill::default(), move |_t| {
                if tries.fetch_add(1, Ordering::SeqCst) == 2 {
                    panic!("a panic this test asked for");
                }
                let transport = transports.pop().ok_or("three connections in this test")?;
                Ok(Parts { transport, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None, clipboard: None })
            })
        });
        tx.send(Cmd::Connect(Target { mode: Mode::Guide, ..target() })).unwrap();
        assert_eq!(recv(&mut brains[0], "session.create")["data"]["mode"], "guide");
        tx.send(Cmd::Replay("open the notes".into())).unwrap();
        assert_eq!(recv(&mut brains[1], "session.create")["data"]["mode"], "dry-run");
        tx.send(Cmd::Ask("save it".into())).unwrap();
        assert_eq!(recv(&mut brains[2], "session.create")["data"]["mode"], "guide");
        assert!(asked(&mut brains[2]).is_empty());
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
    }
}
