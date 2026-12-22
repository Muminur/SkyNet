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

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use fancy_regex::Regex as FancyRegex;
use skynet_lines::commands::{POINTER, Parsed, VERB_ALIASES, parse_line};
use regex::Regex;
use serde_json::{Value, json};

use crate::decider::{Decider, Kind, Question};
use crate::live_backends::{LiveBackend, LiveEvent, Usage, voiced};
use crate::live_resolve::{Found, Resolver};
use crate::provider::Image;
use crate::session::Session;

pub const RAW_TOLERANCE_PX: i64 = 16;
/// `live.state` when the provider closed Live, before the provider's reason.
const CLOSED: &str = "live session closed";
/// How long `close` waits for Live's threads.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// Outcome words that mean a line did not run.
const ACT_FAIL: &[&str] = &["denied", "error", "skipped", "busy", "refused"];
use crate::session::BUSY;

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
    R.get_or_init(|| Regex::new(r"^\s*(?:[-*•>]+\s*|\d+[.)]\s+|`+)?([A-Za-z_]+)\b").unwrap())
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

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Default)]
pub struct Metrics {
    pub started_t: f64,
    pub frames_sent: u64,
    pub frames_skipped: u64,
    pub audio_s: f64,
    pub tool_calls: Vec<Value>,
    pub usage: Usage,
    pub decisions: u64,
    pub interrupts: u64,
    pub errors: Vec<String>,
    pub speech_events: Vec<(f64, bool)>,
}

struct ToolRun {
    call_id: String,
    cancel: Arc<AtomicBool>,
    thread: ThreadId,
    handle: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Inner {
    last_voice_t: f64,
    last_tool_t: f64,
    last_act_t: Option<f64>,
    /// When somebody last talked or the model last did something.
    last_used_t: f64,
    /// The provider's last error: why Live ended, when it did.
    last_error: Option<String>,
    refs: Vec<(String, Found)>,
    runs: HashMap<u64, ToolRun>,
    next_run: u64,
    /// Calls the model cancelled (`toolCallCancellation`): they get no reply.
    cancelled_calls: BTreeSet<String>,
    /// Answers to finished calls by id (the newest 64): a call delivered
    /// again after a reconnect gets its answer again and never runs twice.
    answered: VecDeque<(String, Value)>,
    repeated_calls: u64,
    agent_text: String,
    user_text: String,
    trace: Vec<Value>,
    metrics: Metrics,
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
    act_lock: Mutex<()>,
    closed: AtomicBool,
    /// The session has told the client that Live is on (`told_on`): only
    /// then may anything else of it be told, its end too.
    on: AtomicBool,
    /// Set by close: the pumps end.
    stop: Arc<AtomicBool>,
    audio_tx: Mutex<Option<SyncSender<Vec<u8>>>>,
    loops: Mutex<Vec<JoinHandle<()>>>,
    /// The session's label when `told_on` was called.
    #[cfg(test)]
    pub(crate) label_at_on: Mutex<String>,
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
            act_lock: Mutex::new(()),
            closed: AtomicBool::new(false),
            on: AtomicBool::new(false),
            stop: Arc::new(AtomicBool::new(false)),
            audio_tx: Mutex::new(None),
            loops: Mutex::new(vec![]),
            #[cfg(test)]
            label_at_on: Mutex::default(),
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
        let (tx, rx) = sync_channel::<Vec<u8>>(500);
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
        let mut threads = self.cancel_tools();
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

    /// Cancel the running tool calls and return their threads, so the caller
    /// can wait until they let go of the session. The calling thread is left
    /// alone: `task stop` is itself a tool and must finish its stop.
    pub fn cancel_tools(&self) -> Vec<JoinHandle<()>> {
        let me = std::thread::current().id();
        let mut inner = self.inner();
        let mut out = vec![];
        for run in inner.runs.values_mut() {
            if run.thread != me {
                run.cancel.store(true, Ordering::SeqCst);
                if let Some(h) = run.handle.take() {
                    out.push(h);
                }
            }
        }
        drop(inner);
        self.s.notify();
        out
    }

    /// Client mic PCM16 24 kHz. Never blocks the receive loop.
    pub fn feed_audio(&self, pcm: &[u8]) {
        if let Some(tx) = lock(&self.audio_tx).as_ref() {
            let _ = tx.try_send(pcm.to_vec());
        }
    }

    // ------------------------------------------------------------ pumps

    fn audio_loop(self: Arc<Self>, rx: Receiver<Vec<u8>>) {
        while !self.stop.load(Ordering::SeqCst) {
            let Ok(pcm) = rx.recv_timeout(Duration::from_millis(100)) else { continue };
            {
                let now = self.s.now();
                let mut inner = self.inner();
                inner.metrics.audio_s += pcm.len() as f64 / 2.0 / 24_000.0;
                if voiced(&pcm, 0.01) {
                    inner.last_voice_t = now;
                }
            }
            if let Err(e) = self.backend.send_audio(&pcm, 24_000) {
                self.inner().metrics.errors.push(cut(&format!("audio: {e}"), 200));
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
        let (mut last_seq, mut last_sent, mut prev): (u64, Option<Instant>, Option<Arc<Vec<u8>>>) = (0, None, None);
        while !stop.load(Ordering::SeqCst) {
            let next = self.s.wait_until(Some(&stop), Duration::from_secs(5), |st| {
                st.ring.newest().filter(|f| f.seq > last_seq).map(|_| ())
            });
            match next {
                Err(_) => return,
                Ok(None) => {
                    // Keep the provider's idle timer away with the same frame.
                    let f = self.s.lock().ring.newest().cloned();
                    if let Some(f) = f
                        && prev.is_some()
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
                let since = last_sent.map_or(f64::INFINITY, |t| t.elapsed().as_secs_f64());
                let wait = self.frame_gap() - since;
                if wait <= 0.0 || stop.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_secs_f64(wait.min(0.1)));
            }
            let Some(f) = self.s.lock().ring.newest().cloned() else { continue };
            last_seq = f.seq;
            if prev.as_ref().is_some_and(|p| **p == *f.jpeg) {
                self.inner().metrics.frames_skipped += 1;
                continue;
            }
            match self.backend.send_frame(&f, "") {
                Ok(true) => {
                    self.inner().metrics.frames_sent += 1;
                    last_sent = Some(Instant::now());
                    prev = Some(f.jpeg.clone());
                }
                Ok(false) => {}
                Err(e) => self.inner().metrics.errors.push(cut(&format!("frame: {e}"), 200)),
            }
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
            let Some(ev) = self.backend.next_event(Duration::from_millis(100)) else {
                if let Some(why) = self.idle_too_long() {
                    return self.s.live_ended(&self, &why);
                }
                continue;
            };
            let closed = ev == LiveEvent::Closed;
            self.on_event(ev);
            if closed {
                let why = self.inner().last_error.clone();
                return self.s.live_ended(&self, &why.map_or(CLOSED.into(), |e| cut(&format!("{CLOSED}: {e}"), 300)));
            }
        }
    }

    /// Nobody has talked to Live for `Config::live_idle_s`, and nothing runs:
    /// why it turns off (a forgotten Live streams a room and a screen).
    fn idle_too_long(&self) -> Option<String> {
        let limit = self.s.cfg.live_idle_s;
        if limit <= 0.0 || self.s.now() - self.inner().last_used_t < limit {
            return None;
        }
        if self.s.lock().job_running() || !self.inner().runs.is_empty() {
            self.used(); // the wait starts over when the task ends
            return None;
        }
        let time = if limit < 90.0 { format!("{limit:.0} seconds") } else { format!("{:.0} minutes", limit / 60.0) };
        Some(format!("nobody talked to it for {time}, so it turned itself off. Your microphone and screen are no longer shared."))
    }

    fn used(&self) {
        let now = self.s.now();
        self.inner().last_used_t = now;
    }

    fn trace(&self, v: Value) {
        self.inner().trace.push(v);
    }

    fn on_event(self: &Arc<Self>, ev: LiveEvent) {
        let s = &self.s;
        let t = (s.now() * 1000.0).round() / 1000.0;
        if !matches!(ev, LiveEvent::Usage(_) | LiveEvent::Error(_) | LiveEvent::Closed | LiveEvent::ToolCancel(_)) {
            self.used();
        }
        match ev {
            LiveEvent::ToolCall { call_id, name, args } => {
                let mut inner = self.inner();
                // Under the lock `cancel_tools` takes: what `close` does not find
                // running there is not started after it.
                if self.stop.load(Ordering::SeqCst) {
                    return;
                }
                if !call_id.is_empty() {
                    let running = inner.runs.values().any(|r| r.call_id == call_id);
                    let answered = inner.answered.iter().find(|(c, _)| *c == call_id).map(|(_, r)| r.clone());
                    if running || answered.is_some() {
                        // The same call again (a reconnect that resends it):
                        // never a second click. A running call answers when it ends.
                        inner.repeated_calls += 1;
                        inner.trace.push(json!({"t": t, "repeated_call": name}));
                        drop(inner);
                        if let Some(result) = answered {
                            self.reply(&call_id, &name, result);
                        }
                        return;
                    }
                }
                inner.next_run += 1;
                let id = inner.next_run;
                let cancel = Arc::new(AtomicBool::new(false));
                let me = self.clone();
                let (c2, cid, nm) = (cancel.clone(), call_id.clone(), name.clone());
                // Registered before it starts, so a stop always sees it.
                let spawned = std::thread::Builder::new()
                    .name("skynet-live-tool".into())
                    .spawn(move || {
                        let _scope = crate::cancel::scope(c2.clone());
                        me.tool(id, &cid, &nm, args, c2)
                    });
                if let Ok(h) = spawned {
                    let thread = h.thread().id();
                    inner.runs.insert(id, ToolRun { call_id, cancel, thread, handle: Some(h) });
                }
            }
            LiveEvent::ToolCancel(ids) => {
                let mut inner = self.inner();
                for cid in ids {
                    let hit = inner.runs.values().find(|r| r.call_id == cid).map(|r| r.cancel.clone());
                    if let Some(c) = hit {
                        inner.cancelled_calls.insert(cid);
                        c.store(true, Ordering::SeqCst);
                    }
                }
                drop(inner);
                s.notify();
            }
            LiveEvent::TranscriptIn { text, last } => {
                let user = {
                    let mut inner = self.inner();
                    inner.user_text = if last { text } else { format!("{}{text}", inner.user_text) };
                    let user = inner.user_text.clone();
                    inner.trace.push(json!({"t": t, "user": tail(&user, 200)}));
                    user
                };
                s.emit("live.transcript", json!({"role": "user", "text": tail(&user, 400), "final": last}));
            }
            LiveEvent::TranscriptOut(text) => {
                let agent = {
                    let mut inner = self.inner();
                    inner.agent_text.push_str(&text);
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
                {
                    let mut inner = self.inner();
                    inner.metrics.speech_events.push((s.now(), active));
                    inner.trace.push(json!({"t": t, "vad": if active { "start" } else { "end" }}));
                    if active {
                        inner.user_text.clear();
                    }
                }
                s.emit("live.activity", json!({"who": "user", "active": active}));
            }
            LiveEvent::Interrupted => {
                {
                    let mut inner = self.inner();
                    inner.agent_text.clear(); // the partial reply is gone
                    inner.metrics.interrupts += 1;
                }
                s.emit("live.activity", json!({"who": "agent", "active": false, "interrupted": true}));
            }
            LiveEvent::TurnComplete => {
                let said = std::mem::take(&mut self.inner().agent_text);
                if !said.trim().is_empty() {
                    self.trace(json!({"t": t, "agent": tail(&said, 200)}));
                    s.emit("live.transcript", json!({"role": "agent", "text": tail(&said, 400), "final": true}));
                }
            }
            LiveEvent::Usage(u) => self.inner().metrics.usage.add(&u),
            LiveEvent::Error(e) => {
                let mut inner = self.inner();
                inner.metrics.errors.push(cut(&e, 200));
                inner.last_error = Some(e);
            }
            LiveEvent::Closed => {}
        }
    }

    // ------------------------------------------------------------ tools

    fn tool(self: Arc<Self>, id: u64, call_id: &str, name: &str, args: Value, cancel: Arc<AtomicBool>) {
        let t0 = self.s.now();
        self.inner().last_tool_t = t0;
        let result = match self.run_tool(name, &args, &cancel) {
            Ok(r) => r,
            Err(e) => json!({"ok": false, "error": cut(&e, 200)}),
        };
        let cancelled = cancel.load(Ordering::SeqCst);
        let silent = cancelled && self.inner().cancelled_calls.remove(call_id);
        let result = if cancelled { json!({"ok": false, "error": "stopped by the user"}) } else { result };
        let done = self.s.now();
        {
            let mut inner = self.inner();
            inner.last_tool_t = done;
            let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(true);
            inner.metrics.tool_calls.push(json!({"t": t0, "done_t": done, "name": name, "args": args, "ok": ok}));
            inner.trace.push(json!({"t": (t0 * 1000.0).round() / 1000.0, "ms": ((done - t0) * 1000.0).round(),
                                    "tool": name, "args": args, "result": result}));
        }
        if silent {
            // Cancelled by the model: no reply, and never run again.
            self.remember(call_id, json!({"ok": false, "error": "cancelled"}));
        } else {
            self.reply(call_id, name, result);
        }
        let mut inner = self.inner();
        inner.runs.remove(&id);
    }

    fn remember(&self, call_id: &str, result: Value) {
        if call_id.is_empty() {
            return;
        }
        let mut inner = self.inner();
        if !inner.answered.iter().any(|(c, _)| c == call_id) {
            inner.answered.push_back((call_id.to_string(), result));
        }
        while inner.answered.len() > 64 {
            inner.answered.pop_front();
        }
    }

    fn reply(&self, call_id: &str, name: &str, result: Value) {
        if !call_id.is_empty() {
            let mut inner = self.inner();
            inner.answered.retain(|(c, _)| c != call_id);
            inner.answered.push_back((call_id.to_string(), result.clone()));
            while inner.answered.len() > 64 {
                inner.answered.pop_front();
            }
        }
        if let Err(e) = self.backend.send_tool_result(call_id, name, &result) {
            self.inner().metrics.errors.push(cut(&format!("tool reply: {e}"), 200));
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
            _ => self.tool_task(&text("op", "status")?, &text("text", "")?),
        }
    }

    fn add_ref(&self, found: Found) -> String {
        let mut inner = self.inner();
        let key = format!("t{}", inner.refs.len() + 1);
        inner.refs.push((key.clone(), found));
        key
    }

    fn tool_find(&self, target: &str, cancel: &AtomicBool) -> Value {
        let Some(f) = self.resolver.find(target, Duration::from_millis(600), Some(cancel)) else {
            return json!({"ok": true, "found": false, "target": target});
        };
        self.s.emit(
            "ink.draw",
            json!({"shape": "circle", "params": {"x": f.x - 14, "y": f.y - 14, "w": 28, "h": 28},
                   "color": "#4285ff", "ttl_ms": 900}),
        );
        let (label, via) = (f.label.clone(), f.via.clone());
        json!({"ok": true, "found": true, "ref": self.add_ref(f), "label": label, "via": via})
    }

    /// Replace @"target" / @tN with coordinates, then check the line: a
    /// pointer action only lands near something `find` returned.
    fn resolve_line(&self, line: &str, cancel: &AtomicBool) -> Result<String, String> {
        let m_verb = verb_re().captures(line);
        let verb = m_verb.as_ref().map_or(String::new(), |m| {
            let v = m[1].to_lowercase();
            VERB_ALIASES.iter().find(|(a, _)| *a == v).map_or(v, |(_, b)| b.to_string())
        });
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
                let desc = m.get(1).or(m.get(2)).map(|g| g.as_str().to_string());
                let f = match &desc {
                    Some(d) => {
                        let f = self
                            .resolver
                            .find(d, Duration::from_millis(1500), Some(cancel))
                            .ok_or_else(|| format!("could not find {} on screen", skynet_pycompat::text::repr(d)))?;
                        self.add_ref(f.clone());
                        f
                    }
                    None => {
                        let key = m.get(3).map_or("", |g| g.as_str());
                        self.inner()
                            .refs
                            .iter()
                            .find(|(k, _)| k == key)
                            .map(|(_, f)| f.clone())
                            .ok_or_else(|| format!("unknown ref {key}"))?
                    }
                };
                parts.push_str(&format!("{} {}", f.x, f.y));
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
            let inner = self.inner();
            for (x, y) in pts {
                let near = inner.refs.iter().any(|(_, f)| {
                    (f.x as f64 - x).abs() <= RAW_TOLERANCE_PX as f64 && (f.y as f64 - y).abs() <= RAW_TOLERANCE_PX as f64
                });
                if !near {
                    return Err(format!(
                        "{}: use @\"description\" or a find ref, not raw coordinates",
                        skynet_pycompat::text::repr(line)
                    ));
                }
            }
        }
        Ok(resolved)
    }

    fn tool_act(&self, lines: Vec<String>, cancel: &Arc<AtomicBool>) -> Result<Value, String> {
        if lines.is_empty() {
            return Ok(json!({"ok": false, "error": "no lines"}));
        }
        let mut done: Vec<String> = vec![];
        let _act = lock(&self.act_lock);
        // One turn for the whole batch: a typed request, an instant command
        // or a delegated task cannot start between two lines and act in the middle.
        let Some(_turn) = self.s.live_turn() else {
            return Ok(json!({"ok": false, "done": done, "error": BUSY}));
        };
        for line in lines.iter().take(12) {
            let resolved = match self.resolve_line(line.trim(), cancel) {
                Ok(r) => r,
                Err(e) => return Ok(json!({"ok": false, "done": done, "error": e})),
            };
            let out = self.s.live_act(&[resolved], cancel, self.scripted())?;
            let status = out.last().cloned().unwrap_or_else(|| "no result".into());
            done.push(status.clone());
            self.inner().last_act_t = Some(self.s.now());
            if act_failed(&status) {
                return Ok(json!({"ok": false, "done": done, "error": status}));
            }
        }
        Ok(json!({"ok": true, "done": done}))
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
                let desc = m.get(1).or(m.get(2)).map(|g| g.as_str().to_string());
                let key = m.get(3).map(|g| g.as_str().to_string());
                let (start, end) = (whole.start(), whole.end());
                let f = match &desc {
                    Some(d) => self.resolver.find(d, Duration::from_millis(1500), Some(cancel)),
                    None => {
                        let k = key.clone().unwrap_or_default();
                        self.inner().refs.iter().find(|(r, _)| *r == k).map(|(_, f)| f.clone())
                    }
                };
                let Some(f) = f else {
                    let what = desc.or(key).unwrap_or_default();
                    return Ok(json!({"ok": false, "error": format!("could not find {} on screen", skynet_pycompat::text::repr(&what))}));
                };
                if desc.is_some() {
                    self.add_ref(f.clone());
                }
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
            self.s.live_act(&ready, cancel, self.scripted())?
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

    fn tool_task(self: &Arc<Self>, op: &str, text: &str) -> Result<Value, String> {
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
                let me = self.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                let c = cancel.clone();
                let mut inner = self.inner();
                inner.next_run += 1;
                let n = inner.next_run;
                let watcher = std::thread::Builder::new()
                    .name("skynet-live-delegate".into())
                    .spawn(move || me.watch_delegate(n, id, c));
                if let Ok(h) = watcher {
                    let thread = h.thread().id();
                    inner.runs.insert(n, ToolRun { call_id: String::new(), cancel, thread, handle: Some(h) });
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
                s.stop(true);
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
            let _ = self.backend.send_text(&msg);
        }
        self.inner().runs.remove(&run);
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
            "tool_calls": m.tool_calls.len(),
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
        Found { x, y, label: "AXButton 'OK'".into(), via: "ax".into(), ms: 1.0, score: 1.0, role: "AXButton".into() }
    }

    #[test]
    fn raw_coordinates_only_near_something_find_returned() {
        let (a, _rx) = agent();
        let no = AtomicBool::new(false);
        let err = a.resolve_line("click 100 100", &no).unwrap_err();
        assert_eq!(err, "'click 100 100': use @\"description\" or a find ref, not raw coordinates");
        assert_eq!(a.resolve_line("click @t1", &no).unwrap_err(), "unknown ref t1");
        a.add_ref(found(100, 100));
        assert_eq!(a.resolve_line("click @t1", &no).unwrap(), "click 100 100");
        assert_eq!(a.resolve_line("click 116 84", &no).unwrap(), "click 116 84", "within 16 px");
        assert!(a.resolve_line("click 117 100", &no).is_err());
        assert!(a.resolve_line("drag 100 100 300 300", &no).is_err(), "both ends of a drag count");
        assert_eq!(a.resolve_line("type \"x 5 5\"", &no).unwrap(), "type \"x 5 5\"", "not a pointer line");
        assert_eq!(a.resolve_line("- click @t1", &no).unwrap(), "- click 100 100", "list markers are fine");
        // Not found with no AX and no grounder: says so.
        assert_eq!(a.resolve_line("click @\"nowhere\"", &no).unwrap_err(), "could not find 'nowhere' on screen");
        assert!(a.resolve_line("hello there", &no).unwrap_err().starts_with("not a command"));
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
            Some(LiveEvent::ToolCall { call_id: "c1".into(), name: "say".into(), args: json!({"text": "too late"}) })
        }
        fn close(&self) {}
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
}
