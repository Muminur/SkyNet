//! The app's session with its brain, on a thread of its own: the core
//! `Client` against the supervised brain, with the UI's requests (ask, stop,
//! connect) coming in and what the user should see (label, tasks, replies,
//! errors, the confirm pill) going out.
//!
//! Frames are captured only while a request runs (and right before it is
//! sent), so nothing is shared while SkyNet sits idle in the tray.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use skynet_client_core::backend::Backends;
use skynet_client_core::displays::DisplayRule;
use skynet_client_core::privacy::{CaptureScope, TargetBinding};
use skynet_client_core::protocol::{BrainEvent, ClockReport, Mode};
use skynet_client_core::safety::ConfirmPolicy;
use skynet_client_core::session::UserMonitor;
use skynet_client_core::transport::Transport;
use skynet_client_core::{Client, ClientConfig};

use crate::history::{Step, TaskUpdate};
use crate::pill::{Pill, wait_s};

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

/// How often a running request looks at the screen (as on macOS, at most
/// four frames a second); unchanged frames are not sent again (`FrameGate`).
const FRAME_EVERY: Duration = Duration::from_millis(250);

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
    /// Microphone audio, PCM16 24 kHz mono (push to talk or Live).
    Audio(Vec<u8>),
    /// The push to talk ended.
    AudioEnd,
    /// Live mode on or off; `speak`: the model answers aloud.
    Live { on: bool, speak: bool },
    /// The planner context for `memory.set` ("" clears it): sent now when
    /// connected, and again at the start of every later session.
    Memory(String),
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    pub id: String,
    pub title: String,
    pub state: String,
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
    Tasks(Vec<TaskRow>),
    Said(String),
    Error(String),
    /// The command lines of a batch the brain sent (in dry-run: what it
    /// would do; nothing was clicked).
    Planned(Vec<String>),
    /// The confirm pill has something to show (read it from the `Pill`).
    Confirm,
    /// The agent's voice, PCM16 24 kHz mono, to play.
    Voice(Vec<u8>),
    /// Live mode turned on or off (with why, when it failed).
    Live { on: bool, error: Option<String> },
    /// What was heard (`user`) or said (`agent`) in Live mode.
    Transcript { role: String, text: String, last: bool },
    /// Live mode: the person (`user`) or SkyNet (`agent`) started or stopped
    /// speaking; `interrupted`: SkyNet was talked over (its voice stops).
    Activity { who: String, active: bool, interrupted: bool },
    /// Stop or Esc twice: whatever SkyNet is saying stops too.
    Stopped,
    /// Every `task.updated`, in full, for History and Memory.
    Task(TaskUpdate),
    /// A command finished (for History).
    Step { session: String, step: Step },
    /// A command's clocks added up, in ms (for History's log).
    Clock { session: String, cmd_id: String, ms: f64 },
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

/// Why `connect` made no connection.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectError {
    /// The brain (or the OS side) failed: tried again with a growing wait.
    Brain(String),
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
/// (`binding`). `running`: the running apps' exe names and descriptions;
/// `alive`: that process still runs (same pid and start time); `find` binds
/// the app's instance now (`win::find_target`, the topmost window of any
/// instance).
pub fn check_target(
    app: &str,
    running: &[String],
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
            crate::explain::target_missing(app, running)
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

/// Run until `Quit` (or the UI goes away). `connect` opens a connection for
/// a target (real: WebSocket and Windows backends; tests: fakes).
pub fn run<T: Transport>(
    cmds: Receiver<Cmd>,
    notify: Notify,
    pill: Pill,
    mut connect: impl FnMut(&Target) -> Result<Parts<T>, ConnectError>,
) {
    let mut client: Option<Client<T>> = None;
    // The last Prepare's resolver: a reconnect asks it again for the brain's
    // port, so a brain that died is started again. None after a bare Connect.
    let mut prepared: Option<Prepare> = None;
    let mut preparing: Option<Prepare> = None;
    // Background's app is not there: (app, why). No retries until a new
    // Prepare or Connect.
    let mut missing: Option<(String, String)> = None;
    let mut target: Option<Target> = None;
    let mut tasks: BTreeMap<String, TaskRow> = BTreeMap::new();
    let mut busy = false;
    let mut live = crate::live::Link::default();
    let mut last_frame = Instant::now();
    let mut memory = String::new();
    // Command lines by id, and how many of the client's results were reported.
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    let mut reported = 0usize;
    // During a History replay: the user's own target, and when to go back.
    let mut restore: Option<Target> = None;
    let mut restore_at: Option<Instant> = None;
    // Without a session but with a target: when to connect again, and the
    // wait after that one.
    let mut retry_at: Option<Instant> = None;
    let mut retry_wait = RETRY_FIRST;
    loop {
        // The UI's requests first; wait a little when there is no session.
        let wait = if client.is_some() { Duration::ZERO } else { Duration::from_millis(200) };
        let cmd = match cmds.recv_timeout(wait) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // Mode changes must retire the previous connection, including a
        // pending replay or retry, before a new Live request can reach it.
        let cmd = match cmd {
            Some(Cmd::Prepare(prepare)) => {
                pill.dismiss();
                if live.end() {
                    if let Some(c) = client.as_mut() {
                        let _ = c.live_stop();
                    }
                    notify(Event::Live { on: false, error: None });
                }
                drop(client.take());
                (target, restore, restore_at, retry_at) = (None, None, None, None);
                (busy, lines, reported) = (false, BTreeMap::new(), 0);
                (prepared, missing) = (None, None);
                tasks.clear();
                match prepare() {
                    Ok(Some(t)) => {
                        preparing = Some(prepare); // kept by the Connect below
                        Some(Cmd::Connect(t))
                    }
                    result => {
                        notify(Event::Tasks(vec![]));
                        if let Err(e) = result {
                            notify(Event::Disconnected(e));
                        } else {
                            notify(Event::Label("Choose app".into()));
                        }
                        continue;
                    }
                }
            }
            other => other,
        };
        // More microphone audio is probably queued: take it before waiting.
        let audio = matches!(cmd, Some(Cmd::Audio(_)));
        // Asked, talked or Live during a replay: that is for the user's own
        // mode, which comes back first.
        if matches!(cmd, Some(Cmd::Ask(_) | Cmd::Audio(_) | Cmd::Live { on: true, .. }))
            && let Some(user) = restore.take()
        {
            reopen(&user, &mut client, &memory, &notify, &pill, &mut connect, &mut live, &mut missing);
            (busy, lines, reported, restore_at) = (false, BTreeMap::new(), 0, None);
            tasks.clear();
            target = Some(user);
        }
        // A capture found Background's app closed under this session.
        let mut gone = false;
        match cmd {
            Some(Cmd::Prepare(_)) => unreachable!("resolved before dispatch"),
            Some(Cmd::Quit) => {
                if live.end()
                    && let Some(c) = client.as_mut()
                {
                    let _ = c.live_stop();
                }
                return;
            }
            Some(Cmd::Connect(t)) => {
                (retry_at, retry_wait) = (None, RETRY_FIRST);
                (prepared, missing) = (preparing.take(), None);
                reopen(&t, &mut client, &memory, &notify, &pill, &mut connect, &mut live, &mut missing);
                (busy, lines, reported) = (false, BTreeMap::new(), 0);
                tasks.clear();
                target = Some(t);
                (restore, restore_at) = (None, None); // the user's choice wins over a replay
            }
            Some(Cmd::Replay(text)) => match replay_start(busy, target.as_ref(), client.is_some()) {
                Err(e) => notify(Event::Error(e)),
                Ok(dry) => {
                    if let Some(dry) = dry {
                        reopen(&dry, &mut client, &memory, &notify, &pill, &mut connect, &mut live, &mut missing);
                        (lines, reported) = (BTreeMap::new(), 0);
                        tasks.clear();
                        if let Some(user) = target.replace(dry).filter(|u| u.mode != Mode::DryRun) {
                            restore = Some(user);
                        }
                    }
                    let sent = match client.as_mut() {
                        None => Err(None), // `open` said why
                        Some(c) => {
                            c.choose_display();
                            c.capture_once().and_then(|_| c.send_replay(&text)).map_err(Some)
                        }
                    };
                    match sent {
                        Ok(()) => {
                            busy = true;
                            last_frame = Instant::now();
                            restore_at = None; // back once this one has run
                        }
                        Err(e) => {
                            if let Some(e) = e {
                                notify(Event::Error(e));
                            }
                            if restore.is_some() {
                                restore_at = Some(Instant::now()); // nothing runs: back now
                            }
                        }
                    }
                }
            },
            Some(Cmd::Ask(text)) => match client.as_mut() {
                None => notify(Event::Error(no_session(&missing, target.is_some()))),
                Some(c) => {
                    // The monitor the user works on now (or the app's).
                    c.choose_display();
                    let from = c.log.len();
                    let frame = c.capture_once();
                    crate::applog::line(&format!("asked: frame {frame:?}, client log {:?}", &c.log[from..]));
                    // The app is gone: a request would run blind.
                    gone = c.target_gone();
                    let sent = if gone { Ok(()) } else { frame.and_then(|_| c.send_text(&text)) };
                    match sent {
                        Ok(()) => {
                            busy = true;
                            last_frame = Instant::now();
                        }
                        Err(e) => notify(Event::Error(e)),
                    }
                }
            },
            Some(Cmd::Audio(pcm)) => {
                // A failed chunk is not reported 25 times a second: a broken
                // connection shows up on the next pump.
                if let Some(c) = client.as_mut()
                    && !live.drops_audio()
                {
                    let _ = c.send_audio(&pcm);
                }
            }
            Some(Cmd::AudioEnd) => match client.as_mut() {
                None => notify(Event::Error(no_session(&missing, target.is_some()))),
                Some(c) => {
                    // The monitor the user works on now (or the app's), then
                    // the frame the brain plans on, before the words.
                    c.choose_display();
                    let from = c.log.len();
                    let frame = c.capture_once();
                    crate::applog::line(&format!("talk ended: frame {frame:?}, client log {:?}", &c.log[from..]));
                    gone = c.target_gone();
                    let sent = if gone { Ok(()) } else { frame.and_then(|_| c.audio_end()) };
                    match sent {
                        Ok(()) => {
                            busy = true;
                            last_frame = Instant::now();
                        }
                        Err(e) => notify(Event::Error(e)),
                    }
                }
            },
            Some(Cmd::Live { on, speak }) => match client.as_mut() {
                None if on => {
                    let why = no_session(&missing, target.is_some());
                    notify(Event::Live { on: false, error: Some(why) });
                }
                None => {}
                Some(c) if live.ask(on) => {
                    // The brain's own Live model (Settings > Live model).
                    let r = if on {
                        c.choose_display();
                        let frame = c.capture_once();
                        gone = c.target_gone();
                        if gone { Ok(()) } else { frame.and_then(|_| c.live_start(None, speak)) }
                    } else {
                        c.live_stop()
                    };
                    last_frame = Instant::now();
                    if let Err(e) = r {
                        live.end();
                        notify(Event::Live { on: false, error: Some(e) });
                    }
                }
                Some(_) => {}
            },
            Some(Cmd::Memory(text)) => {
                memory = text;
                if let Some(c) = client.as_mut()
                    && let Err(e) = c.set_memory(&memory)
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
            }
            None => {}
        }
        if gone {
            park(&mut client, &target, &mut missing, &notify, &mut live);
            busy = false;
            continue;
        }
        // A replay has run: the user's own mode again.
        if restore_at.is_some_and(|at| Instant::now() >= at)
            && let Some(user) = restore.take()
        {
            reopen(&user, &mut client, &memory, &notify, &pill, &mut connect, &mut live, &mut missing);
            (busy, lines, reported, restore_at) = (false, BTreeMap::new(), 0, None);
            tasks.clear();
            target = Some(user);
        }
        // The connection was lost (or never made): try again, with a
        // growing wait, as long as there is a target. A new target resets it.
        // Each try resolves the brain again (`Prepare`), so a brain that died
        // is started again and its new port used. Background's app missing
        // is not the brain's fault: nothing is tried until the person acts.
        if client.is_none()
            && missing.is_none()
            && let Some(t) = target.clone()
        {
            let now = Instant::now();
            match retry_at {
                None => retry_at = Some(now + retry_wait),
                Some(at) if now >= at => {
                    let fresh = match prepared.as_ref().map(|p| p()) {
                        None | Some(Ok(None)) => Ok(t),
                        Some(Ok(Some(new))) => Ok(Target { url: new.url, ..t }),
                        Some(Err(e)) => Err(e),
                    };
                    client = match fresh {
                        Ok(t) => {
                            let c = open(&t, &notify, &pill, &mut connect, &mut missing);
                            target = Some(t);
                            c
                        }
                        Err(e) => {
                            notify(Event::Disconnected(e));
                            None
                        }
                    };
                    if client.is_some() {
                        send_memory(&mut client, &memory, &notify);
                        (busy, lines, reported) = (false, BTreeMap::new(), 0);
                        tasks.clear();
                        notify(Event::Tasks(vec![]));
                        (retry_at, retry_wait) = (None, RETRY_FIRST);
                    } else {
                        retry_wait = next_retry(retry_wait);
                        retry_at = Some(now + retry_wait);
                    }
                }
                Some(_) => {}
            }
        }
        let Some(c) = client.as_mut() else { continue };
        // Live streams the microphone: never sit on its chunks for long.
        let wait = if audio { Duration::ZERO } else if live.on() { Duration::from_millis(20) } else { Duration::from_millis(100) };
        let step = (|| -> Result<Option<BrainEvent>, String> {
            c.poll_user()?;
            c.pump(wait)
        })();
        match step {
            Ok(Some(ev)) => match ev {
                BrainEvent::Label(l) => notify(Event::Label(l.label)),
                BrainEvent::Say(s) => notify(Event::Said(s.text)),
                BrainEvent::Error(e) => {
                    crate::applog::line(&format!("brain error {}: {}", e.code, e.message));
                    // Nothing heard, nothing to do: frames stop with the request.
                    busy = tasks.values().any(|r| r.state == "active");
                    notify(Event::Error(e.message))
                }
                BrainEvent::Commands(batch) => {
                    notify(Event::Planned(batch.cmds.iter().map(|c| c.line.clone()).collect()));
                    lines.extend(batch.cmds.into_iter().map(|w| (w.cmd_id, w.line)));
                }
                BrainEvent::TaskUpdated(t) => {
                    let id = match &t.task_id {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    notify(Event::Task(TaskUpdate {
                        session: c.session.clone().unwrap_or_default(),
                        task_id: id.clone(),
                        title: t.title.clone(),
                        state: t.state.clone(),
                        origin: t.origin.clone(),
                        notes: task_notes(t.notes.as_ref()),
                        mode: target.as_ref().map(|t| t.mode.as_str().to_string()).unwrap_or_default(),
                    }));
                    tasks.insert(id.clone(), TaskRow { id, title: t.title, state: t.state });
                    busy = tasks.values().any(|r| r.state == "active");
                    notify(Event::Tasks(tasks.values().rev().take(20).cloned().collect()));
                    if restore.is_some() {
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
                report_steps(c, &mut lines, &mut reported, &notify);
                client = None;
                busy = false;
                if live.end() {
                    notify(Event::Live { on: false, error: None });
                }
                notify(Event::Disconnected(format!("Lost the connection to the brain ({e}). Reconnecting…")));
                if restore.is_some() {
                    restore_at = Some(Instant::now()); // a lost replay: the user's mode again
                }
                continue;
            }
        }
        report_steps(c, &mut lines, &mut reported, &notify);
        while let Some(pcm) = c.voice.pop_front() {
            notify(Event::Voice(pcm));
        }
        while let Some((kind, data)) = c.events.pop_front() {
            match kind.as_str() {
                "live.state" => {
                    let error = data["error"].as_str().map(str::to_string);
                    if let Some((on, error)) = live.state(data["on"].as_bool().unwrap_or(false), error) {
                        notify(Event::Live { on, error });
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
                _ => {}
            }
        }
        if c.stopped() {
            // Esc twice ends this session for good (and Live with it, at the
            // brain too): start a fresh one.
            if live.end() {
                notify(Event::Live { on: false, error: None });
            }
            notify(Event::Stopped);
            notify(Event::Label("Stopped".into()));
            client = None;
            busy = false;
            if let Some(user) = restore.take() {
                // Stopped during a replay: the fresh session is the user's own.
                (target, restore_at) = (Some(user), None);
            }
            if let Some(t) = &target {
                client = open(t, &notify, &pill, &mut connect, &mut missing);
                send_memory(&mut client, &memory, &notify);
                (lines, reported) = (BTreeMap::new(), 0);
            }
            continue;
        }
        if (busy || live.on()) && last_frame.elapsed() >= FRAME_EVERY {
            if let Err(e) = c.capture_once() {
                notify(Event::Error(e));
            }
            last_frame = Instant::now();
            if c.target_gone() {
                report_steps(c, &mut lines, &mut reported, &notify);
                park(&mut client, &target, &mut missing, &notify, &mut live);
                busy = false;
            }
        }
    }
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
fn park<T: Transport>(
    client: &mut Option<Client<T>>,
    target: &Option<Target>,
    missing: &mut Option<(String, String)>,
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
    let app = target.as_ref().and_then(|t| t.app.clone()).unwrap_or_default();
    let why = "it was closed".to_string();
    *missing = Some((app.clone(), why.clone()));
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
#[allow(clippy::too_many_arguments)]
fn reopen<T: Transport>(
    t: &Target,
    client: &mut Option<Client<T>>,
    memory: &str,
    notify: &Notify,
    pill: &Pill,
    connect: &mut impl FnMut(&Target) -> Result<Parts<T>, ConnectError>,
    live: &mut crate::live::Link,
    missing: &mut Option<(String, String)>,
) {
    if live.end() {
        notify(Event::Live { on: false, error: None }); // a new session starts without it
    }
    drop(client.take());
    notify(Event::Tasks(vec![]));
    *client = open(t, notify, pill, connect, missing);
    send_memory(client, memory, notify);
}

/// The client's results not reported yet, as History steps.
fn report_steps<T: Transport>(
    c: &Client<T>,
    lines: &mut BTreeMap<String, String>,
    reported: &mut usize,
    notify: &Notify,
) {
    let session = c.session.clone().unwrap_or_default();
    for r in c.results.iter().skip(*reported) {
        let line = lines.remove(&r.cmd_id).unwrap_or_default();
        let step = Step { cmd_id: r.cmd_id.clone(), line, ok: r.ok, error: r.error.clone(), ms: None };
        notify(Event::Step { session: session.clone(), step });
    }
    *reported = c.results.len();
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
    notify: &Notify,
    pill: &Pill,
    connect: &mut impl FnMut(&Target) -> Result<Parts<T>, ConnectError>,
    missing: &mut Option<(String, String)>,
) -> Option<Client<T>> {
    let parts = match connect(t) {
        Ok(p) => p,
        Err(ConnectError::Brain(e)) => {
            notify(Event::Disconnected(e));
            return None;
        }
        Err(ConnectError::Target(why)) => {
            let app = t.app.clone().unwrap_or_default();
            *missing = Some((app.clone(), why.clone()));
            notify(Event::TargetMissing { app, why });
            return None;
        }
    };
    *missing = None;
    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.platform = Some(if cfg!(windows) { "windows" } else { "linux" }.into());
    cfg.mode = t.mode;
    cfg.drive_consent = t.mode == Mode::Drive && t.drive_consent;
    cfg.confirm = ConfirmPolicy::Ask;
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
    let (p, n, limit, app) = (pill.clone(), notify.clone(), t.countdown_s, t.app.clone());
    c.set_confirmer(Box::new(move |r| {
        // Plain words for what, where and why; the line only when nothing better exists.
        let said = crate::confirm_text::describe(&r.summary, r.reason.as_deref(), app.as_deref());
        p.ask(&said, wait_s(r.countdown_s, limit), || n(Event::Confirm))
    }));
    match c.start(Duration::from_secs(5)) {
        Ok(created) => {
            notify(Event::Connected { brain: created.brain });
            Some(c)
        }
        Err(e) => {
            notify(Event::Disconnected(e));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc::channel;

    use skynet_client_core::backend::Input;
    use skynet_client_core::fakes;
    use skynet_client_core::plan::{Held, PlannedEvent};
    use skynet_client_core::protocol::{encode, ev};
    use skynet_client_core::safety::{UserEvent, UserEventKind};
    use skynet_client_core::transport::{MemTransport, mem_pair};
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
        // A confirmation: the pill shows it; Now answers yes.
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

    /// A recording input backend the test thread can read (the core's
    /// fakes are single-threaded). Posts nothing anywhere.
    #[derive(Clone, Default)]
    struct SharedInput {
        posted: Arc<Mutex<Vec<String>>>,
        held: Arc<Mutex<Held>>,
    }

    impl Input for SharedInput {
        fn name(&self) -> &'static str {
            "shared-fake"
        }
        fn post(&mut self, events: &[PlannedEvent], mode: Mode, _t: Option<TargetBinding>) -> Result<&'static str, String> {
            assert_eq!(mode, Mode::Drive, "only drive reaches the input backend in these tests");
            for e in events {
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

        // Quitting with a key down lets go of it too.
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
        tx.send(Cmd::Audio(vec![1, 0, 2, 0])).unwrap();
        tx.send(Cmd::AudioEnd).unwrap();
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
        tx.send(Cmd::Audio(vec![0; 960])).unwrap();
        tx.send(Cmd::AudioEnd).unwrap();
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
        for i in 0..30u8 {
            tx.send(Cmd::Audio(vec![i, 0, i, 0])).unwrap();
        }
        // While the audio streams: the label, and an event this app does not know.
        brain.send_text(encode(ev::LABEL_UPDATED, Some("s_1"), 1.0, 2, &json!({"label": "Listening"}))).unwrap();
        brain.send_text(encode("speech.model.progress", Some("s_1"), 1.0, 3, &json!({"percent": 5}))).unwrap();
        tx.send(Cmd::AudioEnd).unwrap();
        recv(&mut brain, "input.audio.end");
        let missing = "The speech model parakeet:v3 is not downloaded. Download it in Settings > Voice.";
        brain.send_text(encode(ev::ERROR, Some("s_1"), 2.0, 4, &json!({"code": "audio", "message": missing}))).unwrap();
        assert!(told(&seen, &Event::Error(missing.into())));
        // Again, with nothing heard.
        tx.send(Cmd::Audio(vec![0; 960])).unwrap();
        tx.send(Cmd::AudioEnd).unwrap();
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
        assert!(matches!(&seen[2], Event::Error(m) if m.contains("not connected")));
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
        assert_eq!(check_target("Notepad", &running, &bound_to(a), live, found(a)), TargetCheck::Bound);
        // Another instance is on top (the person works in it) while the
        // bound one still runs, minimized say: the session stays with its own.
        assert_eq!(check_target("Notepad", &running, &bound_to(a), live, found(b)), TargetCheck::Bound);
        // The bound one was closed and the app opened again: bind again first.
        assert_eq!(check_target("Notepad", &running, &bound_to(a), dead, found(b)), TargetCheck::Rebind);
        // Not bound yet (it was closed when the session started): bind now.
        assert_eq!(check_target("Notepad", &running, &Binding::default(), live, found(a)), TargetCheck::Rebind);
        // Bound to another app: this one binds now.
        let paint = Binding { bound: Some(("Paint".into(), a)), preparing: None };
        assert_eq!(check_target("Notepad", &running, &paint, live, found(a)), TargetCheck::Rebind);
        // Not running: the "open it" guidance, and nothing is bound.
        let closed = check_target("Notepad", &[], &bound_to(a), dead, |_| Err("no open window".into()));
        assert!(matches!(&closed, TargetCheck::Missing(m) if m.starts_with("Notepad isn't open")), "{closed:?}");
        // Running without a window to bind (another desktop): the binder says why.
        let hidden = check_target("Notepad", &running, &bound_to(a), dead, |_| Err("on another virtual desktop".into()));
        assert!(matches!(&hidden, TargetCheck::Missing(m) if m.contains("another virtual desktop")), "{hidden:?}");
        let none = check_target("", &[], &Binding::default(), |_| panic!("no app"), |_| panic!("no app"));
        assert_eq!(none, TargetCheck::Bound, "mode_problem says it");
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
        assert_eq!(check_target("Notepad", &running, &rec, dead, |_| Ok(b)), TargetCheck::Bound);
        // Not for another app.
        assert_eq!(check_target("Paint", &running, &rec, dead, |_| Ok(b)), TargetCheck::Rebind);
        // The connect bound it: the record holds it and nothing is pending.
        let r = rec.choose("Notepad", dead, |_| Ok(b));
        rec.record("Notepad", &r);
        rec.settled("Notepad");
        assert_eq!(rec, Binding { bound: Some(("Notepad".into(), b)), preparing: None });
        assert_eq!(check_target("Notepad", &running, &rec, |t| t == b, |_| Ok(b)), TargetCheck::Bound);
        // A Prepare that failed (no brain) does not leave requests queued forever.
        rec.prepare(Some("Notepad"));
        rec.settled("Notepad");
        assert_eq!(check_target("Notepad", &running, &rec, dead, |_| Ok(a)), TargetCheck::Rebind);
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
        // A replay's dry run (or a reconnect) while `b` is on top: still `a`,
        // and the record is the same afterwards.
        let alive_a = |t: TargetBinding| t == a;
        let r = rec.choose("Notepad", alive_a, |_| Ok(b));
        assert_eq!(r, Ok(a));
        rec.record("Notepad", &r);
        assert_eq!(rec.bound, Some(("Notepad".into(), a)));
        assert_eq!(check_target("Notepad", &[], &rec, alive_a, |_| Ok(b)), TargetCheck::Bound, "no Prepare after the replay");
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
}
