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
use skynet_client_core::privacy::{CaptureScope, TargetBinding};
use skynet_client_core::protocol::{BrainEvent, Mode};
use skynet_client_core::safety::ConfirmPolicy;
use skynet_client_core::session::UserMonitor;
use skynet_client_core::transport::Transport;
use skynet_client_core::{Client, ClientConfig};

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
        Target {
            url,
            mode,
            app: (s.mode == "background" && !s.app.trim().is_empty()).then(|| s.app.trim().to_string()),
            countdown_s: s.countdown_s as f64,
            drive_consent,
        }
    }
}

pub enum Cmd {
    Connect(Target),
    Ask(String),
    Stop,
    /// Microphone audio, PCM16 24 kHz mono (push to talk or Live).
    Audio(Vec<u8>),
    /// The push to talk ended.
    AudioEnd,
    /// Live mode on or off; `speak`: the model answers aloud.
    Live { on: bool, speak: bool },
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
}

pub type Notify = Arc<dyn Fn(Event) + Send + Sync>;

/// Run until `Quit` (or the UI goes away). `connect` opens a connection for
/// a target (real: WebSocket and Windows backends; tests: fakes).
pub fn run<T: Transport>(
    cmds: Receiver<Cmd>,
    notify: Notify,
    pill: Pill,
    mut connect: impl FnMut(&Target) -> Result<Parts<T>, String>,
) {
    let mut client: Option<Client<T>> = None;
    let mut target: Option<Target> = None;
    let mut tasks: BTreeMap<String, TaskRow> = BTreeMap::new();
    let mut busy = false;
    let mut live = crate::live::Link::default();
    let mut last_frame = Instant::now();
    loop {
        // The UI's requests first; wait a little when there is no session.
        let wait = if client.is_some() { Duration::ZERO } else { Duration::from_millis(200) };
        let cmd = match cmds.recv_timeout(wait) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // More microphone audio is probably queued: take it before waiting.
        let audio = matches!(cmd, Some(Cmd::Audio(_)));
        match cmd {
            Some(Cmd::Quit) => {
                if live.end()
                    && let Some(c) = client.as_mut()
                {
                    let _ = c.live_stop();
                }
                return;
            }
            Some(Cmd::Connect(t)) => {
                if live.end() {
                    notify(Event::Live { on: false, error: None }); // a new session starts without it
                }
                drop(client.take()); // the old session ends first
                busy = false;
                tasks.clear();
                notify(Event::Tasks(vec![]));
                client = open(&t, &notify, &pill, &mut connect);
                target = Some(t);
            }
            Some(Cmd::Ask(text)) => match client.as_mut() {
                None => notify(Event::Error("SkyNet is not connected to its brain yet.".into())),
                Some(c) => {
                    let sent = c.capture_once().and_then(|_| c.send_text(&text));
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
                None => notify(Event::Error("SkyNet is not connected to its brain yet.".into())),
                Some(c) => {
                    // The frame the brain plans on comes before the words.
                    let sent = c.capture_once().and_then(|_| c.audio_end());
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
                    let why = "SkyNet is not connected to its brain yet.".to_string();
                    notify(Event::Live { on: false, error: Some(why) });
                }
                None => {}
                Some(c) if live.ask(on) => {
                    // The brain's own Live model (Settings > Live model).
                    let r = if on { c.capture_once().and_then(|_| c.live_start(None, speak)) } else { c.live_stop() };
                    last_frame = Instant::now();
                    if let Err(e) = r {
                        live.end();
                        notify(Event::Live { on: false, error: Some(e) });
                    }
                }
                Some(_) => {}
            },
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
                    // Nothing heard, nothing to do: frames stop with the request.
                    busy = tasks.values().any(|r| r.state == "active");
                    notify(Event::Error(e.message))
                }
                BrainEvent::Commands(batch) => {
                    notify(Event::Planned(batch.cmds.iter().map(|c| c.line.clone()).collect()));
                }
                BrainEvent::TaskUpdated(t) => {
                    let id = match &t.task_id {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    tasks.insert(id.clone(), TaskRow { id, title: t.title, state: t.state });
                    busy = tasks.values().any(|r| r.state == "active");
                    notify(Event::Tasks(tasks.values().rev().take(20).cloned().collect()));
                }
                _ => {}
            },
            Ok(None) => {}
            Err(e) => {
                client = None;
                busy = false;
                if live.end() {
                    notify(Event::Live { on: false, error: None });
                }
                notify(Event::Disconnected(e));
                continue;
            }
        }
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
            if let Some(t) = &target {
                client = open(t, &notify, &pill, &mut connect);
            }
            continue;
        }
        if (busy || live.on()) && last_frame.elapsed() >= Duration::from_secs(1) {
            if let Err(e) = c.capture_once() {
                notify(Event::Error(e));
            }
            last_frame = Instant::now();
        }
    }
}

fn open<T: Transport>(
    t: &Target,
    notify: &Notify,
    pill: &Pill,
    connect: &mut impl FnMut(&Target) -> Result<Parts<T>, String>,
) -> Option<Client<T>> {
    let parts = match connect(t) {
        Ok(p) => p,
        Err(e) => {
            notify(Event::Disconnected(e));
            return None;
        }
    };
    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.platform = Some(if cfg!(windows) { "windows" } else { "linux" }.into());
    cfg.mode = t.mode;
    cfg.drive_consent = t.mode == Mode::Drive && t.drive_consent;
    cfg.confirm = ConfirmPolicy::Ask;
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
    let (p, n, limit) = (pill.clone(), notify.clone(), t.countdown_s);
    c.set_confirmer(Box::new(move |r| p.ask(&r.summary, wait_s(r.countdown_s, limit), || n(Event::Confirm))));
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
        Target { url: "mem".into(), mode: Mode::DryRun, app: None, countdown_s: 3.0, drive_consent: false }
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
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None })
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
                Ok(Parts { transport: t, backends, monitor: Some(monitor), binding: None, overlay: None })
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
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None })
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
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None })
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
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: Some(monitor), binding: None, overlay: None })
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
}
