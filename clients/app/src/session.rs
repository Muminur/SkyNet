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
}

pub enum Cmd {
    Connect(Target),
    Ask(String),
    /// History's "Replay in Dry-run": this request again in a dry-run
    /// session (nothing is clicked), then back to the user's own mode.
    Replay(String),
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
    /// A command's clocks added up, in ms (for History's log).
    Clock { session: String, cmd_id: String, ms: f64 },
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
    // During a History replay: the user's own target, and when to go back.
    let mut restore: Option<Target> = None;
    let mut restore_at: Option<Instant> = None;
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
                reopen(&t, &mut client, &memory, &notify, &pill, &mut connect);
                (busy, lines, reported) = (false, BTreeMap::new(), 0);
                tasks.clear();
                target = Some(t);
                (restore, restore_at) = (None, None); // the user's choice wins over a replay
            }
            Some(Cmd::Replay(text)) => match replay_start(busy, target.as_ref(), client.is_some()) {
                Err(e) => notify(Event::Error(e)),
                Ok(dry) => {
                    if let Some(dry) = dry {
                        reopen(&dry, &mut client, &memory, &notify, &pill, &mut connect);
                        (lines, reported) = (BTreeMap::new(), 0);
                        tasks.clear();
                        if let Some(user) = target.replace(dry).filter(|u| u.mode != Mode::DryRun) {
                            restore = Some(user);
                        }
                    }
                    let sent = match client.as_mut() {
                        None => Err(None), // `open` said why
                        Some(c) => c.capture_once().and_then(|_| c.send_replay(&text)).map_err(Some),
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
            Some(Cmd::Ask(text)) => {
                // Asked during a replay: the request is for the user's own mode.
                if let Some(user) = restore.take() {
                    reopen(&user, &mut client, &memory, &notify, &pill, &mut connect);
                    (busy, lines, reported, restore_at) = (false, BTreeMap::new(), 0, None);
                    tasks.clear();
                    target = Some(user);
                }
                match client.as_mut() {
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
                }
            }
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
        // A replay has run: the user's own mode again.
        if restore_at.is_some_and(|at| Instant::now() >= at)
            && let Some(user) = restore.take()
        {
            reopen(&user, &mut client, &memory, &notify, &pill, &mut connect);
            (busy, lines, reported, restore_at) = (false, BTreeMap::new(), 0, None);
            tasks.clear();
            target = Some(user);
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
                notify(Event::Disconnected(e));
                if restore.is_some() {
                    restore_at = Some(Instant::now()); // a lost replay: the user's mode again
                }
                continue;
            }
        }
        report_steps(c, &mut lines, &mut reported, &notify);
        if c.stopped() {
            // Esc twice ends this session for good: start a fresh one.
            notify(Event::Label("Stopped".into()));
            client = None;
            busy = false;
            if let Some(user) = restore.take() {
                // Stopped during a replay: the fresh session is the user's own.
                (target, restore_at) = (Some(user), None);
            }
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

/// A new session on `t` in place of the old one, which ends first; the
/// popover's tasks clear and the memory goes out before any request.
fn reopen<T: Transport>(
    t: &Target,
    client: &mut Option<Client<T>>,
    memory: &str,
    notify: &Notify,
    pill: &Pill,
    connect: &mut impl FnMut(&Target) -> Result<Parts<T>, String>,
) {
    drop(client.take());
    notify(Event::Tasks(vec![]));
    *client = open(t, notify, pill, connect);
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
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None })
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
                Ok(Parts { transport: t, backends: fakes::backends(None).0, monitor: None, binding: None, overlay: None })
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
