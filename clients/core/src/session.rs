//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends, Focused, PointerAt};
use crate::displays::{self, DisplayRule, Moment};
use crate::frame_gate::FrameGate;
use crate::lines::{self, Line};
use crate::looks::Look;
use crate::media::{self, MediaKind};
use crate::plan::{self, Mapping};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding, WindowInfo};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, StopFlag, UserEvent};
use crate::state::{self, StateLane};
use crate::transport::{Incoming, Transport};

#[derive(Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "skynet-windows/0.1".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// How the captured monitor is picked (`displays::choose`). Fixed: the
    /// scope's display, as set.
    pub display_rule: DisplayRule,
    /// An unchanged screen is sent again this often (s).
    pub heartbeat_s: f64,
    /// The brain's owner token (`SKYNET_OWNER_TOKEN`, which the app that
    /// started the brain gave it): sent once as `owner_token` in
    /// session.create, so the brain knows the client is its owner (Drive
    /// without `SKYNET_DRIVE_ALLOWED`). Never logged; Debug leaves it out.
    pub owner_token: Option<String>,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
            display_rule: DisplayRule::Fixed,
            heartbeat_s: HEARTBEAT_S,
            owner_token: None,
        }
    }
}

/// Every field but the owner token's value (only whether there is one).
impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("client_name", &self.client_name)
            .field("mode", &self.mode)
            .field("scope", &self.scope)
            .field("drive_consent", &self.drive_consent)
            .field("confirm", &self.confirm)
            .field("platform", &self.platform)
            .field("display_rule", &self.display_rule)
            .field("heartbeat_s", &self.heartbeat_s)
            .field("owner_token", &self.owner_token.as_ref().map(|_| "<set>"))
            .finish()
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

/// Asks the user about one `confirm.request` (the app's confirm pill) and
/// returns their answer; it may block until they answer or time runs out.
/// While it waits it calls the second argument every moment: true means the
/// user pressed Esc twice or Stop, and the answer is no.
pub type Confirmer = Box<dyn FnMut(&ConfirmRequest, &mut dyn FnMut() -> bool) -> bool>;

/// `memory.set` text, at most (the protocol's maxLength).
pub const MEMORY_CHARS: usize = 2000;

/// How long a frame sent can be acted on (s): a model may think for a
/// minute while a busy screen sends four frames a second. And how many at most.
const KEEP_FRAMES_S: f64 = 120.0;
/// The most a plan may be behind a screen that has looked the same ever since.
/// "The same" is the gate's coarse measure (FrameGate): a small change of
/// text can escape it, and the longer ago the likelier.
const SAME_AT_MOST_S: f64 = 600.0;
const KEEP_FRAMES: usize = 2000;
/// A position on a frame older than this many needs the picture to be of
/// the same place still: the app's window may have moved since.
const SAME_PLACE_AFTER: usize = 16;
/// An unchanged screen is sent again this often (s), as on macOS: an empty
/// `changed_rect` says it is the same picture.
pub const HEARTBEAT_S: f64 = 1.0;
/// How many reads of an app's elements must fail in a row before the brain's
/// last list of them is emptied and the app is left alone for a while.
const FAILED_READS_EMPTY: u32 = 3;
/// The most frames that go out without a new try to read the elements of an
/// app whose reads fail.
const SKIP_READS_MOST: u32 = 8;
/// The error of `Client::start` when the brain took the connection and then
/// said nothing.
pub const NOT_CREATED: &str = "no session.created from the brain";
/// How the session's log says that a read failed (the reason follows).
pub const ELEMENTS_NOT_READ: &str = "the app's elements were not read";
/// How a line of the session's log about the capture itself begins: how long
/// it takes, a window that cannot be captured (`Capture::notes`).
pub const CAPTURE_NOTE: &str = "capture: ";
/// How long an element table can be acted on (s), and how many elements all
/// kept tables hold at most (the newest table stays in any case).
const KEEP_TABLES_S: f64 = 120.0;
const KEEP_ELEMENTS: usize = 30_000;
/// An element is read again before a line acts on it. For a number from a
/// table older than this many it must also be the only one of its name: a
/// list may have moved on by a row, and each row have a "Delete".
const ONE_OF_ITS_NAME_AFTER: usize = 8;
/// How many entries `log`, `said`, `labels` and `results` keep, the newest.
const KEEP_HISTORY: usize = 1000;
/// How long a stop refuses what was already on its way when no label will say
/// that the brain has read it (it was Paused before, so nothing ran; it
/// reads its messages at once).
const REFUSE_MOST: Duration = Duration::from_secs(3);
/// How long a stop refuses lines planned on a frame from before it, and all
/// lines when its Paused may not come. The brain gives a stopped job two
/// seconds to end.
const REFUSE_OLD_FRAMES: Duration = Duration::from_secs(10);
/// After the person's own request or answer the hand comes to rest: that long
/// pointer motion alone does not take over while no line waits to run.
const HAND_RESTS: Duration = Duration::from_secs(1);

/// How long a window shown again gets before its picture is taken: Windows
/// animates it, and a browser draws its page anew.
const SHOWN_SETTLE: Duration = Duration::from_millis(600);

/// A frame that was sent, for the lines planned on it.
struct SentFrame {
    seq: u32,
    map: Mapping,
    /// When it was captured (session clock).
    at: f64,
}

/// An element table that was sent.
struct SentTable {
    id: String,
    elements: Vec<AxElement>,
    /// The window or dialog each of them was in.
    places: Vec<privacy::Place>,
    /// When it last was the app's (session clock).
    at: f64,
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<SentFrame>,
    guard: FrameGuard,
    /// The last capture found no window of the bound target (`target_gone`).
    no_target_window: bool,
    /// The last try to take a picture failed (an error, not an app without a
    /// window to show).
    capture_failed: bool,
    /// What the last look at the screen found.
    look: Look,
    /// The frames sent that showed the picture of the newest one, and when each
    /// was captured (session clock): the last new one and all since, for
    /// `SAME_AT_MOST_S`.
    same: VecDeque<(u32, f64)>,
    /// Unchanged frames are not sent again (`FrameGate`), except as a
    /// heartbeat. The gate starts over when the region or size changes.
    gate: FrameGate,
    gate_view: Option<([f64; 4], [u32; 2])>,
    /// When the last frame sent was captured (session clock).
    last_sent: Option<f64>,
    tables: VecDeque<SentTable>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    /// Whether that table was sent as `truncated`.
    last_truncated: bool,
    /// Element reads that failed in a row, and how many frames go out
    /// without another try (`send_table`).
    failed_reads: u32,
    skip_reads: u32,
    /// Reads of the elements since the last line about the capture's times:
    /// how many, how long together, and the longest.
    read_times: (u32, Duration, Duration),
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    /// The running line was stopped by the password-field floor after this
    /// many characters of its text (`Input::take_typed`).
    typed: Option<usize>,
    stopped: bool,
    /// The app's Stop, raised before its `cancel` arrives.
    stop: StopFlag,
    /// The brain works on a task (label Thinking or Working). It sends one
    /// line at a time, so the queue is empty while the model thinks: in Drive
    /// the person's input is a takeover then too.
    planning: bool,
    /// A line has just run: input since it began is a takeover in Drive.
    acting: bool,
    /// The brain's last label was Paused: a stop brings no new one.
    paused: bool,
    /// A Stop or takeover the brain may not have read yet: what it sent
    /// before is refused. Over with the brain's Paused or Listening, the
    /// person's next request, a new session, or at `refusing_until`.
    refusing: bool,
    refusing_until: Option<Instant>,
    /// The last frame sent before that stop. A line planned on it or an
    /// earlier one is the stopped task's, also after the next request, until
    /// the brain says that task is over or the time has passed.
    before_stop: Option<(u32, Instant)>,
    /// How many Paused labels the brain still owes for stops: an earlier
    /// stop's must not end a later one's refusal.
    owed: u32,
    /// `forget_audio` brings a Paused too, until then at the latest.
    forgot: Option<Instant>,
    /// The person asked for something since the last stop.
    requested: bool,
    /// When the person last sent a request, answered a question or talked to
    /// Live.
    asked: Option<Instant>,
    /// When their input was last read: what is read next came after that.
    polled: Option<Instant>,
    /// When the person last pressed or let go of a mouse button, by the
    /// events' own clock.
    clicked: Option<f64>,
    /// What the user did while a confirmation waited, for the next `poll_user`.
    kept: Vec<UserEvent>,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Answers confirmations under `ConfirmPolicy::Ask`.
    confirmer: Option<Confirmer>,
    /// Why the gate asks, by command (`computer.safety.finished` with
    /// outcome "confirm"), newest last, for the confirm pill's words.
    confirm_reasons: VecDeque<(String, String)>,
    /// Drawings and the companion (an app with an overlay sends `draw`).
    overlay: Option<Box<dyn crate::draw::Overlay>>,
    /// Where `copy` puts its picture.
    clipboard: Option<Box<dyn crate::clip::Clipboard>>,
    pub scene: crate::draw::Scene,
    companion: crate::draw::Companion,
    audio_seq: u32,
    /// The agent's voice (PCM16 24 kHz mono), oldest first, for the app to play.
    pub voice: VecDeque<Vec<u8>>,
    /// Events this client does not act on itself (live.state,
    /// live.transcript, live.activity ...), with their data, for the app.
    pub events: VecDeque<(String, Value)>,
    /// Local-only notes (never sent to the brain or a model). This list and
    /// the three below keep the newest [`KEEP_HISTORY`]: read what is new
    /// with `log_since` and `results_since`, not by index.
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// How many entries of `log`, `results` and `said` were dropped.
    log_dropped: usize,
    results_dropped: usize,
    said_dropped: usize,
    /// Why the last capture had no picture, noted when it changes.
    no_frame: Option<privacy::Refusal>,
    /// What the brain is told of the app in front and the focus.
    state: StateLane,
    /// The brain reads the pointer of a request.
    takes_pointer: bool,
    /// Where the pointer was at the request about to be sent.
    pointer: Option<PointerAt>,
    /// The displays as `session.create` told them: the brain maps a pointer
    /// on a whole display by them.
    told_displays: Vec<DisplayInfo>,
}

/// Drop the oldest entries past [`KEEP_HISTORY`]; how many.
fn keep_newest<E>(list: &mut Vec<E>) -> usize {
    let over = list.len().saturating_sub(KEEP_HISTORY);
    list.drain(..over);
    over
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            guard,
            no_target_window: false,
            capture_failed: false,
            look: Look::Nothing,
            same: VecDeque::new(),
            gate: FrameGate::default(),
            gate_view: None,
            last_sent: None,
            tables: VecDeque::new(),
            last_table: None,
            last_truncated: false,
            failed_reads: 0,
            skip_reads: 0,
            read_times: Default::default(),
            table_serial: 0,
            arbiter: InputArbiter::new(),
            queue: VecDeque::new(),
            wake: None,
            finished: Vec::new(),
            typed: None,
            stopped: false,
            stop: StopFlag::default(),
            planning: false,
            acting: false,
            paused: false,
            refusing: false,
            refusing_until: None,
            before_stop: None,
            owed: 0,
            forgot: None,
            requested: false,
            asked: None,
            polled: None,
            clicked: None,
            kept: Vec::new(),
            monitor: None,
            confirmer: None,
            confirm_reasons: VecDeque::new(),
            overlay: None,
            clipboard: None,
            scene: crate::draw::Scene::default(),
            companion: crate::draw::Companion::Idle,
            audio_seq: 0,
            voice: VecDeque::new(),
            events: VecDeque::new(),
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
            log_dropped: 0,
            results_dropped: 0,
            said_dropped: 0,
            no_frame: None,
            state: StateLane::default(),
            takes_pointer: false,
            pointer: None,
            told_displays: Vec::new(),
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn note(&mut self, line: String) {
        self.log.push(line);
        self.log_dropped += keep_newest(&mut self.log);
    }

    /// Where `log` stands now, for `log_since`.
    pub fn log_mark(&self) -> usize {
        self.log_dropped + self.log.len()
    }

    /// The notes since `mark` that are still kept.
    pub fn log_since(&self, mark: usize) -> &[String] {
        self.log.get(mark.saturating_sub(self.log_dropped)..).unwrap_or_default()
    }

    /// Where `results` stands now, for `results_since`.
    pub fn results_mark(&self) -> usize {
        self.results_dropped + self.results.len()
    }

    /// The results since `mark` (0: all) that are still kept.
    pub fn results_since(&self, mark: usize) -> &[CommandResult] {
        self.results.get(mark.saturating_sub(self.results_dropped)..).unwrap_or_default()
    }

    /// How many of the oldest `results` and `said` are no longer kept.
    pub fn dropped(&self) -> (usize, usize) {
        (self.results_dropped, self.said_dropped)
    }

    /// What the last look at the screen (`capture_once`) found.
    pub fn last_look(&self) -> Look {
        self.look
    }

    /// The person stopped or took over: what the brain sent before it knows
    /// is refused from here on.
    fn refuse(&mut self) {
        let now = Instant::now();
        if self.before_stop.is_none_or(|(_, end)| now >= end) {
            // The stops before this one are over; a talk dropped just now
            // (`forget_audio`) may still be answered.
            self.owed = u32::from(self.forgot.is_some_and(|end| now < end));
        }
        // The brain says Paused when that is news: not for a stop that only
        // repeats the last one.
        if self.requested || (self.owed == 0 && !self.paused) {
            self.owed += 1;
        }
        self.requested = false;
        self.planning = false;
        self.refusing = true;
        self.refusing_until = match self.owed {
            0 => Some(now + REFUSE_MOST),
            1 if !self.paused => None, // its Paused comes
            _ => Some(now + REFUSE_OLD_FRAMES),
        };
        self.before_stop = Some((self.seq, now + REFUSE_OLD_FRAMES));
    }

    /// The person asks for something new: what comes next is for that.
    fn requested(&mut self) {
        self.refusing = false;
        self.requested = true;
        self.asked = Some(Instant::now());
    }

    fn refusing(&mut self) -> bool {
        if self.refusing_until.is_some_and(|end| Instant::now() >= end) {
            self.refusing = false;
            self.refusing_until = None;
        }
        self.refusing
    }

    /// Whether `c` was sent before the brain read the last stop.
    fn refuses(&mut self, c: &WireCommand) -> bool {
        let old = self.before_stop.is_some_and(|(last, end)| {
            Instant::now() < end && c.frame_seq.or(c.seq).is_some_and(|seq| seq <= last)
        });
        self.refusing() || old
    }

    /// How the pixels of the frame `seq` map to the screen, while it is kept
    /// and, for one from long ago, still shows the same place. A frame no
    /// longer kept will do when the screen has shown the same ever since.
    fn mapping(&self, seq: Option<u32>) -> Result<Mapping, &'static str> {
        if let (Some(seq), Some(oldest), Some(map)) = (seq, self.frames.front(), self.newest_mapping())
            && seq < oldest.seq
            && self.same_since(seq)
        {
            return Ok(map);
        }
        let back = seq.and_then(|s| self.frames.iter().rev().position(|f| f.seq == s)).ok_or("no_frame_mapping")?;
        let map = self.frames[self.frames.len() - 1 - back].map;
        if back >= SAME_PLACE_AFTER && Some(map) != self.newest_mapping() {
            return Err("stale_target");
        }
        Ok(map)
    }

    /// Every frame sent after `seq` showed the same picture as it, and it is
    /// not from longer ago than `SAME_AT_MOST_S`.
    fn same_since(&self, seq: u32) -> bool {
        self.same.iter().any(|(s, at)| *s == seq && self.now() - at <= SAME_AT_MOST_S)
    }

    /// The frame `seq` is from longer ago than frames are kept, and newer ones
    /// showed something else; or the newest is that old and the last try to
    /// look again failed, so nobody knows what is there now. An app at rest,
    /// which sends no new frames, is neither.
    fn outdated(&self, seq: Option<u32>) -> bool {
        let (Some(seq), Some(newest)) = (seq, self.frames.back()) else { return false };
        let old = |f: &SentFrame| self.now() - f.at > KEEP_FRAMES_S;
        if self.capture_failed && old(newest) {
            return true;
        }
        let sent = self.frames.iter().find(|f| f.seq == seq);
        seq < newest.seq && !self.same_since(seq) && sent.is_none_or(old)
    }

    fn newest_mapping(&self) -> Option<Mapping> {
        self.frames.back().map(|f| f.map)
    }

    /// Private mode: the bound app instance is gone (it exited, or its pid
    /// now belongs to another process), as the last capture found it: the
    /// frame guard latched on it, or there was no window of it to capture
    /// (`Refusal::NoTargetWindow`, so the guard never ran) and the process
    /// no longer runs. A minimized or hidden target that still runs is not
    /// gone. Capture stays off either way; a new session binds again.
    pub fn target_gone(&self) -> bool {
        let Some(b) = self.binding() else { return false };
        self.guard.target_exited() || (self.no_target_window && self.b.probe.start_time(b.pid) != Some(b.start_time))
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if self.overlay.is_some() {
            capabilities.push("draw".into());
        }
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        if self.b.input.tells_focus_kind() {
            capabilities.push(CAPABILITIES[2].to_string()); // focus.kind: ax.query with focus
        }
        if self.b.input.tells_state() {
            capabilities.push(CAP_FOCUS_ID.to_string());
        }
        if self.cfg.display_rule != DisplayRule::Fixed {
            self.choose_display();
        }
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let CaptureScope::Private { display, .. } = self.cfg.scope
            && let Some(index) = displays.iter().position(|d| d.id == display)
        {
            displays[..=index].rotate_right(1);
        }
        self.told_displays = displays.clone();
        let create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
        };
        let mut create = serde_json::to_value(&create).map_err(|e| format!("session.create: {e}"))?;
        if let Some(token) = &self.cfg.owner_token {
            // Not a field of the wire type: the brain takes it out before reading the rest.
            create["owner_token"] = json!(token);
        }
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(BrainEvent::SessionCreated(c)) = self.pump(deadline - Instant::now())? {
                return Ok(c);
            }
        }
        Err(NOT_CREATED.into())
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.requested();
        let data = self.with_pointer(json!({ "text": text }));
        self.send(ev::INPUT_TEXT_APPEND, &data)
    }

    /// Where the pointer was when the person asked for what is sent next
    /// (`send_text`, `audio_end`; for that one only): a spoken "click" lands
    /// there. None: not known, or over the client's own windows.
    pub fn set_request_pointer(&mut self, at: Option<PointerAt>) {
        self.pointer = at;
    }

    /// `data` of a request with its pointer, when that is over what the brain
    /// sees: on the captured display, in Private mode over the app's window in
    /// the newest frame. Nothing is said of one that is elsewhere.
    fn with_pointer(&mut self, mut data: Value) -> Value {
        let Some(at) = self.pointer.take().filter(|_| self.takes_pointer) else { return data };
        let inside = |[x, y, w, h]: [f64; 4]| x <= at.x && at.x < x + w && y <= at.y && at.y < y + h;
        let seen = match self.binding() {
            Some(app) => at.owner == Some(app) && self.newest_mapping().is_some_and(|m| inside(m.region)),
            None => {
                let display = self.cfg.scope.display();
                let of = |list: &[DisplayInfo]| list.iter().find(|d| d.id == display).cloned();
                let now = of(&self.b.capture.displays());
                now.is_some() && now == of(&self.told_displays) && self.b.capture.display_bounds(display).is_some_and(inside)
            }
        };
        if seen {
            data["pointer"] = json!(Point { x: at.x, y: at.y });
        }
        data
    }

    /// History's "Replay in Dry-run": the brain starts it as a model task
    /// (the title may be model text), so it is never remembered.
    pub fn send_replay(&mut self, text: &str) -> Result<(), String> {
        self.requested();
        self.pointer = None;
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text, "replay": true }))
    }

    /// `memory.set`: the user's local memory as planner context for this
    /// session ("" clears it), cut to the protocol's 2000 characters.
    pub fn set_memory(&mut self, text: &str) -> Result<(), String> {
        let text: String = text.chars().take(MEMORY_CHARS).collect();
        self.send(ev::MEMORY_SET, &json!({ "text": text }))
    }

    /// Pick the monitor to capture by the display rule, as a request
    /// starts (the app calls it before each request). Returns its id.
    pub fn choose_display(&mut self) -> u32 {
        self.b.capture.refresh();
        let windows = self.b.capture.windows();
        self.pick_display(&windows)
    }

    fn pick_display(&mut self, windows: &[WindowInfo]) -> u32 {
        let current = self.cfg.scope.display();
        if self.cfg.display_rule == DisplayRule::Fixed {
            return current;
        }
        let binding = self.binding();
        let app = binding.and_then(|b| privacy::private_display(b, &self.b.capture.displays(), windows));
        let now = Moment {
            pointer: self.b.capture.pointer(),
            app,
            private: binding.is_some(),
        };
        let next = displays::choose(&self.cfg.display_rule, current, &self.b.capture.monitors(), now);
        if next != current {
            match &mut self.cfg.scope {
                CaptureScope::FullScreen { display } | CaptureScope::Private { display, .. } => *display = next,
            }
            self.note(format!("display {current} -> {next}"));
        }
        next
    }

    /// The picture a request goes with, before its words: Background's app is
    /// shown again first when it was minimized since the session began
    /// (`show_target`), and has a moment to draw itself; then the monitor is
    /// picked (`choose_display`) and one frame sent. The error
    /// `safety::STOPPED_BY_USER`: the person stopped it meanwhile, so the
    /// request must not be sent.
    pub fn capture_for_request(&mut self) -> Result<bool, String> {
        if self.show_target() {
            std::thread::sleep(SHOWN_SETTLE);
        }
        self.choose_display();
        self.no_frame = None; // a request's log says why it had no picture
        if self.failed_reads > 0 {
            // A request is worth a new try, on an unchanged screen too.
            self.skip_reads = 0;
            self.last_sent = None;
        }
        // The focus is read while the picture is taken.
        self.state.requested();
        self.look(true);
        let sent = self.capture(false)?;
        self.tell_request_state()?;
        Ok(sent)
    }

    /// The brain plans or a line waits: the state is looked at now and then.
    fn works(&self) -> bool {
        self.planning || !self.queue.is_empty()
    }

    /// Looks at the app in front, and begins to read the focus. A session that
    /// posts nothing asks no app for its focus.
    fn look(&mut self, request: bool) {
        if !self.state.on || self.stopped {
            return;
        }
        let tell = self.state.look(request);
        let front = self.b.input.front_app();
        let display = self.b.capture.display_bounds(self.cfg.scope.display());
        let name = privacy::frontmost_for_wire(front.as_ref(), &self.cfg.scope, display);
        self.state.front = match front.zip(name) {
            Some((f, name)) => self.state.front_name(name, f.owner),
            None => None,
        };
        let ask = !self.cfg.mode.posts_nothing() && !self.state.settling();
        if ask {
            self.b.input.begin_focus_read(self.cfg.mode, self.binding());
        }
        self.state.reads(tell, ask);
    }

    /// The focus read in progress, when it is over. True when none goes on.
    fn take_focus(&mut self) -> Option<bool> {
        let read = if self.state.unread() { Focused::Unknown } else { self.b.input.focus_read()? };
        let region = self.newest_mapping().map(|m| m.region);
        let focus = privacy::focus_for_wire(&read, &self.cfg.scope, region, self.state.after());
        let focus = focus.filter(|f| self.state.at_rest(f)).and_then(|f| self.state.tellable(&read, f));
        Some(self.state.read_over(focus))
    }

    /// What a request goes with: the state as it is now, its focus only when
    /// that is read within [`state::REQUEST_WAIT`] (it is told later otherwise).
    fn tell_request_state(&mut self) -> Result<(), String> {
        if !self.state.on || self.stopped {
            return Ok(());
        }
        let end = Instant::now() + state::REQUEST_WAIT;
        while self.state.reading() && self.take_focus().is_none() {
            if self.stop.raised() || Instant::now() >= end {
                break; // unknown so far
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.tell_state(true)
    }

    /// `client.state`, when something in it changed (`tell`: anyway).
    fn tell_state(&mut self, tell: bool) -> Result<(), String> {
        let state = ClientState {
            held: self.b.input.held(),
            frontmost_app: self.state.front.clone(),
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            ax_focus: self.state.focus(),
        };
        if self.state.tells(&state, tell) { self.send(ev::CLIENT_STATE, &state) } else { Ok(()) }
    }

    /// One step of `client.state`, after each message or when a look is due.
    fn step_state(&mut self) -> Result<(), String> {
        if !self.state.on || self.stopped {
            return Ok(());
        }
        if self.state.expire() {
            self.tell_state(false)?;
        }
        if self.state.reading() {
            return self.take_focus().map_or(Ok(()), |tell| self.tell_state(tell));
        }
        if self.state.due(self.works()) {
            self.look(false);
        }
        Ok(())
    }

    /// Background: with no window of the app on screen, show its minimized
    /// one again behind the person's windows (`Capture::show_again`). True
    /// when one was shown.
    pub fn show_target(&mut self) -> bool {
        let Some(target) = self.binding() else { return false };
        if self.cfg.mode != Mode::Background || self.stopped || self.guard.tripped().is_some() {
            return false;
        }
        let shown = self.b.capture.show_again(target);
        if shown {
            self.note("the target was minimized: shown again".into());
        }
        shown
    }

    /// Background's app is a browser (or built on one) completely behind
    /// other windows: its picture is an old one (`Capture::page_covered`).
    pub fn page_covered(&self) -> bool {
        self.cfg.mode == Mode::Background && self.binding().is_some_and(|t| self.b.capture.page_covered(t))
    }

    /// Background's app runs, but the last capture found no window of it on
    /// screen: minimized, hidden or on another virtual desktop.
    pub fn target_hidden(&self) -> bool {
        self.no_target_window && !self.target_gone()
    }

    /// Capture and send one frame if the scope allows it and something
    /// changed since the last frame sent (or the heartbeat is due), then the
    /// target's element table (Private mode). Returns whether a frame was sent.
    /// A stop that ends the read of the elements is no failure: the frame went
    /// out, and the stop itself is handled next (`cancel`, `poll_user`).
    pub fn capture_once(&mut self) -> Result<bool, String> {
        self.capture_after(false)
    }

    /// `capture_once`, `rests` when the looks before it say that the screen is
    /// at rest after a command (`Looks::tells_rest`): the same picture again is
    /// then sent as a heartbeat at once, and the brain, which waits for the
    /// screen to come to rest, goes on.
    pub fn capture_after(&mut self, rests: bool) -> Result<bool, String> {
        match self.capture(rests) {
            Err(why) if why == safety::STOPPED_BY_USER => Ok(true),
            sent => sent,
        }
    }

    fn capture(&mut self, rests: bool) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        (self.capture_failed, self.look) = (true, Look::Nothing);
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        let windows = self.b.capture.windows();
        // A chosen monitor (it may come and go) and Private mode following
        // the app are checked every frame; the pointer only per request.
        // So is a monitor that went away under any rule but Fixed.
        let every_frame = match self.cfg.display_rule {
            DisplayRule::Monitor(_) => true,
            DisplayRule::FollowApp => self.binding().is_some(),
            DisplayRule::Pointer => self.b.capture.display_bounds(self.cfg.scope.display()).is_none(),
            DisplayRule::Fixed => false,
        };
        if every_frame {
            self.pick_display(&windows);
        }
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let plan = privacy::plan_capture(&self.cfg.scope, bounds, &windows);
        self.no_target_window = plan.as_ref().is_err_and(|r| *r == privacy::Refusal::NoTargetWindow);
        let plan = match plan {
            Ok(p) => p,
            Err(why) => {
                self.capture_failed = false;
                if self.no_frame.as_ref() != Some(&why) {
                    self.note(format!("no frame: {why:?}"));
                    self.no_frame = Some(why);
                }
                return Ok(false);
            }
        };
        self.no_frame = None;
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let called = self.now();
        let looked = self.b.capture.look(display, &plan);
        self.note_capture();
        let seen = looked?;
        self.capture_failed = false;
        // Never later than the pixels: a picture the OS made before the last
        // command must not count as what came of it.
        let captured = seen
            .taken
            .map_or(called, |t| called.min(t.saturating_duration_since(self.started).as_secs_f64()));
        let frame = seen.frame;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.note(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        let size = [frame.width, frame.height];
        let changed_rect = match frame.grid.as_deref().filter(|g| !g.is_empty()) {
            None => None,
            Some(grid) => {
                let view = (plan.region, size);
                if self.gate_view != Some(view) {
                    self.gate.reset();
                    self.gate_view = Some(view);
                }
                let blind = FrameGate::cells_in(plan.region, &seen.blind);
                if !blind.is_empty() {
                    // No change is told, but nobody can say it is the same.
                    self.same.clear();
                }
                match self.gate.feed_at(grid, frame.width, frame.height, called, &blind) {
                    Some(rect) => Some(rect.to_vec()),
                    // A heartbeat: the same picture, nothing to check again.
                    // (Nobody can say that of a picture with parts missing.)
                    None if rests && blind.is_empty()
                        || self.last_sent.is_none_or(|t| captured - t >= self.cfg.heartbeat_s) =>
                    {
                        Some(Vec::new())
                    }
                    None => {
                        self.look = Look::Same;
                        return Ok(false);
                    }
                }
            }
        };
        // Only a frame that goes out is encoded.
        let frame = match self.b.capture.encode(frame) {
            Ok(f) => f,
            Err(why) => {
                if changed_rect.as_ref().is_none_or(|r| !r.is_empty()) {
                    self.gate_view = None; // the change is still to be sent
                }
                self.capture_failed = true;
                return Err(why);
            }
        };
        self.look = match &changed_rect {
            None => Look::Unknown,
            Some(rect) if rect.is_empty() => Look::Same,
            Some(_) => Look::Changed,
        };
        self.last_sent = Some(captured);
        self.seq += 1;
        if self.look != Look::Same {
            self.same.clear();
        }
        self.same.push_back((self.seq, captured));
        while self.same.front().is_some_and(|(_, at)| captured - at > SAME_AT_MOST_S) {
            self.same.pop_front();
        }
        let seq = self.seq;
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        let map = Mapping {
            region: plan.region,
            frame: size,
        };
        self.frames.push_back(SentFrame { seq, map, at: captured });
        while self.frames.len() > KEEP_FRAMES || self.frames.front().is_some_and(|f| captured - f.at > KEEP_FRAMES_S) {
            self.frames.pop_front();
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
        }
        Ok(true)
    }

    /// What the capture has to say, and with its times those of the reads of
    /// the elements, in the local log.
    fn note_capture(&mut self) {
        let notes = self.b.capture.notes();
        if notes.is_empty() {
            return;
        }
        for n in notes {
            self.note(format!("{CAPTURE_NOTE}{n}"));
        }
        let (reads, all, longest) = std::mem::take(&mut self.read_times);
        if reads > 0 {
            self.note(format!(
                "{CAPTURE_NOTE}elements read {reads} times, {} ms each, {} ms at most",
                all.as_millis() / reads as u128,
                longest.as_millis()
            ));
        }
    }

    /// The element table of the frame `seq`. When the app's elements cannot be
    /// read the session goes on from the picture. The brain asks before a
    /// click on a "Delete" by the name in its last table, so one that lists
    /// something is kept at first: the frame goes out without a table, and the
    /// next one is read again. From the [`FAILED_READS_EMPTY`]th failure in a
    /// row, or without such a table, an empty one marked `truncated` is sent
    /// (there may be elements, none are listed). From that failure on the app
    /// is also left alone for 1, 2, 4 and at most [`SKIP_READS_MOST`] frames:
    /// it may hang, and each try waits for it. Only a read the person stopped
    /// is an error.
    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let read = if self.skip_reads > 0 {
            self.skip_reads -= 1;
            None
        } else {
            let began = Instant::now();
            let read = self.b.ax.tree(target, region, size);
            let took = began.elapsed();
            let (reads, all, longest) = self.read_times;
            self.read_times = (reads + 1, all + took, longest.max(took));
            match read {
                // As a failed read, but the third time the windows that do
                // answer are listed.
                Ok(tree) if self.b.ax.missed_window() => {
                    if self.failed_reads + 1 < FAILED_READS_EMPTY
                        && self.last_table.as_ref().is_some_and(|(listed, _)| !listed.is_empty())
                    {
                        self.failed_reads += 1;
                        self.note(format!("{ELEMENTS_NOT_READ}: a window of the app did not answer"));
                        return Ok(());
                    }
                    Some(tree)
                }
                Ok(tree) => {
                    self.failed_reads = 0;
                    Some(tree)
                }
                Err(why) if why == safety::STOPPED_BY_USER => {
                    // This frame has no table: the next is due at once.
                    self.last_sent = None;
                    return Err(why);
                }
                Err(why) => {
                    self.failed_reads += 1;
                    self.note(format!("{ELEMENTS_NOT_READ}: {why}"));
                    if self.failed_reads >= FAILED_READS_EMPTY {
                        let more = (self.failed_reads - FAILED_READS_EMPTY).min(16);
                        self.skip_reads = (1 << more).min(SKIP_READS_MOST);
                    } else if self.last_table.as_ref().is_some_and(|(listed, _)| !listed.is_empty()) {
                        return Ok(());
                    }
                    None
                }
            }
        };
        let cut = read.is_some() && self.b.ax.cut();
        let (elements, places, truncated) = match &read {
            Some(tree) => privacy::placed_table(tree, target, size),
            None => (Vec::new(), Vec::new(), true),
        };
        let truncated = truncated || cut;
        let now = self.now();
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && self.last_truncated == truncated
            && let Some(last) = self.tables.back_mut()
            && last.places == places // (else another dialog, that looks the same)
        {
            last.at = now;
            let table = last.id.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        let unread = elements.iter().filter(|e| e.unread == Some(true)).count();
        if unread > 0 {
            self.note(format!("text not read of {unread} field(s)"));
        }
        if cut {
            self.note("not every element of the app was read".into());
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back(SentTable { id: table.clone(), elements: elements.clone(), places, at: now });
        let mut held: usize = self.tables.iter().map(|t| t.elements.len()).sum();
        while self.tables.len() > 1 && (held > KEEP_ELEMENTS || now - self.tables[0].at > KEEP_TABLES_S) {
            held -= self.tables.pop_front().map_or(0, |t| t.elements.len());
        }
        self.last_table = Some((elements.clone(), size));
        self.last_truncated = truncated;
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`, or
    /// when `client.state` has something to do.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        let event = self.receive(timeout)?;
        self.step_state()?;
        Ok(event)
    }

    fn receive(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let timeout = self.state.wait(self.works()).filter(|_| !self.stopped).map_or(timeout, |t| timeout.min(t));
        let text = match self.t.recv(timeout)? {
            // Only when nothing has arrived: a stop already sent comes first.
            None => return self.run_queue().map(|_| None),
            Some(Incoming::Binary(b)) => {
                // The agent's voice; anything else is ignored.
                if let Ok((MediaKind::VoiceOut, _, _, pcm)) = media::decode(&b) {
                    self.voice.push_back(pcm.to_vec());
                    while self.voice.len() > 512 {
                        self.voice.pop_front();
                    }
                }
                return Ok(None);
            }
            Some(Incoming::Closed) => return Err("brain closed the session".into()),
            Some(Incoming::Text(t)) => t,
        };
        // One message this client cannot read is skipped, not the end of the
        // session: only the socket itself failing ends it.
        let event = match BrainEvent::parse(&text) {
            Ok(e) => e,
            Err(why) => {
                self.note(format!("skipped: {why}"));
                return Ok(None);
            }
        };
        if let BrainEvent::Other(kind) = &event
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            if kind == ev::SAFETY_FINISHED
                && v["data"]["outcome"] == "confirm"
                && let (Some(id), Some(why)) = (v["data"]["cmd_id"].as_str(), v["data"]["reason"].as_str())
            {
                self.confirm_reasons.push_back((id.to_string(), why.to_string()));
                while self.confirm_reasons.len() > 16 {
                    self.confirm_reasons.pop_front();
                }
            }
            self.events.push_back((kind.clone(), v["data"].clone()));
            while self.events.len() > 256 {
                self.events.pop_front();
            }
        }
        self.handle(&event)?;
        Ok(Some(event))
    }

    /// The event that has just come (the newest of `events`) tells of the
    /// person's speech to Live.
    fn of_user(&self, kind: &str) -> bool {
        let who = match kind {
            ev::LIVE_ACTIVITY => "who",
            ev::LIVE_TRANSCRIPT => "role",
            _ => return false,
        };
        self.events.back().is_some_and(|(_, data)| data[who] == "user")
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => {
                self.session = Some(c.session.clone());
                (self.planning, self.refusing, self.before_stop) = (false, false, None);
                (self.paused, self.requested, self.owed) = (false, false, 0);
                self.takes_pointer = c.request_pointer;
                self.state.begin(c.request_pointer && self.b.input.tells_state(), c.expect_focus);
            }
            BrainEvent::Label(l) => {
                let planning = matches!(l.label.as_str(), "Thinking" | "Working");
                if planning && !self.planning {
                    // What the person did before this is no takeover: the
                    // click that sent the request, or answered the question.
                    self.poll_user()?;
                }
                self.planning = planning;
                self.paused = l.label == "Paused";
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    if self.paused {
                        self.requested &= self.owed > 0; // that Paused is not for the request
                        self.owed = self.owed.saturating_sub(1);
                    }
                    // Not while a stop before the last one is unanswered: then
                    // this label is from before the last one.
                    if self.owed == 0 || (!self.paused && self.owed == 1) {
                        self.refusing = false;
                    }
                    // The answer to a stop is Paused. A Listening may be from just
                    // before it, with a new line behind it (Live's next step).
                    if self.paused && self.owed == 0 {
                        (self.before_stop, self.forgot) = (None, None);
                    }
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.queue.clear();
                    self.wake = None;
                    self.release_input();
                    if self.state.on && !self.stopped && !self.state.told_held(&self.b.input.held()) {
                        self.tell_state(false)?;
                    }
                }
                self.labels.push(l.label.clone());
                keep_newest(&mut self.labels);
                self.companion = crate::draw::Companion::from_label(&l.label);
                self.show_overlay(None);
            }
            BrainEvent::Say(s) => {
                self.said.push(s.text.clone());
                self.said_dropped += keep_newest(&mut self.said);
            }
            // Said to Live: a request, like one that was typed. While something
            // runs, late words (or its own voice in the microphone) are none.
            BrainEvent::Other(kind) if self.of_user(kind) => {
                if !self.planning && !self.acting && self.queue.is_empty() {
                    self.asked = Some(Instant::now());
                }
            }
            // The brain writes a line that enters keys masked in its messages
            // (its stop message included), so the message is kept: the
            // parity runs read it here.
            BrainEvent::Error(e) => self.note(format!("brain error {}: {}", e.code, e.message)),
            BrainEvent::Commands(c) => {
                for c in &c.cmds {
                    if self.refuses(c) {
                        // On its way when the person stopped: answered, never run.
                        self.finished.push(CommandResult {
                            cmd_id: c.cmd_id.clone(),
                            ok: false,
                            at: self.now(),
                            error: Some(safety::STOPPED_BY_USER.into()),
                            observed: None,
                        });
                    } else {
                        self.queue.push_back(c.clone());
                    }
                }
                self.run_queue()?;
            }
            BrainEvent::ConfirmRequest(r) => {
                // The gate's reason for this command, when the brain sent it before.
                let mut r = r.clone();
                if r.reason.is_none() {
                    r.reason = self
                        .confirm_reasons
                        .iter()
                        .rev()
                        .find(|(id, _)| Some(id) == r.cmd_id.as_ref())
                        .map(|(_, why)| why.clone());
                } else if let (Some(id), Some(why)) = (&r.cmd_id, &r.reason) {
                    // The request's own reason is the one asked (`confirm_reason`).
                    self.confirm_reasons.push_back((id.clone(), why.clone()));
                    while self.confirm_reasons.len() > 16 {
                        self.confirm_reasons.pop_front();
                    }
                }
                let approved = !self.stopped
                    && !self.refusing()
                    && !self.stop.raised()
                    && match self.cfg.confirm {
                        ConfirmPolicy::Deny => false,
                        ConfirmPolicy::Approve => true,
                        ConfirmPolicy::Ask => self.ask_user(&r)?,
                    };
                // Never the summary: it may hold text typed into a password field.
                self.note(format!(
                    "confirm {:?}: {} ({})",
                    approved,
                    r.cmd_id.as_deref().unwrap_or("?"),
                    r.reason.as_deref().unwrap_or("no reason")
                ));
                self.send(
                    ev::CONFIRM_REPLY,
                    &ConfirmReply {
                        confirm_id: r.confirm_id.clone(),
                        approved,
                    },
                )?;
            }
            BrainEvent::AxQuery(q) if q.focus == Some(true) => {
                // Only what the password-field floor would decide for the
                // focus now (Background: inside the bound target), never
                // an element or a value. Nothing is asked of a session that
                // posts nothing.
                let focus = if self.cfg.mode.posts_nothing() {
                    FocusKind::Unknown
                } else {
                    let target = self.binding();
                    self.b.input.focus_kind(self.cfg.mode, target)
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements: Vec::new(),
                        frame: None,
                        focus: Some(focus),
                    },
                )?;
            }
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.newest_mapping()) {
                    (Some(target), Some(m)) => match self.b.ax.tree(target, m.region, m.frame) {
                        Ok(tree) => (privacy::element_table(&tree, target, m.frame).0, Some(m.frame)),
                        // The app's tree could not be read: no elements, the session goes on.
                        Err(why) => {
                            self.note(format!("ax.query: {why}"));
                            (Vec::new(), Some(m.frame))
                        }
                    },
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                        focus: None,
                    },
                )?;
            }
            BrainEvent::TaskUpdated(_) | BrainEvent::Clock(_) | BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    /// Ask the user about `r`. Their input is watched meanwhile: Esc twice
    /// answers no and stops everything, as at any other time.
    fn ask_user(&mut self, r: &ConfirmRequest) -> Result<bool, String> {
        let Some(ask) = self.confirmer.as_mut() else { return Ok(false) };
        let (monitor, stop) = (&mut self.monitor, &self.stop);
        // Esc twice as the arbiter will tell it, from where it stands now.
        let mut kill = self.arbiter.kill.clone();
        let mut seen: Vec<UserEvent> = Vec::new();
        let approved = ask(r, &mut || {
            for e in monitor.as_mut().map(|m| m()).unwrap_or_default() {
                if e.tag != safety::EVENT_TAG && e.kind == (safety::UserEventKind::KeyDown { escape: true }) {
                    kill.on_escape(e.t);
                }
                seen.push(e);
            }
            kill.stopped() || stop.raised()
        });
        self.kept.extend(seen);
        self.asked = Some(Instant::now());
        if kill.stopped() {
            self.poll_user()?;
        }
        Ok(approved && !self.stopped && !self.stop.raised())
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            // Stop was pressed: nothing more runs; the app's `cancel`, on
            // its way, answers for the rest.
            if self.stop.raised() {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped
                && self.cfg.mode != Mode::DryRun // it plans only: the wait is acknowledged, not waited out
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            // After a long wait here the focus told last counts no more.
            if self.state.expire() {
                self.tell_state(false)?;
            }
            let result = self.execute(&c);
            self.state.ran(&c.cmd_id, &c.line);
            self.finished.push(result);
            self.queue.pop_front();
            if self.queue.is_empty() {
                // Nothing follows here, but the brain may: input during the
                // last line is a takeover before its next one comes.
                self.acting = true;
                let polled = self.poll_user();
                self.acting = false;
                polled?;
            }
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        // Before the results: the brain checks its next line by what is held,
        // and "done" by the app in front.
        if self.state.on && !self.state.told_held(&self.b.input.held()) {
            self.tell_state(false)?;
        }
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.results_dropped += keep_newest(&mut self.results);
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        self.typed = None;
        let outcome = self.run(c);
        let at = self.now();
        // A line the password-field floor stopped: how much of its text went
        // out first (never the text itself), so the brain can ask for the rest.
        let typed = self.typed.take();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: typed.map(|n| json!({ "typed": n })),
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err(safety::STOPPED_BY_USER.into());
        }
        if self.overlay.is_some() && crate::draw::verb_of(&c.line).is_some() {
            return self.run_draw(c);
        }
        if let Some(point) = crate::draw::parse_point(&c.line) {
            return self.run_point(c, point.map_err(|e| format!("bad_command: {e}"))?);
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if let Line::Copy { .. } = line {
            return self.copy(c);
        }
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let mapping = if line.point().is_some() {
            self.mapping(c.frame_seq.or(c.seq))?
        } else {
            // Keys and text go where the focus is: no position, so no mapping.
            // Something else may have it after so long: look again first.
            // Letting go of a key is always right.
            if !matches!(line, Line::Release { .. }) && self.outdated(c.frame_seq.or(c.seq)) {
                return Err("stale_target".into());
            }
            Mapping { region: [0.0, 0.0, 1.0, 1.0], frame: [1, 1] }
        };
        // The companion flies to where the line acts.
        if let Some((px, py)) = line.point()
            && let Ok(g) = mapping.to_global(px, py)
        {
            self.show_overlay(Some(g));
        }
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        // Nobody was asked, because that element had the focus: only if it still has.
        let expected = match &c.expect_focus {
            Some(id) => Some(self.state.expected(id).ok_or(FOCUS_CHANGED)?),
            None => None,
        };
        self.b.input.expect_focus(expected);
        // A password field takes keys only for a line the user confirmed for it.
        self.b.input.confirm_secure_entry(c.secure_ok == Some(true));
        let posted = self.b.input.post(&events, self.cfg.mode, target);
        self.b.input.confirm_secure_entry(false);
        self.b.input.expect_focus(None);
        let typed = self.b.input.take_typed();
        if posted.is_err() {
            self.typed = typed;
        }
        match posted {
            Ok(via) => {
                let mut observed = json!({ "via": via });
                if let Line::Scroll { dx, dy, .. } = line
                    && let Some(left) = plan::scroll_left(dx, dy)
                {
                    observed["scroll_left"] = json!(left);
                }
                Ok(observed)
            }
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.note(format!("released after a failed post: {released:?}"));
                }
                Err(e)
            }
        }
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.note(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// The app's Stop button, shared: once raised, the line in progress ends
    /// early and no other runs, before `cancel` (which clears it) is called.
    pub fn set_stop_flag(&mut self, stop: StopFlag) {
        self.b.input.watch_stop(stop.clone());
        self.b.ax.watch_stop(stop.clone());
        self.stop = stop;
    }

    /// Where drawings and the companion go. With one, the session offers
    /// the `draw` capability and runs drawing lines on it (never as input).
    pub fn set_overlay(&mut self, overlay: Box<dyn crate::draw::Overlay>) {
        self.overlay = Some(overlay);
    }

    fn show_overlay(&mut self, target: Option<(f64, f64)>) {
        let now = self.now();
        if let Some(o) = self.overlay.as_mut() {
            o.update(&self.scene, now, self.companion, target);
        }
    }

    /// One drawing line onto the scene, in screen points.
    fn run_draw(&mut self, c: &WireCommand) -> Result<Value, String> {
        let seq = c.frame_seq.or(c.seq);
        let mapping = self.mapping(seq).ok().or_else(|| self.newest_mapping()).ok_or("no_frame_mapping")?;
        let table: Vec<AxElement> = self.last_table.as_ref().map(|(t, _)| t.clone()).unwrap_or_default();
        let element = |n: u32| {
            table.iter().find(|e| e.n == Some(n)).map(|e| [e.x as f64, e.y as f64, e.w as f64, e.h as f64])
        };
        let line = crate::draw::parse(&c.line, &element)
            .ok_or("bad_command: not a drawing")?
            .map_err(|e| format!("bad_command: {e}"))?;
        // The same map as input's (`Mapping::point`): drawings land where a
        // click at the same frame pixel would.
        let (sx, sy) = mapping.scale();
        let point = |x: f64, y: f64| mapping.point(x, y);
        let line = match line {
            crate::draw::DrawLine::Draw(mut d) => {
                d.shape = crate::draw::map_shape(&d.shape, point, (sx + sy) / 2.0);
                crate::draw::DrawLine::Draw(d)
            }
            crate::draw::DrawLine::EraseRect { x, y, w, h } => {
                let (x, y) = point(x, y);
                crate::draw::DrawLine::EraseRect { x, y, w: w * sx, h: h * sy }
            }
            other => other,
        };
        let now = self.now();
        self.scene.apply(line, now).map_err(|e| format!("bad_command: {e}"))?;
        self.show_overlay(None);
        Ok(json!({ "via": "overlay" }))
    }

    /// `point X Y "label"` / `point #N "label"` (Guide's point_at and
    /// el_point): the companion flies there, an element is outlined and the
    /// label written under it, as on the Mac. Nothing is posted. Without an
    /// overlay there is nothing to show.
    fn run_point(
        &mut self,
        c: &WireCommand,
        (at, label): (crate::draw::PointAt, Option<String>),
    ) -> Result<Value, String> {
        use crate::draw::{DEFAULT_COLOR, DrawLine, Drawing, PointAt, Shape};
        if self.overlay.is_none() {
            return Ok(json!({ "via": "noop" }));
        }
        let seq = c.frame_seq.or(c.seq);
        let mapping = self.mapping(seq).ok().or_else(|| self.newest_mapping()).ok_or("no_frame_mapping")?;
        let (point, area) = match at {
            PointAt::Xy(x, y) => (mapping.point(x, y), None),
            PointAt::Element(n) => {
                let table = match &c.element {
                    Some(r) => self.tables.iter().find(|t| t.id == r.table).map(|t| t.elements.clone()),
                    None => self.last_table.as_ref().map(|(t, _)| t.clone()),
                };
                let e = table.unwrap_or_default().into_iter().find(|e| e.n == Some(n)).ok_or("stale_target")?;
                let (x0, y0) = mapping.point(e.x as f64, e.y as f64);
                let (x1, y1) = mapping.point((e.x + e.w) as f64, (e.y + e.h) as f64);
                (((x0 + x1) / 2.0, (y0 + y1) / 2.0), Some([x0, y0, x1 - x0, y1 - y0]))
            }
        };
        let now = self.now();
        let mark = |shape: Shape, text: Option<String>| {
            let (color, keep, width, speed) = (DEFAULT_COLOR, false, 3.0, 600.0);
            DrawLine::Draw(Drawing { id: None, shape, text, color, keep, width, speed })
        };
        // Under the companion, which lands on the point.
        let mut below = point.1 + 34.0;
        if let Some([x, y, w, h]) = area.filter(|r| r[2] > 2.0 && r[3] > 2.0) {
            let outline = Shape::Box { x: x - 4.0, y: y - 4.0, w: w + 8.0, h: h + 8.0 };
            self.scene.apply(mark(outline, None), now).map_err(|e| format!("bad_command: {e}"))?;
            below = below.max(y + h + 8.0);
        }
        if let Some(text) = label.filter(|t| !t.trim().is_empty()) {
            let at = Shape::Label { x: point.0, y: below };
            self.scene.apply(mark(at, Some(text)), now).map_err(|e| format!("bad_command: {e}"))?;
        }
        self.show_overlay(Some(point));
        Ok(json!({ "via": "overlay" }))
    }

    /// Where `copy` puts its picture (the OS clipboard). Without one, `copy`
    /// outside Dry-run fails and says so.
    pub fn set_clipboard(&mut self, clipboard: Box<dyn crate::clip::Clipboard>) {
        self.clipboard = Some(clipboard);
    }

    /// `copy X Y W H`: the picture the brain sent with the line goes to the
    /// clipboard (PNG and bitmap). No input events. Dry-run reads the
    /// picture and reports only; Guide refuses, as for any acting line.
    fn copy(&mut self, c: &WireCommand) -> Result<Value, String> {
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, true)?;
        let missing = || "bad_command: copy came without a picture".to_string();
        let image = c.image.as_ref().ok_or_else(missing)?;
        let png = crate::clip::base64_decode(&image.png).map_err(|_| missing())?;
        let (w, h, rgba) = crate::clip::png_rgba(&png).map_err(|e| format!("bad_command: the picture: {e}"))?;
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["copy picture"], "copied": "picture" }));
        }
        let clipboard = self.clipboard.as_mut().ok_or("copy_failed: this client has no clipboard")?;
        clipboard
            .put_picture(&png, &crate::clip::dibv5(w, h, &rgba))
            .map_err(|e| format!("copy_failed: {e}"))?;
        Ok(json!({ "via": "clipboard", "copied": "picture", "width": w, "height": h }))
    }

    /// One chunk of microphone audio: PCM16 mono at 24 kHz (push to talk,
    /// or Live mode's stream).
    pub fn send_audio(&mut self, pcm: &[u8]) -> Result<(), String> {
        if pcm.is_empty() {
            return Ok(());
        }
        self.audio_seq += 1;
        let frame = media::encode(MediaKind::AudioIn, self.now(), self.audio_seq, &pcm[..pcm.len() / 2 * 2]);
        self.t.send_binary(frame)
    }

    /// The push to talk ended: the brain transcribes what it got.
    pub fn audio_end(&mut self) -> Result<(), String> {
        self.requested();
        let data = self.with_pointer(json!({}));
        self.send(ev::INPUT_AUDIO_END, &data)
    }

    /// Live mode on (`provider` None: the brain's own choice). `speak`: the
    /// model's voice comes back as kind-3 media.
    pub fn live_start(&mut self, provider: Option<&str>, speak: bool) -> Result<(), String> {
        let mut data = json!({ "speak": speak });
        if let Some(p) = provider {
            data["provider"] = json!(p);
        }
        self.requested();
        self.send(ev::LIVE_START, &data)
    }

    pub fn live_stop(&mut self) -> Result<(), String> {
        self.send(ev::LIVE_STOP, &json!({}))
    }

    /// Who answers confirmations under `ConfirmPolicy::Ask`.
    pub fn set_confirmer(&mut self, confirmer: Confirmer) {
        self.confirmer = Some(confirmer);
    }

    /// The reason the brain last gave for asking about `cmd_id` (the gate's
    /// "confirm", or the confirmation's own), among the last few.
    pub fn confirm_reason(&self, cmd_id: &str) -> Option<&str> {
        self.confirm_reasons.iter().rev().find(|(id, _)| id == cmd_id).map(|(_, why)| why.as_str())
    }

    /// The app's Stop button: what is in flight is dropped and the brain
    /// stops the task, like user input taking over, but the session stays
    /// usable for the next request (Esc twice ends it for good). What the
    /// brain sent before it reads this is refused (`refuse`).
    pub fn cancel(&mut self) -> Result<(), String> {
        self.stop.clear();
        self.refuse();
        let released = self.release_input();
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some(safety::STOPPED_BY_USER.into()),
            observed: None,
        }));
        let nack = InputNack {
            scope: NackScope::UserInput,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()
    }

    /// What was said so far without an end (`audio_end`) is not a request: the
    /// brain forgets it. No task may run (`cancel` ends that one too, and
    /// refuses what is on its way). Nothing is refused here, so a request that
    /// follows at once, on a screen that has not changed, can still be acted
    /// on; a Stop raised meanwhile stays raised.
    pub fn forget_audio(&mut self) -> Result<(), String> {
        if self.planning || !self.queue.is_empty() || !self.b.input.held().is_empty() {
            return self.cancel();
        }
        if !self.paused && self.owed == 0 {
            // It answers with Paused, which is not for a later stop.
            (self.owed, self.forgot) = (1, Some(Instant::now() + REFUSE_OLD_FRAMES));
        }
        let nack = InputNack { scope: NackScope::UserInput, cmd_ids: Vec::new(), released: Vec::new() };
        self.send(ev::INPUT_NACK, &nack)
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        self.b.input.retry_release();
        let mut events = std::mem::take(&mut self.kept);
        if let Some(m) = self.monitor.as_mut() {
            events.extend(m());
        }
        let polled = Instant::now();
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        self.polled = Some(polled);
        Ok(strongest)
    }

    /// `open "name"`: no input events (`crate::open` decides what the name
    /// means). As on macOS: Dry-run resolves and reports only; Background
    /// opens without taking focus (a minimized window is restored behind the
    /// user's); Drive brings the app to the front and names it in
    /// `opened_app`. A session with a target app opens only that app, and
    /// says why otherwise.
    fn open(&mut self, name: &str) -> Result<Value, String> {
        let mode = self.cfg.mode;
        let target = match &self.cfg.scope {
            CaptureScope::Private { name, binding, .. } => Some((name.clone(), binding.pid)),
            CaptureScope::FullScreen { .. } => None,
        };
        let Some(launcher) = self.b.launcher.as_mut() else {
            let app = |s: &str| crate::open::app_key(s);
            if let Some((t, _)) = &target
                && app(name) != app(t)
            {
                return Err(crate::open::off_target(mode, t, name, "app"));
            }
            if mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
            }
            return Err("bad_command: this client cannot open apps or folders yet".into());
        };
        let mut found = crate::open::resolve(name, launcher.as_ref(), target.as_ref().map(|t| t.1))?;
        if let Some((t, pid)) = &target {
            let l = &*launcher;
            crate::open::check_target(&mut found, name, crate::open::Target { name: t, pid: *pid }, mode, || {
                l.browser(*pid)
            })?;
        }
        let kind = found.kind();
        if mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": [found.plan()], "open": kind, "found": found.source() }));
        }
        let foreground = mode == Mode::Drive;
        let before = if self.state.on && foreground { self.b.input.front_app().map(|f| f.owner) } else { None };
        let (launched, front) = match &found {
            crate::open::OpenTarget::Window(w) => (false, launcher.bring(w, foreground)?),
            other => {
                launcher.launch(other, foreground)?;
                (true, foreground)
            }
        };
        let mut observed = json!({ "via": "workspace", "open": kind, "found": found.source(), "launched": launched });
        if !launched {
            observed["activated"] = json!(front);
        }
        if mode == Mode::Drive
            && let Some(app) = found.app_name()
        {
            self.state.opened(&app, before);
            observed["opened_app"] = json!(app);
        }
        // Asked to show itself again; an app that hangs does not.
        let shown = match &found {
            crate::open::OpenTarget::Window(w) if w.minimized => {
                let stays = launcher.windows().iter().any(|now| now.hwnd == w.hwnd && now.minimized);
                if stays { ": still minimized" } else { ": shown again" }
            }
            _ => "",
        };
        self.note(format!("open {kind}: {}{shown}", found.plan()));
        Ok(observed)
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let back = self.tables.iter().rev().position(|t| t.id == r.table).ok_or("stale_target")?;
        let table = &self.tables[self.tables.len() - 1 - back];
        let i = table.elements.iter().position(|e| e.n == Some(n)).ok_or("stale_target")?;
        let (el, place) = (table.elements[i].clone(), table.places[i].clone());
        let named = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
        };
        let several = |list: &[AxElement]| list.iter().filter(|e| named(e)).count() > 1;
        let repeated = several(&table.elements);
        // Re-read: the element must still be there with the same role, name and
        // frame, in the same window or dialog: the brain's gate judged an "OK"
        // by what its dialog said.
        let m = self.newest_mapping().ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame).map_err(|why| {
            if why == safety::STOPPED_BY_USER {
                return why;
            }
            // Nothing was done: as for an element that is gone, the brain
            // takes a fresh frame and goes on.
            self.note(format!("{ELEMENTS_NOT_READ}: {why}"));
            "stale_target".into()
        })?;
        let (now, places, _) = privacy::placed_table(&tree, target, m.frame);
        if back >= ONE_OF_ITS_NAME_AFTER && (repeated || several(&now)) {
            return Err("stale_target".into());
        }
        let same = |e: &AxElement| {
            named(e)
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let name = el.title.as_deref().unwrap_or("");
        // Of several, as in two maximized windows, the backend takes the first
        // too (that of the window in front), so that is the one to look at.
        let (current, here) = now.iter().zip(&places).find(|(e, _)| same(e)).ok_or("stale_target")?;
        if !place.holds(here, name) {
            return Err("stale_target".into());
        }
        let current = current.clone();
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let acted = self.b.ax.act(target, &current, &action);
        // Pressed, focused or filled through accessibility: the focus may have moved (even part
        // way), so the input waits for the target before it next tells the focus kind.
        self.b.input.focus_moved();
        let via = acted?;
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, in Drive also while the
    /// brain plans the next line, and not in background or guide mode (the
    /// user keeps working elsewhere there). One takeover is told once: until
    /// the brain has answered it, what it still sends is refused. Esc twice
    /// applies in every mode, always. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        // Between lines the motion may have waited for the read of a slow app:
        // it counts from when the input was read before. Not after a line: that
        // may have taken long itself, and the next one may come at once.
        let read = if self.acting { None } else { self.polled };
        let resting = e.kind == safety::UserEventKind::MouseMove
            && self.asked.is_some_and(|t| read.map_or(t.elapsed() < HAND_RESTS, |p| p < t + HAND_RESTS));
        // A hand that has just clicked (Allow in the confirm pill) moves away.
        // By the events' clock: they may be read much later, after a long line.
        if e.tag != safety::EVENT_TAG
            && matches!(e.kind, safety::UserEventKind::MouseDown | safety::UserEventKind::MouseUp)
        {
            self.clicked = Some(e.t);
        }
        let leaving = e.kind == safety::UserEventKind::MouseMove
            && self.clicked.is_some_and(|t| (0.0..=HAND_RESTS.as_secs_f64()).contains(&(e.t - t)));
        let works = self.cfg.mode == Mode::Drive && (self.acting || self.planning) && !resting;
        let busy = interrupts
            && !self.refusing()
            && !leaving
            && (works || !self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        // One Esc clears the drawings (Esc twice still stops everything).
        if d != Decision::KillAll
            && matches!(e.kind, safety::UserEventKind::KeyDown { escape: true })
            && self.scene.clear()
        {
            self.show_overlay(None);
            self.send(ev::DRAW_EVENT, &json!({"kind": "cleared", "by": "user"}))?;
        }
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                NackScope::Escape
            }
        };
        self.refuse();
        let released = self.release_input();
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()?;
        Ok(d)
    }
}

/// How long a client that ends goes on trying to let go of what the OS keeps
/// down (Windows blocks input while UAC or the lock screen is up). Shorter
/// than the app waits for its session at Quit (3 s).
const RELEASE_AT_END: Duration = Duration::from_millis(1500);

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
        // No poll comes after this one to try again.
        let end = Instant::now() + RELEASE_AT_END;
        while !self.cfg.mode.posts_nothing() && !self.b.input.held().is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
            self.b.input.retry_release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes;
    use crate::transport::mem_pair;

    fn drive() -> (Client<crate::transport::MemTransport>, crate::transport::MemTransport, fakes::FakeHandles) {
        let (end, brain) = mem_pair();
        let mut cfg = ClientConfig::new("skynet-test/0.1");
        (cfg.mode, cfg.drive_consent) = (Mode::Drive, true);
        let (backends, h) = fakes::backends(None);
        (Client::new(cfg, end, backends), brain, h)
    }

    fn label(c: &mut Client<crate::transport::MemTransport>, brain: &mut crate::transport::MemTransport, label: &str) {
        let say = json!({"type": ev::LABEL_UPDATED, "id": "e", "session": "s", "ts": 0.0, "data": {"label": label}});
        brain.send_text(say.to_string()).unwrap();
        c.pump(Duration::from_secs(1)).unwrap();
    }

    fn line(line: &str, frame: u32) -> WireCommand {
        serde_json::from_value(json!({"cmd_id": "c", "line": line, "frame_seq": frame})).unwrap()
    }

    /// Whether the person's hand, moving on, takes over.
    fn moves(c: &mut Client<crate::transport::MemTransport>) -> bool {
        let mv = |i| UserEvent { kind: safety::UserEventKind::MouseMove, tag: 0, t: 1.0 + 0.01 * f64::from(i) };
        (0..4).any(|i| c.on_user_event(mv(i)).unwrap() == Decision::Interrupt)
    }

    /// The hand comes to rest for one second after a request or answer.
    /// Motion that is read late, between lines, may be from then; motion
    /// during a line that took longer than that is not.
    #[test]
    fn the_hand_rests_for_one_second_also_when_a_line_takes_longer() {
        let ago = |ms| Instant::now().checked_sub(Duration::from_millis(ms));
        for (what, asked, polled, acting, takes_over) in [
            ("just asked", ago(100), ago(50), false, false),
            ("read late", ago(4000), ago(3500), false, false),
            ("read since", ago(4000), ago(2900), false, true),
            ("an answer, then a short line", ago(300), ago(250), true, false),
            ("an answer, then a line of 3 s", ago(3100), ago(3000), true, true),
        ] {
            let (mut c, mut brain, _) = drive();
            label(&mut c, &mut brain, "Working");
            (c.asked, c.polled, c.acting) = (asked, polled, acting);
            assert_eq!(moves(&mut c), takes_over, "{what}");
        }
    }

    /// Stop, a new request at once, Stop again, and only then the first
    /// stop's Paused: the second stop still refuses. Its own Paused ends
    /// that, or the time, since the brain may have nothing new to say.
    #[test]
    fn an_earlier_stops_paused_does_not_end_a_later_stop() {
        for answered in [true, false] {
            let (mut c, mut brain, _) = drive();
            label(&mut c, &mut brain, "Working");
            c.cancel().unwrap();
            c.send_text("do this instead").unwrap();
            c.cancel().unwrap();
            // Also a Listening from before the first one.
            for early in ["Listening", "Paused", "Thinking", "Working"] {
                label(&mut c, &mut brain, early);
                assert!(c.refuses(&line("press a", 99)), "after {early}");
            }
            if answered {
                label(&mut c, &mut brain, "Paused");
            } else {
                let past = Instant::now();
                assert!(c.refusing_until.is_some(), "it cannot stick");
                c.refusing_until = Some(past);
                c.before_stop = c.before_stop.map(|(seq, _)| (seq, past));
            }
            assert!(!c.refuses(&line("press a", 99)) && !c.refuses(&line("press a", 0)), "answered {answered}");
            // The count begins anew: one stop, one Paused.
            label(&mut c, &mut brain, "Working");
            c.cancel().unwrap();
            assert!(c.refuses(&line("press a", 99)));
            label(&mut c, &mut brain, "Paused");
            assert!(!c.refuses(&line("press a", 99)));
        }
        // Stop pressed twice with nothing in between is one stop to the brain.
        let (mut c, mut brain, _) = drive();
        label(&mut c, &mut brain, "Working");
        c.cancel().unwrap();
        c.cancel().unwrap();
        label(&mut c, &mut brain, "Paused");
        assert!(!c.refuses(&line("press a", 0)));
    }

    /// Text planned on a picture from more than two minutes ago may land in
    /// a window that has come up since: refused, so the brain looks again.
    /// Not when nothing newer was sent (an app at rest sends no frames), and
    /// letting go of a key always works.
    #[test]
    fn keys_planned_on_a_picture_from_long_ago_are_stale() {
        let (mut c, _brain, h) = drive();
        for _ in 0..3 {
            assert!(c.capture_once().unwrap());
        }
        for (i, age) in [130.0, 110.0, 130.0].into_iter().enumerate() {
            c.frames[i].at = c.now() - age;
        }
        for keys in ["type \"hi\"", "press a", "hold shift"] {
            assert_eq!(c.run(&line(keys, 1)), Err("stale_target".into()), "{keys}");
            assert_eq!(c.run(&line(keys, 0)), Err("stale_target".into()), "{keys}: no longer kept");
        }
        assert!(h.posted.borrow().is_empty());
        for (ok, frame) in [("hold shift", 2), ("release shift", 1), ("press a", 3)] {
            assert!(c.run(&line(ok, frame)).is_ok(), "{ok} on {frame}");
        }
    }

    /// A screen that shows its pictures as grids: `shown` is what it shows,
    /// `broken` makes it fail.
    struct Still {
        fake: fakes::FakeCapture,
        shown: std::rc::Rc<std::cell::Cell<u8>>,
        broken: std::rc::Rc<std::cell::Cell<bool>>,
    }

    impl crate::backend::Capture for Still {
        fn displays(&self) -> Vec<DisplayInfo> {
            self.fake.displays()
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            self.fake.display_bounds(display)
        }
        fn windows(&self) -> Vec<WindowInfo> {
            self.fake.windows()
        }
        fn grab(&mut self, display: u32, plan: &privacy::CapturePlan) -> Result<crate::backend::Frame, String> {
            if self.broken.get() {
                return Err("capture: device".into());
            }
            let mut f = self.fake.grab(display, plan)?;
            f.grid = Some(vec![self.shown.get(); crate::frame_gate::COLS * crate::frame_gate::ROWS]);
            Ok(f)
        }
    }

    #[allow(clippy::type_complexity)]
    fn still() -> (
        Client<crate::transport::MemTransport>,
        crate::transport::MemTransport,
        std::rc::Rc<std::cell::Cell<u8>>,
        std::rc::Rc<std::cell::Cell<bool>>,
    ) {
        let (mut c, brain, _) = drive();
        let (shown, broken): (std::rc::Rc<std::cell::Cell<u8>>, std::rc::Rc<std::cell::Cell<bool>>) = Default::default();
        c.b.capture = Box::new(Still { fake: fakes::FakeCapture::new(), shown: shown.clone(), broken: broken.clone() });
        c.cfg.heartbeat_s = 0.0; // each look at the same screen is a heartbeat
        (c, brain, shown, broken)
    }

    /// The hand that pressed Allow moves away while the approved line runs,
    /// and is read after it: no takeover. Motion later than that is one.
    #[test]
    fn the_hand_leaving_the_pill_does_not_stop_what_it_allowed() {
        for (moved_after, waits, takes_over) in [(0.3, false, false), (1.5, false, true), (0.3, true, false), (1.5, true, true)] {
            let (mut c, mut brain, _) = drive();
            label(&mut c, &mut brain, "Working");
            // The answer came long ago by now: the line took 5 s.
            c.asked = Instant::now().checked_sub(Duration::from_secs(5));
            c.acting = true;
            if waits {
                c.queue.push_back(line("press a", 1)); // the approved line is still to run
            }
            c.clicked = Some(10.0);
            let mv = |i| UserEvent { kind: safety::UserEventKind::MouseMove, tag: 0, t: 10.0 + moved_after + 0.01 * f64::from(i) };
            let took = (0..4).any(|i| c.on_user_event(mv(i)).unwrap() == Decision::Interrupt);
            assert_eq!(took, takes_over, "{moved_after} s after the click, a line waits: {waits}");
        }
        // The click itself is seen when the pill's events are read.
        let (mut c, _brain, _) = drive();
        c.on_user_event(UserEvent { kind: safety::UserEventKind::MouseDown, tag: 0, t: 3.0 }).unwrap();
        assert_eq!(c.clicked, Some(3.0));
        c.on_user_event(UserEvent { kind: safety::UserEventKind::MouseDown, tag: safety::EVENT_TAG, t: 4.0 }).unwrap();
        assert_eq!(c.clicked, Some(3.0), "not the agent's own");
    }

    /// A model that thinks for longer than frames are kept can still act on a
    /// screen that has not changed since, and only then.
    #[test]
    fn a_plan_for_a_screen_that_stays_still_does_not_grow_old() {
        let (mut c, _brain, shown, _) = still();
        shown.set(100);
        for _ in 0..4 {
            assert!(c.capture_once().unwrap());
        }
        assert_eq!((c.last_look(), c.same.len(), c.seq), (Look::Same, 4, 4));
        c.frames.drain(..3); // no longer kept
        for l in ["type \"hi\"", "press a", "click 10 10"] {
            assert!(c.run(&line(l, 1)).is_ok(), "{l}: {:?}", c.run(&line(l, 1)));
        }
        // From very long ago: a small change may have escaped the measure.
        c.same[0].1 = c.now() - SAME_AT_MOST_S - 1.0;
        assert_eq!(c.run(&line("type \"hi\"", 1)), Err("stale_target".into()));
        assert_eq!(c.run(&line("click 10 10", 1)), Err("no_frame_mapping".into()));
        assert!(c.run(&line("type \"hi\"", 2)).is_ok());
        shown.set(200);
        assert!(c.capture_once().unwrap());
        assert_eq!((c.last_look(), c.same.len()), (Look::Changed, 1));
        assert_eq!(c.run(&line("type \"hi\"", 1)), Err("stale_target".into()));
        assert_eq!(c.run(&line("click 10 10", 1)), Err("no_frame_mapping".into()));
        assert!(c.run(&line("type \"hi\"", 5)).is_ok());
    }

    /// No picture for minutes because looking fails: nobody knows what has the
    /// keyboard. Not so for an app at rest, nor for a picture that failed once.
    #[test]
    fn keys_wait_while_the_screen_cannot_be_seen() {
        let (mut c, _brain, _, broken) = still();
        assert!(c.capture_once().unwrap());
        let age = |c: &mut Client<_>, s: f64| {
            let at = c.now() - s;
            c.frames.back_mut().unwrap().at = at;
        };
        age(&mut c, 130.0);
        assert!(c.run(&line("press a", 1)).is_ok(), "an app at rest");
        broken.set(true);
        assert!(c.capture_once().is_err());
        assert_eq!(c.run(&line("press a", 1)), Err("stale_target".into()));
        age(&mut c, 20.0);
        assert!(c.run(&line("press a", 1)).is_ok(), "a recent picture will do");
        age(&mut c, 130.0);
        broken.set(false);
        assert!(c.capture_once().unwrap());
        assert!(c.run(&line("press a", 1)).is_ok());
    }

    /// Dropping a talk nobody finished is no Stop: the request that follows it
    /// at once, on the same picture, is acted on.
    #[test]
    fn forgetting_a_talk_refuses_nothing() {
        for said in ["Paused", "Listening"] {
            let (mut c, mut brain, _, _) = still();
            c.capture_once().unwrap();
            label(&mut c, &mut brain, said);
            c.stop.raise();
            c.forget_audio().unwrap();
            assert!(c.stop.raised(), "a Stop pressed meanwhile stays");
            c.stop.clear();
            c.send_text("open the settings").unwrap();
            assert!(!c.refuses(&line("press a", 1)), "after {said}");
            // The Paused it brings is not the answer to a Stop that follows.
            c.cancel().unwrap();
            if said == "Listening" {
                label(&mut c, &mut brain, "Paused");
                assert!(c.refuses(&line("press a", 1)));
            }
            label(&mut c, &mut brain, "Paused");
            assert!(!c.refuses(&line("press a", 1)));
        }
        // While a task runs it ends that task, as before.
        let (mut c, mut brain, _) = drive();
        label(&mut c, &mut brain, "Working");
        c.forget_audio().unwrap();
        assert!(c.refuses(&line("press a", 0)));
    }

    /// Stop pressed while the brain is Paused already: it answers with no
    /// label, so the refusal ends by itself and a task that another program
    /// starts later is not refused for ever. While the brain works, only its
    /// answer or the person ends it.
    #[test]
    fn a_stop_with_nothing_running_cannot_stick() {
        for (said, sticks) in [("Paused", false), ("Working", true)] {
            let (mut c, mut brain, _) = drive();
            label(&mut c, &mut brain, said);
            c.cancel().unwrap();
            assert!(c.refusing(), "{said}: at first in any case");
            assert!(c.refuses(&line("press a", 0)));
            // The time has passed.
            let past = Instant::now();
            c.refusing_until = c.refusing_until.map(|_| past);
            c.before_stop = c.before_stop.map(|(seq, _)| (seq, past));
            assert_eq!(c.refuses(&line("press a", 0)), sticks, "{said}");
        }
    }
}
