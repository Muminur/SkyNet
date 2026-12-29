//! One client session (`server/session.py`): one app, one task store and at
//! most one acting turn at a time.
//!
//! The connection thread (`server.rs`) reads the socket and calls
//! [`Session::receive`]; a task runs on a job thread of its own
//! (`planner.rs`) and waits for the client's acknowledgements on the
//! session's condition variable. Everything either thread sends goes
//! through one channel back to the connection thread, in order.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skynet_lines::elements::{ElementStore, ElementTable, MAX_ELEMENTS};
use skynet_protocol::brain::{ClientEvent, Incoming, Point, encode_brain};
use skynet_protocol::{FocusKind, ev};
use serde_json::{Map, Value, json};

use crate::clock::SessionClock;
use crate::frames::{Frame, FrameRing};
use crate::gate::TypedLine;
use crate::instant;
use crate::planner;
use crate::provider::{is_demo, scripted};
use crate::tasks::TaskStore;
use crate::{BRAIN_NAME, Config, ids, jpeg, resolve_platform};

pub const MODES: [&str; 4] = ["dry-run", "background", "drive", "guide"];
pub const MAX_MEMORY_CHARS: usize = 2000;
const HEADER: usize = 13;

/// What goes out on the socket.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    Text(String),
    /// A media frame (kind 3: the Live model's voice).
    Binary(Vec<u8>),
    Close(u16, String),
    /// The connection is over: nothing is sent after this.
    End,
}

/// Errors a client event can cause; each becomes an `error` event, and the
/// session stays open.
#[derive(Debug, Clone, PartialEq)]
pub enum EventError {
    /// A scripted planner asked to act outside dry-run (`dry_run_only`).
    DryRunOnly,
    /// The Demo model was picked outside dry-run (`dry_run_only`): it only
    /// shows a plan.
    DemoOnly,
    /// The chosen model needs an API key that is not set (`missing_key`).
    MissingKey(String),
    /// Anything invalid, or the session is busy (`bad_event`).
    Bad(String),
}

impl From<String> for EventError {
    fn from(s: String) -> Self {
        EventError::Bad(s)
    }
}

impl From<&str> for EventError {
    fn from(s: &str) -> Self {
        EventError::Bad(s.into())
    }
}

/// What a Live batch gets while another action holds the turn.
pub const BUSY: &str = "busy: another action is running (task stop to cancel it)";

/// The message of an error, as Python's `str(exc)`.
pub fn event_error_text(e: &EventError) -> String {
    match e {
        EventError::DryRunOnly => DRY_RUN_ONLY.into(),
        EventError::DemoOnly => DEMO_ONLY.into(),
        EventError::MissingKey(m) | EventError::Bad(m) => m.clone(),
    }
}

pub const DRY_RUN_ONLY: &str = "The Demo model is scripted and runs in dry-run only. \
                                Switch to Dry-run, or pick a real model for Background or Drive.";

/// Why the Demo model does nothing in Background, Drive or Guide.
pub const DEMO_ONLY: &str = "The Demo model only shows a plan. Pick a model in Settings to act.";

/// `live.state` code: speech stays on this computer and the selected Live
/// provider is not allowed to hear and see (detail: which one).
pub const LIVE_NEEDS_CONSENT: &str = "live_needs_consent";

/// How long a stop waits for the jobs it cancelled.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// The planning providers a key can be given for, in the order the Demo
/// refusal names them.
const PLAN_KEY_VENDORS: &[&str] = &["openai", "anthropic", "gemini", "openrouter", "deepseek", "groq", "mistral", "vercel"];

/// The Demo refusal's detail: the providers this brain has a key for
/// ("openai,gemini"), their names only. None: no key at all.
pub fn demo_detail(cfg: &Config) -> Option<String> {
    let have: Vec<&str> = PLAN_KEY_VENDORS.iter().copied().filter(|v| cfg.api_key(v).is_some()).collect();
    (!have.is_empty()).then(|| have.join(","))
}

/// A wait was cut short by a stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

pub struct Job {
    pub handle: JoinHandle<()>,
    pub cancel: Arc<AtomicBool>,
}

/// The session state both threads share, under one lock.
pub struct State {
    pub ring: FrameRing,
    pub tasks: TaskStore,
    pub mode: String,
    pub modes: BTreeSet<String>,
    pub consent: bool,
    /// The frame guard tripped and this session was stopped for it.
    pub guard_stopped: bool,
    /// This session presented the owner token of the app that started the
    /// brain (`Hub::is_owner`).
    pub owner: bool,
    published: HashMap<i64, (String, bool, bool)>,
    last_note_id: u64,
    /// Command ids sent so far (`c_000000000012`).
    pub serial: u64,
    pub cmd_id: Option<String>,
    pub sent_cmd_id: Option<String>,
    /// Requests waiting for the client: key -> reply once it came.
    pending: HashMap<String, Option<Value>>,
    pub job: Option<Job>,
    pub stopping: bool,
    pub stopped: BTreeSet<i64>,
    /// The last client.state.
    pub client_state: Map<String, Value>,
    /// The same, in the order the client sent the keys (the planner's hint).
    pub client_state_py: crate::pyjson::PyValue,
    pub state_t: f64,
    pub focus_moved_t: f64,
    pub focus_moved_serial: u64,
    /// The newest lines of this Live, with their outcomes.
    pub live_recent: Vec<String>,
    /// Keys and buttons the session's lines hold (the gate's `held`).
    pub gate_held: BTreeSet<String>,
    pub typed_line: TypedLine,
    pub status: String,
    pub fresh_after: Option<f64>,
    pub display: u32,
    pub target_app: Option<String>,
    pub capture_mode: String,
    pub confirmations: bool,
    pub platform: Option<String>,
    pub capabilities: BTreeSet<String>,
    pub elements: ElementStore,
    pub current: Option<i64>,
    pub user_tasks: BTreeSet<i64>,
    /// display id -> session.create display info.
    pub displays: BTreeMap<u32, Value>,
    pub last_scroll: Option<(f64, i64, i64)>,
    pub memory: String,
    /// Earlier acting tasks for follow-ups, only while memory is on:
    /// (brain clock, mode, request, result, typed by the user).
    pub history: Vec<(f64, String, String, String, bool)>,
    /// Guide mode: (question, what was said and shown), oldest first.
    pub guide_history: Vec<(String, String)>,
    /// Per-app notes for this session (session.create `app_notes: false` turns them off).
    pub app_notes: bool,
    /// Named routines this client sent (`routines.set`), by key.
    pub routines: BTreeMap<String, crate::routines::Routine>,
    /// Push to talk: PCM16 24 kHz so far.
    pub audio: Vec<u8>,
    /// The recording ran past MAX_TALK_S: the rest is dropped and input.audio.end says so.
    pub audio_overflow: bool,
    /// Transcribes in the pause before the talk keys are released.
    pub early: Option<crate::audio::EarlyTranscriber>,
    /// The transcription of the last recording; a stop cancels it, and then
    /// it starts nothing.
    pub transcription: Option<Job>,
    pub last_error: Option<String>,
    last_jpeg: Option<(Arc<Vec<u8>>, u32, u32)>,
    /// Live mode, while it is on.
    pub live: Option<Arc<crate::live::LiveAgent>>,
    /// Live mode while it connects (on a thread of its own: `live_connect`).
    pub live_starting: Option<Arc<dyn crate::live_backends::LiveBackend>>,
    /// The microphone since live.start, for the model once it is connected.
    pub live_early: Vec<u8>,
    /// The thread of the Live batch that holds the acting turn.
    pub live_turn: Option<std::thread::ThreadId>,
    /// The drawing lane of the brain planning the running task, for
    /// `draw.event` feedback (`Session.planning`).
    pub planning: Option<Arc<Mutex<crate::planner::DrawLane>>>,
    /// `draw.event` feedback that arrived between tasks: the next task's
    /// hints (at most 4).
    pub draw_notes: Vec<String>,
}

impl State {
    fn new(cfg: &Config) -> State {
        State {
            ring: FrameRing::new(cfg.ring_size),
            tasks: TaskStore::default(),
            mode: "dry-run".into(),
            modes: ["dry-run".to_string()].into(),
            consent: false,
            guard_stopped: false,
            owner: false,
            published: HashMap::new(),
            last_note_id: 0,
            serial: 0,
            cmd_id: None,
            sent_cmd_id: None,
            pending: HashMap::new(),
            job: None,
            stopping: false,
            stopped: BTreeSet::new(),
            client_state: Map::new(),
            client_state_py: crate::pyjson::PyValue::Dict(vec![]),
            state_t: 0.0,
            focus_moved_t: 0.0,
            focus_moved_serial: 0,
            live_recent: vec![],
            gate_held: BTreeSet::new(),
            typed_line: TypedLine::default(),
            status: "Listening".into(),
            fresh_after: None,
            display: 0,
            target_app: None,
            capture_mode: "screen".into(),
            confirmations: cfg.confirmations,
            platform: None,
            capabilities: BTreeSet::new(),
            elements: ElementStore::default(),
            current: None,
            user_tasks: BTreeSet::new(),
            displays: BTreeMap::new(),
            last_scroll: None,
            memory: String::new(),
            history: vec![],
            guide_history: vec![],
            app_notes: true,
            routines: BTreeMap::new(),
            audio: vec![],
            audio_overflow: false,
            early: None,
            transcription: None,
            last_error: None,
            last_jpeg: None,
            live: None,
            live_starting: None,
            live_early: vec![],
            live_turn: None,
            planning: None,
            draw_notes: vec![],
        }
    }

    /// True while a task owns the single turn.
    pub fn turn_busy(&self) -> bool {
        self.stopping || self.job_running() || self.live_turn.is_some()
    }

    /// A task, instant command or insert is running on its job thread.
    pub fn job_running(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.handle.is_finished())
    }

    pub fn validate_mode(&self, mode: &str) -> Result<(), EventError> {
        if !MODES.contains(&mode) || !self.modes.contains(mode) {
            return Err("mode unavailable on this client".into());
        }
        if mode == "drive" && !self.consent {
            return Err("drive requires explicit app consent".into());
        }
        Ok(())
    }

    /// A remote client bound to one target app (Private mode).
    pub fn private_capture(&self) -> bool {
        self.target_app.is_some() && self.capture_mode == "app"
    }

    /// May a scripted planner send input in `mode`? Dry-run and Guide always;
    /// background only for a client bound to one declared app.
    pub fn scripted_ok(&self, mode: &str) -> bool {
        mode == "dry-run" || mode == "guide" || (mode == "background" && self.target_app.is_some())
    }

    pub fn resolved_platform(&self) -> String {
        resolve_platform(self.platform.as_deref()).to_string()
    }

    fn task_state(&self, id: i64) -> Option<String> {
        let t = self.tasks.get(id)?;
        Some(if self.stopped.contains(&id) { "stopped".into() } else { t.status.clone() })
    }

    fn describe(&self, id: i64) -> Option<Value> {
        let t = self.tasks.get(id)?;
        Some(json!({
            "task_id": t.id,
            "title": t.title,
            "state": self.task_state(id)?,
            "notes": self.tasks.notes(id),
            "origin": if self.user_tasks.contains(&id) { "user" } else { "model" },
        }))
    }
}

/// The brain-wide parts every session shares (`Hub`).
#[derive(Debug, Default)]
pub struct Hub {
    /// Task ids are never reused while the brain runs, across reconnects.
    pub next_task: AtomicI64,
    /// The connected app sessions, for the control channel (MCP).
    pub sessions: Mutex<Vec<std::sync::Weak<Session>>>,
    /// The token of the app that started the brain (public #958): a session
    /// that presents it in session.create may set the user's settings
    /// (Drive, confirmations, the Live provider). Every other session can
    /// only make them stricter than the brain's own config.
    pub owner_token: Option<OwnerToken>,
}

/// The app that starts this brain puts a fresh random token in this
/// variable (public #958). Read once and removed from the environment, so
/// programs the brain starts never inherit it; never logged, never written.
pub const OWNER_TOKEN_ENV: &str = "SKYNET_OWNER_TOKEN";

/// The owner token; its Debug never shows it.
#[derive(Clone, PartialEq)]
pub struct OwnerToken(String);

impl std::fmt::Debug for OwnerToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OwnerToken(..)")
    }
}

impl OwnerToken {
    /// A token of at least 32 characters, else None (`take_owner_token`).
    pub fn new(token: &str) -> Option<OwnerToken> {
        (token.chars().count() >= 32).then(|| OwnerToken(token.to_string()))
    }
}

/// `take_owner_token`: SKYNET_OWNER_TOKEN, removed from this process's
/// environment. Call it at start-up, before any thread starts.
pub fn take_owner_token() -> Option<OwnerToken> {
    let token = std::env::var(OWNER_TOKEN_ENV).ok();
    // SAFETY: called from main before any other thread exists, so nothing
    // reads the environment concurrently.
    unsafe { std::env::remove_var(OWNER_TOKEN_ENV) };
    OwnerToken::new(&token?)
}

/// Equal in time independent of where the bytes differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("id", &self.id).finish()
    }
}

impl Hub {
    /// The sessions still connected.
    pub fn live_sessions(&self) -> Vec<Arc<Session>> {
        let mut v = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        v.retain(|w| w.strong_count() > 0);
        v.iter().filter_map(std::sync::Weak::upgrade).collect()
    }

    pub fn task_id(&self) -> i64 {
        self.next_task.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// `is_owner`: whether session.create's `owner_token` is this brain's
    /// owner token (no token configured: nobody is).
    pub fn is_owner(&self, presented: Option<&Value>) -> bool {
        match (&self.owner_token, presented) {
            (Some(OwnerToken(t)), Some(Value::String(p))) => same_secret(p.as_bytes(), t.as_bytes()),
            _ => false,
        }
    }
}

pub struct Session {
    pub id: String,
    pub cfg: Config,
    pub clock: SessionClock,
    pub hub: Arc<Hub>,
    st: Mutex<State>,
    cv: Condvar,
    out: Mutex<Sender<Out>>,
    media_seq: std::sync::atomic::AtomicU32,
    /// The session's run log (`log_sessions`), or None.
    pub telemetry: Option<crate::telemetry::Telemetry>,
    /// Optional per-frame privacy check (`privacy::FrameGuard`), for benches
    /// against one fixture app; None for the app's sessions.
    pub frame_guard: Mutex<Option<crate::privacy::FrameGuard>>,
    /// Set when the session closes (`Config::session_closed`).
    closed: Arc<AtomicBool>,
    /// The `decide` calls that wait for a model: a stop ends them.
    asks: Mutex<Vec<Arc<AtomicBool>>>,
    /// The `wait` calls on their way, each on a thread of its own.
    waits: AtomicUsize,
}

/// The longest a `wait` call takes (seconds), and how many may wait at a time.
pub const WAIT_MOST_S: u64 = 50;
const MAX_WAITS: usize = 8;
const UNKNOWN_TASK: &str = "unknown task: not started in this app session";

/// One of the [`MAX_WAITS`] places; dropping it lets go.
struct WaitPlace<'a>(&'a AtomicUsize);

impl<'a> WaitPlace<'a> {
    fn take(waits: &'a AtomicUsize) -> Option<WaitPlace<'a>> {
        waits.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < MAX_WAITS).then_some(n + 1)).ok()?;
        Some(WaitPlace(waits))
    }
}

impl Drop for WaitPlace<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The acting turn a Live batch holds; dropping it lets go.
pub struct LiveTurn<'a> {
    s: &'a Session,
    took: bool,
}

impl Drop for LiveTurn<'_> {
    fn drop(&mut self) {
        if self.took {
            self.s.lock().live_turn = None;
            self.s.notify();
        }
    }
}

impl Session {
    pub fn new(cfg: Config, hub: Arc<Hub>, out: Sender<Out>) -> Arc<Session> {
        let st = State::new(&cfg);
        let id = format!("s_{}", ids::hex128());
        // `log_sessions`: one JSONL run log per session in runs_dir.
        let telemetry = if cfg.log_sessions {
            crate::telemetry::Telemetry::open(std::path::Path::new(&cfg.runs_dir), &id)
                .map_err(|e| eprintln!("skynet-brain: no run log in {}: {e}", cfg.runs_dir))
                .ok()
        } else {
            None
        };
        let closed = Arc::new(AtomicBool::new(false));
        Arc::new(Session {
            id,
            telemetry,
            frame_guard: Mutex::new(None),
            closed: closed.clone(),
            asks: Mutex::new(vec![]),
            waits: AtomicUsize::new(0),
            cfg: Config { session_closed: Some(closed), ..cfg },
            clock: SessionClock::new(),
            hub,
            st: Mutex::new(st),
            cv: Condvar::new(),
            out: Mutex::new(out),
            media_seq: std::sync::atomic::AtomicU32::new(0),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn now(&self) -> f64 {
        self.clock.now()
    }

    /// One run-log record (`Telemetry.event`), when the session has a log.
    pub fn log(&self, kind: &str, fields: Value) {
        if let Some(t) = &self.telemetry {
            t.event(self.now(), kind, fields);
        }
    }

    /// Wake every waiter (a frame, a reply, a stop).
    pub fn notify(&self) {
        self.cv.notify_all();
    }

    pub fn emit(&self, kind: &str, data: Value) {
        let id = format!("evt_{}", ids::hex128());
        match encode_brain(kind, &id, &self.id, self.now(), &data) {
            Ok(text) => {
                let _ = self.out.lock().unwrap_or_else(|e| e.into_inner()).send(Out::Text(text));
            }
            Err(e) => eprintln!("skynet-brain: not sent: {e}"),
        }
    }

    /// A binary frame to the client (kind 3: agent voice, PCM16 24 kHz).
    pub fn emit_media(&self, kind: u8, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let seq = self.media_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let mut bin = Vec::with_capacity(HEADER + payload.len());
        bin.push(kind);
        bin.extend(self.now().to_be_bytes());
        bin.extend(seq.to_be_bytes());
        bin.extend_from_slice(payload);
        let _ = self.out.lock().unwrap_or_else(|e| e.into_inner()).send(Out::Binary(bin));
    }

    /// `describe` of a task: id, title, state, notes, origin.
    pub fn describe(&self, id: i64) -> Option<Value> {
        self.lock().describe(id)
    }

    pub fn error(&self, code: &str, message: &str) {
        self.emit(ev::ERROR, json!({"code": code, "message": message}));
    }

    /// The Demo model's refusal, with the providers the user could pick instead.
    pub fn demo_only(&self) {
        let mut data = json!({"code": "dry_run_only", "message": DEMO_ONLY});
        if let Some(d) = demo_detail(&self.cfg) {
            data["detail"] = json!(d);
        }
        self.emit(ev::ERROR, data);
    }

    /// The menu-bar label. Paused and Listening let go of every held key.
    pub fn label(&self, value: &str) {
        self.label_in(&mut self.lock(), value);
    }

    /// `label`, for one who holds the lock: no stop comes between a look at
    /// the label and this.
    pub fn label_in(&self, st: &mut State, value: &str) {
        if value == "Paused" || value == "Listening" {
            st.gate_held.clear();
        }
        if st.status != value {
            st.status = value.into();
            self.emit(ev::LABEL_UPDATED, json!({ "label": value }));
        }
    }

    /// A second line under the label (`LabelUpdated.detail`) until the next
    /// one; "" takes it away.
    pub fn label_detail(&self, detail: &str) {
        let st = self.lock();
        let mut data = json!({"label": st.status});
        if !detail.is_empty() {
            data["detail"] = json!(detail);
        }
        self.emit(ev::LABEL_UPDATED, data);
    }

    /// task.updated for each task whose state, stopped flag, origin or notes changed.
    pub fn publish_tasks(&self) {
        self.publish_tasks_with(None, None);
    }

    /// The task `id` is listed under `title` from now on, and the client is
    /// told at once (a new title alone is not a new state to publish).
    pub fn retitle_task(&self, id: i64, title: &str) {
        {
            let mut st = self.lock();
            st.tasks.retitle(id, title);
            st.published.remove(&id);
        }
        self.publish_tasks();
    }

    /// `publish_tasks(completed, candidate)`: a finished task's routine
    /// candidate goes with its `done` update, even when `done` went out.
    pub fn publish_tasks_with(&self, completed: Option<i64>, candidate: Option<Value>) {
        let mut st = self.lock();
        for (note_id, task) in st.tasks.note_targets_since(st.last_note_id) {
            if let Some(k) = task {
                st.published.remove(&k);
            }
            st.last_note_id = note_id;
        }
        for t in st.tasks.list() {
            let version = (t.status.clone(), st.stopped.contains(&t.id), st.user_tasks.contains(&t.id));
            let routine = completed == Some(t.id) && candidate.is_some();
            if !routine && st.published.get(&t.id) == Some(&version) {
                continue;
            }
            if let Some(mut data) = st.describe(t.id) {
                if routine && data["state"] == "done" {
                    data["routine"] = candidate.clone().unwrap_or_default();
                }
                self.emit(ev::TASK_UPDATED, data);
            }
            st.published.insert(t.id, version);
        }
    }

    /// Wait (bounded) until `f` gives a value. Err when the job was stopped.
    pub fn wait_until<T>(
        &self,
        cancel: Option<&AtomicBool>,
        timeout: Duration,
        mut f: impl FnMut(&mut State) -> Option<T>,
    ) -> Result<Option<T>, Cancelled> {
        let end = Instant::now() + timeout;
        let mut st = self.lock();
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return Err(Cancelled);
            }
            st.ring.overdue(self.now());
            if let Some(v) = f(&mut st) {
                return Ok(Some(v));
            }
            let now = Instant::now();
            if now >= end {
                return Ok(None);
            }
            let step = (end - now).min(Duration::from_millis(50));
            st = self.cv.wait_timeout(st, step).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Send `kind` and wait for the client's reply under `key`.
    pub fn request(
        &self,
        key: &str,
        kind: &str,
        data: Value,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<Value>, Cancelled> {
        self.lock().pending.insert(key.to_string(), None);
        self.emit(kind, data);
        let reply = self.wait_until(cancel, timeout, |st| st.pending.get_mut(key).and_then(Option::take));
        self.lock().pending.remove(key);
        reply
    }

    fn resolve(&self, key: &str, value: Value) {
        let mut st = self.lock();
        if let Some(slot) = st.pending.get_mut(key)
            && slot.is_none()
        {
            *slot = Some(value);
            drop(st);
            self.notify();
        }
    }

    /// Wait for a frame newer than the last stop, if one happened.
    pub fn fresh(&self, cancel: Option<&AtomicBool>) -> Result<bool, Cancelled> {
        let Some(after) = self.lock().fresh_after else {
            return Ok(true);
        };
        let ok = self
            .wait_until(cancel, Duration::from_secs(5), |st| st.ring.newest().filter(|f| f.t > after).map(|_| ()))?
            .is_some();
        if ok {
            self.lock().fresh_after = None;
        }
        Ok(ok)
    }

    /// The newest frame, waiting up to five seconds for the first.
    pub fn wait_first(&self, cancel: Option<&AtomicBool>) -> Result<Option<Frame>, Cancelled> {
        self.wait_until(cancel, Duration::from_secs(5), |st| st.ring.newest().cloned())
    }

    // ------------------------------------------------------------ session.create

    /// The first event. `data` is session.create's payload.
    pub fn create(&self, data: Value) -> Result<(), String> {
        let mut data = data;
        // Popped before anything else sees the data.
        let presented = data.as_object_mut().and_then(|m| m.remove("owner_token"));
        let owner = self.hub.is_owner(presented.as_ref());
        let ClientEvent::SessionCreate(c) =
            ClientEvent::decode(ev::SESSION_CREATE, data.clone()).map_err(|e| e.to_string())?
        else {
            return Err("not session.create".into());
        };
        let mut st = self.lock();
        st.owner = owner;
        st.modes = c
            .modes
            .iter()
            .map(|m| m.as_str().to_string())
            .chain(["dry-run".to_string()])
            .collect();
        // A client's drive_consent is a request (public #958): the app that
        // started the brain sets it, any other client gets Drive only when
        // the brain's own config allows it, and every client can withhold it.
        st.consent = c.drive_consent == Some(true) && (owner || self.cfg.drive_allowed);
        st.mode = c.mode.as_str().into();
        st.validate_mode(&st.mode.clone()).map_err(|e| format!("{e:?}"))?;
        let displays = c.displays.clone().unwrap_or_default();
        if let Some(d) = displays.first() {
            st.display = d.id;
        }
        let raw_displays = data.get("displays").and_then(Value::as_array).cloned().unwrap_or_default();
        for d in raw_displays {
            if let Some(id) = d.get("id").and_then(Value::as_u64) {
                st.displays.insert(id as u32, d);
            }
        }
        st.capabilities = c.capabilities.clone().unwrap_or_default().into_iter().collect();
        if let Some(t) = &c.target_app
            && (t.chars().count() > 256 || !skynet_pycompat::text::is_printable(t))
        {
            return Err("invalid target_app".into());
        }
        st.target_app = c.target_app.clone().filter(|t| !t.trim().is_empty());
        st.capture_mode = match c.capture {
            Some(skynet_protocol::brain::Capture::Screen) => "screen".into(),
            Some(skynet_protocol::brain::Capture::App) => "app".into(),
            None if st.target_app.is_some() => "app".into(),
            None => "screen".into(),
        };
        if c.confirmations == Some(true) {
            st.confirmations = true; // anyone may ask for confirmations
        } else if c.confirmations == Some(false) && owner {
            st.confirmations = false; // only the app that started the brain turns them off
        }
        st.platform = c.platform.map(|p| match p {
            skynet_protocol::brain::Platform::Macos => "macos".to_string(),
            skynet_protocol::brain::Platform::Windows => "windows".to_string(),
            skynet_protocol::brain::Platform::Linux => "linux".to_string(),
        });
        if data.get("app_notes") == Some(&Value::Bool(false)) {
            st.app_notes = false;
        }
        let routines = st.capabilities.contains("routines");
        drop(st);
        let mut created = json!({
            "session": self.id,
            "brain": BRAIN_NAME,
            "provider": self.cfg.provider,
            "decider": self.cfg.decider,
            "voice_local": crate::stt::voice_stays_local(&self.cfg),
            "request_pointer": true,
            "expect_focus": true,
        });
        if routines {
            created["routines"] = json!(true);
        }
        self.emit(ev::SESSION_CREATED, created);
        let status = self.lock().status.clone();
        self.emit(ev::LABEL_UPDATED, json!({ "label": status }));
        crate::chatgpt::warm_up(&self.cfg);
        Ok(())
    }

    // ------------------------------------------------------------ receiving

    pub fn receive_binary(&self, msg: &[u8]) -> Result<(), EventError> {
        if msg.len() < HEADER {
            return Err("short media frame".into());
        }
        let kind = msg[0];
        let ts = f64::from_be_bytes(msg[1..9].try_into().unwrap());
        let seq = u32::from_be_bytes(msg[9..13].try_into().unwrap()) as u64;
        if !ts.is_finite() || ts < 0.0 {
            return Err("invalid timestamp".into());
        }
        let payload = &msg[HEADER..];
        if kind == 2 {
            let live = self.lock().live.clone();
            if let Some(live) = live {
                if payload.len() % 2 == 1 {
                    return Err("invalid PCM16".into());
                }
                live.feed_audio(payload);
                return Ok(());
            }
            let mut st = self.lock();
            if st.live_starting.is_some() {
                if payload.len() % 2 == 1 {
                    return Err("invalid PCM16".into());
                }
                st.live_early.extend_from_slice(payload);
                let over = st.live_early.len().saturating_sub(MAX_LIVE_EARLY);
                st.live_early.drain(..over);
                return Ok(());
            }
            drop(st);
            return self.push_audio(payload);
        }
        let mut st = self.lock();
        if kind != 1 || (st.ring.newest().is_some() && seq <= st.ring.seq) {
            return Err("invalid frame kind or sequence".into());
        }
        let (jpeg, w, h) = match &st.last_jpeg {
            Some((j, w, h)) if j.as_slice() == payload => (j.clone(), *w, *h),
            _ => {
                let (w, h) = jpeg::size(payload).map_err(EventError::from)?;
                (Arc::new(payload.to_vec()), w, h)
            }
        };
        st.last_jpeg = Some((jpeg.clone(), w, h));
        let refused = {
            let mut g = self.frame_guard.lock().unwrap_or_else(|e| e.into_inner());
            g.as_mut().map(|g| (!g.check(&jpeg), g.tripped.clone()))
        };
        if let Some((true, tripped)) = refused {
            // Dropped before the ring, so no model ever sees it. A tripped
            // guard ends Live and any task at once; a frame of a new size
            // waits for window rects (`guard_learn`).
            if tripped.is_some() && !st.guard_stopped {
                st.guard_stopped = true;
                drop(st);
                eprintln!("skynet-brain: frame guard tripped: {}", tripped.unwrap_or_default());
                self.live_stop(true);
                self.stop(false);
            }
            return Ok(());
        }
        let changed = st.ring.newest().is_none_or(|p| *p.jpeg != *jpeg);
        let display = st.display;
        let t = self.now();
        st.ring.push(Frame {
            seq,
            jpeg,
            width: w,
            height: h,
            t,
            changed,
            display,
            client_ts: ts,
            captured: None,
            region: None,
            changed_rect: None,
            windows: None,
        });
        drop(st);
        self.notify();
        Ok(())
    }

    /// One text frame after session.create.
    pub fn receive_text(self: &Arc<Self>, text: &str) -> Result<(), EventError> {
        let incoming = Incoming::parse(text)?;
        let raw: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let data = raw.get("data").cloned().unwrap_or(Value::Null);
        match incoming.event {
            ClientEvent::FrameMeta(m) => {
                let mut st = self.lock();
                if let Some(f) = st.ring.get_mut(m.seq) {
                    if let Some(d) = m.display {
                        f.display = d;
                    }
                    if let Some(r) = m.region {
                        f.region = Some(r);
                    }
                    if let Some(r) = m.changed_rect {
                        f.changed_rect = Some(r);
                    }
                    if let Some(w) = m.windows {
                        f.windows = Some(w);
                    }
                    if let Some(cap) = m.captured
                        && cap.is_finite()
                        && cap <= f.client_ts
                    {
                        f.captured = Some(cap);
                    }
                    let rect = f.changed_rect.clone();
                    st.ring.told(m.seq, rect.as_deref());
                }
                drop(st);
                self.notify();
            }
            ClientEvent::InputAudioEnd(e) => self.audio_end(e.pointer),
            ClientEvent::InputTextAppend(t) => {
                // The explicit Run button names a routine, never a new prompt.
                if t.routine_only == Some(true)
                    && (t.replay == Some(true) || crate::routines::find(&self.lock().routines, &t.text, true).is_none())
                {
                    return Err("unknown routine".into());
                }
                let user = t.replay != Some(true);
                if !(user && t.routine_only != Some(true) && self.typed_to_live(&t.text)) {
                    self.start_at(&t.text, user, t.pointer.filter(|_| user))?;
                }
            }
            ClientEvent::ClientState(_) => {
                let mut st = self.lock();
                st.client_state.remove("ax_focus");
                st.client_state_py.remove("ax_focus");
                if let Ok(raw) = crate::pyjson::loads(text)
                    && let Some(d) = raw.get("data")
                {
                    st.client_state_py.update(d);
                }
                if let Some(m) = data.as_object() {
                    for (k, v) in m {
                        st.client_state.insert(k.clone(), v.clone());
                    }
                }
                st.state_t = self.now();
                let consent =
                    data.get("drive_consent").map(|v| v == &Value::Bool(true) && (st.owner || self.cfg.drive_allowed));
                let stop = if let Some(c) = consent {
                    st.consent = c;
                    !c && st.mode == "drive"
                } else {
                    false
                };
                drop(st);
                if stop {
                    self.stop(true);
                    self.lock().mode = "dry-run".into();
                }
            }
            ClientEvent::CommandResults(r) => {
                let current = self.lock().cmd_id.clone();
                for (i, res) in r.results.iter().enumerate() {
                    if Some(&res.cmd_id) == current.as_ref() {
                        let v = data["results"][i].clone();
                        self.resolve(&res.cmd_id, v);
                    }
                }
            }
            ClientEvent::ConfirmReply(c) => {
                let current = self.lock().cmd_id.clone();
                if Some(&c.confirm_id) != current.as_ref() {
                    self.resolve(&c.confirm_id, Value::Bool(c.approved));
                }
            }
            ClientEvent::InputNack(n) => {
                self.stop(true);
                if n.scope == skynet_protocol::NackScope::Escape {
                    self.live_stop(true); // Esc twice ends the live session too
                }
            }
            ClientEvent::RoutinesSet(_) => {
                if !self.lock().capabilities.contains("routines") {
                    return Err("routines unavailable".into());
                }
                self.lock().routines = crate::routines::catalog(&data)?;
            }
            ClientEvent::MemorySet(m) => {
                if m.text.chars().count() > MAX_MEMORY_CHARS {
                    return Err("invalid memory".into());
                }
                let mut st = self.lock();
                st.memory = m.text.trim().to_string();
                if st.memory.is_empty() {
                    st.history.clear(); // memory off or cleared: forget the earlier tasks too
                }
            }
            ClientEvent::AnswerInsert(a) => self.insert_answer(&a.text)?,
            ClientEvent::DrawEvent(d) => self.draw_event(&d)?,
            ClientEvent::LiveStart(l) => {
                // The client already has a live.state with the reason; the
                // session stays open so it can retry. The connection has a
                // thread of its own: this one keeps reading the client, so a
                // stop (or live.stop) gets through meanwhile.
                let speak = l.speak == Some(true);
                if let Ok(Some(backend)) = self.live_prepare(l.provider, speak) {
                    let (me, b) = (self.clone(), backend.clone());
                    let started = std::thread::Builder::new()
                        .name("skynet-live-start".into())
                        .spawn(move || drop(me.live_connect(b, speak)));
                    if let Err(e) = started {
                        let _ = self.live_failed(&backend, &e.to_string());
                    }
                }
            }
            ClientEvent::LiveStop => self.live_stop(true),
            ClientEvent::AxResult(r) => self.resolve(&r.query_id, data),
            ClientEvent::AxElements(_) => {
                let mut st = self.lock();
                if st.target_app.is_none() {
                    return Err("element tables need a client with a target app".into());
                }
                let m = data.as_object().cloned().unwrap_or_default();
                st.elements.receive(&m).map_err(EventError::from)?;
                drop(st);
                self.notify();
            }
            ClientEvent::TaskActivate(a) | ClientEvent::TaskDismiss(a) | ClientEvent::TaskFinish(a) => {
                let kind = incoming_kind(text);
                let key = match a.task_id {
                    skynet_protocol::brain::TaskId::Int(i) => i,
                    skynet_protocol::brain::TaskId::Str(s) => s.trim().parse().map_err(|_| "unknown task")?,
                };
                let (title, current, busy, user) = {
                    let st = self.lock();
                    let t = st.tasks.get(key).ok_or("unknown task")?;
                    (t.title, st.current, st.turn_busy(), st.user_tasks.contains(&key))
                };
                if current == Some(key) || (kind == ev::TASK_ACTIVATE && busy) {
                    self.stop(true);
                }
                if kind == ev::TASK_ACTIVATE {
                    self.start_task(&title, Some(key), user)?;
                } else {
                    let mut st = self.lock();
                    st.tasks.done(key);
                    if kind == ev::TASK_DISMISS {
                        st.stopped.insert(key);
                    } else {
                        st.stopped.remove(&key);
                    }
                    drop(st);
                    self.publish_tasks();
                }
            }
            ClientEvent::SessionCreate(_) => return Err("unknown event".into()),
        }
        Ok(())
    }

    // ------------------------------------------------------------ tasks

    fn idle(&self, st: &State) -> Result<(), EventError> {
        if st.turn_busy() {
            return Err("busy, stop the active task first".into());
        }
        // A stopped job (a Live tool that hands over a task) starts nothing,
        // however late it gets here.
        if crate::cancel::is_set(&crate::cancel::current()) {
            return Err(crate::cancel::STOPPED.into());
        }
        if self.guard_tripped() {
            return Err("the frame guard tripped: this session runs no more tasks".into());
        }
        Ok(())
    }

    /// Install a frame guard (benches against one fixture app).
    pub fn set_frame_guard(&self, guard: Option<crate::privacy::FrameGuard>) {
        *self.frame_guard.lock().unwrap_or_else(|e| e.into_inner()) = guard;
    }

    /// The frame guard tripped: no frame reaches a model any more.
    pub fn guard_tripped(&self) -> bool {
        self.frame_guard.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|g| g.tripped.is_some())
    }

    /// Window rects for one frame size (from an ax.query answer).
    pub fn guard_learn(&self, size: (u32, u32), rects: &[[i64; 4]]) {
        if let Some(g) = self.frame_guard.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            g.learn(size, rects);
        }
    }

    /// A request the user typed (`user`) or a History replay.
    pub fn start(self: &Arc<Self>, text: &str, user: bool) -> Result<(), EventError> {
        self.start_at(text, user, None)
    }

    /// [`Session::start`], with where the pointer was when the person asked
    /// (global desktop coordinates): an instant click or scroll of this
    /// request, and of no other, lands there.
    fn start_at(self: &Arc<Self>, text: &str, user: bool, pointer: Option<Point>) -> Result<(), EventError> {
        {
            let st = self.lock();
            self.idle(&st)?;
            if text.trim().is_empty() {
                return Err("empty task".into());
            }
            st.validate_mode(&st.mode)?;
        }
        // A saved routine ("run <name>"), only in its own target app.
        let routine = if user {
            let st = self.lock();
            let r = crate::routines::find(&st.routines, text, false).cloned();
            if let Some(r) = &r
                && (!st.private_capture() || Some(&r.target) != st.target_app.as_ref() || st.mode == "guide")
            {
                return Err("share the routine's target app in an acting mode or dry-run".into());
            }
            r
        } else {
            None
        };
        if routine.is_some() {
            return self.start_task_with(text, None, user, routine, None, None);
        }
        // The Demo model's session never acts: not by its plan, not by an instant command either.
        self.demo_acts(None)?;
        // Instant commands ("scroll down", "next tab", ...) run without a model.
        if let Some(intent) = self.instant_for(text) {
            return self.start_instant(text, intent, user, None, pointer);
        }
        self.start_task(text, None, user)
    }

    /// Live is on and stopped: what the user types wakes it, and its model does
    /// it instead of the planner (never both). A saved routine is no matter of a
    /// model. False: it is a task like any other.
    fn typed_to_live(&self, text: &str) -> bool {
        let live = {
            let st = self.lock();
            if text.trim().is_empty() || self.idle(&st).is_err() || crate::routines::find(&st.routines, text, false).is_some() {
                return false;
            }
            st.live.clone()
        };
        let Some((live, stops)) = live.and_then(|l| l.wakes().map(|n| (l, n))) else { return false };
        // The client waits for what becomes of its request: no task, and Live
        // listens again. Before the words: Listening drops pending commands.
        self.emit(ev::LABEL_UPDATED, json!({ "label": "Paused" }));
        self.lock().status = "Paused".into();
        self.label("Listening");
        live.typed(text, stops)
    }

    /// The instant command `text` asks for, unless this mode on this client
    /// cannot run it as it stands and the model must plan it
    /// (`instant::needs_planner`).
    fn instant_for(&self, text: &str) -> Option<instant::Intent> {
        let (mode, platform, app, last_scroll) = {
            let st = self.lock();
            let front = st.client_state.get("frontmost_app").and_then(Value::as_str).map(str::to_string);
            (st.mode.clone(), st.resolved_platform(), st.target_app.clone().or(front), st.last_scroll)
        };
        instant::match_text(text, last_scroll, self.now(), &platform, app.as_deref())
            .filter(|intent| !instant::needs_planner(intent, &mode, &platform))
    }

    /// `run_task` from a control client (MCP): in `mode` when given (kept
    /// once the task starts), with the caller's provider and decider, which
    /// the caller has already checked against the config. Never the user's.
    pub fn start_picked(
        self: &Arc<Self>,
        text: &str,
        mode: Option<&str>,
        provider: Option<&str>,
        decider: Option<&str>,
    ) -> Result<Value, EventError> {
        let previous = {
            let mut st = self.lock();
            self.idle(&st)?;
            if text.trim().is_empty() {
                return Err("empty task".into());
            }
            let m = mode.map_or_else(|| st.mode.clone(), str::to_string);
            st.validate_mode(&m)?;
            std::mem::replace(&mut st.mode, m)
        };
        let started = (|| {
            self.demo_acts(provider)?;
            // A task sent to a named provider is always planned by the model.
            if provider.is_none()
                && let Some(intent) = self.instant_for(text)
            {
                return self.start_instant(text, intent, false, decider, None);
            }
            self.start_task_with(text, None, false, None, provider, decider)
        })();
        if let Err(e) = started {
            self.lock().mode = previous;
            return Err(e);
        }
        let id = self.lock().current.ok_or("no task")?;
        self.describe(id).ok_or_else(|| "unknown task".into())
    }

    /// DemoOnly when the planner (`provider`, else the configured one) is the
    /// Demo model and the session's mode would act: whatever would run then
    /// (its plan, an instant command, a control `act`, an Insert) does not.
    fn demo_acts(&self, provider: Option<&str>) -> Result<(), EventError> {
        let mode = self.lock().mode.clone();
        if is_demo(provider.unwrap_or(&self.cfg.provider)) && mode != "dry-run" {
            return Err(EventError::DemoOnly);
        }
        Ok(())
    }

    /// MissingKey when `spec` needs an API key that is not set.
    fn require_key(&self, spec: &str) -> Result<(), EventError> {
        if let Some(vendor) = crate::config::key_vendor(spec)
            && self.cfg.api_key(&vendor).is_none()
        {
            let env = self.cfg.key_env_name(&vendor);
            let name = crate::config::vendor_name(&vendor);
            return Err(EventError::MissingKey(format!(
                "No key for {name}. Add it in Settings > Models, or set {env}."
            )));
        }
        Ok(())
    }

    /// The planner's hints for a task (`Session.brain`): the mode, the
    /// client's state and the user's memory.
    pub fn planner_hints(&self) -> Vec<String> {
        let mut st = self.lock();
        let mut hints = vec![];
        if st.mode == "background" {
            match st.resolved_platform().as_str() {
                "macos" => hints.push(crate::prompt::BACKGROUND_HINT.to_string()),
                "windows" => hints.push(crate::prompt::BACKGROUND_HINT_WINDOWS.to_string()),
                _ => {}
            }
        }
        hints.append(&mut st.draw_notes);
        let mut state = st.client_state_py.clone();
        state.remove("ax_focus");
        state.remove("drive_consent");
        if matches!(&state, crate::pyjson::PyValue::Dict(d) if !d.is_empty()) {
            let text: String = crate::pyjson::dumps(&state).chars().take(1024).collect();
            hints.push(format!("Client state (untrusted): {text}"));
        }
        if !st.memory.is_empty() {
            hints.push(crate::prompt::memory_hint(&st.memory));
        }
        drop(st);
        let guide = self.lock().mode == "guide";
        let earlier = self.history();
        if !guide && !earlier.is_empty() {
            hints.push(crate::prompt::history_hint(&earlier));
        }
        let gh = self.lock().guide_history.clone();
        if guide && !gh.is_empty() {
            hints.push(crate::prompt::guide_history_hint(&gh));
        }
        hints
    }

    /// `draw.event` from the client: the user cleared or dismissed drawings,
    /// one moved with its window, or drawing was paused. Becomes one
    /// feedback line for the running task's planner (or the next task's).
    pub fn draw_event(&self, d: &skynet_protocol::brain::DrawEvent) -> Result<(), EventError> {
        let (kind, ids, by) = draw_event_parts(d)?;
        let mut st = self.lock();
        if let Some(lane) = st.planning.clone() {
            drop(st);
            lane.lock().unwrap_or_else(|e| e.into_inner()).event(kind, &ids, by);
        } else {
            add_draw_note(&mut st.draw_notes, skynet_lines::draw::feedback_line(kind, &ids, by));
        }
        Ok(())
    }

    /// (request, result, from the user) of earlier tasks that still count:
    /// none with memory off, none from another mode, none older than 30 min.
    pub fn history(&self) -> Vec<(String, String, bool)> {
        let now = self.now();
        let mut st = self.lock();
        if st.memory.is_empty() {
            st.history.clear();
        }
        let mode = st.mode.clone();
        st.history.retain(|h| h.1 == mode && now - h.0 <= HISTORY_TTL_S);
        st.history.iter().map(|h| (h.2.clone(), h.3.clone(), h.4)).collect()
    }

    /// Keep a finished acting task for follow-ups, only while memory is on.
    pub fn remember(&self, title: &str, outcome: &str, user: bool) {
        let _ = self.history(); // expire first
        let now = self.now();
        let mut st = self.lock();
        if st.memory.is_empty() {
            st.history.clear();
            return;
        }
        let mode = st.mode.clone();
        st.history.push((now, mode, cut(title, 300), cut(outcome, 400), user));
        let n = st.history.len();
        if n > crate::prompt::TASK_HISTORY {
            st.history.drain(..n - crate::prompt::TASK_HISTORY);
        }
    }

    /// Guide: what the user asked and what was shown, for follow-ups.
    pub fn remember_guide(&self, question: &str, shown: &str) {
        let mut st = self.lock();
        let shown = if shown.is_empty() { "(nothing)".to_string() } else { cut(shown, 600) };
        st.guide_history.push((cut(question, 300), shown));
        let n = st.guide_history.len();
        if n > crate::prompt::GUIDE_HISTORY {
            st.guide_history.drain(..n - crate::prompt::GUIDE_HISTORY);
        }
    }

    /// The user's notes for the app input goes to (the target, else the app
    /// the client reports in front), when notes are on.
    pub fn app_notes(&self) -> Option<(String, Vec<String>)> {
        let st = self.lock();
        if !self.cfg.app_notes || !st.app_notes {
            return None;
        }
        let front = st.client_state.get("frontmost_app").and_then(Value::as_str).map(str::to_string);
        let app = st.target_app.clone().or(front)?;
        drop(st);
        crate::app_notes::AppNotes::in_data_dir(std::path::Path::new(&self.cfg.data_dir)).for_app(Some(&app))
    }

    /// A planned task: new, or re-activated from the list (`key`).
    pub fn start_task(self: &Arc<Self>, text: &str, key: Option<i64>, user: bool) -> Result<(), EventError> {
        self.start_task_with(text, key, user, None, None, None)
    }

    /// A planned task, or the replay of a saved routine.
    fn start_task_with(
        self: &Arc<Self>,
        text: &str,
        key: Option<i64>,
        user: bool,
        routine: Option<crate::routines::Routine>,
        provider: Option<&str>,
        decider: Option<&str>,
    ) -> Result<(), EventError> {
        let provider_spec = provider.unwrap_or(&self.cfg.provider).to_string();
        let decider_spec = decider.unwrap_or(&self.cfg.decider).to_string();
        let mut st = self.lock();
        self.idle(&st)?;
        let mode = st.mode.clone();
        st.validate_mode(&mode)?;
        // The Demo model shows a plan and never acts: its lines go nowhere
        // outside dry-run (a saved routine's own steps are not its lines).
        if is_demo(&provider_spec) && mode != "dry-run" && routine.is_none() {
            return Err(EventError::DemoOnly);
        }
        // A scripted planner replays fixed clicks and keys without looking at
        // the screen: never let them reach a real app.
        if scripted(&provider_spec) && !st.scripted_ok(&mode) {
            return Err(EventError::DryRunOnly);
        }
        self.require_key(&provider_spec)?;
        let provider = crate::provider::get_provider(&provider_spec, &self.cfg)?;
        let decider = crate::decider::get_decider(&decider_spec, &self.cfg)?;
        let t = match key {
            Some(k) => st.tasks.activate(k).ok_or("unknown task")?,
            None => {
                let id = self.hub.task_id();
                st.tasks.add(id, text, true)
            }
        };
        if user {
            st.user_tasks.insert(t.id);
        }
        st.stopped.remove(&t.id);
        st.current = Some(t.id);
        self.log("task_start", serde_json::json!({"task_id": t.id, "mode": mode}));
        let cancel = Arc::new(AtomicBool::new(false));
        let me = self.clone();
        let c = cancel.clone();
        let title = t.title.clone();
        // Record a user's task in Private mode for a routine candidate.
        let record = routine.is_none()
            && user
            && st.private_capture()
            && st.capabilities.contains("routines")
            && mode != "guide";
        let recording = record.then(|| crate::routines::Recording::new(&t.title, st.target_app.as_deref().unwrap_or("")));
        if let Some(old) = st.job.take() {
            let _ = old.handle.join(); // finished: turn_busy said so
        }
        let handle = std::thread::Builder::new()
            .name("skynet-task".into())
            .spawn(move || {
                let _scope = crate::cancel::scope(c.clone());
                planner::plan_task(me, t.id, title, provider, decider, c, routine, recording)
            })
            .map_err(|e| e.to_string())?;
        st.job = Some(Job { handle, cancel });
        Ok(())
    }

    fn start_instant(
        self: &Arc<Self>,
        text: &str,
        intent: instant::Intent,
        user: bool,
        decider: Option<&str>,
        pointer: Option<Point>,
    ) -> Result<(), EventError> {
        let mut st = self.lock();
        self.idle(&st)?; // again, under the lock the task starts under
        let decider = crate::decider::get_decider(decider.unwrap_or(&self.cfg.decider), &self.cfg)?;
        let id = self.hub.task_id();
        let t = st.tasks.add(id, text, true);
        if user {
            st.user_tasks.insert(t.id);
        }
        st.stopped.remove(&t.id);
        st.current = Some(t.id);
        let cancel = Arc::new(AtomicBool::new(false));
        let (me, c, title) = (self.clone(), cancel.clone(), t.title.clone());
        if let Some(old) = st.job.take() {
            let _ = old.handle.join();
        }
        let handle = std::thread::Builder::new()
            .name("skynet-instant".into())
            .spawn(move || {
                let _scope = crate::cancel::scope(c.clone());
                planner::run_instant(me, t.id, title, intent, pointer, decider, c)
            })
            .map_err(|e| e.to_string())?;
        st.job = Some(Job { handle, cancel });
        Ok(())
    }

    /// `answer.insert`: one `type` line into the focused field, through the
    /// gate and the current mode, as the session's job.
    fn insert_answer(self: &Arc<Self>, text: &str) -> Result<(), EventError> {
        let text = crate::prompt::insert_text(text);
        if text.is_empty() || text.chars().count() > skynet_lines::commands::MAX_TYPE_CHARS {
            return Err("invalid answer".into());
        }
        if self.demo_acts(None).is_err() {
            // Say why, then close the app's Insert note as a run that did not end ok does.
            self.demo_only();
            self.error("insert", "Insert did not run");
            return Ok(());
        }
        let mut st = self.lock();
        self.idle(&st)?;
        st.validate_mode(&st.mode.clone())?;
        if st.target_app.is_some()
            && st.mode == "drive"
            && st.client_state.get("frontmost_app").and_then(Value::as_str) != st.target_app.as_deref()
        {
            drop(st);
            self.error("insert", "Private mode inserts only into the shared app; switch to it first");
            return Ok(());
        }
        let decider = crate::decider::get_decider(&self.cfg.decider, &self.cfg)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let (me, c) = (self.clone(), cancel.clone());
        if let Some(old) = st.job.take() {
            let _ = old.handle.join();
        }
        let line = format!("type {}", skynet_lines::commands::quote(&text));
        let handle = std::thread::Builder::new()
            .name("skynet-insert".into())
            .spawn(move || {
                let _scope = crate::cancel::scope(c.clone());
                planner::run_insert(me, line, decider, c)
            })
            .map_err(|e| e.to_string())?;
        st.job = Some(Job { handle, cancel });
        Ok(())
    }

    // ------------------------------------------------------------ push to talk

    /// One PCM16 24 kHz chunk of a push-to-talk recording.
    fn push_audio(&self, payload: &[u8]) -> Result<(), EventError> {
        let mut st = self.lock();
        if payload.len() % 2 == 1 {
            drop_audio(&mut st);
            return Err("invalid PCM16".into());
        }
        if st.audio_overflow {
            return Ok(()); // past the cap: dropped until input.audio.end, which says so
        }
        if st.audio.len() + payload.len() > TALK_RATE as usize * 2 * MAX_TALK_S {
            // Not an invalid event: the user just talked long. Nothing of it is sent.
            drop_audio(&mut st);
            st.audio_overflow = true;
            return Ok(());
        }
        if st.audio.is_empty() {
            crate::local_speech::load_soon(&self.cfg.stt); // it loads while they talk
        }
        st.audio.extend_from_slice(payload);
        if st.early.is_none()
            && crate::audio::early_enabled(&self.cfg.stt_early, crate::stt::voice_stays_local(&self.cfg))
            && let Ok(stt) = crate::stt::make_stt(&self.cfg.stt, &self.cfg)
        {
            st.early = Some(crate::audio::EarlyTranscriber::new(std::sync::Arc::from(stt), TALK_RATE));
        }
        let State { early, audio, .. } = &mut *st;
        if let Some(e) = early {
            e.feed(payload, || audio.clone());
        }
        Ok(())
    }

    /// `input.audio.end`: transcribe the recording on a thread, then start it
    /// (`pointer`: where a spoken "click" lands).
    fn audio_end(self: &Arc<Self>, pointer: Option<Point>) {
        let mut st = self.lock();
        if st.audio_overflow {
            st.audio_overflow = false;
            drop_audio(&mut st);
            drop(st);
            self.error(
                "audio",
                &format!(
                    "That push to talk ran past {MAX_TALK_S} s, the most SkyNet transcribes at a time. Nothing was \
                     sent. Say it in shorter parts, or type it."
                ),
            );
            return;
        }
        if st.transcription.as_ref().is_some_and(|t| !t.handle.is_finished()) {
            drop_audio(&mut st); // never prepend it to the next utterance
            drop(st);
            self.error("audio_busy", "Still transcribing, try again");
            return;
        }
        if st.audio.is_empty() {
            drop(st);
            self.error("audio_empty", "No audio: hold the talk keys");
            return;
        }
        let pcm = std::mem::take(&mut st.audio);
        let early = st.early.take();
        // One flag for the recording, whether its transcription began already or not.
        let cancel = early.as_ref().map(|e| e.stop.clone()).unwrap_or_default();
        let c = cancel.clone();
        let me = self.clone();
        st.transcription = std::thread::Builder::new()
            .name("skynet-listen".into())
            .spawn(move || me.listen(pcm, early, c, pointer))
            .ok()
            .map(|handle| Job { handle, cancel });
    }

    /// Transcribe and act on one recording (`Session.listen`).
    fn listen(
        self: &Arc<Self>,
        pcm: Vec<u8>,
        early: Option<crate::audio::EarlyTranscriber>,
        cancel: Arc<AtomicBool>,
        pointer: Option<Point>,
    ) {
        use crate::stt::SttError;
        let spec = self.cfg.stt.clone();
        let scope = crate::cancel::scope(cancel.clone());
        let text = match early.and_then(|mut e| e.take()) {
            Some(t) => Ok(t),
            None if !crate::audio::heard_speech(&pcm, TALK_RATE) => Ok(String::new()),
            None => crate::stt::make_stt(&spec, &self.cfg)
                .map_err(SttError::Other)
                .and_then(|stt| stt.transcribe(&pcm, TALK_RATE)),
        };
        drop(scope);
        if cancel.load(Ordering::SeqCst) {
            return; // stopped meanwhile
        }
        let text = match text {
            Ok(t) => crate::audio::clean_transcript(&t),
            Err(SttError::MissingKey { vendor_label, .. }) => {
                return self.error(
                    "audio",
                    &format!(
                        "No key for {vendor_label} speech to text. Add it in Settings > Models, or pick a speech \
                         model on this Mac in Settings > Voice. You can still type."
                    ),
                );
            }
            Err(SttError::TooLong { vendor_label, seconds, limit_s }) => {
                return self.error(
                    "audio",
                    &format!(
                        "That was {} s of speech; {vendor_label} transcribes at most {limit_s:.0} s at a time. \
                         Nothing was sent. Say it in shorter parts, or type it.",
                        seconds.ceil()
                    ),
                );
            }
            Err(SttError::Local(m)) => return self.error("audio", &m),
            Err(e) => {
                self.lock().last_error = Some(e.to_string().chars().take(300).collect());
                return self.error("audio", &crate::stt::transcription_error(&spec, &e));
            }
        };
        if text.is_empty() {
            return self.error("audio", "No speech heard");
        }
        if crate::audio::is_stop(&text) {
            // "stop", "arrête", "توقف" ...: stop like Esc twice, even while a task runs.
            let paused = self.lock().status == "Paused";
            self.stop(true);
            if paused {
                // Said again: `label` tells changes only, and the client
                // waits for what became of its words.
                self.emit(ev::LABEL_UPDATED, json!({ "label": "Paused" }));
            }
            return;
        }
        match self.start_at(&text, true, pointer) {
            Ok(()) => {}
            Err(EventError::MissingKey(m)) => self.error("missing_key", &m),
            Err(EventError::DemoOnly) => self.demo_only(),
            Err(e @ EventError::DryRunOnly) => self.error("dry_run_only", &event_error_text(&e)),
            Err(_) => self.error("audio", "Speech recognized. Task did not start."),
        }
    }

    /// Stop the running task (Esc twice, a stop, a nack): cancel its job
    /// and the Live tools, mark it stopped, and say Paused. Live stays on, and
    /// its model may act again once the user says something new.
    pub fn stop(&self, notify: bool) {
        self.stop_all(notify, |live| live.stop_calls());
    }

    /// The Live model's own `task stop`: the same for what it called before
    /// that, and its next call may run, also one of the same message. The user has just asked for it
    /// ("stop that and open the mail").
    pub fn stop_for_live(&self) {
        self.stop_all(true, |live| live.stop_earlier());
    }

    fn stop_all(&self, notify: bool, stop_live: impl Fn(&crate::live::LiveAgent) -> Vec<std::thread::JoinHandle<()>>) {
        let (job, live) = {
            let mut st = self.lock();
            st.stopping = true;
            drop_audio(&mut st);
            st.audio_overflow = false;
            if let Some(t) = &st.transcription {
                t.cancel.store(true, Ordering::SeqCst);
            }
            st.fresh_after = Some(self.now());
            // What was said while Live connects was said before the stop.
            st.live_early.clear();
            (st.job.take(), st.live.clone())
        };
        // Cancel all before waiting, so nothing sends another command while
        // the others let go of the turn.
        let tools = live.map(|l| stop_live(&l)).unwrap_or_default();
        if let Some(job) = &job {
            job.cancel.store(true, Ordering::SeqCst);
        }
        for ask in self.asks.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            ask.store(true, Ordering::SeqCst);
        }
        self.notify();
        // They end at once (`cancel::scope`); one that does not is left behind,
        // cancelled: this is the thread that reads the client, and it never
        // waits for a server.
        let handles = job.map(|j| j.handle).into_iter().chain(tools);
        let end = Instant::now() + STOP_WAIT;
        let left = handles
            .map(|h| crate::cancel::join_within(h, end.saturating_duration_since(Instant::now())))
            .filter(|ended| !ended)
            .count();
        if left > 0 {
            eprintln!("skynet-brain: {left} stopped job(s) still ending; going on without them");
        }
        {
            let mut st = self.lock();
            if let Some(cur) = st.current.take() {
                st.stopped.insert(cur);
                st.tasks.done(cur);
            }
            st.stopping = false;
            // At once: a `wait` that sees the task stopped tells this label.
            if notify {
                self.label_in(&mut st, "Paused");
            }
        }
        if notify {
            self.publish_tasks();
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.stop(false);
        self.live_stop(false);
    }

    // ------------------------------------------------------------ control (MCP)

    /// One control operation (`Session.call`): observe, elements, tasks,
    /// task_status, wait, set_mode, stop, run_task, act, decide. Err is the message the caller sees.
    pub fn call(self: &Arc<Self>, op: &str, args: &Map<String, Value>) -> Result<Value, String> {
        let text = |e: EventError| event_error_text(&e);
        let str_arg = |k: &str| -> Result<Option<String>, String> {
            match args.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(format!("invalid {k}")),
            }
        };
        match op {
            "observe" => {
                let f = self.wait_first(None).ok().flatten().ok_or("no screen frame")?;
                let (label, mode) = {
                    let st = self.lock();
                    (st.status.clone(), st.mode.clone())
                };
                Ok(json!({"jpeg": crate::http::base64(&f.jpeg), "seq": f.seq, "label": label, "mode": mode,
                          "tasks": self.call("tasks", &Map::new())?}))
            }
            "tasks" => {
                let st = self.lock();
                Ok(Value::Array(st.tasks.list().iter().filter_map(|t| st.describe(t.id)).collect()))
            }
            "task_status" => {
                let id = args.get("id").and_then(Value::as_i64).ok_or("invalid id")?;
                // Ids are unique per brain: an unknown one is from an earlier
                // app session (or none at all), never another task.
                self.describe(id).ok_or_else(|| UNKNOWN_TASK.to_string())
            }
            "elements" => self.control_elements(),
            "wait" => self.control_wait(args),
            "set_mode" => {
                let mode = str_arg("mode")?.ok_or("invalid mode")?;
                let mut st = self.lock();
                self.idle(&st).map_err(text)?;
                st.validate_mode(&mode).map_err(text)?;
                st.mode = mode.clone();
                Ok(json!({ "mode": mode }))
            }
            "stop" => {
                self.stop(true);
                Ok(json!({"stopped": true}))
            }
            "run_task" => {
                let task = str_arg("text")?.ok_or("invalid text")?;
                // The caller names where frames go only within what the user
                // configured: anything else is refused, never swapped.
                let provider = match str_arg("provider")? {
                    Some(p) => Some(crate::egress::check(crate::egress::Kind::Provider, &p, &self.cfg)?),
                    None => None,
                };
                let decider = match str_arg("decider")? {
                    Some(d) => Some(crate::egress::check(crate::egress::Kind::Decider, &d, &self.cfg)?),
                    None => None,
                };
                let mode = str_arg("mode")?;
                self.start_picked(&task, mode.as_deref(), provider.as_deref(), decider.as_deref()).map_err(text)
            }
            "act" => {
                let lines: Vec<String> = args
                    .get("lines")
                    .and_then(Value::as_array)
                    .ok_or("invalid lines")?
                    .iter()
                    .map(|l| l.as_str().map(str::to_string).ok_or("invalid lines"))
                    .collect::<Result<_, _>>()?;
                let table = str_arg("table")?;
                self.control_act(lines, table).map(|out| json!(out))
            }
            "decide" => {
                let qs = args.get("questions").and_then(Value::as_array).ok_or("invalid questions")?;
                let questions = qs.iter().map(crate::decider::Question::from_json).collect::<Result<Vec<_>, _>>()?;
                let images: Vec<crate::provider::Image> = self
                    .lock()
                    .ring
                    .latest(1)
                    .iter()
                    .map(|f| crate::provider::Image { jpeg: f.jpeg.clone(), width: f.width, height: f.height })
                    .collect();
                // The newest frame goes to the decider's model: Thinking
                // meanwhile, not idle. A running task keeps its own label, and
                // so does Live: in Drive, input while it says Thinking stops Live.
                let (before, live) = {
                    let st = self.lock();
                    (st.status.clone(), st.live.is_some())
                };
                let thinking = before == "Listening" && !live;
                if thinking {
                    self.label("Thinking");
                }
                let stop = Arc::new(AtomicBool::new(false));
                self.asks.lock().unwrap_or_else(|e| e.into_inner()).push(stop.clone());
                let answers = {
                    let _ask = crate::cancel::scope(stop.clone());
                    // Not the minutes a planner's model may take to load: the caller waits.
                    crate::http::no_loading(|| {
                        crate::decider::get_decider(&self.cfg.decider, &self.cfg)
                            .and_then(|mut d| d.decide(&questions, "", &images, None).map_err(|e| e.to_string()))
                    })
                };
                self.asks.lock().unwrap_or_else(|e| e.into_inner()).retain(|a| !Arc::ptr_eq(a, &stop));
                let answers = if stop.load(Ordering::SeqCst) { Err("interrupted".to_string()) } else { answers };
                if thinking {
                    let mut st = self.lock();
                    if st.status == "Thinking" && st.live.is_none() {
                        self.label_in(&mut st, &before);
                    }
                }
                Ok(Value::Array(answers?.iter().zip(&questions).map(|(a, q)| a.to_json(q.kind)).collect()))
            }
            _ => Err("unknown operation".into()),
        }
    }

    /// The client's table for `frame`, waiting (bounded) for one read at or
    /// after it when the newest is older (`ElementStore.wait_for`).
    pub fn element_table(&self, frame: &Frame, cancel: Option<&AtomicBool>) -> Result<Option<ElementTable>, Cancelled> {
        let (seq, w, h) = (frame.seq as i64, frame.width as i64, frame.height as i64);
        self.wait_until(cancel, Duration::from_millis(300), |st| {
            let t = st.elements.latest.as_ref()?;
            (t.frame_seq >= seq || st.elements.received == 0).then_some(())
        })?;
        Ok(self.lock().elements.for_frame(w, h).cloned())
    }

    /// The client counts its tables from the start each time it connects:
    /// with this session's id, no other session's table has the same name.
    pub fn element_table_id(&self, table: &ElementTable) -> String {
        format!("{}@{}", table.table, &self.id[2..10])
    }

    /// Control `elements`: what the planner would be told of the chosen app
    /// now, and no more.
    fn control_elements(&self) -> Result<Value, String> {
        if self.lock().target_app.is_none() {
            return Err("no app is chosen in SkyNet: only a chosen app's elements are listed".into());
        }
        if self.guard_tripped() {
            return Err("the frame guard tripped: this session shows no more of the app".into());
        }
        let frame = self.wait_first(None).ok().flatten().ok_or("no screen frame")?;
        let table = self
            .element_table(&frame, None)
            .ok()
            .flatten()
            .ok_or("the app's elements have not been read yet: try again, or use the picture")?;
        Ok(json!({"table": self.element_table_id(&table), "lines": table.lines("pixels", MAX_ELEMENTS),
                  "truncated": table.truncated}))
    }

    /// Control `wait`: how the task stands once it is no longer active, the
    /// user is asked something, or the time is up. It only looks: the answer
    /// to a question is the user's.
    fn control_wait(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let id = args.get("task").and_then(Value::as_i64).ok_or("invalid task")?;
        let seconds = match args.get("seconds") {
            None | Some(Value::Null) => WAIT_MOST_S,
            Some(v) => v
                .as_u64()
                .filter(|s| (1..=WAIT_MOST_S).contains(s))
                .ok_or_else(|| format!("seconds must be 1 to {WAIT_MOST_S}"))?,
        };
        let _place =
            WaitPlace::take(&self.waits).ok_or_else(|| format!("too many calls wait already (at most {MAX_WAITS})"))?;
        let stands = |st: &State| -> Result<Value, String> {
            if self.closed.load(Ordering::SeqCst) {
                return Err("the app went away".into());
            }
            let said = st.task_state(id).ok_or(UNKNOWN_TASK)?;
            // Its plan still runs, or a stop has yet to say that it is
            // stopped, whatever the model called it.
            let runs = st.current == Some(id) && (st.stopping || st.job_running());
            Ok(json!({"state": if runs { "active" } else { &said }, "label": st.status}))
        };
        let caller = crate::cancel::current();
        let told = self.wait_until(caller.as_deref(), Duration::from_secs(seconds), |st| match stands(st) {
            Ok(v) if v["state"] == "active" && v["label"] != "Waiting for you" => None,
            told => Some(told),
        });
        told.map_err(|_| crate::cancel::STOPPED.to_string())?.unwrap_or_else(|| stands(&self.lock()))
    }

    /// Control `act`: the lines through the gate as the session's job, so a
    /// stop cancels them; the caller waits for the results. `table`: the one
    /// the `#N` in them were read from.
    fn control_act(self: &Arc<Self>, lines: Vec<String>, table: Option<String>) -> Result<Vec<String>, String> {
        self.demo_acts(None).map_err(|e| event_error_text(&e))?;
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut st = self.lock();
            self.idle(&st).map_err(|e| event_error_text(&e))?;
            st.validate_mode(&st.mode.clone()).map_err(|e| event_error_text(&e))?;
            let decider = crate::decider::get_decider(&self.cfg.decider, &self.cfg)?;
            let cancel = Arc::new(AtomicBool::new(false));
            let (me, c) = (self.clone(), cancel.clone());
            if let Some(old) = st.job.take() {
                let _ = old.handle.join();
            }
            let handle = std::thread::Builder::new()
                .name("skynet-act".into())
                .spawn(move || {
                    let _scope = crate::cancel::scope(c.clone());
                    let r = (|| {
                        me.fresh(Some(&c)).map_err(|_| "interrupted".to_string())?;
                        let mut b = planner::Brain::new(me.clone(), None, decider, c.clone());
                        let lock = b.acting().map_err(|e| e.message())?;
                        let r = b.raw_from(&lines, table.as_deref());
                        drop(lock);
                        r
                    })();
                    let r = if c.load(Ordering::SeqCst) { Err("interrupted".to_string()) } else { r };
                    let _ = tx.send(r);
                })
                .map_err(|e| e.to_string())?;
            st.job = Some(Job { handle, cancel });
        }
        let result = rx.recv().unwrap_or_else(|_| Err("interrupted".into()));
        self.label("Listening");
        result
    }

    // ------------------------------------------------------------ live mode

    /// Prepare and connect in one go, on this thread.
    pub fn live_start(self: &Arc<Self>, provider: Option<String>, speak: bool) -> Result<(), String> {
        match self.live_prepare(provider, speak)? {
            Some(backend) => self.live_connect(backend, speak),
            None => Ok(()),
        }
    }

    /// `live.start` up to the network: which realtime model, and whether it
    /// may start. None: Live is on or connecting already. Err (already
    /// reported to the client in a live.state) says why it may not.
    fn live_prepare(
        self: &Arc<Self>,
        provider: Option<String>,
        speak: bool,
    ) -> Result<Option<Arc<dyn crate::live_backends::LiveBackend>>, String> {
        use crate::redact::redact;
        {
            let st = self.lock();
            if st.live.is_some() || st.live_starting.is_some() {
                return Ok(None);
            }
        }
        if self.guard_tripped() {
            return Ok(None);
        }
        let cfg = &self.cfg;
        let mut spec = cfg.live_provider.clone();
        let owner = self.lock().owner;
        if let Some(p) = provider.filter(|p| !p.is_empty()) {
            // The app that started the brain sends the user's Live choice;
            // any other client picks only what the brain's config allows (or
            // a local backend).
            let checked = if owner { Ok(p.clone()) } else { crate::egress::check(crate::egress::Kind::LiveProvider, &p, cfg) };
            match checked {
                Ok(s) => spec = s,
                Err(e) => {
                    eprintln!("skynet-brain: refused live.start: {e}");
                    let name = redact(&cut(&p, 256), &[]);
                    self.emit(ev::LIVE_STATE, json!({"on": false, "provider": name, "error": e}));
                    return Err(e);
                }
            }
        }
        let vendor = crate::config::split_spec(&spec).0;
        // The app says which companies the user agreed to (SKYNET_LIVE_AGREED): no other one's
        // Live starts, whoever asks (the owner too) and whatever the speech setting.
        if let Some(agreed) = &cfg.live_agreed
            && vendor != "fake"
        {
            use crate::live_backends::LiveCompany;
            let company = LiveCompany::of(&vendor);
            if !company.is_some_and(|c| agreed.iter().any(|a| a == c.id())) {
                let (reason, who) = match company {
                    Some(c) => (c.needs_agreement(), c.id().to_string()),
                    None => {
                        let v = redact(&cut(&vendor, 64), &[]);
                        (crate::live_backends::no_agreement_for(&v), v)
                    }
                };
                let name = redact(&cut(&spec, 256), &[]);
                self.emit(
                    ev::LIVE_STATE,
                    json!({"on": false, "provider": name, "error": reason, "code": LIVE_NEEDS_CONSENT, "detail": who}),
                );
                return Err(reason);
            }
        }
        // Speech stays on this computer: Live sends audio and the screen out,
        // so each company needs its own consent (the other's never counts),
        // and only for the provider this brain was started with.
        if crate::stt::voice_stays_local(cfg) && vendor != "fake" {
            use crate::live_backends::LiveCompany;
            let company = LiveCompany::of(&vendor);
            if !company.is_some_and(|c| c.allowed(cfg) && spec == cfg.live_provider) {
                let (reason, who) = match company {
                    Some(c) => (c.needs_consent(), c.id().to_string()),
                    None => {
                        let v = redact(&cut(&vendor, 64), &[]);
                        (crate::live_backends::no_consent_for(&v), v)
                    }
                };
                self.emit(
                    ev::LIVE_STATE,
                    json!({"on": false, "provider": spec, "error": reason, "code": LIVE_NEEDS_CONSENT, "detail": who}),
                );
                return Err(reason);
            }
        }
        // The selected provider or none: never another company's on the
        // brain's own initiative, not even when this one has no key.
        let backend = match crate::live_backends::make_backend_speaking(&spec, cfg, cfg.live_silence_ms, speak) {
            Ok(b) => b,
            Err(e) => {
                let kind = if e.starts_with("unknown live provider") { "ValueError" } else { "ProviderError" };
                let missing = crate::config::key_vendor(&spec)
                    .filter(|k| cfg.api_key(k).is_none() && e.contains("API key"))
                    .map(|k| ("missing_key", cfg.key_env_name(&k)));
                return Err(self.live_not_started(&spec, kind, &e, missing));
            }
        };
        let mut st = self.lock();
        st.live_starting = Some(backend.clone());
        st.live_early.clear();
        Ok(Some(backend))
    }

    /// Tell the client why Live did not start; the reason, scrubbed.
    fn live_not_started(&self, name: &str, kind: &str, e: &str, code: Option<(&str, String)>) -> String {
        use crate::redact::redact;
        let reason: String = redact(&format!("{kind}: {e}"), &[])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(300)
            .collect();
        eprintln!("Live startup failed: {reason}");
        let mut data = json!({"on": false, "provider": redact(name, &[]), "error": reason});
        if let Some((code, detail)) = code {
            data["code"] = json!(code);
            data["detail"] = json!(detail);
        }
        self.emit(ev::LIVE_STATE, data);
        reason
    }

    /// The connection of `backend` failed: said, unless Live was turned off
    /// meanwhile (that was told already).
    fn live_failed(&self, backend: &Arc<dyn crate::live_backends::LiveBackend>, e: &str) -> String {
        let mut st = self.lock();
        if !st.live_starting.as_ref().is_some_and(|b| Arc::ptr_eq(b, backend)) {
            return crate::cancel::STOPPED.into();
        }
        st.live_starting = None;
        st.live_early.clear();
        self.live_not_started(&backend.name(), "ProviderError", e, None)
    }

    /// Connect what `live_prepare` made: seconds, or most of a minute with a
    /// server that does not answer. Turning Live off ends it.
    fn live_connect(
        self: &Arc<Self>,
        backend: Arc<dyn crate::live_backends::LiveBackend>,
        speak: bool,
    ) -> Result<(), String> {
        let cfg = &self.cfg;
        let started = (|| -> Result<Arc<crate::live::LiveAgent>, String> {
            let grounder = (!cfg.grounder.is_empty())
                .then(|| crate::live_resolve::Grounder::new(&cfg.grounder, cfg).ok())
                .flatten()
                .map(Mutex::new);
            let (ax, elements) = {
                let st = self.lock();
                (st.capabilities.contains("ax.query"), st.target_app.is_some())
            };
            let resolver = crate::live_resolve::Resolver {
                s: self.clone(),
                ax,
                elements,
                grounder,
                chooser: Some(Mutex::new(crate::decider::get_decider(&cfg.decider, cfg)?)),
                max_choices: 40,
                stats: Mutex::new(Default::default()),
            };
            let decider = crate::decider::get_decider(&cfg.decider, cfg)?;
            let agent = Arc::new(crate::live::LiveAgent::new(self.clone(), backend.clone(), resolver, decider, speak));
            agent.start()?;
            Ok(agent)
        })();
        let agent = match started {
            Ok(a) => a,
            Err(e) => {
                backend.close();
                return Err(self.live_failed(&backend, &e));
            }
        };
        // Closes the agent, once the lock below is free, unless it is told on.
        let _starting = crate::live::Starting(agent.clone());
        {
            let mut st = self.lock();
            if !st.live_starting.as_ref().is_some_and(|b| Arc::ptr_eq(b, &backend)) {
                // Turned off while it connected: the client was told.
                return Err(crate::cancel::STOPPED.into());
            }
            st.live_starting = None;
            st.live_recent.clear();
            // What was said meanwhile, before anything newer.
            for pcm in std::mem::take(&mut st.live_early).chunks(4800) {
                agent.feed_audio(pcm);
            }
            st.live = Some(agent.clone());
            drop_audio(&mut st);
            st.audio_overflow = false;
            // Told under the lock: an off that follows is told after it.
            self.emit(
                ev::LIVE_STATE,
                json!({"on": true, "provider": backend.name(), "fps": backend.max_fps(), "audio_rate": TALK_RATE}),
            );
        }
        // Listening tells clients to drop pending commands and release held input.
        if !self.lock().turn_busy() {
            self.label("Listening");
        }
        // Only now may the model's first line run: Listening would drop it.
        agent.told_on();
        Ok(())
    }

    /// End Live mode, or its start while it still connects.
    pub fn live_stop(&self, notify: bool) {
        let (agent, starting) = {
            let mut st = self.lock();
            st.live_early.clear();
            (st.live.take(), st.live_starting.take())
        };
        if let Some(agent) = agent {
            self.live_close(&agent, notify, None);
        } else if let Some(backend) = starting {
            backend.close(); // `live_connect` finds it is not wanted any more
            if notify {
                self.emit(ev::LIVE_STATE, json!({"on": false, "provider": backend.name()}));
            }
        }
    }

    /// `agent` ended by itself (the provider closed it, nobody used it): the
    /// client hears why, unless Live was turned off meanwhile.
    pub fn live_ended(&self, agent: &Arc<crate::live::LiveAgent>, why: &str) {
        {
            let mut st = self.lock();
            if !st.live.as_ref().is_some_and(|a| Arc::ptr_eq(a, agent)) {
                return;
            }
            st.live = None;
        }
        self.live_close(agent, true, Some(why));
    }

    fn live_close(&self, agent: &Arc<crate::live::LiveAgent>, notify: bool, why: Option<&str>) {
        agent.close();
        if notify {
            agent.decided();
        }
        // A replacement may have started while the old backend was closing.
        let mut st = self.lock();
        if notify && st.live.is_none() && st.live_starting.is_none() {
            let mut data = json!({"on": false, "provider": agent.backend.name()});
            if let Some(why) = why {
                // It ended by itself: what the client's microphone sent
                // meanwhile was for Live, and is no push to talk.
                drop_audio(&mut st);
                data["error"] = json!(crate::redact::redact(why, &[]));
            }
            self.emit(ev::LIVE_STATE, data);
        }
    }

    /// Take the one acting turn for a Live batch. Some (not taking it again)
    /// when this thread already holds it; None while anything else holds it.
    pub fn live_turn(&self) -> Option<LiveTurn<'_>> {
        let me = std::thread::current().id();
        let mut st = self.lock();
        if st.live_turn == Some(me) {
            return Some(LiveTurn { s: self, took: false });
        }
        if st.turn_busy() {
            return None;
        }
        st.live_turn = Some(me);
        Some(LiveTurn { s: self, took: true })
    }

    /// Live `act` / `draw`: the lines through the safety gate and the
    /// current mode, like an Insert. `about`: what the gate cannot read from
    /// them. Err is a tool error.
    pub fn live_act(
        self: &Arc<Self>,
        lines: &[String],
        cancel: &Arc<AtomicBool>,
        scripted: bool,
        mut about: Option<crate::live_resolve::LiveAct>,
    ) -> Result<Vec<String>, String> {
        let Some(_turn) = self.live_turn() else {
            return Ok(vec![BUSY.into()]);
        };
        {
            let st = self.lock();
            st.validate_mode(&st.mode).map_err(|e| format!("ValueError: {}", event_error_text(&e)))?;
            // The Demo never acts outside dry-run, whatever runs its lines: the offline
            // try-out's script (no model chose them) is no exception (`demo_acts`).
            if scripted && is_demo(&self.cfg.provider) && st.mode != "dry-run" {
                return Ok(vec![format!("denied: {DEMO_ONLY}")]);
            }
            if scripted && !st.scripted_ok(&st.mode) {
                return Ok(vec![format!("denied: {DRY_RUN_ONLY}")]);
            }
        }
        let more = about.as_ref().is_some_and(|a| a.more);
        let result = (|| {
            self.fresh(Some(cancel)).map_err(|_| "stopped".to_string())?;
            let decider = crate::decider::get_decider(&self.cfg.decider, &self.cfg)?;
            let mut b = planner::Brain::new(self.clone(), None, decider, cancel.clone());
            let lock = b.acting().map_err(|e| format!("AgentActing: {}", e.message()))?;
            let live = about.is_some();
            if let Some(a) = &mut about {
                a.recent.clone_from(&self.lock().live_recent);
            }
            let r = b.raw_about(lines, about).map_err(|e| format!("ValueError: {e}"));
            drop(lock);
            if live {
                let mut st = self.lock();
                st.live_recent.extend(b.confirmed.iter().map(|l| crate::live::without_text(l)));
                let old = st.live_recent.len().saturating_sub(4);
                st.live_recent.drain(..old);
            }
            r
        })();
        if !more {
            self.label("Listening");
        }
        result
    }

    /// The actionable elements of the target app (only that app when one is
    /// set), in frame pixels. None: the client did not answer.
    pub fn ax_query(&self, cancel: Option<&AtomicBool>) -> Option<Vec<Map<String, Value>>> {
        let key = format!("ax_{}", ids::hex128());
        let reply = self.request(&key, ev::AX_QUERY, json!({"query_id": key}), Duration::from_secs(2), cancel).ok()??;
        // The target's window rects, in the pixels of one frame size.
        let windows: Vec<[i64; 4]> = reply
            .get("windows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let r = r.as_array().filter(|r| r.len() == 4)?;
                let v: Vec<i64> = r.iter().filter_map(Value::as_f64).map(|x| x as i64).collect();
                (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
            })
            .collect();
        let size = reply.get("frame").and_then(Value::as_array).filter(|f| f.len() == 2).and_then(|f| {
            Some((f[0].as_u64()? as u32, f[1].as_u64()? as u32))
        });
        if let Some(size) = size {
            self.guard_learn(size, &windows);
        }
        Some(reply.get("elements")?.as_array()?.iter().filter_map(|e| e.as_object().cloned()).collect())
    }

    /// Whether the keyboard focus is a password field now, as the client's
    /// own check would decide (`ax.query` with `focus: true`). None: the
    /// client cannot tell (no `focus.kind` capability), and is not asked. No
    /// answer within 7 s, or an answer without a kind it names, is Unknown.
    pub fn focus_kind(&self, cancel: Option<&AtomicBool>) -> Result<Option<FocusKind>, Cancelled> {
        if !self.lock().capabilities.contains(skynet_protocol::CAP_FOCUS_KIND) {
            return Ok(None);
        }
        let key = format!("ax_{}", ids::hex128());
        let reply = self.request(&key, ev::AX_QUERY, json!({"query_id": key, "focus": true}), FOCUS_KIND_WAIT, cancel)?;
        let kind = reply
            .and_then(|r| r.get("focus").cloned())
            .and_then(|f| serde_json::from_value::<FocusKind>(f).ok())
            .unwrap_or(FocusKind::Unknown);
        Ok(Some(kind))
    }

}

/// How long the brain waits for a client's focus kind (`Session::focus_kind`).
pub const FOCUS_KIND_WAIT: Duration = Duration::from_secs(7);

pub const HISTORY_TTL_S: f64 = 30.0 * 60.0;
/// The longest push to talk transcribed (also DeepSeek's cap).
pub const MAX_TALK_S: usize = 120;
/// Push-to-talk audio: PCM16 mono at this rate.
pub const TALK_RATE: u32 = 24_000;
/// The microphone kept while Live connects: the last ten seconds.
const MAX_LIVE_EARLY: usize = 10 * 2 * TALK_RATE as usize;

/// Discard the recording so far and its early transcription.
fn drop_audio(st: &mut State) {
    st.audio.clear();
    if let Some(mut e) = st.early.take() {
        e.cancel();
    }
}

/// A `draw.event`'s kind, ids and reporter, checked: at most 32 ids, each a
/// drawing name (`Session.draw_event`).
pub fn draw_event_parts(
    d: &skynet_protocol::brain::DrawEvent,
) -> Result<(&'static str, Vec<String>, &'static str), EventError> {
    use skynet_protocol::brain::{DrawBy, DrawKind};
    let kind = match d.kind {
        DrawKind::Cleared => "cleared",
        DrawKind::Dismissed => "dismissed",
        DrawKind::Moved => "moved",
        DrawKind::Paused => "paused",
        DrawKind::Resumed => "resumed",
    };
    let by = match d.by {
        Some(DrawBy::Client) => "client",
        Some(DrawBy::User) | None => "user",
    };
    let ids = d.ids.clone().unwrap_or_default();
    if ids.len() > 32 || !ids.iter().all(|i| skynet_lines::draw::valid_id(i)) {
        return Err("invalid draw ids".into());
    }
    Ok((kind, ids, by))
}

/// A `draw.event` line between tasks: kept once, the last four.
pub fn add_draw_note(notes: &mut Vec<String>, line: String) {
    if !notes.contains(&line) {
        notes.push(line);
        let extra = notes.len().saturating_sub(4);
        notes.drain(..extra);
    }
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}


fn incoming_kind(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    /// A session whose Live model is `live` and whose app agreed to `agreed`
    /// (SKYNET_LIVE_AGREED; None: not set). No key can be found, so a start
    /// that gets past every consent check stops at the key, before any network.
    fn session(live: &str, agreed: Option<&[&str]>, owner: bool) -> (Arc<Session>, std::sync::mpsc::Receiver<Out>) {
        let mut cfg = Config {
            live_provider: live.into(),
            live_agreed: agreed.map(|a| a.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        };
        for vendor in ["gemini", "openai", "dashscope"] {
            cfg.key_envs.insert(vendor.into(), vec!["SKYNET_TEST_NO_SUCH_KEY_VARIABLE".into()]);
        }
        let hub = Hub { owner_token: OwnerToken::new(TOKEN), ..Default::default() };
        let (tx, rx) = std::sync::mpsc::channel();
        let s = Session::new(cfg, Arc::new(hub), tx);
        let mut create = json!({"client": "t/0", "modes": ["dry-run"], "mode": "dry-run"});
        if owner {
            create["owner_token"] = json!(TOKEN);
        }
        s.create(create).unwrap();
        assert_eq!(s.lock().owner, owner);
        (s, rx)
    }

    /// A stop on its way has taken the job but not yet said that the task is
    /// stopped: a wait does not call it done meanwhile, as the model did.
    #[test]
    fn a_task_being_stopped_is_not_over_yet() {
        let (s, _rx) = session("fake:x", None, false);
        {
            let mut st = s.lock();
            st.tasks.add(1, "tidy up", true);
            st.tasks.done(1);
            (st.current, st.stopping) = (Some(1), true);
        }
        let args = json!({"task": 1, "seconds": 5});
        let waiting = {
            let (s, args) = (s.clone(), args.as_object().unwrap().clone());
            std::thread::spawn(move || s.call("wait", &args))
        };
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished());
        s.stop(true);
        assert_eq!(waiting.join().unwrap(), Ok(json!({"state": "stopped", "label": "Paused"})));
    }

    /// A stop between the first look and the start of an instant command.
    #[test]
    fn an_instant_command_looks_again_before_it_starts() {
        let (s, _rx) = session("fake:x", None, false);
        let intent = s.instant_for("scroll down").unwrap();
        s.lock().stopping = true;
        assert!(s.start_instant("scroll down", intent, true, None, None).is_err());
        let st = s.lock();
        assert!(st.tasks.list().is_empty() && st.job.is_none());
    }

    /// While Live is on, its own label says when input is a takeover: typing
    /// during another program's question is none.
    #[test]
    fn an_mcp_decide_says_thinking_only_while_live_is_off() {
        for on in [false, true] {
            let cfg = Config { decider: "fake".into(), ..Default::default() };
            let (tx, rx) = std::sync::mpsc::channel();
            let s = Session::new(cfg, Arc::new(Hub::default()), tx);
            s.create(json!({"client": "t/0", "modes": ["dry-run"], "mode": "dry-run"})).unwrap();
            if on {
                let backend = Arc::new(Eager { events: Mutex::default(), drained: AtomicBool::new(false), broken: AtomicBool::new(false) });
                s.lock().live_starting = Some(backend.clone());
                s.live_connect(backend, false).unwrap();
            }
            let _ = rx.try_iter().count();
            let q = json!({"questions": [{"name": "q", "kind": "predicate", "instructions": "Is a dialog open?"}]});
            s.call("decide", q.as_object().unwrap()).unwrap();
            let labels: Vec<Value> = rx
                .try_iter()
                .filter_map(|o| match o {
                    Out::Text(t) => serde_json::from_str::<Value>(&t).ok(),
                    _ => None,
                })
                .filter(|m| m["type"] == ev::LABEL_UPDATED)
                .map(|m| m["data"]["label"].clone())
                .collect();
            let told = if on { vec![] } else { vec!["Thinking", "Listening"] };
            assert_eq!(labels, told, "Live on: {on}");
            s.live_stop(false);
        }
    }

    /// `skynet_decide` with a model server that never answers.
    #[test]
    fn a_stop_ends_a_decide_call() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut cfg = Config { decider: "structured:ollama:x".into(), ..Default::default() };
        cfg.base_urls.insert("ollama".into(), format!("http://{}/v1", l.local_addr().unwrap()));
        let (tx, _rx) = std::sync::mpsc::channel();
        let s = Session::new(cfg, Arc::new(Hub::default()), tx);
        s.create(json!({"client": "t/0", "modes": ["dry-run"], "mode": "dry-run"})).unwrap();
        let (asks, (told, answer)) = (s.clone(), std::sync::mpsc::channel());
        std::thread::spawn(move || {
            let questions = json!([{"name": "q", "kind": "predicate", "instructions": "Open?"}]);
            let args = json!({"questions": questions});
            let _ = told.send(asks.call("decide", args.as_object().unwrap()));
        });
        let _held = l.accept().unwrap();
        assert!(answer.recv_timeout(Duration::from_millis(100)).is_err(), "it waits");
        s.stop(true);
        assert_eq!(answer.recv_timeout(Duration::from_secs(20)).unwrap(), Err("interrupted".into()));
        assert!(s.asks.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stop_drops_what_was_said_while_live_connects() {
        let (s, _rx) = session("fake:x", None, false);
        s.lock().live_starting = Some(Arc::new(crate::live_backends::FakeBackend::new("t", None, 300)));
        let mut pcm = vec![2u8];
        pcm.extend([0; 12]);
        pcm.extend([1; 960]);
        s.receive_binary(&pcm).unwrap();
        assert_eq!(s.lock().live_early.len(), 960);
        s.stop(true);
        assert!(s.lock().live_early.is_empty());
        s.receive_binary(&pcm).unwrap();
        assert_eq!(s.lock().live_early.len(), 960, "what comes after it is kept");
    }

    /// The live.state events sent so far.
    fn states(rx: &std::sync::mpsc::Receiver<Out>) -> Vec<Value> {
        rx.try_iter()
            .filter_map(|o| match o {
                Out::Text(t) => serde_json::from_str::<Value>(&t).ok(),
                _ => None,
            })
            .filter(|m| m["type"] == "live.state")
            .map(|m| m["data"].clone())
            .collect()
    }

    /// (code, detail) of the one live.state a start that did not happen sent.
    fn refused(s: &Arc<Session>, rx: &std::sync::mpsc::Receiver<Out>, provider: Option<&str>) -> (String, String) {
        assert!(s.live_start(provider.map(str::to_string), false).is_err());
        let st = states(rx);
        assert_eq!(st.len(), 1, "{st:?}");
        assert_eq!(st[0]["on"], false, "{st:?}");
        (st[0]["code"].as_str().unwrap_or_default().to_string(), st[0]["detail"].as_str().unwrap_or_default().to_string())
    }

    #[test]
    fn live_starts_only_with_a_company_the_app_says_was_agreed_to() {
        // Not set (another client, an older app): as before; here it stops at the missing key.
        let (s, rx) = session("gemini-live:x", None, false);
        assert_eq!(refused(&s, &rx, None).0, "missing_key");
        // Set and empty: no company was agreed to.
        let (s, rx) = session("gemini-live:x", Some(&[]), false);
        assert_eq!(refused(&s, &rx, None), (LIVE_NEEDS_CONSENT.to_string(), "gemini".to_string()));
        // Agreed: past the check, to the key.
        let (s, rx) = session("gemini-live:x", Some(&["gemini"]), false);
        assert_eq!(refused(&s, &rx, None).0, "missing_key");
        let (s, rx) = session("openai-realtime:x", Some(&["gemini", "openai"]), false);
        assert_eq!(refused(&s, &rx, None).0, "missing_key");
        // The other company's agreement never counts.
        let (s, rx) = session("openai-realtime:x", Some(&["gemini"]), false);
        assert_eq!(refused(&s, &rx, None), (LIVE_NEEDS_CONSENT.to_string(), "openai".to_string()));
        // A vendor no one can agree to.
        let (s, rx) = session("qwen:x", Some(&["gemini", "openai"]), false);
        assert_eq!(refused(&s, &rx, None), (LIVE_NEEDS_CONSENT.to_string(), "qwen".to_string()));
        // The owner too, for the configured provider and for one it names.
        let (s, rx) = session("gemini-live:x", Some(&[]), true);
        assert_eq!(refused(&s, &rx, None), (LIVE_NEEDS_CONSENT.to_string(), "gemini".to_string()));
        let (s, rx) = session("gemini-live:x", Some(&["gemini"]), true);
        assert_eq!(refused(&s, &rx, Some("openai-realtime:x")), (LIVE_NEEDS_CONSENT.to_string(), "openai".to_string()));
    }

    #[test]
    fn the_scripted_live_try_out_needs_no_agreement() {
        let (s, rx) = session("fake:x", Some(&[]), false);
        s.live_start(None, false).unwrap();
        let st = states(&rx);
        assert_eq!(st.last().map(|v| v["on"].clone()), Some(json!(true)), "{st:?}");
        s.live_stop(false);
    }

    /// A Live model that talks the moment it is connected. The session asks
    /// for its name to tell the client that Live is on: that waits until the
    /// events were all handled, or for 300 ms when nobody takes them. Asked
    /// for the first time while `broken`, it panics.
    struct Eager {
        events: Mutex<std::collections::VecDeque<crate::live_backends::LiveEvent>>,
        drained: AtomicBool,
        broken: AtomicBool,
    }

    impl crate::live_backends::LiveBackend for Eager {
        fn name(&self) -> String {
            assert!(!self.broken.swap(false, Ordering::SeqCst), "broken on purpose");
            let end = Instant::now() + Duration::from_millis(300);
            while !self.drained.load(Ordering::SeqCst) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            "eager:x".into()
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
        fn send_frame(&self, _frame: &Frame, _note: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn send_text(&self, _text: &str) -> Result<(), String> {
            Ok(())
        }
        fn send_tool_result(&self, _call_id: &str, _name: &str, _result: &Value) -> Result<(), String> {
            Ok(())
        }
        fn next_event(&self, timeout: Duration) -> Option<crate::live_backends::LiveEvent> {
            let next = self.events.lock().unwrap().pop_front();
            if next.is_none() {
                self.drained.store(true, Ordering::SeqCst);
                std::thread::sleep(timeout);
            }
            next
        }
        fn close(&self) {}
        fn mark_stop(&self, _n: u64) {}
    }

    /// Whatever a model says while Live starts, the client hears first that
    /// Live is on (and Listening, which drops pending commands), then all of
    /// it, in order.
    #[test]
    fn live_is_told_on_before_anything_the_model_says() {
        use crate::live_backends::LiveEvent;
        let (s, rx) = session("fake:x", None, false);
        s.label("Paused"); // as after a stop: Live says Listening again
        let _ = rx.try_iter().count();
        let events = [
            LiveEvent::Activity(true),
            LiveEvent::TranscriptIn { text: "say hi".into(), last: true },
            LiveEvent::TranscriptOut("Sure".into()),
            LiveEvent::TurnComplete,
            LiveEvent::ToolCall { call_id: "c1".into(), name: "say".into(), args: json!({"text": "hi"}), batch: 1, asked: crate::live_backends::Asked::Unknown },
        ];
        let backend = Arc::new(Eager { events: Mutex::new(events.into()), drained: AtomicBool::new(false), broken: AtomicBool::new(false) });
        s.lock().live_starting = Some(backend.clone());
        s.live_connect(backend, false).unwrap();
        // The label is sent within microseconds, so its place among the events
        // below could be luck: it was out before the model's events were let go.
        let agent = s.lock().live.clone().unwrap();
        assert_eq!(*agent.label_at_on.lock().unwrap(), "Listening");
        let mut seen = vec![];
        // `say` runs on a thread of its own: read until both it and the state came.
        while !["say", "live.state"].iter().all(|k| seen.iter().any(|s: &String| s.starts_with(k))) {
            let Out::Text(t) = rx.recv_timeout(Duration::from_secs(10)).expect("an event is missing") else { continue };
            let m: Value = serde_json::from_str(&t).unwrap();
            let d = &m["data"];
            seen.push(match m["type"].as_str().unwrap() {
                "live.state" => format!("live.state {}", d["on"]),
                "live.transcript" => format!("live.transcript {} {} {}", d["role"], d["text"], d["final"]),
                "computer.label.updated" => format!("label {}", d["label"]),
                kind @ ("live.activity" | "say") => kind.to_string(),
                _ => continue, // nothing the model said
            });
        }
        s.live_stop(false);
        assert_eq!(
            seen,
            [
                "live.state true",
                "label \"Listening\"",
                "live.activity",
                "live.transcript \"user\" \"say hi\" true",
                "live.transcript \"agent\" \"Sure\" false",
                "live.transcript \"agent\" \"Sure\" true",
                "say",
            ]
        );
    }

    /// A start that ends before the client was told that Live is on leaves
    /// no Live behind: nothing listens, no thread waits, and what the model
    /// said is told nobody.
    #[test]
    fn a_live_that_is_never_told_on_is_closed() {
        use crate::live_backends::LiveEvent;
        for wanted in [true, false] {
            let (s, rx) = session("fake:x", None, false);
            let _ = rx.try_iter().count();
            let events = Mutex::new([LiveEvent::TranscriptOut("Sure".into())].into());
            let backend = Arc::new(Eager { events, drained: AtomicBool::new(false), broken: AtomicBool::new(wanted) });
            // It panics on the way, or it was turned off while it connected.
            s.lock().live_starting = wanted.then(|| backend.clone() as _);
            let b = backend.clone();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.live_connect(b, false)));
            assert_eq!(r.is_err(), wanted);
            assert!(s.lock().live.is_none(), "Live is still on");
            assert_eq!(Arc::strong_count(&backend), 1, "a thread still runs");
            let told: Vec<Value> = rx
                .try_iter()
                .filter_map(|o| match o {
                    Out::Text(t) => serde_json::from_str::<Value>(&t).ok(),
                    _ => None,
                })
                .collect();
            // An off that was asked for is told by the one who asked.
            assert_eq!(told.len(), wanted as usize, "{told:?}");
            assert!(told.iter().all(|m| m["type"] == "live.state" && m["data"]["on"] == false), "{told:?}");
        }
    }

    #[test]
    fn the_agreed_companies_come_from_the_environment_list() {
        assert_eq!(crate::config::live_agreed_list(""), Vec::<String>::new());
        assert_eq!(crate::config::live_agreed_list("gemini,openai"), ["gemini", "openai"]);
        assert_eq!(crate::config::live_agreed_list(" Gemini , ,openai "), ["gemini", "openai"]);
    }
}
