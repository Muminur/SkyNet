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
}

pub enum Cmd {
    Connect(Target),
    Ask(String),
    Stop,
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
    Label(String),
    Tasks(Vec<TaskRow>),
    Said(String),
    Error(String),
    /// The confirm pill has something to show (read it from the `Pill`).
    Confirm,
    /// Every `task.updated`, in full, for History and Memory.
    Task(TaskUpdate),
    /// A command finished (for History).
    Step { session: String, step: Step },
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
    let mut last_frame = Instant::now();
    let mut memory = String::new();
    // Command lines by id, and how many of the client's results were reported.
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    let mut reported = 0usize;
    loop {
        // The UI's requests first; wait a little when there is no session.
        let wait = if client.is_some() { Duration::ZERO } else { Duration::from_millis(200) };
        let cmd = match cmds.recv_timeout(wait) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match cmd {
            Some(Cmd::Quit) => return,
            Some(Cmd::Connect(t)) => {
                drop(client.take()); // the old session ends first
                busy = false;
                tasks.clear();
                notify(Event::Tasks(vec![]));
                client = open(&t, &notify, &pill, &mut connect);
                send_memory(&mut client, &memory, &notify);
                (lines, reported) = (BTreeMap::new(), 0);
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
                if let Some(c) = client.as_mut()
                    && let Err(e) = c.cancel()
                {
                    notify(Event::Error(e));
                }
            }
            None => {}
        }
        let Some(c) = client.as_mut() else { continue };
        let step = (|| -> Result<Option<BrainEvent>, String> {
            c.poll_user()?;
            c.pump(Duration::from_millis(100))
        })();
        match step {
            Ok(Some(ev)) => match ev {
                BrainEvent::Label(l) => notify(Event::Label(l.label)),
                BrainEvent::Say(s) => notify(Event::Said(s.text)),
                BrainEvent::Error(e) => notify(Event::Error(e.message)),
                BrainEvent::Commands(batch) => {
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
                }
                _ => {}
            },
            Ok(None) => {}
            Err(e) => {
                report_steps(c, &mut lines, &mut reported, &notify);
                client = None;
                busy = false;
                notify(Event::Disconnected(e));
                continue;
            }
        }
        report_steps(c, &mut lines, &mut reported, &notify);
        if c.stopped() {
            // Esc twice ends this session for good: start a fresh one.
            notify(Event::Label("Stopped".into()));
            client = None;
            busy = false;
            if let Some(t) = &target {
                client = open(t, &notify, &pill, &mut connect);
                send_memory(&mut client, &memory, &notify);
                (lines, reported) = (BTreeMap::new(), 0);
            }
            continue;
        }
        if busy && last_frame.elapsed() >= Duration::from_secs(1) {
            if let Err(e) = c.capture_once() {
                notify(Event::Error(e));
            }
            last_frame = Instant::now();
        }
    }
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
        let step = Step { cmd_id: r.cmd_id.clone(), line, ok: r.ok, error: r.error.clone() };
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

    use skynet_client_core::fakes;
    use skynet_client_core::protocol::{encode, ev};
    use skynet_client_core::transport::{MemTransport, mem_pair};
    use serde_json::{Value, json};

    use super::*;

    fn target() -> Target {
        Target { url: "mem".into(), mode: Mode::DryRun, app: None, countdown_s: 3.0 }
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
        // A confirmation: the pill shows it; Now answers yes.
        let req = json!({"confirm_id": "k_1", "summary": "Send the email", "countdown_s": 30.0});
        brain.send_text(encode(ev::CONFIRM_REQUEST, Some("s_1"), 1.0, 3, &req)).unwrap();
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
        assert_eq!(nack["data"]["scope"], "user-input");
        tx.send(Cmd::Quit).unwrap();
        session.join().unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen.contains(&Event::Connected { brain: "skynet/0.2".into() }));
        assert!(seen.contains(&Event::Confirm));
        assert!(seen.iter().any(|e| matches!(e, Event::Tasks(t) if t.len() == 1 && t[0].state == "active")));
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
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None })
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
