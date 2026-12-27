//! Live mode's realtime backends (`live/base.py`, `fake.py`, `gemini.py`,
//! `openai.py`, `qwen.py`, `providers/gemini_live.py`).
//!
//! A backend is one persistent session with a multimodal model: mic audio
//! and screen frames go in, events come out (transcripts, agent audio,
//! function calls, barge-in, usage). The socket backends run one IO thread
//! that owns the WebSocket: sends queue to it, events come back on a channel.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::frames::Frame;
use crate::wsclient::{Recv, WsClient};
use crate::{Config, http};

/// $ per 1M tokens (paid tier, 2026-12-14): in_text, in_audio, in_image, out_text, out_audio.
pub const PRICES: &[(&str, [f64; 5])] = &[
    ("gemini-4-live", [0.75, 3.00, 1.00, 4.50, 12.00]),
    ("gpt-realtime-2.1", [4.00, 32.00, 5.00, 24.00, 64.00]),
    ("gpt-realtime-2.1-mini", [0.60, 10.00, 0.80, 2.40, 20.00]),
    ("qwen3.8-omni-flash-realtime", [0.23, 0.93, 0.23, 0.70, 1.87]),
    ("gemini-3.5-flash-lite", [0.30, 0.30, 0.30, 2.50, 2.50]),
    ("gemini-3.1-flash-lite", [0.25, 0.50, 0.25, 1.50, 1.50]),
    ("gpt-6-luna", [0.10, 0.10, 0.10, 0.50, 0.50]),
];

/// Token counts by modality, summed over a session.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    pub in_text: u64,
    pub in_audio: u64,
    pub in_image: u64,
    pub out_text: u64,
    pub out_audio: u64,
}

impl Usage {
    fn parts(&self) -> [u64; 5] {
        [self.in_text, self.in_audio, self.in_image, self.out_text, self.out_audio]
    }

    pub fn add(&mut self, o: &Usage) {
        self.in_text += o.in_text;
        self.in_audio += o.in_audio;
        self.in_image += o.in_image;
        self.out_text += o.out_text;
        self.out_audio += o.out_audio;
    }

    pub fn cost(&self, model: &str) -> f64 {
        let Some((_, p)) = PRICES.iter().find(|(m, _)| *m == model) else { return 0.0 };
        self.parts().iter().zip(p).map(|(n, p)| *n as f64 * p).sum::<f64>() / 1e6
    }

    pub fn total(&self) -> u64 {
        self.parts().iter().sum()
    }

    pub fn to_json(&self) -> Value {
        json!({"in_text": self.in_text, "in_audio": self.in_audio, "in_image": self.in_image,
               "out_text": self.out_text, "out_audio": self.out_audio})
    }
}

/// What the provider's response ids tell about a call after a user stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// Nothing (Gemini has no response ids): the agent's own gate decides.
    Unknown,
    /// Its response was asked for before the newest stop: it never runs.
    Old,
    /// Its response was asked for after the newest stop, by new speech or by
    /// words the user typed.
    New,
}

/// One thing that happened in the live session.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    TranscriptIn { text: String, last: bool },
    TranscriptOut(String),
    AudioOut(Vec<u8>),
    /// `batch`: the calls of one model turn share it (one Gemini message, one
    /// Realtime response); 0: not told.
    ToolCall { call_id: String, name: String, args: Value, batch: u64, asked: Asked },
    ToolCancel(Vec<String>),
    Interrupted,
    Activity(bool),
    TurnComplete,
    Usage(Usage),
    Error(String),
    Closed,
    /// Not the provider's: mark_stop put it here. What comes before it had
    /// arrived when the user pressed stop, what comes after it had not.
    StopMark(u64),
    /// Not the provider's either: the connection is lost, and the first try at
    /// a new one failed.
    Reconnecting,
    /// A new connection is up: what comes from here on is from it.
    Moved(Moved),
    /// Not the provider's either: here `typed` sent the user's words, after
    /// stop `n`, to a model without response ids.
    Typed(u64),
}

/// What the model knows on a new connection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moved {
    /// The old one was lost (or else left in time).
    pub dropped: bool,
    /// How old the state is that the model goes on from: nothing later has
    /// happened for it. None: a new session, which knows only the `recap`.
    pub state_age: Option<Duration>,
    /// How many texts typed after the newest stop are still to go out.
    pub typed: u32,
}

pub trait LiveBackend: Send + Sync {
    /// `gemini-live:gemini-4-live`.
    fn name(&self) -> String;
    fn model(&self) -> String;
    /// Frames per second the provider accepts.
    fn max_fps(&self) -> f64;
    fn connect(&self, system: &str, tools: &[Value]) -> Result<(), String>;
    /// Mono PCM16LE at `rate`; the backend resamples to its own rate.
    fn send_audio(&self, pcm: &[u8], rate: u32) -> Result<(), String>;
    /// False when the frame was not sent (rate cap).
    fn send_frame(&self, frame: &Frame, note: &str) -> Result<bool, String>;
    /// The same, now: past the provider's rate cap (the picture after an action).
    fn send_frame_now(&self, frame: &Frame, note: &str) -> Result<bool, String> {
        self.send_frame(frame, note)
    }
    fn send_text(&self, text: &str) -> Result<(), String>;
    /// This model takes what the user types (`typed`).
    fn takes_text(&self) -> bool {
        false
    }
    /// Words the user typed after stop `n`, while the model may start nothing.
    /// The calls of the reply to them come as `Asked::New`, or behind
    /// `LiveEvent::Typed(n)`. Never blocks.
    fn typed(&self, text: &str, _n: u64) -> Result<(), String> {
        self.send_text(text)
    }
    fn send_tool_result(&self, call_id: &str, name: &str, result: &Value) -> Result<(), String>;
    /// The answer to a call that a stop dropped: like `send_tool_result`, but
    /// the model is not asked to go on. It waits for the user.
    fn drop_tool_call(&self, call_id: &str, name: &str, result: &Value) -> Result<(), String> {
        self.send_tool_result(call_id, name, result)
    }
    /// The next event, or None after `timeout`.
    fn next_event(&self, timeout: Duration) -> Option<LiveEvent>;
    fn close(&self);
    /// The user pressed stop: put `StopMark(n)` behind every event that has
    /// arrived. Never blocks.
    fn mark_stop(&self, n: u64);
    /// What a new session is told of this one, should the connection be lost.
    fn recap(&self, _text: &str) {}
    /// Seconds since the last message went out (the 120 s idle close).
    fn idle_s(&self) -> f64 {
        0.0
    }
    fn reconnects(&self) -> u64 {
        0
    }
    fn frames_sent(&self) -> u64 {
        0
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Linear resample of mono PCM16LE. Cheap and good enough for speech.
pub fn resample_pcm16(pcm: &[u8], src: u32, dst: u32) -> Vec<u8> {
    if src == dst || pcm.is_empty() {
        return pcm.to_vec();
    }
    let a: Vec<i16> = pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let n = a.len();
    let m = ((n as f64 * dst as f64 / src as f64) as usize).max(1);
    let ratio = src as f64 / dst as f64;
    let mut out = Vec::with_capacity(m * 2);
    for i in 0..m {
        let x = i as f64 * ratio;
        let j = x as usize;
        let f = x - j as f64;
        let s0 = if j < n { a[j] } else { *a.last().unwrap_or(&0) } as f64;
        let s1 = if j + 1 < n { a[j + 1] as f64 } else { s0 };
        out.extend(((s0 + (s1 - s0) * f) as i16).to_le_bytes());
    }
    out
}

/// Cheap energy check on PCM16LE: RMS over full scale of every fourth
/// sample of the first 100 ms (`voiced`).
pub fn voiced(pcm: &[u8], threshold: f64) -> bool {
    let n = (pcm.len() / 2 * 2).min(4800 * 2) / 2;
    if n == 0 {
        return false;
    }
    let picked: Vec<f64> = (0..n).step_by(4).map(|i| i16::from_le_bytes([pcm[2 * i], pcm[2 * i + 1]]) as f64).collect();
    (picked.iter().map(|x| x * x).sum::<f64>() / picked.len() as f64).sqrt() / 32768.0 > threshold
}

/// Standard base64, padding optional; None on anything else.
pub fn b64decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        buf = buf << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------- fake

/// A scripted call: (tool name, arguments).
pub type Script = Vec<Vec<(String, Value)>>;

/// The FixtureApp request: search for Jev, then open the second result.
pub fn fixture_script() -> Script {
    vec![
        vec![("act".into(), json!({"lines": ["click @\"search field\"", "type \"Jev\"", "press enter"]}))],
        vec![
            ("act".into(), json!({"lines": ["click @\"second result\""]})),
            ("check".into(), json!({"question": "Is the second result opened?"})),
        ],
    ]
}

struct FakeState {
    speaking: bool,
    quiet_s: f64,
    utterance: usize,
    calls: u64,
}

/// Scripted live backend for tests and offline benches (no network). It
/// listens to the audio it is sent (energy VAD) and, when an utterance ends
/// (`silence_ms` of quiet after speech), calls the next scripted tools.
/// Everything around it is real: the audio path, frame pacing, tools, the
/// AX resolver, the safety gate and the client.
pub struct FakeBackend {
    pub model: String,
    script: Script,
    silence_s: f64,
    state: Mutex<FakeState>,
    tx: Sender<LiveEvent>,
    rx: Mutex<Receiver<LiveEvent>>,
    pub frames: AtomicU64,
    /// (tool, result) of every answered call.
    pub results: Mutex<Vec<(String, Value)>>,
    pub system: Mutex<String>,
    pub tools: Mutex<Vec<String>>,
}

impl FakeBackend {
    pub fn new(model: &str, script: Option<Script>, silence_ms: u32) -> FakeBackend {
        let (tx, rx) = mpsc::channel();
        FakeBackend {
            model: if model.is_empty() { "fixture".into() } else { model.into() },
            script: script.unwrap_or_else(fixture_script),
            silence_s: silence_ms as f64 / 1000.0,
            state: Mutex::new(FakeState { speaking: false, quiet_s: 0.0, utterance: 0, calls: 0 }),
            tx,
            rx: Mutex::new(rx),
            frames: AtomicU64::new(0),
            results: Mutex::new(vec![]),
            system: Mutex::new(String::new()),
            tools: Mutex::new(vec![]),
        }
    }
}

impl LiveBackend for FakeBackend {
    fn name(&self) -> String {
        format!("fake:{}", self.model)
    }

    fn model(&self) -> String {
        self.model.clone()
    }

    fn max_fps(&self) -> f64 {
        1.0
    }

    fn connect(&self, system: &str, tools: &[Value]) -> Result<(), String> {
        *lock(&self.system) = system.into();
        *lock(&self.tools) = tools.iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect();
        Ok(())
    }

    fn send_audio(&self, pcm: &[u8], rate: u32) -> Result<(), String> {
        let dur = pcm.len() as f64 / 2.0 / rate as f64;
        let mut st = lock(&self.state);
        if voiced(pcm, 0.01) {
            if !st.speaking {
                st.speaking = true;
                let _ = self.tx.send(LiveEvent::Activity(true));
            }
            st.quiet_s = 0.0;
            return Ok(());
        }
        if !st.speaking {
            return Ok(());
        }
        st.quiet_s += dur;
        if st.quiet_s >= self.silence_s {
            st.speaking = false;
            let _ = self.tx.send(LiveEvent::Activity(false));
            st.utterance += 1;
            let _ = self.tx.send(LiveEvent::TranscriptIn { text: format!("(utterance {})", st.utterance), last: true });
            if let Some(calls) = self.script.get(st.utterance - 1) {
                for (name, args) in calls {
                    st.calls += 1;
                    let _ = self.tx.send(LiveEvent::ToolCall {
                        call_id: format!("call_{}", st.calls),
                        name: name.clone(),
                        args: args.clone(),
                        batch: st.utterance as u64,
                        asked: Asked::Unknown,
                    });
                }
                let _ = self.tx.send(LiveEvent::TurnComplete);
            }
        }
        Ok(())
    }

    fn send_frame(&self, _frame: &Frame, _note: &str) -> Result<bool, String> {
        self.frames.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    fn send_text(&self, _text: &str) -> Result<(), String> {
        let _ = self.tx.send(LiveEvent::TranscriptOut("ok".into()));
        let _ = self.tx.send(LiveEvent::TurnComplete);
        Ok(())
    }

    fn send_tool_result(&self, _call_id: &str, name: &str, result: &Value) -> Result<(), String> {
        lock(&self.results).push((name.into(), result.clone()));
        let _ = self.tx.send(LiveEvent::Usage(Usage::default()));
        Ok(())
    }

    fn next_event(&self, timeout: Duration) -> Option<LiveEvent> {
        lock(&self.rx).recv_timeout(timeout).ok()
    }

    fn close(&self) {
        let _ = self.tx.send(LiveEvent::Closed);
    }

    fn mark_stop(&self, n: u64) {
        let _ = self.tx.send(LiveEvent::StopMark(n));
    }

    fn frames_sent(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
}

// ---------------------------------------------------------------- the socket

/// What a protocol does with the socket's messages.
trait Proto: Send {
    /// Events for one server message (JSON text).
    fn parse(&mut self, text: &str, out: &mut Vec<LiveEvent>);
    /// This server told that it closes the socket soon.
    fn leaving(&self) -> bool {
        false
    }
    /// A fresh socket, set up, with the messages already read from it.
    /// `dropped`: the old one is gone.
    fn open(&mut self, dropped: bool, stop: &Arc<AtomicBool>) -> Result<(WsClient, Vec<String>), String>;
    /// The fresh socket is the one in use now: what waits in `out` for the
    /// model as it was, and means nothing to it as it is, goes.
    fn moved(&mut self, dropped: bool, out: &Mutex<Outbox>) -> Moved;
    /// The model waits for the answer to this call.
    fn expects(&self, call_id: &str) -> bool;
    /// That answer went out.
    fn answered(&mut self, _call_id: &str, _text: &str) {}
    fn closed_error(&self, code: u16, reason: &str) -> String;
    /// A message that is due by now, asked for before every send.
    fn due(&mut self) -> Option<Value> {
        None
    }
}

/// How long a lost connection is tried again before Live ends.
const RETRY_FOR: Duration = Duration::from_millis(if cfg!(test) { 1500 } else { 60_000 });
/// The waits before each try; the last one repeats.
const RETRY_WAITS: [Duration; 6] = [
    Duration::ZERO,
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
/// A socket that lasted this long is a good one: the next loss is a new one.
const STABLE: Duration = Duration::from_secs(10);
/// A connection that is lost this often within this long is no connection.
const MAX_LOSSES: usize = 8;
const LOSSES: Duration = Duration::from_secs(300);

/// The provider will say the same again: a wrong key, no credit, no such model.
fn hopeless(why: &str) -> bool {
    let why = why.to_lowercase();
    let http = why.split_once("http error: 4").is_some_and(|(_, code)| !code.starts_with("08") && !code.starts_with("29"));
    http || ["api key", "api_key", "quota", "billing", "permission denied", "permission_denied", "unauthenticated", "not found", "not_found", "invalid argument", "invalid_argument"]
        .iter()
        .any(|w| why.contains(w))
}

/// A close that a new connection does not mend: the code says the client did
/// something wrong, or is the provider's own.
fn refuses(code: u16, why: &str) -> bool {
    // (Its time was up, whatever the code: a new session has its own.)
    !why.contains("session_expired") && (matches!(code, 1002 | 1003 | 1007..=1010 | 3000..=4999) || hopeless(why))
}

/// The tries at a fresh socket.
#[derive(Default)]
struct Retry {
    since: Option<Instant>,
    dropped: bool,
    tries: usize,
    last: Option<Instant>,
    /// The newest losses.
    losses: Vec<Instant>,
}

impl Retry {
    /// A fresh socket. A server that only leaves soon still answers on the old
    /// one: None keeps that, and the next try waits its turn. When the socket
    /// is lost the tries follow each other here. `tell`: the first one failed.
    fn next(
        &mut self,
        proto: &mut dyn Proto,
        dropped: bool,
        stop: &Arc<AtomicBool>,
        tell: impl Fn(),
    ) -> Option<Result<(WsClient, Vec<String>), String>> {
        if self.last.is_none_or(|t| t.elapsed() >= STABLE) || (dropped && !self.dropped) {
            let losses = std::mem::take(&mut self.losses);
            *self = Retry { since: Some(Instant::now()), dropped, losses, ..Retry::default() };
        }
        let mut why = String::from("it kept closing");
        if dropped {
            self.losses.retain(|t| t.elapsed() < LOSSES);
            self.losses.push(Instant::now());
            if self.losses.len() > MAX_LOSSES {
                return Some(Err(format!("could not reconnect: {why}")));
            }
        }
        loop {
            let wait = RETRY_WAITS[self.tries.min(RETRY_WAITS.len() - 1)];
            while self.last.is_some_and(|t| t.elapsed() < wait) {
                if !dropped {
                    return None;
                }
                if stop.load(Ordering::SeqCst) {
                    return Some(Err(crate::cancel::STOPPED.into()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if dropped && self.since.is_some_and(|t| t.elapsed() >= RETRY_FOR) {
                return Some(Err(format!("could not reconnect: {why}")));
            }
            self.tries += 1;
            let fresh = proto.open(dropped, stop);
            self.last = Some(Instant::now());
            match fresh {
                Ok(ws) => return Some(Ok(ws)),
                Err(e) if stop.load(Ordering::SeqCst) => return Some(Err(e)),
                Err(e) if dropped && hopeless(&e) => return Some(Err(e)),
                Err(e) if dropped => {
                    if self.tries == 1 {
                        tell();
                    }
                    why = e;
                }
                Err(e) => {
                    eprintln!("skynet-brain: Live stays on its old connection: {e}");
                    return None;
                }
            }
        }
    }
}

/// Audio and screenshots that could not go out for this long are of no use
/// any more: the conversation has moved on.
const STALE: Duration = Duration::from_secs(10);

/// What a message is to the queue: sound and pictures are dropped when they
/// are late, the rest goes out in order, unless a new connection makes it
/// meaningless (`Proto::moved`).
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Must,
    /// The answer to the call with this id.
    Answer(String),
    /// Words for the model; `true`: the user typed them.
    Text(bool),
    Audio,
    /// A screenshot, with the id it can be deleted by.
    Frame(Option<String>),
    /// Deletes the screenshot with this id.
    FrameGone(String),
}

type Item = (Instant, Kind, String);

/// What waits for the socket. A slow or stuck connection never piles up
/// more than `STALE` of audio and the newest screenshot.
#[derive(Default)]
struct Outbox {
    items: VecDeque<Item>,
    /// Screenshots that never went out: nothing to delete later.
    never_sent: HashSet<String>,
    open: bool,
    /// Stops so far: what is in the hands of the IO thread is not in `items`.
    stops: u64,
}

impl Outbox {
    fn push(&mut self, now: Instant, kind: Kind, text: String) {
        match &kind {
            Kind::Frame(_) => self.drop_media(|_, k| matches!(k, Kind::Frame(_))),
            Kind::FrameGone(id) if self.never_sent.remove(id) => return,
            _ => {}
        }
        self.items.push_back((now, kind, text));
        self.drop_media(|at, _| now.saturating_duration_since(at) > STALE);
    }

    fn pop(&mut self, now: Instant) -> Option<Item> {
        self.drop_media(|at, _| now.saturating_duration_since(at) > STALE);
        self.items.pop_front()
    }

    /// It was taken after `stops` stops and could not be sent: it is the next
    /// one again, unless Live is off or a stop has dropped it meanwhile.
    fn put_back(&mut self, item: Item, stops: u64) {
        if self.open && (stops == self.stops || !matches!(item.1, Kind::Text(_) | Kind::Audio)) {
            self.items.push_front(item);
        }
    }

    fn keep(&mut self, which: impl Fn(&Kind) -> bool) {
        self.items.retain(|(_, kind, _)| which(kind));
    }

    /// The user pressed stop: nothing they said or typed before it goes out
    /// after it.
    fn stop(&mut self) {
        self.stops += 1;
        self.keep(|k| !matches!(k, Kind::Text(_) | Kind::Audio));
    }

    fn typed(&self) -> u32 {
        self.items.iter().filter(|(_, k, _)| *k == Kind::Text(true)).count() as u32
    }

    /// Drop the sound and pictures `late` picks.
    fn drop_media(&mut self, late: impl Fn(Instant, &Kind) -> bool) {
        let mut dropped = vec![];
        self.items.retain(|(at, kind, _)| {
            let go = matches!(kind, Kind::Audio | Kind::Frame(_)) && late(*at, kind);
            if let (true, Kind::Frame(Some(id))) = (go, kind) {
                dropped.push(id.clone());
            }
            !go
        });
        for id in dropped {
            let gone = Kind::FrameGone(id.clone());
            match self.items.iter().position(|(_, k, _)| *k == gone) {
                Some(i) => drop(self.items.remove(i)),
                None => drop(self.never_sent.insert(id)),
            }
        }
    }
}

/// However the IO thread ends, nothing more is queued for it.
struct Shut(Arc<Mutex<Outbox>>);

impl Drop for Shut {
    fn drop(&mut self) {
        *lock(&self.0) = Outbox::default();
    }
}

/// How long `close` waits for the IO thread. It sends nothing more either
/// way: a connect it may be in ends by itself.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// The IO thread of a socket backend.
struct Link {
    out: Arc<Mutex<Outbox>>,
    events: Mutex<Receiver<LiveEvent>>,
    /// The other end of `events`, for `mark_stop`.
    marks: Mutex<Sender<LiveEvent>>,
    /// Held while a message is read into events and these are queued: a stop
    /// falls before or after a message, never into it.
    order: Arc<Mutex<()>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    closing: Arc<AtomicBool>,
    last_send: Arc<Mutex<Instant>>,
    rotations: Arc<AtomicU64>,
}

impl Link {
    fn idle() -> Link {
        let (tx, rx) = mpsc::channel();
        Link {
            out: Arc::default(),
            events: Mutex::new(rx),
            marks: Mutex::new(tx),
            order: Arc::default(),
            thread: Mutex::new(None),
            closing: Arc::new(AtomicBool::new(false)),
            last_send: Arc::new(Mutex::new(Instant::now())),
            rotations: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Run the socket on its thread. `first`: messages already read from it.
    fn start(&self, mut ws: WsClient, mut proto: Box<dyn Proto>, first: Vec<String>) {
        let (ev_tx, ev_rx) = mpsc::channel::<LiveEvent>();
        lock(&self.out).open = true;
        *lock(&self.events) = ev_rx;
        *lock(&self.marks) = ev_tx.clone();
        let out = self.out.clone();
        let closing = self.closing.clone();
        let last_send = self.last_send.clone();
        let rotations = self.rotations.clone();
        let order = self.order.clone();
        let handle = std::thread::Builder::new()
            .name("skynet-live-ws".into())
            .spawn(move || {
                let _shut = Shut(out.clone());
                let mut events = vec![];
                let mut retry = Retry::default();
                for t in &first {
                    proto.parse(t, &mut events);
                }
                loop {
                    // Once Live is off not one more message goes out.
                    let mut broken = false;
                    if let Some(m) = proto.due() {
                        lock(&out).push(Instant::now(), Kind::Must, m.to_string());
                    }
                    while !broken && !closing.load(Ordering::SeqCst) {
                        let (next, stops) = {
                            let mut out = lock(&out);
                            (out.pop(Instant::now()), out.stops)
                        };
                        let Some(item) = next else { break };
                        if matches!(&item.1, Kind::Answer(id) if !proto.expects(id)) {
                            continue; // the model on this connection never made that call
                        }
                        broken = ws.send_text(item.2.clone()).is_err();
                        if broken {
                            lock(&out).put_back(item, stops);
                        } else if let Kind::Answer(id) = &item.1 {
                            proto.answered(id, &item.2);
                        }
                        *lock(&last_send) = Instant::now();
                    }
                    if closing.load(Ordering::SeqCst) {
                        ws.close();
                        return;
                    }
                    let got = ws.recv();
                    let ordered = lock(&order);
                    let dropped = match got {
                        // A send failed and the server left no reason.
                        Recv::Idle if broken => Some((1006, String::new())),
                        Recv::Idle => None,
                        Recv::Text(t) => {
                            proto.parse(&t, &mut events);
                            None
                        }
                        Recv::Binary(b) => {
                            // Gemini Live sends its JSON as binary frames too.
                            proto.parse(&String::from_utf8_lossy(&b), &mut events);
                            None
                        }
                        Recv::Closed(code, reason) => Some((code, reason)),
                    };
                    for e in events.drain(..) {
                        let _ = ev_tx.send(e);
                    }
                    drop(ordered);
                    if closing.load(Ordering::SeqCst) {
                        ws.close();
                        return;
                    }
                    let end = |why: String| {
                        let _ = ev_tx.send(LiveEvent::Error(why));
                        let _ = ev_tx.send(LiveEvent::Closed);
                    };
                    let is_dropped = dropped.is_some();
                    if let Some((code, reason)) = dropped {
                        let why = proto.closed_error(code, &reason);
                        if refuses(code, &why) {
                            return end(why);
                        }
                    } else if !proto.leaving() {
                        continue;
                    }
                    let tell = || drop(ev_tx.send(LiveEvent::Reconnecting));
                    match retry.next(proto.as_mut(), is_dropped, &closing, tell) {
                        Some(Ok((fresh, read))) => {
                            let mut old = std::mem::replace(&mut ws, fresh);
                            {
                                // A stop falls before or after all of it.
                                let _ordered = lock(&order);
                                let _ = ev_tx.send(LiveEvent::Moved(proto.moved(is_dropped, &out)));
                                for t in &read {
                                    proto.parse(t, &mut events);
                                }
                                for e in events.drain(..) {
                                    let _ = ev_tx.send(e);
                                }
                            }
                            rotations.fetch_add(1, Ordering::Relaxed);
                            if !is_dropped {
                                old.close();
                            }
                        }
                        Some(Err(e)) => {
                            ws.close();
                            return end(e);
                        }
                        None => {}
                    }
                }
            })
            .ok();
        *lock(&self.thread) = handle;
    }

    fn send(&self, payload: &Value) -> Result<(), String> {
        self.send_as(Kind::Must, payload)
    }

    fn send_as(&self, kind: Kind, payload: &Value) -> Result<(), String> {
        let mut out = lock(&self.out);
        if !out.open {
            return Err("Live WebSocket is not connected".into());
        }
        out.push(Instant::now(), kind, payload.to_string());
        Ok(())
    }

    fn next(&self, timeout: Duration) -> Option<LiveEvent> {
        lock(&self.events).recv_timeout(timeout).ok()
    }

    /// Put `ev` behind every event that has arrived; `first` runs in between.
    fn mark(&self, ev: LiveEvent, first: impl FnOnce()) {
        let _order = lock(&self.order);
        first();
        let _ = lock(&self.marks).send(ev);
    }

    /// The user pressed stop for the `n`-th time; `then` may queue something.
    fn mark_stop(&self, n: u64, then: impl FnOnce()) {
        self.mark(LiveEvent::StopMark(n), || {
            lock(&self.out).stop();
            then();
        });
    }

    fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        *lock(&self.out) = Outbox::default();
        if let Some(h) = lock(&self.thread).take()
            && h.thread().id() != std::thread::current().id()
        {
            crate::cancel::join_within(h, CLOSE_WAIT);
        }
    }

    fn idle_s(&self) -> f64 {
        lock(&self.last_send).elapsed().as_secs_f64()
    }
}

/// What the provider said was wrong (`error` of a server message): its code
/// and its words, scrubbed.
fn provider_error(err: &Value, key: &str) -> String {
    let code = [err.get("status"), err.get("code"), err.get("type")].into_iter().flatten().find(|v| truthy(Some(v))).map(s);
    let words = err.get("message").filter(|m| truthy(Some(m))).map(s);
    let text = match (code, words) {
        (Some(c), Some(w)) if !w.contains(&c) => format!("{w} ({c})"),
        (_, Some(w)) => w,
        (Some(c), None) => c,
        (None, None) => "unknown error".into(),
    };
    crate::redact::redact(&text, &[key]).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect()
}

/// The provider's last error, for the close that follows it.
#[derive(Default)]
struct LastError(Option<(Instant, String)>);

impl LastError {
    fn note(&mut self, msg: &Map<String, Value>, key: &str) {
        if let Some(err) = msg.get("error").filter(|e| truthy(Some(e))) {
            self.0 = Some((Instant::now(), provider_error(err, key)));
        }
    }

    /// `closed`, with the error that came right before it.
    fn explain(&self, closed: String) -> String {
        match &self.0 {
            Some((at, why)) if at.elapsed() < Duration::from_secs(10) => format!("{why} ({closed})"),
            _ => closed,
        }
    }
}

/// Wait for one JSON object on a fresh socket (setup replies).
fn recv_json(ws: &mut WsClient, deadline: Instant, stop: &AtomicBool) -> Result<Map<String, Value>, String> {
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(crate::cancel::STOPPED.into());
        }
        if Instant::now() >= deadline {
            return Err("timed out".into());
        }
        let text = match ws.recv() {
            Recv::Idle => continue,
            Recv::Text(t) => t,
            Recv::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
            Recv::Closed(code, reason) => return Err(format!("closed:{code}:{reason}")),
        };
        return match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err("non-object".into()),
        };
    }
}

fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python's `str(...)` of a status field: numbers as written.
fn int(v: Option<&Value>) -> u64 {
    v.and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)).or_else(|| v.as_str()?.parse().ok()))
        .unwrap_or(0)
}

// ---------------------------------------------------------------- Gemini Live

pub const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const GEMINI_AUDIO_RATE: u32 = 16_000;
/// The Live voice the client plays (media kind 3): PCM16 mono at this rate,
/// as Gemini Live sends it and as OpenAI Realtime is asked for it.
pub const LIVE_VOICE_RATE: u32 = crate::session::TALK_RATE;
pub const MAX_VIDEO_FPS: f64 = 1.0;
pub const RESUMPTION_HANDLE_TTL_S: f64 = 2.0 * 60.0 * 60.0;
pub const RECV_TIMEOUT_S: f64 = 60.0;

/// The BidiGenerateContent WebSocket URL from a Gemini REST base URL.
pub fn gemini_ws_url(base_url: &str) -> String {
    let base = if base_url.is_empty() { GEMINI_BASE_URL } else { base_url };
    let (scheme, rest) = base.split_once("://").unwrap_or(("", base));
    let scheme = scheme.to_ascii_lowercase();
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (netloc, tail) = rest.split_at(end);
    let path = tail.split(['?', '#']).next().unwrap_or_default();
    if (scheme == "ws" || scheme == "wss") && path.contains("BidiGenerateContent") {
        return base.to_string();
    }
    let ws = if scheme == "http" || scheme == "ws" { "ws" } else { "wss" };
    let host = if netloc.is_empty() { "generativelanguage.googleapis.com" } else { netloc };
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let version = segments.first().filter(|s| s.starts_with('v')).copied().unwrap_or("v1beta");
    format!("{ws}://{host}/ws/google.ai.generativelanguage.{version}.GenerativeService.BidiGenerateContent")
}

/// The parts of `LiveSessionConfig` Live mode sets.
#[derive(Debug, Clone)]
pub struct GeminiConfig {
    pub silence_ms: Option<u32>,
    pub media_resolution: Option<String>,
    pub thinking_level: Option<String>,
    pub proactive_video: bool,
    pub input_transcription: bool,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        GeminiConfig {
            silence_ms: Some(300),
            media_resolution: Some("MEDIA_RESOLUTION_LOW".into()),
            thinking_level: None,
            proactive_video: false,
            input_transcription: true,
        }
    }
}

/// The first client message (`build_setup_message`). `tools`: name,
/// description, parameters each.
pub fn gemini_setup(model: &str, cfg: &GeminiConfig, system: &str, tools: &[Value], handle: Option<&str>) -> Value {
    let resource = if model.starts_with("models/") { model.to_string() } else { format!("models/{model}") };
    let mut gen_cfg = json!({"responseModalities": ["AUDIO"]});
    if let Some(r) = &cfg.media_resolution {
        gen_cfg["mediaResolution"] = json!(r);
    }
    if let Some(t) = &cfg.thinking_level {
        gen_cfg["thinkingConfig"] = json!({"thinkingLevel": t});
    }
    let mut setup = json!({"model": resource, "generationConfig": gen_cfg});
    if !system.is_empty() {
        setup["systemInstruction"] = json!({"parts": [{"text": system}]});
    }
    if !tools.is_empty() {
        let non_blocking = cfg
            .thinking_level
            .as_deref()
            .is_some_and(|t| ["LOW", "MEDIUM", "HIGH"].contains(&t.trim().to_ascii_uppercase().as_str()));
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                let mut d = json!({"name": t["name"], "description": t["description"]});
                if truthy(t.get("parameters")) {
                    d["parameters"] = t["parameters"].clone();
                }
                if non_blocking {
                    d["behavior"] = json!("NON_BLOCKING");
                }
                d
            })
            .collect();
        setup["tools"] = json!([{"functionDeclarations": decls}]);
    }
    setup["outputAudioTranscription"] = json!({});
    if cfg.input_transcription {
        setup["inputAudioTranscription"] = json!({});
    }
    let mut rt = json!({"activityHandling": "START_OF_ACTIVITY_INTERRUPTS"});
    if let Some(ms) = cfg.silence_ms {
        rt["automaticActivityDetection"] = json!({"silenceDurationMs": ms});
    }
    setup["realtimeInputConfig"] = rt;
    setup["contextWindowCompression"] = json!({"slidingWindow": {}});
    let mut resumption = json!({});
    if let Some(h) = handle.filter(|h| !h.is_empty()) {
        resumption["handle"] = json!(h);
    }
    setup["sessionResumption"] = resumption;
    if cfg.proactive_video {
        setup["proactivity"] = json!({"proactiveAudio": true, "proactiveVideo": true});
    }
    json!({ "setup": setup })
}

/// `usageMetadata` -> Usage. Each turn bills the whole context window.
pub fn gemini_usage(meta: &Map<String, Value>) -> Usage {
    let mut u = Usage::default();
    let prompt = meta.get("promptTokensDetails").and_then(Value::as_array).filter(|a| !a.is_empty());
    for d in prompt.into_iter().flatten() {
        let n = int(d.get("tokenCount"));
        match d.get("modality").and_then(Value::as_str) {
            Some("AUDIO") => u.in_audio += n,
            Some("IMAGE" | "VIDEO") => u.in_image += n,
            _ => u.in_text += n,
        }
    }
    if prompt.is_none() {
        u.in_text += int(meta.get("promptTokenCount"));
    }
    let response = meta.get("responseTokensDetails").and_then(Value::as_array).filter(|a| !a.is_empty());
    for d in response.into_iter().flatten() {
        let n = int(d.get("tokenCount"));
        if d.get("modality").and_then(Value::as_str) == Some("AUDIO") {
            u.out_audio += n;
        } else {
            u.out_text += n;
        }
    }
    if response.is_none() {
        u.out_text += int(meta.get("responseTokenCount"));
    }
    u.out_text += int(meta.get("thoughtsTokenCount"));
    u
}

/// The resumption state the IO thread keeps across socket rotations.
#[derive(Debug, Default)]
struct Resumption {
    handle: Option<String>,
    at: Option<Instant>,
    go_away: bool,
}

impl Resumption {
    fn valid(&self) -> Option<String> {
        let at = self.at?;
        (at.elapsed().as_secs_f64() < RESUMPTION_HANDLE_TTL_S).then(|| self.handle.clone()).flatten()
    }

    /// `_handle_control_fields`.
    fn control(&mut self, msg: &Map<String, Value>) {
        let update = msg.get("sessionResumptionUpdate").or_else(|| msg.get("session_resumption_update"));
        if let Some(Value::Object(u)) = update
            && let Some(Value::String(h)) = u.get("newHandle").or_else(|| u.get("new_handle"))
            && !h.is_empty()
        {
            self.handle = Some(h.clone());
            self.at = Some(Instant::now());
        }
        if let Some(Value::Object(_)) = msg.get("goAway").or_else(|| msg.get("go_away")) {
            self.go_away = true;
        }
    }
}

struct GeminiOpen {
    url: String,
    key: String,
    model: String,
    cfg: GeminiConfig,
    system: String,
    tools: Vec<Value>,
    recap: Arc<Mutex<String>>,
}

impl GeminiOpen {
    /// Open the socket, send setup, wait up to `wait` for setupComplete.
    /// Without a resumption handle the model is told the recap.
    fn open(&self, res: &mut Resumption, wait: Duration, stop: &Arc<AtomicBool>) -> Result<WsClient, String> {
        let handle = res.valid();
        let system = if handle.is_some() { self.system.clone() } else { with_recap(&self.system, &lock(&self.recap)) };
        let scrub = |m: String| crate::redact::redact(&m, &[self.key.as_str()]);
        let headers = [("x-goog-api-key", self.key.clone())];
        let mut ws = WsClient::connect_until(&self.url, &headers, Some(stop.clone())).map_err(scrub)?;
        let setup = gemini_setup(&self.model, &self.cfg, &system, &self.tools, handle.as_deref());
        ws.send_text(setup.to_string()).map_err(scrub)?;
        let deadline = Instant::now() + wait;
        loop {
            let msg = match recv_json(&mut ws, deadline, stop) {
                Ok(m) => m,
                Err(e) if e == crate::cancel::STOPPED => return Err(e),
                Err(e) if e == "timed out" => return Err("Gemini Live setup timed out".into()),
                Err(e) if e.starts_with("closed:") => {
                    let mut parts = e.splitn(3, ':').skip(1);
                    let code: u16 = parts.next().and_then(|c| c.parse().ok()).unwrap_or(1006);
                    return Err(gemini_closed(code, parts.next().unwrap_or_default(), &self.key));
                }
                Err(_) => return Err("Gemini Live sent a non-object WebSocket payload".into()),
            };
            res.control(&msg);
            if let Some(err) = msg.get("error") {
                return Err(format!("Gemini Live setup error: {}", provider_error(err, &self.key)));
            }
            if msg.contains_key("setupComplete") || msg.contains_key("setup_complete") {
                return Ok(ws);
            }
        }
    }
}

/// The instructions of a new session that takes over from a lost one.
fn with_recap(system: &str, recap: &str) -> String {
    if recap.is_empty() { system.into() } else { format!("{system}\n\n{recap}") }
}

fn gemini_closed(code: u16, reason: &str, key: &str) -> String {
    let reason = crate::redact::redact(reason.trim(), &[key]);
    if reason.is_empty() {
        format!("Gemini Live WebSocket closed (code={code})")
    } else {
        format!("Gemini Live WebSocket closed (code={code}, reason={reason})")
    }
}

/// The most a fresh socket's setup may take while the conversation waits.
const ROTATE_SETUP: Duration = Duration::from_secs(15);

struct GeminiProto {
    open: GeminiOpen,
    res: Resumption,
    last_error: LastError,
    /// When the newest calls came, and which of them the model does not know of
    /// on this connection: it goes on from a state before them.
    calls: VecDeque<(String, Instant)>,
    lost: HashSet<String>,
    /// The answers that went out since the state that would be resumed.
    sent: Vec<(String, Instant, String)>,
    /// The state this connection was resumed from.
    from: Option<Instant>,
    /// Messages with tool calls so far (`LiveEvent::ToolCall::batch`).
    batch: u64,
}

impl Proto for GeminiProto {
    fn parse(&mut self, text: &str, out: &mut Vec<LiveEvent>) {
        let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(text) else {
            out.push(LiveEvent::Error("Gemini Live sent a non-object WebSocket payload".into()));
            return;
        };
        self.res.control(&msg);
        self.last_error.note(&msg, &self.open.key);
        if let Some(at) = self.res.at {
            self.sent.retain(|(_, sent, _)| *sent > at);
        }
        let from = out.len();
        gemini_events(&msg, out);
        self.batch += 1;
        for e in &mut out[from..] {
            if let LiveEvent::ToolCall { call_id, batch, .. } = e {
                *batch = self.batch;
                self.lost.remove(call_id);
                self.calls.retain(|(id, _)| id != call_id);
                self.calls.push_back((call_id.clone(), Instant::now()));
                if self.calls.len() > 64 {
                    self.calls.pop_front();
                }
            }
        }
    }

    fn leaving(&self) -> bool {
        self.res.go_away && self.res.valid().is_some()
    }

    /// With the resumption handle, or without one a new session.
    fn open(&mut self, dropped: bool, stop: &Arc<AtomicBool>) -> Result<(WsClient, Vec<String>), String> {
        self.from = self.res.valid().and(self.res.at);
        let mut ws = self.open.open(&mut self.res, ROTATE_SETUP, stop);
        if let Err(e) = &ws
            && self.from.is_some()
            && dropped
            && ["setup error", "code=1007", "code=1008"].iter().any(|w| e.contains(w))
        {
            // The server answers, and does not take the handle.
            self.from = None;
            self.res = Resumption::default();
            ws = self.open.open(&mut self.res, ROTATE_SETUP, stop);
        }
        let ws = ws?;
        self.res.go_away = false; // the new socket's own goAway counts again
        Ok((ws, vec![]))
    }

    fn moved(&mut self, dropped: bool, out: &Mutex<Outbox>) -> Moved {
        let mut out = lock(out);
        let from = self.from;
        // Lost until the model makes that call again, whatever comes after.
        let lost = &mut self.lost;
        self.calls.retain(|(id, at)| {
            let known = from.is_some_and(|f| *at <= f);
            if !known {
                lost.insert(id.clone());
            }
            known
        });
        if dropped {
            out.keep(|k| *k != Kind::Audio); // never old sound
        }
        // Answers from after that state: the model waits for them again.
        for (id, at, text) in std::mem::take(&mut self.sent).into_iter().rev() {
            if from.is_some_and(|f| at > f) {
                out.put_back((Instant::now(), Kind::Answer(id), text), 0);
            }
        }
        Moved { dropped, state_age: from.map(|f| f.elapsed()), typed: out.typed() }
    }

    fn expects(&self, call_id: &str) -> bool {
        !self.lost.contains(call_id)
    }

    fn answered(&mut self, call_id: &str, text: &str) {
        self.sent.push((call_id.into(), Instant::now(), text.into()));
        if self.sent.len() > 64 {
            self.sent.remove(0);
        }
    }

    fn closed_error(&self, code: u16, reason: &str) -> String {
        self.last_error.explain(gemini_closed(code, reason, &self.open.key))
    }
}

/// The events in one Gemini Live server message (`GeminiLiveBackend.events`).
pub fn gemini_events(msg: &Map<String, Value>, out: &mut Vec<LiveEvent>) {
    if let Some(err) = msg.get("error") {
        let text = [err.get("status"), err.get("code")].into_iter().flatten().find(|v| truthy(Some(v))).map(s);
        out.push(LiveEvent::Error(text.unwrap_or_else(|| "error".into())));
        return;
    }
    if let Some(Value::Object(call)) = msg.get("toolCall") {
        for fc in call.get("functionCalls").and_then(Value::as_array).into_iter().flatten() {
            let args = fc.get("args").filter(|a| truthy(Some(a))).cloned().unwrap_or(json!({}));
            out.push(LiveEvent::ToolCall {
                call_id: fc.get("id").map(s).unwrap_or_default(),
                name: fc.get("name").and_then(Value::as_str).unwrap_or_default().into(),
                args,
                batch: 0,
                asked: Asked::Unknown,
            });
        }
    }
    if let Some(Value::Object(c)) = msg.get("toolCallCancellation").or_else(|| msg.get("tool_call_cancellation")) {
        let ids: Vec<String> = c.get("ids").and_then(Value::as_array).into_iter().flatten().map(s).collect();
        if !ids.is_empty() {
            out.push(LiveEvent::ToolCancel(ids));
        }
    }
    if let Some(Value::Object(va)) = msg.get("voiceActivity") {
        out.push(LiveEvent::Activity(va.get("type").and_then(Value::as_str) == Some("ACTIVITY_START")));
    }
    if let Some(Value::Object(sc)) = msg.get("serverContent") {
        if let Some(Value::Object(tx)) = sc.get("inputTranscription")
            && truthy(tx.get("text"))
        {
            out.push(LiveEvent::TranscriptIn { text: s(&tx["text"]), last: truthy(tx.get("finished")) });
        }
        // Text on the interrupted message is the tail of the reply just cut
        // off: shown nowhere, so the next reply does not open with it.
        let interrupted = truthy(sc.get("interrupted"));
        if interrupted {
            out.push(LiveEvent::Interrupted);
        }
        if let Some(Value::Object(turn)) = sc.get("modelTurn") {
            for part in turn.get("parts").and_then(Value::as_array).into_iter().flatten() {
                let Some(part) = part.as_object() else { continue };
                if truthy(part.get("thought")) {
                    continue;
                }
                if let Some(Value::Object(inline)) = part.get("inlineData")
                    && truthy(inline.get("data"))
                    && let Some(audio) = b64decode(&s(&inline["data"]))
                {
                    out.push(LiveEvent::AudioOut(audio));
                }
                if truthy(part.get("text")) && !interrupted {
                    out.push(LiveEvent::TranscriptOut(s(&part["text"])));
                }
            }
        }
        if let Some(Value::Object(o)) = sc.get("outputTranscription")
            && truthy(o.get("text"))
            && !interrupted
        {
            out.push(LiveEvent::TranscriptOut(s(&o["text"])));
        }
        if truthy(sc.get("turnComplete")) && sc.get("interactionStatus").and_then(Value::as_str) != Some("IN_PROGRESS") {
            out.push(LiveEvent::TurnComplete);
        }
    }
    if let Some(Value::Object(meta)) = msg.get("usageMetadata") {
        out.push(LiveEvent::Usage(gemini_usage(meta)));
    }
}

/// Gemini Live (`gemini-live:gemini-4-live`): audio and video through
/// `realtimeInput`, function calls as `toolCall`, answers as `toolResponse`;
/// context window compression and session resumption keep it going past
/// the 2-minute audio+video cap and the 10-minute socket.
pub struct GeminiBackend {
    model: String,
    key: String,
    base_url: String,
    cfg: GeminiConfig,
    link: Link,
    recap: Arc<Mutex<String>>,
    last_frame: Mutex<Option<Instant>>,
    frames: AtomicU64,
}

impl GeminiBackend {
    pub fn new(model: &str, key: Option<String>, base_url: &str, silence_ms: u32) -> Result<GeminiBackend, String> {
        let key = key.filter(|k| !k.is_empty()).ok_or("no Gemini API key (set GEMINI_API_KEY)")?;
        let model = if model.is_empty() { "gemini-4-live" } else { model };
        Ok(GeminiBackend {
            model: model.strip_prefix("models/").unwrap_or(model).to_string(),
            key,
            base_url: if base_url.is_empty() { GEMINI_BASE_URL.into() } else { base_url.trim_end_matches('/').into() },
            cfg: GeminiConfig { silence_ms: Some(silence_ms), ..GeminiConfig::default() },
            link: Link::idle(),
            recap: Arc::default(),
            last_frame: Mutex::new(None),
            frames: AtomicU64::new(0),
        })
    }
}

impl LiveBackend for GeminiBackend {
    fn name(&self) -> String {
        format!("gemini-live:{}", self.model)
    }

    fn model(&self) -> String {
        self.model.clone()
    }

    fn max_fps(&self) -> f64 {
        MAX_VIDEO_FPS
    }

    fn connect(&self, system: &str, tools: &[Value]) -> Result<(), String> {
        let open = GeminiOpen {
            url: gemini_ws_url(&self.base_url),
            key: self.key.clone(),
            model: self.model.clone(),
            cfg: self.cfg.clone(),
            system: system.into(),
            tools: tools.to_vec(),
            recap: self.recap.clone(),
        };
        let mut res = Resumption::default();
        let ws = open.open(&mut res, Duration::from_secs_f64(RECV_TIMEOUT_S), &self.link.closing)?;
        let proto = GeminiProto {
            open,
            res,
            last_error: LastError::default(),
            calls: VecDeque::new(),
            lost: HashSet::new(),
            sent: vec![],
            from: None,
            batch: 0,
        };
        self.link.start(ws, Box::new(proto), vec![]);
        Ok(())
    }

    fn send_audio(&self, pcm: &[u8], rate: u32) -> Result<(), String> {
        let chunk = resample_pcm16(pcm, rate, GEMINI_AUDIO_RATE);
        if chunk.is_empty() {
            return Ok(());
        }
        let audio = json!({"mimeType": format!("audio/pcm;rate={GEMINI_AUDIO_RATE}"), "data": http::base64(&chunk)});
        self.link.send_as(Kind::Audio, &json!({"realtimeInput": {"audio": audio}}))
    }

    fn send_frame_now(&self, frame: &Frame, note: &str) -> Result<bool, String> {
        *lock(&self.last_frame) = None;
        self.send_frame(frame, note)
    }

    fn send_frame(&self, frame: &Frame, _note: &str) -> Result<bool, String> {
        // At most one frame a second: a frame too soon is dropped.
        let mut last = lock(&self.last_frame);
        if last.is_some_and(|t| t.elapsed().as_secs_f64() < 1.0 / MAX_VIDEO_FPS) {
            return Ok(false);
        }
        *last = Some(Instant::now());
        drop(last);
        let video = json!({"mimeType": "image/jpeg", "data": http::base64(&frame.jpeg)});
        self.link.send_as(Kind::Frame(None), &json!({"realtimeInput": {"video": video}}))?;
        self.frames.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    fn send_text(&self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        self.link.send_as(Kind::Text(false), &json!({"realtimeInput": {"text": text}}))
    }

    fn takes_text(&self) -> bool {
        true
    }

    fn typed(&self, text: &str, n: u64) -> Result<(), String> {
        let mut sent = Ok(());
        let text = json!({"realtimeInput": {"text": text}});
        self.link.mark(LiveEvent::Typed(n), || sent = self.link.send_as(Kind::Text(true), &text));
        sent
    }

    fn send_tool_result(&self, call_id: &str, name: &str, result: &Value) -> Result<(), String> {
        let answer = json!({"toolResponse": {"functionResponses": [{"id": call_id, "name": name, "response": result}]}});
        self.link.send_as(Kind::Answer(call_id.into()), &answer)
    }

    fn next_event(&self, timeout: Duration) -> Option<LiveEvent> {
        self.link.next(timeout)
    }

    fn close(&self) {
        self.link.close();
    }

    fn mark_stop(&self, n: u64) {
        self.link.mark_stop(n, || ());
    }

    fn idle_s(&self) -> f64 {
        self.link.idle_s()
    }

    fn recap(&self, text: &str) {
        *lock(&self.recap) = text.into();
    }

    fn reconnects(&self) -> u64 {
        self.link.rotations.load(Ordering::Relaxed)
    }

    fn frames_sent(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
}

// ---------------------------------------------------------------- OpenAI Realtime, Qwen

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeVendor {
    OpenAi,
    /// Alibaba Model Studio (`qwen:`): EXPERIMENTAL, never run against the live API.
    Qwen,
}

pub const QWEN_BASE_URL: &str = "https://dashscope-intl.aliyuncs.com/api-ws/v1";

/// `usage` of response.done -> Usage.
pub fn realtime_usage(u: &Map<String, Value>) -> Usage {
    let empty = Map::new();
    let i = u.get("input_token_details").and_then(Value::as_object).filter(|m| !m.is_empty()).unwrap_or(&empty);
    let o = u.get("output_token_details").and_then(Value::as_object).filter(|m| !m.is_empty()).unwrap_or(&empty);
    let mut out = Usage {
        in_text: int(i.get("text_tokens")),
        in_audio: int(i.get("audio_tokens")),
        in_image: int(i.get("image_tokens")),
        out_text: int(o.get("text_tokens")),
        out_audio: int(o.get("audio_tokens")),
    };
    if i.is_empty() && truthy(u.get("input_tokens")) {
        out.in_text = int(u.get("input_tokens"));
    }
    if o.is_empty() && truthy(u.get("output_tokens")) {
        out.out_text = int(u.get("output_tokens"));
    }
    out
}

/// `quote_plus` for the model name in the URL.
fn quote_plus(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl RealtimeVendor {
    fn label(self) -> &'static str {
        match self {
            RealtimeVendor::OpenAi => "OpenAI Realtime",
            RealtimeVendor::Qwen => "Qwen Realtime",
        }
    }

    fn closed(self, code: u16, reason: &str, key: &str) -> String {
        let reason = crate::redact::redact(reason.trim(), &[key]);
        let reason = if reason.is_empty() { reason } else { format!(", reason={reason}") };
        format!("{} closed the connection (code={code}{reason})", self.label())
    }
}

/// The metadata key of a response SkyNet asked for: the server gives it back.
const TAG: &str = "skynet";
/// An asked-for response that has not started after this long never will.
const ASK_WAIT: Duration = Duration::from_secs(10);
/// The server answers speech by itself (server VAD). It has not, this long
/// after the speech ended: SkyNet may ask again.
const VAD_WAIT: Duration = Duration::from_secs(3);
/// A request that failed is made again this often, after 1, 2 and 4 seconds.
const MAX_RETRIES: u32 = 3;

struct Reply {
    id: String,
    batch: u64,
    old: bool,
}

/// What the model has not reacted to yet: a response whose calls were
/// answered, or a text; and since when.
type Wants = HashMap<String, Instant>;

/// A request for a response, with what it is for.
struct Ask {
    tag: String,
    stops: u64,
    at: Instant,
    wants: Wants,
}

/// The responses of a Realtime session. Only one may run at a time: a
/// `response.create` that comes while one runs is an error, and nothing asks
/// again. So the answers to calls go out at once, and one request for the next
/// response waits until the running one is done and all its calls are answered.
/// The server's own id of each response also tells what a user stop is about.
#[derive(Default)]
struct Turns {
    /// This server may leave the metadata out (Qwen).
    tagless: bool,
    /// The newest stop, and whether the user has not spoken since.
    stops: u64,
    silent: bool,
    /// The newest responses, oldest first.
    replies: VecDeque<Reply>,
    batch: u64,
    /// The batch of calls that name no response, until the next one starts.
    loose: Option<u64>,
    /// The response that runs ("": one whose id was not told).
    active: Option<String>,
    /// The user speaks (since then: stopped at). The server answers that itself.
    speech: Option<Option<Instant>>,
    /// Unanswered calls, and the response each is of.
    calls: HashMap<String, String>,
    wants: Wants,
    /// The request sent and not yet begun.
    ask: Option<Ask>,
    asks: u64,
    /// What the running response is to answer.
    doing: Wants,
    /// Requests that failed in a row, and when the next may go out.
    tries: u32,
    hold: Option<Instant>,
}

impl Turns {
    /// A new session: no response and no call of the old one exists in it. What
    /// a stop has shut stays shut.
    fn renew(&mut self, text: Option<Instant>) {
        *self = Turns {
            tagless: self.tagless,
            stops: self.stops,
            silent: self.silent,
            batch: self.batch,
            asks: self.asks,
            ..Turns::default()
        };
        if let Some(now) = text {
            self.text(now);
        }
    }

    /// A response starts. Returns its id when it belongs to something from
    /// before a stop, so it is to be cancelled.
    fn created(&mut self, resp: &Map<String, Value>, now: Instant) -> Option<String> {
        let id = resp.get("id").map(s).unwrap_or_default();
        let tag = resp.get("metadata").and_then(|m| m.get(TAG)).and_then(Value::as_str);
        let ours = match (tag, &self.ask) {
            (Some(tag), _) => tag.split('-').next().and_then(|n| n.parse().ok()),
            (None, Some(a)) if self.tagless && !resp.contains_key("metadata") && now.saturating_duration_since(a.at) < ASK_WAIT => {
                Some(a.stops)
            }
            _ => None,
        };
        let old = ours.map_or(self.silent, |stops| stops != self.stops);
        self.doing.clear();
        if ours.is_some() {
            if let Some(a) = self.ask.take().filter(|_| !old) {
                self.doing = a.wants;
            }
        } else {
            if !old && let Some(ended) = self.speech {
                // The answer to that speech has seen what was sent before it ended.
                let seen = ended.unwrap_or(now);
                let calls = &self.calls;
                self.wants.retain(|k, at| *at > seen || calls.values().any(|r| r == k));
                if let Some(a) = &mut self.ask {
                    a.wants.retain(|_, at| *at > seen);
                }
            }
            self.speech = None;
        }
        self.batch += 1;
        self.loose = None;
        self.active = Some(id.clone());
        self.replies.push_back(Reply { id: id.clone(), batch: self.batch, old });
        if self.replies.len() > 16 {
            self.replies.pop_front();
        }
        old.then_some(id)
    }

    /// A finished call of response `id` ("": not told).
    fn call(&mut self, id: &str, call_id: &str) -> (u64, Asked) {
        let id = if id.is_empty() { self.active.clone().unwrap_or_default() } else { id.to_string() };
        if let Some(r) = self.replies.iter().rev().find(|r| r.id == id) {
            let (batch, old) = (r.batch, r.old);
            if !old {
                if self.active.as_ref() == Some(&id) {
                    self.doing.clear(); // its answer asks for the next one
                }
                self.calls.insert(call_id.into(), id);
            }
            return (batch, if old { Asked::Old } else { Asked::New });
        }
        self.speech = None; // the server answers
        let batch = *self.loose.get_or_insert_with(|| {
            self.batch += 1;
            self.batch
        });
        self.calls.insert(call_id.into(), format!("?{batch}"));
        (batch, Asked::Unknown)
    }

    fn done(&mut self, id: &str, failed: bool, now: Instant) {
        if self.active.as_ref().is_some_and(|a| a == id || a.is_empty() || id.is_empty()) {
            self.active = None;
            let doing = std::mem::take(&mut self.doing);
            if failed && !doing.is_empty() {
                self.again(doing, Some(now));
            } else if !failed {
                self.tries = 0;
            }
        }
        self.loose = None;
    }

    fn want(&mut self, wants: Wants) {
        for (k, at) in wants {
            self.wants.entry(k).or_insert(at);
        }
    }

    /// The request for these failed: they are asked for once more, after a
    /// while (`now` None: at once), unless that failed too often.
    fn again(&mut self, wants: Wants, now: Option<Instant>) {
        self.tries += 1;
        if self.tries > MAX_RETRIES {
            self.tries = 0;
            return;
        }
        self.hold = now.map(|t| t + Duration::from_secs(1 << (self.tries - 1)));
        self.want(wants);
    }

    fn speech(&mut self, active: bool, now: Instant) {
        if active {
            self.silent = false;
        }
        self.speech = Some((!active).then_some(now));
    }

    /// The answer to a call went out; `go_on`: the model is to react to it.
    fn answered(&mut self, call_id: &str, go_on: bool, now: Instant) {
        // Not found: a stop came since, and it is not asked to go on.
        if let Some(r) = self.calls.remove(call_id)
            && go_on
        {
            self.wants.insert(r, now);
        }
    }

    fn text(&mut self, now: Instant) {
        self.wants.insert("text".into(), now);
    }

    /// The user pressed stop: everything so far is old, and nobody asks the
    /// model to go on with it. Returns the running response, to cancel.
    fn stop(&mut self, n: u64) -> Option<String> {
        self.stops = n;
        self.silent = true;
        self.loose = None;
        self.calls.clear();
        self.wants.clear();
        self.doing.clear();
        self.tries = 0;
        self.hold = None;
        for r in &mut self.replies {
            r.old = true;
        }
        self.active.clone()
    }

    /// Whether this server error is about the bookkeeping here only.
    fn error(&mut self, err: &Map<String, Value>, now: Instant) -> bool {
        let code = err.get("code").map(s).unwrap_or_default();
        let words = err.get("message").map(s).unwrap_or_default();
        if code == "response_cancel_not_active" || words.contains("no active response") {
            return true; // it ended just before its cancel came
        }
        if code == "conversation_already_has_active_response" || words.contains("already has an active response") {
            // The server had just started one by itself: ask after that one.
            if let Some(a) = self.ask.take().filter(|a| a.stops == self.stops) {
                self.want(a.wants);
            }
            self.active.get_or_insert_default();
            return true;
        }
        if let Some(a) = self.ask.take_if(|a| err.get("event_id").and_then(Value::as_str) == Some(&a.tag))
            && a.stops == self.stops
        {
            self.again(a.wants, Some(now));
        }
        false
    }

    /// The tag of a request for a response, when one is due.
    fn due(&mut self, now: Instant) -> Option<String> {
        let since = |t: Instant| now.saturating_duration_since(t);
        if self.active.is_some()
            || self.ask.as_ref().is_some_and(|a| since(a.at) < ASK_WAIT)
            || self.hold.is_some_and(|t| now < t)
            || self.speech.is_some_and(|ended| ended.is_none_or(|t| since(t) < VAD_WAIT))
        {
            return None;
        }
        if let Some(a) = self.ask.take().filter(|a| a.stops == self.stops) {
            self.again(a.wants, None); // it never began
        }
        let calls = &self.calls;
        let (open, ready): (Wants, Wants) =
            std::mem::take(&mut self.wants).into_iter().partition(|(k, _)| calls.values().any(|r| r == k));
        self.wants = open;
        if ready.is_empty() {
            return None;
        }
        self.speech = None;
        self.asks += 1;
        let tag = format!("{}-{}", self.stops, self.asks);
        self.ask = Some(Ask { tag: tag.clone(), stops: self.stops, at: now, wants: ready });
        Some(tag)
    }
}

/// End response `id` ("": the one that runs). Qwen documents no id.
fn cancel_message(vendor: RealtimeVendor, id: &str) -> Value {
    match vendor {
        RealtimeVendor::OpenAi if !id.is_empty() => json!({"type": "response.cancel", "response_id": id}),
        _ => json!({"type": "response.cancel"}),
    }
}

/// How a Realtime session is opened.
#[derive(Clone)]
struct RealtimeOpen {
    vendor: RealtimeVendor,
    url: String,
    key: String,
    /// The `session.update`, with the instructions of the first session.
    update: Value,
    recap: Arc<Mutex<String>>,
}

impl RealtimeOpen {
    /// The socket, once the server took the session, and what else it said.
    fn open(&self, stop: &Arc<AtomicBool>) -> Result<(WsClient, Vec<String>), String> {
        let scrub = |e: String| crate::redact::redact(&e, &[self.key.as_str()]);
        let headers = [("Authorization", format!("Bearer {}", self.key))];
        let mut ws = WsClient::connect_until(&self.url, &headers, Some(stop.clone())).map_err(scrub)?;
        let mut update = self.update.clone();
        let system = update["session"]["instructions"].as_str().unwrap_or_default().to_string();
        update["session"]["instructions"] = json!(with_recap(&system, &lock(&self.recap)));
        ws.send_text(update.to_string()).map_err(scrub)?;
        let read = self.accepted(&mut ws, stop)?;
        Ok((ws, read))
    }

    /// Wait for the server's answer to `session.update`: the messages read
    /// (they are events too), or why it refused (a wrong key, no credit, a
    /// model this key may not use), which it says only on the open socket.
    fn accepted(&self, ws: &mut WsClient, stop: &AtomicBool) -> Result<Vec<String>, String> {
        let deadline = Instant::now() + ACCEPT_WAIT;
        let mut read = vec![];
        loop {
            let ev = match recv_json(ws, deadline, stop) {
                Ok(ev) => ev,
                Err(e) if e == "timed out" => return Ok(read),
                Err(e) => match e.strip_prefix("closed:").and_then(|r| r.split_once(':')) {
                    Some((code, reason)) => return Err(self.vendor.closed(code.parse().unwrap_or(1006), reason, &self.key)),
                    None => return Err(e),
                },
            };
            match ev.get("type").and_then(Value::as_str) {
                Some("error") => {
                    let err = ev.get("error").unwrap_or(&Value::Null);
                    return Err(format!("{} refused the session: {}", self.vendor.label(), provider_error(err, &self.key)));
                }
                Some("session.updated") => return Ok(read),
                _ => read.push(Value::Object(ev).to_string()),
            }
        }
    }
}

struct RealtimeProto {
    open: RealtimeOpen,
    last_error: LastError,
    turns: Arc<Mutex<Turns>>,
    images: Arc<Mutex<Images>>,
    /// The calls made on this connection.
    calls: HashSet<String>,
    out: Arc<Mutex<Outbox>>,
}

impl Proto for RealtimeProto {
    fn parse(&mut self, text: &str, out: &mut Vec<LiveEvent>) {
        let Ok(Value::Object(ev)) = serde_json::from_str::<Value>(text) else { return };
        let now = Instant::now();
        let empty = Map::new();
        let part = |k: &str| ev.get(k).and_then(Value::as_object).unwrap_or(&empty);
        let mut turns = lock(&self.turns);
        match ev.get("type").and_then(Value::as_str).unwrap_or_default() {
            "response.created" => {
                if let Some(id) = turns.created(part("response"), now) {
                    lock(&self.out).push(now, Kind::Must, cancel_message(self.open.vendor, &id).to_string());
                }
            }
            "response.done" => {
                let resp = part("response");
                let failed = resp.get("status").and_then(Value::as_str) == Some("failed");
                turns.done(&resp.get("id").map(s).unwrap_or_default(), failed, now);
            }
            "input_audio_buffer.speech_started" => turns.speech(true, now),
            "input_audio_buffer.speech_stopped" => turns.speech(false, now),
            "error" if turns.error(part("error"), now) => return,
            _ => {}
        }
        self.last_error.note(&ev, &self.open.key);
        let from = out.len();
        realtime_events(self.open.vendor, &ev, out);
        for e in &mut out[from..] {
            if let LiveEvent::ToolCall { call_id, batch, asked, .. } = e {
                (*batch, *asked) = turns.call(&ev.get("response_id").map(s).unwrap_or_default(), call_id);
                self.calls.insert(call_id.clone());
            }
        }
    }

    fn due(&mut self) -> Option<Value> {
        let tag = lock(&self.turns).due(Instant::now())?;
        Some(match self.open.vendor {
            RealtimeVendor::OpenAi => json!({"type": "response.create", "event_id": tag, "response": {"metadata": {TAG: tag}}}),
            RealtimeVendor::Qwen => json!({"type": "response.create"}),
        })
    }

    fn closed_error(&self, code: u16, reason: &str) -> String {
        self.last_error.explain(self.open.vendor.closed(code, reason, &self.open.key))
    }

    fn open(&mut self, _dropped: bool, stop: &Arc<AtomicBool>) -> Result<(WsClient, Vec<String>), String> {
        self.open.open(stop)
    }

    /// A Realtime session cannot be resumed: this is a new one.
    fn moved(&mut self, dropped: bool, out: &Mutex<Outbox>) -> Moved {
        // In this order, as `send_frame` and `parse` take them.
        let (mut images, mut turns, mut out) = (lock(&self.images), lock(&self.turns), lock(out));
        images.renew();
        out.keep(|k| matches!(k, Kind::Text(_)));
        out.never_sent.clear();
        self.calls.clear();
        self.last_error = LastError::default();
        // Only texts are left: they want a reply, a note as well.
        turns.renew((!out.items.is_empty()).then(Instant::now));
        Moved { dropped, state_age: None, typed: out.typed() }
    }

    fn expects(&self, call_id: &str) -> bool {
        self.calls.contains(call_id)
    }
}

/// The events in one Realtime server event (`OpenAIRealtimeBackend.events`).
pub fn realtime_events(vendor: RealtimeVendor, ev: &Map<String, Value>, out: &mut Vec<LiveEvent>) {
    let kind = ev.get("type").and_then(Value::as_str).unwrap_or_default();
    let field = |k: &str| ev.get(k).map(s).unwrap_or_default();
    let call_event =
        if vendor == RealtimeVendor::Qwen { "response.function_call_arguments.done" } else { "response.output_item.done" };
    match kind {
        "response.output_text.delta" | "response.output_audio_transcript.delta" => {
            out.push(LiveEvent::TranscriptOut(field("delta")))
        }
        "response.output_audio.delta" => out.push(LiveEvent::AudioOut(b64decode(&field("delta")).unwrap_or_default())),
        "conversation.item.input_audio_transcription.delta" => {
            out.push(LiveEvent::TranscriptIn { text: field("delta"), last: false })
        }
        "conversation.item.input_audio_transcription.completed" => {
            out.push(LiveEvent::TranscriptIn { text: field("transcript"), last: true })
        }
        "input_audio_buffer.speech_started" => out.push(LiveEvent::Activity(true)),
        "input_audio_buffer.speech_stopped" => out.push(LiveEvent::Activity(false)),
        k if k == call_event => {
            let empty = Map::new();
            let call = if kind == "response.output_item.done" {
                // The argument stream can end even when the call is interrupted.
                let item = ev.get("item").and_then(Value::as_object).unwrap_or(&empty);
                if item.get("type").and_then(Value::as_str) != Some("function_call")
                    || item.get("status").and_then(Value::as_str) != Some("completed")
                {
                    return;
                }
                item
            } else {
                ev
            };
            let raw = call.get("arguments").map(s).filter(|a| !a.is_empty()).unwrap_or("{}".into());
            let args = serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({"_raw": call.get("arguments")}));
            out.push(LiveEvent::ToolCall {
                call_id: call.get("call_id").map(s).unwrap_or_default(),
                name: call.get("name").map(s).unwrap_or_default(),
                args,
                batch: 0,
                asked: Asked::Unknown,
            });
        }
        "response.done" => {
            let empty = Map::new();
            let resp = ev.get("response").and_then(Value::as_object).unwrap_or(&empty);
            if resp.get("status").and_then(Value::as_str) == Some("cancelled") {
                out.push(LiveEvent::Interrupted);
            }
            if let Some(Value::Object(u)) = resp.get("usage").filter(|u| truthy(Some(u))) {
                out.push(LiveEvent::Usage(realtime_usage(u)));
            }
            out.push(LiveEvent::TurnComplete);
        }
        "error" => {
            let err = ev.get("error").and_then(Value::as_object).cloned().unwrap_or_default();
            let text = [err.get("code"), err.get("message")].into_iter().flatten().find(|v| truthy(Some(v))).map(s);
            out.push(LiveEvent::Error(text.unwrap_or_else(|| "error".into())));
        }
        _ => {}
    }
}

struct Images {
    ids: VecDeque<String>,
    crops_since_full: u32,
    seq: u64,
    prefers_crops: bool,
}

impl Images {
    /// No screen is in the new conversation yet.
    fn renew(&mut self) {
        self.ids.clear();
        self.crops_since_full = 0;
        self.prefers_crops = false;
    }
}

/// OpenAI Realtime (`openai-realtime:gpt-realtime-2.1`): server VAD with
/// barge-in, audio in at 24 kHz, screen frames as `input_image` items (old
/// ones deleted so the context does not fill up), function calling. With
/// `RealtimeVendor::Qwen` the DashScope variant: images through
/// `input_image_buffer.append`, audio at 16 kHz.
pub struct RealtimeBackend {
    pub vendor: RealtimeVendor,
    model: String,
    key: String,
    base_url: String,
    silence_ms: u32,
    speak: bool,
    transcribe: Option<String>,
    link: Link,
    recap: Arc<Mutex<String>>,
    images: Arc<Mutex<Images>>,
    frames: AtomicU64,
    turns: Arc<Mutex<Turns>>,
}

const KEEP_IMAGES: usize = 2;
/// How long Live waits to hear that its session was taken. A server that
/// says nothing (a compatible one) is taken at its open socket.
const ACCEPT_WAIT: Duration = Duration::from_secs(5);

impl RealtimeBackend {
    pub fn new(
        vendor: RealtimeVendor,
        model: &str,
        key: Option<String>,
        base_url: &str,
        silence_ms: u32,
    ) -> Result<RealtimeBackend, String> {
        let missing = if vendor == RealtimeVendor::Qwen {
            "no Qwen API key (set DASHSCOPE_API_KEY)"
        } else {
            "no OpenAI API key (set OPENAI_API_KEY)"
        };
        let key = key.filter(|k| !k.is_empty()).ok_or(missing)?;
        let default_model = if vendor == RealtimeVendor::Qwen { "qwen3.8-omni-flash-realtime" } else { "gpt-realtime-2.1" };
        Ok(RealtimeBackend {
            vendor,
            model: if model.is_empty() { default_model.into() } else { model.into() },
            key,
            base_url: base_url.trim_end_matches('/').into(),
            silence_ms,
            speak: false,
            transcribe: Some("gpt-4o-mini-transcribe".into()),
            link: Link::idle(),
            recap: Arc::default(),
            images: Arc::new(Mutex::new(Images { ids: VecDeque::new(), crops_since_full: 0, seq: 0, prefers_crops: true })),
            frames: AtomicU64::new(0),
            turns: Arc::default(),
        })
    }

    /// Speak replies (OpenAI only; the Qwen variant stays text, untested
    /// against its live API): the session asks for audio out, PCM16 24 kHz,
    /// the rate the client plays the Live voice at (`live.state` audio_rate).
    pub fn speaking(mut self, speak: bool) -> RealtimeBackend {
        self.speak = speak && self.vendor == RealtimeVendor::OpenAi;
        self
    }

    fn audio_rate(&self) -> u32 {
        if self.vendor == RealtimeVendor::Qwen { 16_000 } else { 24_000 }
    }

    /// The socket URL. Python's `https://` -> `wss://`; `http://` (a local
    /// server, the tests' mock) -> `ws://` here as well.
    pub fn url(&self) -> String {
        let base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            self.base_url.clone()
        };
        match self.vendor {
            RealtimeVendor::OpenAi => format!("{base}/realtime?model={}", quote_plus(&self.model)),
            RealtimeVendor::Qwen => format!("{base}/realtime?model={}", self.model),
        }
    }

    fn text(&self, text: &str, typed: bool) -> Result<(), String> {
        // Not while the connection changes: the request for its reply goes with it.
        let _order = lock(&self.link.order);
        let item = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]});
        self.link.send_as(Kind::Text(typed), &json!({"type": "conversation.item.create", "item": item}))?;
        lock(&self.turns).text(Instant::now());
        Ok(())
    }

    /// The answer to a call; `go_on`: a reply to it is asked for once that may
    /// be (`Turns`).
    fn output(&self, call_id: &str, result: &Value, go_on: bool) -> Result<(), String> {
        let output = crate::pyjson::dumps(&crate::pyjson::PyValue::from_json(result));
        let answer = json!({"type": "conversation.item.create",
            "item": {"type": "function_call_output", "call_id": call_id, "output": output}});
        self.link.send_as(Kind::Answer(call_id.into()), &answer)?;
        lock(&self.turns).answered(call_id, go_on, Instant::now());
        Ok(())
    }

    pub fn session_update(&self, system: &str, tools: &[Value]) -> Value {
        let functions: Vec<Value> = tools
            .iter()
            .map(|t| json!({"type": "function", "name": t["name"], "description": t["description"], "parameters": t["parameters"]}))
            .collect();
        if self.vendor == RealtimeVendor::Qwen {
            let mut session = json!({
                "modalities": if self.speak { json!(["text", "audio"]) } else { json!(["text"]) },
                "instructions": system,
                "input_audio_format": "pcm16",
                "turn_detection": {"type": "server_vad", "silence_duration_ms": self.silence_ms},
                "input_audio_transcription": {"model": "gummy-realtime-v1"},
            });
            if !functions.is_empty() {
                session["tools"] = json!(functions);
            }
            return json!({"type": "session.update", "session": session});
        }
        let mut audio_in = json!({
            "format": {"type": "audio/pcm", "rate": 24000},
            "turn_detection": {"type": "server_vad", "silence_duration_ms": self.silence_ms,
                               "create_response": true, "interrupt_response": true},
        });
        if let Some(t) = &self.transcribe {
            audio_in["transcription"] = json!({"model": t});
        }
        // One output modality: "audio" comes with its transcript
        // (response.output_audio_transcript.delta), "text" is text only.
        let mut audio = json!({"input": audio_in});
        if self.speak {
            audio["output"] = json!({"format": {"type": "audio/pcm", "rate": LIVE_VOICE_RATE}});
        }
        json!({"type": "session.update", "session": {
            "type": "realtime",
            "instructions": system,
            "output_modalities": if self.speak { json!(["audio"]) } else { json!(["text"]) },
            "audio": audio,
            "tools": functions,
            "tool_choice": "auto",
        }})
    }
}

impl LiveBackend for RealtimeBackend {
    fn name(&self) -> String {
        match self.vendor {
            RealtimeVendor::OpenAi => format!("openai-realtime:{}", self.model),
            RealtimeVendor::Qwen => format!("qwen-realtime:{}", self.model),
        }
    }

    fn model(&self) -> String {
        self.model.clone()
    }

    fn max_fps(&self) -> f64 {
        if self.vendor == RealtimeVendor::Qwen { 1.0 } else { 0.5 }
    }

    fn connect(&self, system: &str, tools: &[Value]) -> Result<(), String> {
        let open = RealtimeOpen {
            vendor: self.vendor,
            url: self.url(),
            key: self.key.clone(),
            update: self.session_update(system, tools),
            recap: self.recap.clone(),
        };
        let (ws, first) = open.open(&self.link.closing)?;
        *lock(&self.turns) = Turns { tagless: self.vendor == RealtimeVendor::Qwen, ..Turns::default() };
        lock(&self.images).renew();
        let proto = RealtimeProto {
            open,
            last_error: LastError::default(),
            turns: self.turns.clone(),
            images: self.images.clone(),
            calls: HashSet::new(),
            out: self.link.out.clone(),
        };
        self.link.start(ws, Box::new(proto), first);
        Ok(())
    }

    fn send_audio(&self, pcm: &[u8], rate: u32) -> Result<(), String> {
        let rate_out = self.audio_rate();
        let audio = http::base64(&resample_pcm16(pcm, rate, rate_out));
        self.link.send_as(Kind::Audio, &json!({"type": "input_audio_buffer.append", "audio": audio}))
    }

    fn send_frame(&self, frame: &Frame, note: &str) -> Result<bool, String> {
        if self.vendor == RealtimeVendor::Qwen {
            let image = json!({"type": "input_image_buffer.append", "image": http::base64(&frame.jpeg)});
            self.link.send_as(Kind::Frame(None), &image)?;
            self.frames.fetch_add(1, Ordering::Relaxed);
            return Ok(true);
        }
        // This brain sends whole frames only (no JPEG decoder for crops).
        let crop = false;
        let mut im = lock(&self.images);
        if crop && (im.ids.is_empty() || !im.prefers_crops) {
            return Ok(false);
        }
        im.seq += 1;
        let item_id = format!("img_{:06}", im.seq);
        let mut content = vec![json!({"type": "input_image", "image_url": format!("data:image/jpeg;base64,{}", http::base64(&frame.jpeg))})];
        if !note.is_empty() {
            content.insert(0, json!({"type": "input_text", "text": note}));
        }
        let item = json!({"id": item_id, "type": "message", "role": "user", "content": content});
        self.link
            .send_as(Kind::Frame(Some(item_id.clone())), &json!({"type": "conversation.item.create", "item": item}))?;
        // Crops are relative to the previous update: keep the chain from its
        // full screen, then replace it with a fresh full screen.
        let rebase = im.crops_since_full > 0 && !crop;
        while !im.ids.is_empty() && (rebase || im.ids.len() >= KEEP_IMAGES) {
            let old = if rebase { im.ids.pop_back() } else { im.ids.pop_front() };
            if let Some(old) = old {
                let gone = json!({"type": "conversation.item.delete", "item_id": old});
                self.link.send_as(Kind::FrameGone(old), &gone)?;
            }
        }
        im.ids.push_back(item_id);
        im.crops_since_full = if crop { im.crops_since_full + 1 } else { 0 };
        im.prefers_crops = (im.crops_since_full as usize) + 1 < KEEP_IMAGES;
        self.frames.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    fn send_text(&self, text: &str) -> Result<(), String> {
        self.text(text, false)
    }

    fn typed(&self, text: &str, _n: u64) -> Result<(), String> {
        self.text(text, true)
    }

    /// Qwen takes no text into the conversation (its `conversation.item.create`
    /// is for tool results only): asked to go on, it would answer older words.
    fn takes_text(&self) -> bool {
        self.vendor == RealtimeVendor::OpenAi
    }

    fn send_tool_result(&self, call_id: &str, _name: &str, result: &Value) -> Result<(), String> {
        self.output(call_id, result, true)
    }

    /// The output alone: the next speech starts a reply (server VAD).
    fn drop_tool_call(&self, call_id: &str, _name: &str, result: &Value) -> Result<(), String> {
        self.output(call_id, result, false)
    }

    fn next_event(&self, timeout: Duration) -> Option<LiveEvent> {
        self.link.next(timeout)
    }

    fn close(&self) {
        self.link.close();
    }

    fn mark_stop(&self, n: u64) {
        self.link.mark_stop(n, || {
            if let Some(id) = lock(&self.turns).stop(n) {
                let _ = self.link.send(&cancel_message(self.vendor, &id));
            }
        });
    }

    fn idle_s(&self) -> f64 {
        self.link.idle_s()
    }

    fn recap(&self, text: &str) {
        *lock(&self.recap) = text.into();
    }

    fn reconnects(&self) -> u64 {
        self.link.rotations.load(Ordering::Relaxed)
    }

    fn frames_sent(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
}

// ---------------------------------------------------------------- choosing one

pub const DEFAULT_LIVE: &str = "gemini-live:gemini-4-live";

/// The company behind a Live vendor name, as `make_backend` reads it: each
/// has its own consent to Live while speech stays on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveCompany {
    Gemini,
    OpenAi,
}

impl LiveCompany {
    /// `gemini-live` and `gemini` are Gemini; `openai-realtime`, `realtime`
    /// and `openai` are OpenAI; anything else has no consent of its own.
    pub fn of(vendor: &str) -> Option<LiveCompany> {
        match vendor.trim().to_ascii_lowercase().as_str() {
            "gemini-live" | "gemini" => Some(LiveCompany::Gemini),
            "openai-realtime" | "realtime" | "openai" => Some(LiveCompany::OpenAi),
            _ => None,
        }
    }

    /// The short name clients match (`live.state` detail).
    pub fn id(self) -> &'static str {
        match self {
            LiveCompany::Gemini => "gemini",
            LiveCompany::OpenAi => "openai",
        }
    }

    /// What the user sees it called (Settings > Voice).
    pub fn label(self) -> &'static str {
        match self {
            LiveCompany::Gemini => "Gemini Live",
            LiveCompany::OpenAi => "OpenAI Realtime",
        }
    }

    /// The variable that carries the consent.
    pub fn consent_env(self) -> &'static str {
        match self {
            LiveCompany::Gemini => "SKYNET_ALLOW_GEMINI_LIVE",
            LiveCompany::OpenAi => "SKYNET_ALLOW_OPENAI_LIVE",
        }
    }

    /// This company's own consent; the other's never counts.
    pub fn allowed(self, cfg: &Config) -> bool {
        match self {
            LiveCompany::Gemini => cfg.allow_gemini_live,
            LiveCompany::OpenAi => cfg.allow_openai_live,
        }
    }

    /// Why Live does not start while speech stays on this computer.
    pub fn needs_consent(self) -> String {
        let l = self.label();
        format!("Local speech blocks {l} until you allow it: Settings > Voice > Allow {l} with local push-to-talk.")
    }

    /// Why Live does not start when the app says the user has not agreed
    /// to this company (SKYNET_LIVE_AGREED).
    pub fn needs_agreement(self) -> String {
        let l = self.label();
        format!("{l} needs your agreement first: start Live in SkyNet and answer its question about {l}.")
    }
}

/// Why a Live vendor that cannot be agreed to in the app does not start
/// when the app lists the agreed companies (SKYNET_LIVE_AGREED).
pub fn no_agreement_for(vendor: &str) -> String {
    format!("This Live provider ({vendor}) cannot be agreed to in SkyNet: only Gemini Live and OpenAI Realtime can.")
}

/// Why a Live vendor with no consent of its own does not start while
/// speech stays on this computer.
pub fn no_consent_for(vendor: &str) -> String {
    format!(
        "Local speech blocks this Live provider ({vendor}): only Gemini Live and OpenAI Realtime can be allowed \
         with local push-to-talk, in Settings > Voice."
    )
}

/// `make_backend`: the vendor names Live mode knows.
pub fn make_backend(spec: &str, cfg: &Config, silence_ms: u32) -> Result<Arc<dyn LiveBackend>, String> {
    make_backend_speaking(spec, cfg, silence_ms, false)
}

/// `make_backend` with Speak replies: a backend that can answer in text or
/// voice is asked for voice when `speak` (Gemini Live always answers in
/// voice; the agent plays it only when `speak`).
pub fn make_backend_speaking(spec: &str, cfg: &Config, silence_ms: u32, speak: bool) -> Result<Arc<dyn LiveBackend>, String> {
    let spec = if spec.trim().is_empty() { DEFAULT_LIVE } else { spec };
    let (vendor, model) = crate::config::split_spec(spec);
    let base = |v: &str, default: &str| -> Result<String, String> {
        let url = cfg.base_url(v)?;
        Ok(if url.is_empty() { default.to_string() } else { url })
    };
    Ok(match vendor.as_str() {
        "gemini-live" | "gemini" => {
            Arc::new(GeminiBackend::new(&model, cfg.api_key("gemini"), &base("gemini", GEMINI_BASE_URL)?, silence_ms)?)
        }
        "openai-realtime" | "realtime" | "openai" => Arc::new(
            RealtimeBackend::new(
                RealtimeVendor::OpenAi,
                &model,
                cfg.api_key("openai"),
                &base("openai", "https://api.openai.com/v1")?,
                silence_ms,
            )?
            .speaking(speak),
        ),
        "qwen" | "qwen-omni" | "dashscope" => Arc::new(RealtimeBackend::new(
            RealtimeVendor::Qwen,
            &model,
            cfg.api_key("dashscope"),
            &base("dashscope", QWEN_BASE_URL)?,
            silence_ms,
        )?),
        "fake" => Arc::new(FakeBackend::new(&model, None, silence_ms)),
        _ => {
            return Err(format!(
                "unknown live provider {}; known: dashscope, fake, gemini, gemini-live, openai, openai-realtime, \
                 qwen, qwen-omni, realtime",
                skynet_pycompat::text::repr(&vendor)
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_and_voice() {
        let pcm: Vec<u8> = (0..480i16).flat_map(|i| (i * 10).to_le_bytes()).collect();
        assert_eq!(resample_pcm16(&pcm, 24_000, 16_000).len(), 320 * 2);
        assert_eq!(resample_pcm16(&pcm, 24_000, 24_000), pcm);
        assert!(!voiced(&[0; 960], 0.01));
        let loud: Vec<u8> = (0..480).flat_map(|i| (if i % 2 == 0 { 9000i16 } else { -9000 }).to_le_bytes()).collect();
        assert!(voiced(&loud, 0.01));
    }

    /// A Gemini connection whose state is resumed from `handle`, after `calls`.
    fn resumed(calls: &[(&str, bool)]) -> GeminiProto {
        let open = GeminiOpen {
            url: String::new(),
            key: String::new(),
            model: String::new(),
            cfg: GeminiConfig::default(),
            system: String::new(),
            tools: vec![],
            recap: Arc::default(),
        };
        let mut p = GeminiProto {
            open,
            res: Resumption::default(),
            last_error: LastError::default(),
            calls: VecDeque::new(),
            lost: HashSet::new(),
            sent: vec![],
            from: None,
            batch: 0,
        };
        for before in [true, false] {
            for (id, _) in calls.iter().filter(|c| c.1 == before) {
                std::thread::sleep(Duration::from_millis(2));
                p.parse(&json!({"toolCall": {"functionCalls": [{"id": id, "name": "say"}]}}).to_string(), &mut vec![]);
            }
            std::thread::sleep(Duration::from_millis(2));
            if before {
                p.parse(r#"{"sessionResumptionUpdate": {"newHandle": "h1", "resumable": true}}"#, &mut vec![]);
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        p.from = p.res.valid().and(p.res.at);
        p
    }

    fn texts(out: &Mutex<Outbox>) -> Vec<String> {
        lock(out).items.iter().map(|i| i.2.clone()).collect()
    }

    /// An answer that could not be sent is the next one again. It goes out on
    /// the new connection when the model made that call there.
    #[test]
    fn a_lost_answer_goes_out_again_only_to_a_model_that_waits_for_it() {
        let now = Instant::now();
        let out = Mutex::new(Outbox { open: true, ..Outbox::default() });
        let push = |kind, text: &str| lock(&out).push(now, kind, text.into());
        push(Kind::Answer("c1".into()), "a1");
        push(Kind::Audio, "old sound");
        push(Kind::Answer("c2".into()), "a2");
        push(Kind::Text(true), "typed");
        let item = lock(&out).pop(now).unwrap();
        lock(&out).put_back(item, 0);
        assert_eq!(texts(&out)[0], "a1");
        let mut p = resumed(&[("c0", true), ("c1", true), ("c2", false)]);
        p.answered("c0", "a0"); // went out, and nobody knows whether it arrived
        assert!(p.expects("c2"), "on the connection it was made on");
        let m = p.moved(true, &out);
        assert!(m.dropped && m.typed == 1 && m.state_age.is_some());
        assert_eq!(texts(&out), ["a0", "a1", "a2", "typed"], "no old sound");
        assert_eq!(["c0", "c1", "c2"].map(|c| p.expects(c)), [true, true, false]);
        // Also when the next state it goes on from is newer than that call.
        std::thread::sleep(Duration::from_millis(2));
        p.from = Some(Instant::now());
        p.moved(true, &out);
        assert!(!p.expects("c2") && p.expects("c1"));
        // The model makes that call again: now it waits for the answer.
        p.parse(&json!({"toolCall": {"functionCalls": [{"id": "c2", "name": "say"}]}}).to_string(), &mut vec![]);
        assert!(p.expects("c2"));
        // A stop: no words and no sound from before it.
        lock(&out).push(now, Kind::Audio, "sound".into());
        lock(&out).stop();
        assert_eq!(texts(&out), ["a0", "a1", "a2"]);
        lock(&out).put_back((now, Kind::Text(true), "being sent when the stop came".into()), 0);
        assert_eq!(texts(&out), ["a0", "a1", "a2"]);
        // A new session knows of no call.
        p.from = None;
        p.moved(true, &out);
        assert!(!p.expects("c0") && !p.expects("c1"));
        // Live is off: nothing is kept.
        *lock(&out) = Outbox::default();
        lock(&out).put_back((now, Kind::Must, "x".into()), 0);
        assert!(texts(&out).is_empty());
    }

    #[test]
    fn a_new_realtime_session_gets_no_old_message_and_keeps_the_stop() {
        let out = Arc::new(Mutex::new(Outbox { open: true, ..Outbox::default() }));
        let b = RealtimeBackend::new(RealtimeVendor::OpenAi, "x", Some("k".into()), "", 300).unwrap();
        let open = RealtimeOpen { vendor: b.vendor, url: String::new(), key: String::new(), update: json!({}), recap: Arc::default() };
        let mut p = RealtimeProto {
            open,
            last_error: LastError::default(),
            turns: b.turns.clone(),
            images: b.images.clone(),
            calls: HashSet::new(),
            out: out.clone(),
        };
        let call = json!({"type": "response.output_item.done", "item": {"type": "function_call", "status": "completed", "call_id": "c1", "name": "say"}});
        p.parse(&call.to_string(), &mut vec![]);
        assert!(p.expects("c1"));
        let batch = lock(&b.turns).batch;
        lock(&b.turns).stop(3);
        lock(&b.turns).text(Instant::now());
        for (kind, text) in [
            (Kind::Must, "response.cancel"),
            (Kind::Answer("c1".into()), "answer"),
            (Kind::Audio, "sound"),
            (Kind::Frame(Some("i1".into())), "screen"),
            (Kind::Text(true), "typed"),
        ] {
            lock(&out).push(Instant::now(), kind, text.into());
        }
        assert_eq!(p.moved(true, &out), Moved { dropped: true, state_age: None, typed: 1 });
        assert_eq!(texts(&out), ["typed"]);
        assert!(!p.expects("c1"));
        let mut t = lock(&b.turns);
        assert!(t.silent && t.stops == 3 && t.batch == batch, "still stopped");
        assert_eq!(t.due(Instant::now()).as_deref(), Some("3-1"), "the reply to the typed words");
        drop(t);
        lock(&out).stop();
        p.moved(true, &out);
        assert!(lock(&b.turns).due(Instant::now()).is_none(), "nothing is asked for");
    }

    #[test]
    fn only_a_loss_is_tried_again() {
        for (code, why) in [(1000, ""), (1001, ""), (1005, ""), (1006, "closed"), (1011, "internal error"), (4000, "x (session_expired)")] {
            assert!(!refuses(code, why), "{code} {why}");
        }
        for (code, why) in [(1008, ""), (1007, ""), (3000, "x"), (1011, "You exceeded your current quota"), (1000, "invalid_api_key")] {
            assert!(refuses(code, why), "{code} {why}");
        }
        assert!(hopeless("WebSocket handshake failed: HTTP error: 401 Unauthorized"));
        assert!(!hopeless("WebSocket handshake failed: HTTP error: 429 Too Many Requests"));
        assert!(!hopeless("WebSocket handshake failed: HTTP error: 503 Service Unavailable"));
        assert!(!hopeless("cannot resolve api.openai.com") && !hopeless("no server answered at x:443"));
    }

    /// A lost connection is tried for a while and then given up, with the
    /// reason; Live turned off ends the tries at once.
    #[test]
    fn the_tries_end() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/x", l.local_addr().unwrap());
        drop(l);
        let mut p = resumed(&[]);
        p.open.url = url;
        let told = std::cell::Cell::new(0);
        let tell = || told.set(told.get() + 1);
        let stop = Arc::new(AtomicBool::new(false));
        let t0 = Instant::now();
        let end = Retry::default().next(&mut p, true, &stop, tell).unwrap().err().unwrap();
        assert!(end.starts_with("could not reconnect: no server answered"), "{end}");
        assert!(t0.elapsed() >= RETRY_FOR && told.get() == 1, "{:?} {}", t0.elapsed(), told.get());
        let s2 = stop.clone();
        let off = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            s2.store(true, Ordering::SeqCst);
        });
        let mut r = Retry { since: Some(Instant::now()), dropped: true, tries: 5, last: Some(Instant::now()), losses: vec![] };
        let t0 = Instant::now();
        assert!(r.next(&mut p, true, &stop, tell).unwrap().is_err());
        assert!(t0.elapsed() < Duration::from_millis(1500), "{:?}", t0.elapsed());
        off.join().unwrap();
        // One that is lost again and again, however long each lasted.
        let losses = vec![Instant::now(); MAX_LOSSES];
        let end = Retry { losses, ..Retry::default() }.next(&mut p, true, &Arc::default(), tell).unwrap().err().unwrap();
        assert!(end.contains("it kept closing"), "{end}");
    }

    #[test]
    fn late_sound_and_pictures_are_dropped_and_nothing_else() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut o = Outbox::default();
        o.push(at(0), Kind::Must, "tool".into());
        o.push(at(0), Kind::Audio, "a0".into());
        o.push(at(0), Kind::Frame(Some("i1".into())), "f1".into());
        o.push(at(5), Kind::Audio, "a5".into());
        // A newer screenshot replaces one that has not gone out, and the
        // delete of that one is not sent either.
        o.push(at(6), Kind::Frame(Some("i2".into())), "f2".into());
        o.push(at(6), Kind::FrameGone("i1".into()), "del i1".into());
        o.push(at(6), Kind::FrameGone("i0".into()), "del i0".into());
        let mut got = vec![];
        while let Some((_, _, t)) = o.pop(at(11)) {
            got.push(t);
        }
        assert_eq!(got, ["tool", "a5", "f2", "del i0"]);
        // An hour of audio nobody takes stays small.
        for s in 0..3600 {
            o.push(at(20 + s), Kind::Audio, "x".into());
        }
        assert!(o.items.len() <= 11, "{}", o.items.len());
    }

    #[test]
    fn a_provider_error_is_its_code_and_words_without_the_key() {
        let e = json!({"type": "invalid_request_error", "code": "invalid_api_key", "message": "Incorrect API key: sk-live-secret-1"});
        assert_eq!(provider_error(&e, "sk-live-secret-1"), "Incorrect API key: [redacted] (invalid_api_key)");
        assert_eq!(provider_error(&json!({"status": "PERMISSION_DENIED"}), "k"), "PERMISSION_DENIED");
        assert_eq!(provider_error(&Value::Null, "k"), "unknown error");
    }

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    /// The next response is asked for once: when the running one is done and
    /// every call of it is answered, in whatever order these come.
    #[test]
    fn one_reply_is_asked_for_after_the_response_and_all_its_calls() {
        let t0 = Instant::now();
        let mut t = Turns::default();
        assert_eq!(t.created(&obj(json!({"id": "r1", "metadata": null})), t0), None);
        assert_eq!(t.call("r1", "c1"), (1, Asked::New));
        t.answered("c1", true, t0);
        assert_eq!(t.due(t0), None, "r1 still runs");
        assert_eq!(t.call("r1", "c2"), (1, Asked::New));
        t.done("r1", false, t0);
        assert_eq!(t.due(t0), None, "c2 has no answer");
        t.answered("c2", true, t0);
        let tag = t.due(t0).unwrap();
        assert_eq!(t.due(t0), None, "asked once");
        t.text(t0);
        assert_eq!(t.due(t0), None, "the one asked for has not begun");
        t.created(&obj(json!({"id": "r2", "metadata": {TAG: tag}})), t0);
        assert_eq!(t.call("r2", "c3"), (2, Asked::New));
        t.answered("c3", false, t0);
        t.done("r2", false, t0);
        assert!(t.due(t0).is_some(), "the text");
        // A server that never starts it does not silence Live for good.
        t.text(t0);
        assert_eq!(t.due(at(t0, 9_900)), None);
        assert!(t.due(at(t0, 10_000)).is_some());
    }

    /// The server answers speech itself: that answer has seen the results sent
    /// before the speech ended, and nobody asks for a second one.
    #[test]
    fn the_answer_to_speech_is_not_asked_for_again() {
        let t0 = Instant::now();
        let mut t = Turns::default();
        t.created(&obj(json!({"id": "r1", "metadata": null})), t0);
        t.call("r1", "c1");
        t.call("r1", "c2");
        t.speech(true, t0);
        t.done("r1", false, t0);
        t.answered("c1", true, at(t0, 10));
        t.answered("c2", true, at(t0, 10));
        assert_eq!(t.due(at(t0, 20)), None, "the user speaks");
        t.speech(false, at(t0, 500));
        assert_eq!(t.due(at(t0, 510)), None, "the server is about to answer");
        t.created(&obj(json!({"id": "r2", "metadata": null})), at(t0, 520));
        t.done("r2", false, t0);
        assert_eq!(t.due(at(t0, 530)), None);
        // It does not answer after all: the result is not forgotten.
        t.call("r2", "c3");
        t.speech(true, at(t0, 600));
        t.answered("c3", true, at(t0, 610));
        t.speech(false, at(t0, 700));
        assert_eq!(t.due(at(t0, 3_600)), None);
        assert!(t.due(at(t0, 3_700)).is_some());
    }

    #[test]
    fn a_refused_request_is_made_again_after_the_running_response() {
        let t0 = Instant::now();
        let mut t = Turns::default();
        t.text(t0);
        assert!(t.due(t0).is_some());
        let busy = obj(json!({"code": "conversation_already_has_active_response", "message": "Conversation already has an active response"}));
        assert!(t.error(&busy, t0));
        assert_eq!(t.due(t0), None);
        t.done("whatever ran", false, t0);
        assert!(t.due(t0).is_some());
        assert!(t.error(&obj(json!({"code": "response_cancel_not_active"})), t0));
        // Not after a stop: what it was for is off.
        assert_eq!(t.stop(1), None);
        assert!(t.error(&busy, t0));
        t.done("", false, t0);
        assert_eq!(t.due(t0), None);
    }

    /// Refused, never begun, or begun and failed: asked for again, not at once
    /// and not for good, also when nothing new is wanted meanwhile.
    #[test]
    fn a_request_that_fails_is_made_again_a_few_times() {
        let t0 = Instant::now();
        let fail = |t: &mut Turns, how: &str, ms: u64| {
            let tag = t.ask.as_ref().unwrap().tag.clone();
            match how {
                "refused" => assert!(!t.error(&obj(json!({"code": "server_error", "event_id": tag})), at(t0, ms))),
                "failed" => {
                    t.created(&obj(json!({"id": "r", "metadata": {TAG: tag}})), at(t0, ms));
                    t.done("r", true, at(t0, ms));
                }
                _ => return ms + 10_000,
            }
            ms
        };
        for how in ["refused", "silent", "failed"] {
            let (mut t, mut ms, mut asked) = (Turns::default(), 0, 0);
            t.created(&obj(json!({"id": "r1", "metadata": null})), t0);
            t.call("r1", "c1");
            t.answered("c1", true, t0);
            t.done("r1", false, t0);
            while t.due(at(t0, ms)).is_some() {
                asked += 1;
                ms = fail(&mut t, how, ms);
                if how != "silent" && asked <= MAX_RETRIES {
                    assert_eq!(t.due(at(t0, ms)), None, "{how}: at once");
                }
                ms += 60_000;
            }
            assert_eq!(asked, 1 + MAX_RETRIES, "{how}");
            t.text(at(t0, ms));
            assert!(t.due(at(t0, ms)).is_some(), "{how}: it goes on with what is new");
            // One that works ends the count, and nothing is asked for twice.
            ms = fail(&mut t, how, ms) + 60_000;
            let tag = t.due(at(t0, ms)).unwrap();
            t.created(&obj(json!({"id": "r2", "metadata": {TAG: tag}})), at(t0, ms));
            t.done("r2", false, at(t0, ms));
            assert_eq!((t.due(at(t0, ms + 60_000)), t.tries), (None, 0), "{how}");
            // What a stop came after is off.
            t.text(at(t0, ms));
            assert!(t.due(at(t0, ms)).is_some());
            t.stop(1);
            ms = fail(&mut t, how, ms) + 60_000;
            assert_eq!(t.due(at(t0, ms)), None, "{how}");
        }
    }

    #[test]
    fn the_answer_to_speech_also_answers_a_request_that_was_refused() {
        let t0 = Instant::now();
        let mut t = Turns::default();
        t.text(t0);
        t.speech(false, at(t0, 1_000));
        assert!(t.due(at(t0, 4_000)).is_some());
        t.speech(true, at(t0, 4_100));
        t.speech(false, at(t0, 5_000));
        t.created(&obj(json!({"id": "r1", "metadata": null})), at(t0, 5_100));
        let busy = obj(json!({"code": "conversation_already_has_active_response"}));
        assert!(t.error(&busy, at(t0, 5_200)));
        t.done("r1", false, at(t0, 5_300));
        assert_eq!(t.due(at(t0, 60_000)), None);
    }

    #[test]
    fn only_qwen_may_leave_the_metadata_out() {
        let t0 = Instant::now();
        for tagless in [false, true] {
            let mut t = Turns { tagless, ..Turns::default() };
            t.stop(1);
            t.text(t0);
            assert!(t.due(t0).is_some());
            let old = t.created(&obj(json!({"id": "r1"})), t0);
            assert_eq!(old.is_some(), !tagless);
        }
    }

    /// A user stop: the running response is cancelled, one that was on its way
    /// too, their calls are old for good, and nothing asks to go on.
    #[test]
    fn a_stop_ages_every_response_asked_for_before_it() {
        let t0 = Instant::now();
        let mut t = Turns::default();
        t.created(&obj(json!({"id": "r1", "metadata": null})), t0);
        t.call("r1", "c1");
        t.call("r1", "c2");
        t.answered("c1", true, t0);
        assert_eq!(t.stop(1).as_deref(), Some("r1"));
        t.answered("c2", true, t0);
        t.done("r1", false, t0);
        assert_eq!(t.due(at(t0, 60_000)), None, "a held request outlives the stop");
        // The answer to words from before the stop.
        assert_eq!(t.created(&obj(json!({"id": "r2", "metadata": null})), t0).as_deref(), Some("r2"));
        assert_eq!(t.call("r2", "c3").1, Asked::Old);
        t.done("r2", false, t0);
        t.speech(true, t0);
        assert_eq!(t.call("r1", "c4").1, Asked::Old, "also once the user speaks");
        assert_eq!(t.created(&obj(json!({"id": "r3", "metadata": null})), t0), None);
        assert_eq!(t.call("r3", "c5").1, Asked::New);
        t.answered("c5", true, t0);
        t.done("r3", false, t0);
        // Asked for, and a stop comes before it begins.
        let tag = t.due(t0).unwrap();
        assert_eq!(t.stop(2), None);
        assert_eq!(t.created(&obj(json!({"id": "r4", "metadata": {TAG: tag}})), t0).as_deref(), Some("r4"));
        assert_eq!(t.call("r4", "c6").1, Asked::Old);
        t.done("r4", false, t0);
        // Typed words: only the reply asked for them is new, and what follows it.
        t.text(t0);
        let tag = t.due(t0).unwrap();
        assert!(t.created(&obj(json!({"id": "r5", "metadata": null})), t0).is_some(), "an older one of the server");
        assert_eq!(t.call("r5", "c7").1, Asked::Old);
        assert_eq!(t.created(&obj(json!({"id": "r6", "metadata": {TAG: tag}})), t0), None);
        assert_eq!(t.call("r6", "c8").1, Asked::New);
    }

    #[test]
    fn base64_round_trip() {
        for data in [&b""[..], b"a", b"ab", b"abc", b"\x00\xff\x10 binary"] {
            assert_eq!(b64decode(&http::base64(data)).unwrap(), data);
        }
        assert_eq!(b64decode("a b"), None);
    }

    #[test]
    fn usage_costs() {
        let u = Usage { in_audio: 1_000_000, ..Usage::default() };
        assert_eq!(u.cost("gemini-4-live"), 3.0);
        assert_eq!(u.cost("unknown"), 0.0);
        let m = json!({"promptTokensDetails": [{"modality": "AUDIO", "tokenCount": 5}, {"modality": "IMAGE", "tokenCount": 7},
                       {"modality": "TEXT", "tokenCount": 1}], "responseTokenCount": 3, "thoughtsTokenCount": 2});
        let g = gemini_usage(m.as_object().unwrap());
        assert_eq!((g.in_audio, g.in_image, g.in_text, g.out_text), (5, 7, 1, 5));
        let r = realtime_usage(json!({"input_tokens": 9, "output_token_details": {"audio_tokens": 4}}).as_object().unwrap());
        assert_eq!((r.in_text, r.out_audio), (9, 4));
    }

    #[test]
    fn urls() {
        let b = RealtimeBackend::new(RealtimeVendor::OpenAi, "gpt realtime", Some("k".into()), "https://api.openai.com/v1/", 300)
            .unwrap();
        assert_eq!(b.url(), "wss://api.openai.com/v1/realtime?model=gpt+realtime");
        assert_eq!(b.name(), "openai-realtime:gpt realtime");
        assert!(RealtimeBackend::new(RealtimeVendor::Qwen, "", None, QWEN_BASE_URL, 300).is_err());
        assert!(GeminiBackend::new("", None, "", 300).is_err_and(|e| e.contains("GEMINI_API_KEY")));
    }
}
