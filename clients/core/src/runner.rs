//! The command line both client binaries share.
//!
//! ```text
//! skynet-windows --fake [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
//!                  [--mode dry-run|background|drive] [--private NAME] [--seconds N]
//! ```
//!
//! Dry-run is the default. `--fake` uses the fake backends (fixture frame,
//! scripted accessibility tree, input recorder): nothing on this machine is
//! captured or touched. Without `--fake` the OS backends are used once they
//! exist. A step the brain asks about is refused, unless the binary gives a
//! confirmer that asks the person ([`run_asking`]).

use std::cell::Cell;
use std::io::Write;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::backend::Backends;
use crate::fakes;
use crate::looks::Looks;
use crate::privacy::{CaptureScope, TargetBinding, private_display};
use crate::protocol::{BrainEvent, CommandResult, DEFAULT_BRAIN_URL, Mode};
use crate::safety::{ConfirmPolicy, StopFlag, UserEvent, UserEventKind};
use crate::session::{Client, ClientConfig, Confirmer, UserMonitor};
use crate::transport::{NO_ANSWER, Pings, Transport, WsTransport};

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub brain: String,
    pub text: Option<String>,
    pub mode: Mode,
    pub private: Option<String>,
    pub fake: bool,
    /// The most a run may take. None: it lasts until the task ends.
    pub seconds: Option<u64>,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        brain: DEFAULT_BRAIN_URL.into(),
        text: None,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: None,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--brain" => a.brain = value()?,
            "--text" => a.text = Some(value()?),
            "--mode" => a.mode = Mode::parse(&value()?).ok_or("mode is dry-run, background, guide or drive")?,
            "--private" => a.private = Some(value()?),
            "--seconds" => a.seconds = Some(value()?.parse().map_err(|_| "seconds must be a number")?),
            "--fake" => a.fake = true,
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    // Drive needs the user's consent, and only the app asks for it (its
    // consent dialog, `skynet_app::drive`; the session then sets
    // `ClientConfig::drive_consent` and `safety::check_mode` lets drive
    // commands through). This headless client never asks, so it refuses.
    //
    // Built and tested with fakes (core tests/session_fake.rs, the app's
    // session tests, windows keys.rs): held keys left out of the modifier
    // guard and let go on Esc twice, takeover, a cut-short SendInput and exit
    // (plan::Held, Input::let_go, Client's Drop); takeover firing while a
    // batch runs (Client::poll_user before every command); drive points and
    // keys refused outside the target in Private mode (keys::require_on_target).
    // Still to confirm on a real Windows desktop (SKYNET_WINDOWS_E2E covers
    // only the input backend, not the app): that the low-level hooks see the
    // person's mouse moves and keys while SendInput runs and the arbiter's
    // three-moves-in-250-ms takeover feels right; that a stop mid-drag puts
    // the button down where it went down on a mixed-DPI multi-monitor
    // desktop; and that the app's Quit lets go of a held key before exit.
    // Known limit: inside one long typed line only a key, click or scroll
    // stops it at once (keys::TypingWatch); pointer moves alone stop it
    // before the next command.
    if a.mode == Mode::Drive {
        return Err("drive mode needs the consent the SkyNet app asks for; this headless client never asks".into());
    }
    // Without an app of its own every step would be refused, one by one.
    if a.mode == Mode::Background && a.private.is_none() {
        return Err("Background needs one app: add --private NAME".into());
    }
    if a.text.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err("--text needs a non-empty request".into());
    }
    Ok(a)
}

pub const USAGE: &str =
    "usage: --fake [--brain URL] [--text TEXT] [--mode dry-run|background|guide] [--private NAME] [--seconds N]";

/// The fake app instance `--private` binds to in fake runs.
pub const FAKE_TARGET: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const TASK_TIMEOUT: &str = "timed out before the task ended";

/// How a run ended that did not fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The task is done, or there was none (a connection check).
    Done,
    /// The person stopped it (Esc twice, the stop shortcut), or `RunHooks::stop`.
    ByPerson,
}

/// What kind of failure ended a run: each has its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// No brain, no picture of the screen, a lost connection, the app of
    /// Private mode closed, or the brain did not take the request.
    Error,
    /// The task stopped at a step that got no yes.
    Refused,
    /// The brain stopped the task for any other reason.
    Stopped,
    /// `--seconds` ran out.
    TimeOver,
    /// The brain hangs: it reads nothing, or answered no ping for [`SILENT`].
    Silent,
}

/// Why a run failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: Kind,
    pub why: String,
}

impl Failure {
    fn new(kind: Kind, why: impl Into<String>) -> Self {
        Failure { kind, why: why.into() }
    }
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        if why == NO_ANSWER {
            return Failure::new(Kind::Silent, "the brain stopped answering");
        }
        Failure::new(Kind::Error, why)
    }
}

impl From<&str> for Failure {
    fn from(why: &str) -> Self {
        why.to_string().into()
    }
}

pub type Outcome = Result<Ended, Failure>;

/// The exit code of a run that stopped since nobody read its output any more.
pub const NOT_READ: i32 = 8;

/// The binaries' exit code for a run, with the reason of a failure on stderr.
/// 2 is for bad arguments (the binaries' own). A documented contract
/// (`clients/README.md`): scripts tell the ends apart by it.
/// [`NOT_READ`] is the binaries' own, too.
pub fn exit_code(outcome: Outcome) -> i32 {
    let failure = match outcome {
        Ok(Ended::Done) => return 0,
        Ok(Ended::ByPerson) => return 3,
        Err(failure) => failure,
    };
    let _ = writeln!(std::io::stderr(), "error: {}", failure.why);
    match failure.kind {
        Kind::Error => 1,
        Kind::Refused => 4,
        Kind::Stopped => 5,
        Kind::TimeOver => 6,
        Kind::Silent => 7,
    }
}

pub fn main(client_name: &str, real: fn() -> Result<Backends, String>) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let backends = if a.fake {
        fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0
    } else {
        match real() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    };
    exit_code(run_with_output(client_name, &a, backends, RunHooks::fake(), |line| {
        println!("{line}")
    }))
}

/// What an OS binary adds to [`run`]: the real Private-mode target and the
/// user-input monitor (low-level hooks on Windows).
pub struct RunHooks {
    /// The app instance `--private NAME` binds to.
    pub target: TargetBinding,
    /// User input from the OS monitor. The session owns it and polls it
    /// between brain messages and before every command (Esc twice stops
    /// everything, other input takes over).
    pub user_events: UserMonitor,
    /// Raised from any thread, it stops the run as Esc twice does, and the line
    /// under way: Ctrl+C, output that nobody reads any more ([`to_stdout`]).
    pub stop: StopFlag,
}

impl RunHooks {
    /// The hooks of a `--fake` run: the fake target and no user input.
    pub fn fake() -> Self {
        RunHooks {
            target: FAKE_TARGET,
            user_events: Box::new(Vec::new),
            stop: StopFlag::default(),
        }
    }
}

/// Lines to standard output. When nobody reads them any more (`| head -1`)
/// `closed` and `stop` are raised, where `println!` would panic.
pub fn to_stdout(closed: StopFlag, stop: StopFlag) -> impl FnMut(String) {
    let mut broken = false;
    move |line| {
        if !broken && writeln!(std::io::stdout(), "{line}").is_err() {
            broken = true;
            // After Ctrl+C the reader may just have ended first.
            if !stop.raised() {
                closed.raise();
                stop.raise();
            }
        }
    }
}

/// `monitor`, and a raised `stop` as Esc twice, once.
fn or_stop(mut monitor: UserMonitor, stop: StopFlag) -> UserMonitor {
    let mut told = false;
    Box::new(move || {
        let mut events = monitor();
        if stop.raised() && !told {
            told = true;
            events.extend([UserEvent { kind: UserEventKind::KeyDown { escape: true }, tag: 0, t: 0.0 }; 2]);
        }
        events
    })
}

/// Connect, send one request, answer the brain until the task ends or time is up.
/// A failure drops the lines (the binaries use [`run_with_output`], which
/// prints each as it comes).
pub fn run(client_name: &str, a: &Args, backends: Backends) -> Result<Vec<String>, Failure> {
    run_with(client_name, a, backends, RunHooks::fake())
}

/// [`run`] with a real target and a user-input monitor.
pub fn run_with(client_name: &str, a: &Args, backends: Backends, hooks: RunHooks) -> Result<Vec<String>, Failure> {
    let mut lines = Vec::new();
    run_with_output(client_name, a, backends, hooks, |line| lines.push(line))?;
    Ok(lines)
}

/// [`run_with`] that hands each line to `output` as it comes, so command
/// results and replies stay visible even when the task fails.
pub fn run_with_output(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    output: impl FnMut(String),
) -> Outcome {
    run_asking(client_name, a, backends, hooks, None, output)
}

/// [`run_with_output`] with someone to ask: `confirmer` answers each step the
/// brain wants a yes for (None: every one is refused). The time a question
/// waits is the person's and does not count as the run's. No line comes
/// between a question and its answer: the thread that would print it asks.
pub fn run_asking(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    confirmer: Option<Confirmer>,
    output: impl FnMut(String),
) -> Outcome {
    run_watched(client_name, a, backends, hooks, confirmer, output, Pings { every: Duration::from_secs(30), limit: SILENT })
}

fn run_watched(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    mut confirmer: Option<Confirmer>,
    mut output: impl FnMut(String),
    pings: Pings,
) -> Outcome {
    // Don't submit a task the client would abandon at once.
    if a.text.is_some() && a.seconds == Some(0) {
        return Err(Failure::new(Kind::TimeOver, TASK_TIMEOUT));
    }
    let mut cfg = ClientConfig::new(client_name);
    cfg.mode = a.mode;
    cfg.confirm = ConfirmPolicy::Ask;
    if let Some(name) = &a.private {
        // Select once. Capture still checks the bound instance on every frame.
        let display = if cfg.platform.as_deref() == Some("windows") {
            match backends.capture.displays().as_slice() {
                [] => return Err("no display".into()),
                [only] => only.id,
                displays => private_display(hooks.target, displays, &backends.capture.windows())
                    .ok_or_else(|| format!("no visible window of {name:?} on any display"))?,
            }
        } else {
            1
        };
        cfg.scope = CaptureScope::Private {
            display,
            binding: hooks.target,
            name: name.clone(),
        };
    }
    let t = WsTransport::connect_watched(&a.brain, Duration::from_secs(5), Some(pings))?;
    let mut c = Client::new(cfg, t, backends);
    c.set_stop_flag(hooks.stop.clone());
    c.set_user_monitor(or_stop(hooks.user_events, hooks.stop));
    let asked = Rc::new(Asked::default());
    let tally = asked.clone();
    c.set_confirmer(Box::new(move |request, stop| {
        let began = Instant::now();
        let approved = confirmer.as_mut().is_some_and(|ask| ask(request, stop));
        tally.waited.set(tally.waited.get() + began.elapsed());
        tally.refused.set(!approved);
        approved
    }));
    let created = c.start(Duration::from_secs(5))?;
    output(format!("session {} with {}", created.session, created.brain));
    let budget = a.seconds.map_or(Duration::MAX, Duration::from_secs);
    let mut lines = Lines::default();
    let outcome = ask(&mut c, a.text.as_deref(), budget, &asked, &mut |c| lines.new_ones(c).into_iter().for_each(&mut output));
    // Exit: let go of anything the agent still holds (the Drop does it too;
    // this one reports what was released).
    let released = c.release_input();
    lines.new_ones(&c).into_iter().for_each(&mut output);
    if c.stopped() {
        output("stopped by you".into());
    }
    if !released.is_empty() {
        output(format!("released: {}", released.join(", ")));
    }
    outcome
}

/// What the brain's questions did to the run.
#[derive(Default)]
struct Asked {
    /// How long they waited for the person so far.
    waited: Cell<Duration>,
    /// The last one got no yes.
    refused: Cell<bool>,
}

/// Which results and sentences of the session were printed.
#[derive(Default)]
struct Lines {
    results: usize,
    said: usize,
}

impl Lines {
    /// A line for each result and sentence since the last call. The session
    /// keeps the newest ones only: what is gone already is counted.
    fn new_ones<T: Transport>(&mut self, c: &Client<T>) -> Vec<String> {
        let (results, said) = c.dropped();
        let (lost_results, lost_said) = (results.saturating_sub(self.results), said.saturating_sub(self.said));
        let mut out = Vec::new();
        if lost_results > 0 || lost_said > 0 {
            out.push(format!("earlier output is not shown: {lost_results} result(s), {lost_said} sentence(s)"));
        }
        let new = c.said.get(self.said.saturating_sub(said)..).unwrap_or_default();
        out.extend(new.iter().map(|s| format!("say: {s}")));
        let line = |r: &CommandResult| format!("{} ok={} {}", r.cmd_id, r.ok, r.error.as_deref().unwrap_or_default());
        out.extend(c.results_since(self.results).iter().map(line));
        (self.results, self.said) = (c.results_mark(), said + c.said.len());
        out
    }
}

/// Send the request with the first picture, and wait for its task. The time
/// questions wait does not use up `budget`. `tell` is called after each
/// message, to print what is new.
fn ask<T: Transport>(
    c: &mut Client<T>,
    text: Option<&str>,
    budget: Duration,
    asked: &Asked,
    tell: &mut dyn FnMut(&Client<T>),
) -> Outcome {
    let start = Instant::now();
    first_frame(c, || start.elapsed())?;
    // A stop ends the look it falls into, which is no failure of the look.
    c.poll_user()?;
    match text {
        _ if c.stopped() => Ok(Ended::ByPerson), // before the request went out
        None => Ok(Ended::Done), // a connection check
        Some(text) => {
            c.send_text(text)?;
            let (start, before) = (Instant::now(), asked.waited.get());
            let ran = || start.elapsed().saturating_sub(asked.waited.get().saturating_sub(before));
            wait_for_task(c, budget, asked, ran, tell)
        }
    }
}

/// Answer the brain until the task ends: the one of the request, which is the
/// first the brain tells of. The model may add tasks of its own and finish
/// them, and may call the request's task done and go on: it is over once the
/// label also says that the brain works no more ([`OVER`]). `Ok` when it is done or the
/// user pressed Esc twice. A failure when the brain stopped the task or did not
/// take the request (an error and no word of a task), when it hangs
/// ([`SILENT`]), or when `budget` ran out. Polls take the remaining budget,
/// so a huge `--seconds` never overflows an `Instant`. When the app of Private
/// mode exits, the task may have been to close it: the brain gets
/// [`AFTER_CLOSE`] to say so, and nothing is looked at any more.
fn wait_for_task<T: Transport>(
    c: &mut Client<T>,
    budget: Duration,
    asked: &Asked,
    mut elapsed: impl FnMut() -> Duration,
    tell: &mut dyn FnMut(&Client<T>),
) -> Outcome {
    let mut captures = Captures::default();
    // When the app was found to have exited.
    let mut closed: Option<Duration> = None;
    // The request's task. An error then comes with the end of it.
    let mut task: Option<serde_json::Value> = None;
    let mut task_done = false;
    // Since when that task is done and the brain does not work.
    let mut over: Option<Duration> = None;
    // When its first error came.
    let mut failed_at: Option<Duration> = None;
    let mut last_error: Option<String> = None;
    // How many commands had run when a step was refused last.
    let mut refused_at: Option<usize> = None;
    loop {
        let now = elapsed();
        if now >= budget {
            break;
        }
        c.poll_user()?;
        if c.stopped() {
            return Ok(Ended::ByPerson);
        }
        let done = c.results_mark();
        let wait = if closed.is_some() || over.is_some() { PUMP.min(budget - now) } else { captures.wait(now, budget) };
        let event = c.pump(wait)?;
        tell(c);
        if c.stopped() {
            return Ok(Ended::ByPerson); // Esc twice while a batch ran
        }
        match event {
            Some(BrainEvent::TaskUpdated(t)) if *task.get_or_insert_with(|| t.task_id.clone()) == t.task_id => {
                match t.state.as_str() {
                    "done" => task_done = true,
                    "stopped" => {
                        let refused = refused_at == Some(c.results_mark());
                        let mut why = String::from(if refused { "task stopped: a step got no yes" } else { "task stopped" });
                        if let Some(e) = last_error {
                            why = format!("{why}: {}", e.strip_prefix("Task stopped: ").unwrap_or(&e));
                        }
                        return Err(Failure::new(if refused { Kind::Refused } else { Kind::Stopped }, why));
                    }
                    _ => task_done = false, // activated again
                }
            }
            Some(BrainEvent::Error(e)) => {
                failed_at.get_or_insert(now);
                last_error = Some(e.message);
            }
            Some(BrainEvent::ConfirmRequest(_)) => refused_at = asked.refused.get().then(|| c.results_mark()),
            _ => {}
        }
        let works = c.labels.last().is_some_and(|l| matches!(l.as_str(), "Thinking" | "Working" | "Waiting for you"));
        // A read can cross both the refresh interval and the task timeout.
        let now = elapsed();
        if !task_done || works {
            over = None;
        } else if now.saturating_sub(*over.get_or_insert(now)) >= OVER {
            return Ok(Ended::Done);
        }
        if now >= budget {
            break;
        }
        if let Some(since) = closed {
            if now.saturating_sub(since) >= AFTER_CLOSE {
                break;
            }
            continue;
        }
        if over.is_some() {
            continue; // nothing is looked at any more
        }
        if task.is_none()
            && let (Some(at), Some(why)) = (failed_at, &last_error)
            && now.saturating_sub(at) >= TASK_FOLLOWS
        {
            return Err(Failure::new(Kind::Error, format!("the brain did not take the request: {why}")));
        }
        if c.results_mark() > done {
            captures.looks.command_ran(now);
        }
        if now >= captures.looks.due() {
            match captures.look(c, now, &mut elapsed) {
                Err(why) if why == TARGET_CLOSED => closed = Some(now),
                looked => {
                    looked?;
                }
            }
        }
    }
    // A task that was to close the app may be done while the model still talks.
    if over.is_some() || (closed.is_some() && task_done) {
        return Ok(Ended::Done);
    }
    Err(if closed.is_some() { TARGET_CLOSED.into() } else { Failure::new(Kind::TimeOver, TASK_TIMEOUT) })
}

/// The first picture, which the request goes with. A backend may not have one
/// yet (a stream that just started, a window that moved), so it is tried
/// again for a while. An app with no window to show (minimized, or not drawn
/// yet) gets a shorter while; then the request goes without a picture. Also
/// over once the user pressed Esc twice.
fn first_frame<T: Transport>(c: &mut Client<T>, mut elapsed: impl FnMut() -> Duration) -> Result<(), String> {
    let mut captures = Captures::default();
    loop {
        c.poll_user()?;
        if c.stopped() {
            return Ok(());
        }
        let now = elapsed();
        match captures.look(c, now, &mut elapsed)? {
            Some(true) => return Ok(()),
            Some(false) if now >= NOTHING_TO_SHOW => return Ok(()),
            _ => {}
        }
        c.pump(PUMP)?;
    }
}

/// One wait for the brain, so Esc twice is seen soon.
const PUMP: Duration = Duration::from_millis(100);
/// An error may come just before the word that its task began or stopped. With
/// no such word after this long there is no task (a missing key, for one).
const TASK_FOLLOWS: Duration = Duration::from_secs(2);
/// A stop that comes when the request's task is called done already is told by
/// the label first and the task after it: so long is waited for that word.
const OVER: Duration = Duration::from_millis(300);
/// A brain that answers no ping for this long will not end the task any more.
/// One that answers them is waited for: a slow model on this computer may think
/// longer than this without a word. Time in which the PC slept hardly counts.
pub const SILENT: Duration = Duration::from_secs(600);
/// Captures may fail for this long before the run ends, and this often: a
/// long command between two looks does not make two failures a lasting one.
const FAILING_AT_MOST: Duration = Duration::from_secs(5);
const FAILURES_AT_LEAST: u32 = 5;
/// How long the first picture of an app without a window to show is waited for.
const NOTHING_TO_SHOW: Duration = Duration::from_secs(2);

/// How a capture error begins that no later look gets over: the screen is no
/// longer shared (Wayland), so the run ends at once instead of trying again.
/// The reason follows.
pub const SHARING_ENDED: &str = "screen sharing ended, so SkyNet can no longer see the screen";
/// The app of Private mode exited.
const TARGET_CLOSED: &str = "the app was closed before the task ended";
/// How long the brain may take to end the task after the app exited: its model
/// may have to answer once more to say that it is done.
const AFTER_CLOSE: Duration = Duration::from_secs(10);

/// When to look at the screen next, and since when that has been failing.
/// One capture that fails is an ordinary race (a window moved between the
/// listing and the grab): it is skipped, and only a run of them ends the task.
#[derive(Default)]
struct Captures {
    looks: Looks,
    /// When the failures since the last picture began, how many there were,
    /// and the last reason.
    failing: Option<(Duration, u32, String)>,
}

impl Captures {
    /// How long to wait for the brain at `now`: not past the next look, nor
    /// past the budget.
    fn wait(&self, now: Duration, budget: Duration) -> Duration {
        PUMP.min(self.looks.due().saturating_sub(now)).min(budget.saturating_sub(now))
    }

    /// Note how a look at `now` went, and hand its result back.
    fn seen(&mut self, looked: Result<bool, String>, now: Duration) -> Result<bool, String> {
        match &looked {
            Ok(_) => self.failing = None,
            Err(why) => {
                let (since, before) = self.failing.as_ref().map_or((now, 0), |(since, n, _)| (*since, *n));
                self.failing = Some((since, before + 1, why.clone()));
            }
        }
        looked
    }

    /// Why the run cannot go on, once no look has worked for long enough.
    fn given_up(&self, now: Duration) -> Option<String> {
        let (since, times, why) = self.failing.as_ref()?;
        if why.starts_with(SHARING_ENDED) {
            return Some(why.clone());
        }
        (now.saturating_sub(*since) >= FAILING_AT_MOST && *times >= FAILURES_AT_LEAST)
            .then(|| format!("no picture of the screen for {} s: {why}", FAILING_AT_MOST.as_secs()))
    }

    /// Capture once: whether a frame was sent. Ok(None): it failed, and the
    /// next look tries again. An error: no look will work any more. A
    /// minimized app is waited for, one that exited is not.
    fn look<T: Transport>(
        &mut self,
        c: &mut Client<T>,
        began: Duration,
        elapsed: &mut impl FnMut() -> Duration,
    ) -> Result<Option<bool>, String> {
        let looked = c.capture_once();
        let now = elapsed();
        self.looks.looked(began, now, c.last_look());
        if c.target_gone() {
            return Err(TARGET_CLOSED.into());
        }
        match self.seen(looked, now) {
            Ok(sent) => Ok(Some(sent)),
            Err(why) => {
                c.log.push(format!("no frame: {why}"));
                self.given_up(now).map_or(Ok(None), Err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use crate::backend::{Accessibility, AxAction, Capture, Frame};
    use crate::looks::Look;
    use crate::privacy::{AxNode, CapturePlan, WindowInfo};
    use crate::protocol::{AxElement, DisplayInfo, encode, ev};
    use crate::safety::{STOPPED_BY_USER, UserEvent, UserEventKind};
    use crate::transport::{Incoming, MemTransport, mem_pair};
    use serde_json::json;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// `wait_for_task` with nobody asked and nothing printed.
    fn wait(c: &mut Client<MemTransport>, budget: Duration, clock: impl FnMut() -> Duration) -> Result<(), String> {
        match wait_for_task(c, budget, &Asked::default(), clock, &mut |_| ()) {
            Ok(ended) => {
                assert_eq!(ended == Ended::ByPerson, c.stopped());
                Ok(())
            }
            Err(failure) => Err(failure.why),
        }
    }

    #[test]
    fn refresh_only_while_the_task_is_pending() {
        let check = |states: &[&str], seconds, expected, frames| {
            let (transport, mut brain) = mem_pair();
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut c = Client::new(cfg, transport, backends);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            c.capture_once().unwrap();
            for (i, state) in states.iter().enumerate() {
                let task = json!({"task_id": 1, "state": state, "title": "test"});
                brain
                    .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, i as u64 + 2, &task))
                    .unwrap();
            }
            // The first read passes the refresh boundary.
            let budget = Duration::from_secs(seconds);
            let mut clock = [0, 1, 1, 1].into_iter().map(Duration::from_secs);
            let outcome = wait(&mut c, budget, || clock.next().unwrap_or(budget));
            assert_eq!(outcome, expected);
            assert_eq!(*h.grabs.borrow(), frames);
            assert_eq!(h.ax_reads.borrow().len(), frames as usize);
        };
        check(&["done"], u64::MAX, Ok(()), 1);
        check(&["stopped"], 2, Err("task stopped".into()), 1);
        check(&["active"], 1, Err(TASK_TIMEOUT.into()), 1);
        check(&["active", "done"], 2, Ok(()), 2);
    }

    /// A capture that fails with these errors first, one a grab.
    struct Flaky {
        screen: fakes::FakeCapture,
        errors: VecDeque<String>,
    }

    impl Capture for Flaky {
        fn displays(&self) -> Vec<DisplayInfo> {
            self.screen.displays()
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            self.screen.display_bounds(display)
        }
        fn windows(&self) -> Vec<WindowInfo> {
            self.screen.windows()
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            let frame = self.screen.grab(display, plan)?;
            self.errors.pop_front().map_or(Ok(frame), Err)
        }
    }

    /// A connected dry-run client whose first grabs fail with `errors`, the
    /// brain's end, and how many grabs there were.
    fn flaky(errors: &[&str]) -> (Client<MemTransport>, MemTransport, Rc<RefCell<u32>>) {
        let (transport, mut brain) = mem_pair();
        let (mut backends, h) = fakes::backends(None);
        let mut screen = fakes::FakeCapture::new();
        screen.grabs = h.grabs.clone();
        backends.capture = Box::new(Flaky {
            screen,
            errors: s(errors).into(),
        });
        let mut c = Client::new(ClientConfig::new("test"), transport, backends);
        let created = json!({"session": "s_1", "brain": "test"});
        brain
            .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
            .unwrap();
        c.start(Duration::from_secs(1)).unwrap();
        (c, brain, h.grabs)
    }

    fn task(brain: &mut MemTransport, state: &str) {
        let task = json!({"task_id": 1, "state": state, "title": "test"});
        brain
            .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, 9, &task))
            .unwrap();
    }

    /// A clock that moves on by `step` ms each time it is read.
    fn ticking(step: u64) -> impl FnMut() -> Duration {
        let mut now = 0;
        move || {
            now += step;
            Duration::from_millis(now)
        }
    }

    #[test]
    fn one_failed_capture_does_not_end_the_run() {
        let (mut c, mut brain, grabs) = flaky(&["the window moved"]);
        for state in ["active", "active", "active", "active", "active", "done"] {
            task(&mut brain, state);
        }
        assert_eq!(
            wait(&mut c, Duration::from_secs(60), ticking(300)),
            Ok(())
        );
        assert!(*grabs.borrow() >= 2, "looked again after the failure");
        assert_eq!(c.log.iter().filter(|l| l.contains("the window moved")).count(), 1);
    }

    #[test]
    fn a_screen_that_stays_unreadable_ends_the_run_after_a_while() {
        let (mut c, _brain, grabs) = flaky(&["no window"; 1000]);
        let e = wait(&mut c, Duration::from_secs(600), ticking(300)).unwrap_err();
        assert!(e.contains("no window") && e.contains("5 s"), "{e}");
        assert!((2..=20).contains(&*grabs.borrow()), "{} tries", grabs.borrow());
    }

    #[test]
    fn a_picture_starts_the_count_of_failures_again() {
        // Every other look fails, for far longer than the limit.
        let mut captures = Captures::default();
        for i in 0..100u64 {
            let at = Duration::from_secs(i);
            let looked = if i % 2 == 0 { Err("busy".into()) } else { Ok(true) };
            assert_eq!(captures.seen(looked, at).is_ok(), i % 2 == 1);
            assert_eq!(captures.given_up(at), None, "at {i} s");
        }
        for at in 100..104 {
            assert!(captures.seen(Err("busy".into()), Duration::from_secs(at)).is_err());
        }
        assert_eq!(captures.given_up(Duration::from_secs(109)), None, "a few, with a long command between them");
        assert!(captures.seen(Err("busy".into()), Duration::from_secs(104)).is_err());
        assert_eq!(captures.given_up(Duration::from_millis(104_999)), None);
        assert!(captures.given_up(Duration::from_secs(105)).unwrap().contains("busy"));
    }

    #[test]
    fn sharing_that_stopped_ends_the_run_at_once() {
        let ended = format!("{SHARING_ENDED}: the portal restarted");
        let (mut c, _brain, grabs) = flaky(&[&ended]);
        assert_eq!(
            wait(&mut c, Duration::from_secs(600), ticking(300)),
            Err(ended),
            "with the reason"
        );
        assert_eq!(*grabs.borrow(), 1);
        let (mut c, _brain, _) = flaky(&[SHARING_ENDED]);
        assert_eq!(first_frame(&mut c, ticking(100)), Err(SHARING_ENDED.into()));
    }

    #[test]
    fn the_first_picture_is_waited_for_but_not_for_ever() {
        let (mut c, _brain, grabs) = flaky(&["no frame yet", "no frame yet"]);
        assert_eq!(first_frame(&mut c, ticking(100)), Ok(()));
        assert_eq!(*grabs.borrow(), 3);
        let (mut c, _brain, _) = flaky(&["no frame yet"; 1000]);
        assert!(first_frame(&mut c, ticking(1000)).unwrap_err().contains("no frame yet"));
    }

    fn private(mut backends: Backends, change: impl FnOnce(&mut Backends)) -> (Client<MemTransport>, MemTransport) {
        let (transport, brain) = mem_pair();
        change(&mut backends);
        let mut cfg = ClientConfig::new("test");
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: FAKE_TARGET,
            name: "Fixture".into(),
        };
        (Client::new(cfg, transport, backends), brain)
    }

    #[test]
    fn a_stop_during_the_first_look_keeps_the_request_from_going_out() {
        /// The person presses Esc twice while the app is asked for its elements.
        struct Stopped(Rc<RefCell<Vec<UserEvent>>>);
        impl Accessibility for Stopped {
            fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
                let esc = UserEvent {
                    kind: UserEventKind::KeyDown { escape: true },
                    tag: 0,
                    t: 1.0,
                };
                *self.0.borrow_mut() = vec![esc, esc];
                Err(STOPPED_BY_USER.into())
            }
            fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
                unreachable!()
            }
        }
        for stops in [true, false] {
            let pressed = Rc::new(RefCell::new(Vec::new()));
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let (mut c, mut brain) = private(backends, |b| {
                if stops {
                    b.ax = Box::new(Stopped(pressed.clone()));
                }
            });
            c.set_user_monitor(Box::new(move || std::mem::take(&mut *pressed.borrow_mut())));
            let outcome = ask(&mut c, Some("open the file"), Duration::from_millis(1), &Asked::default(), &mut |_| ());
            assert_eq!(outcome, if stops { Ok(Ended::ByPerson) } else { Err(Failure::new(Kind::TimeOver, TASK_TIMEOUT)) });
            assert_eq!(*h.grabs.borrow(), 1, "the stop came with the first look");
            assert_eq!(c.stopped(), stops);
            let mut asked = false;
            while let Ok(Some(message)) = brain.recv(Duration::ZERO) {
                asked |= matches!(message, Incoming::Text(m) if m.contains(ev::INPUT_TEXT_APPEND));
            }
            assert_eq!(asked, !stops);
        }
    }

    #[test]
    fn an_app_that_exits_ends_the_run_and_a_minimized_one_does_not() {
        for exits in [true, false] {
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            // No window of it is on the screen.
            let (mut c, _brain) = private(backends, |b| b.capture = Box::new(fakes::FakeCapture::new()));
            if exits {
                h.alive.borrow_mut().clear();
            }
            let ended = wait(&mut c, Duration::from_secs(30), ticking(300));
            assert_eq!(ended, Err(if exits { TARGET_CLOSED } else { TASK_TIMEOUT }.into()));
            assert_eq!(first_frame(&mut c, ticking(400)).is_err(), exits);
        }
    }

    #[test]
    fn a_task_that_closes_the_app_can_still_end_as_done() {
        let esc = UserEvent {
            kind: UserEventKind::KeyDown { escape: true },
            tag: 0,
            t: 1.0,
        };
        // What comes 3 s after the command that made the app exit.
        for (then, outcome) in [
            ("done", Ok(())),
            ("stopped", Err("task stopped".to_string())),
            ("esc", Ok(())),
            ("nothing", Err(TARGET_CLOSED.into())),
        ] {
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let (mut c, mut brain) = private(backends, |b| b.capture = Box::new(fakes::FakeCapture::new()));
            let pressed = Rc::new(RefCell::new(Vec::new()));
            let keys = pressed.clone();
            c.set_user_monitor(Box::new(move || std::mem::take(&mut *keys.borrow_mut())));
            let cmd = json!({"cmds": [{"cmd_id": "c_1", "line": "press alt+f4", "frame_seq": 1}]});
            brain.send_text(encode(ev::COMMANDS, None, 1.0, 1, &cmd)).unwrap();
            h.alive.borrow_mut().clear();
            let mut now = Duration::ZERO;
            let ended = wait(&mut c, Duration::from_secs(60), || {
                now += Duration::from_millis(500);
                if now == Duration::from_secs(3) {
                    match then {
                        "esc" => *pressed.borrow_mut() = vec![esc, esc],
                        "nothing" => {}
                        state => task(&mut brain, state),
                    }
                }
                now
            });
            assert_eq!(ended, outcome, "{then}");
            assert_eq!(c.results.len(), 1);
            assert_eq!(c.stopped(), then == "esc");
            let took = now.as_secs();
            if then == "nothing" {
                assert!((10..15).contains(&took), "the brain had its time: {took} s");
            } else {
                assert!(took <= 5, "{then} ends it at once: {took} s");
            }
        }
    }

    #[test]
    fn a_window_that_is_not_drawn_yet_is_waited_for_before_the_request() {
        /// The target's window shows from the third listing on.
        struct Late(fakes::FakeCapture, std::cell::Cell<u32>, u32);
        impl Capture for Late {
            fn displays(&self) -> Vec<DisplayInfo> {
                self.0.displays()
            }
            fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
                self.0.display_bounds(display)
            }
            fn windows(&self) -> Vec<WindowInfo> {
                self.1.set(self.1.get() + 1);
                if self.1.get() > self.2 { self.0.windows() } else { Vec::new() }
            }
            fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
                self.0.grab(display, plan)
            }
        }
        for (late, grabs) in [(2, 1), (u32::MAX, 0)] {
            let (transport, _brain) = mem_pair();
            let (mut backends, h) = fakes::backends(Some(FAKE_TARGET));
            let mut screen = fakes::FakeCapture::new();
            screen.grabs = h.grabs.clone();
            screen.owner = Some(FAKE_TARGET);
            screen.windows = backends.capture.windows();
            backends.capture = Box::new(Late(screen, Default::default(), late));
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut c = Client::new(cfg, transport, backends);
            // Minimized for good: the request goes out all the same.
            assert_eq!(first_frame(&mut c, ticking(400)), Ok(()));
            assert_eq!(*h.grabs.borrow(), grabs);
        }
    }

    #[test]
    fn the_screen_is_looked_at_every_250_ms_and_right_after_a_command() {
        let ms = Duration::from_millis;
        let mut captures = Captures::default();
        assert_eq!(captures.looks.due(), ms(250));
        assert_eq!(captures.wait(ms(200), ms(1000)), ms(50), "not past the next look");
        assert_eq!(captures.wait(ms(0), ms(1000)), ms(100));
        assert_eq!(captures.wait(ms(0), ms(30)), ms(30), "nor past the budget");
        assert_eq!(captures.wait(ms(300), ms(1000)), ms(0));
        captures.looks.looked(ms(250), ms(260), Look::Changed);
        assert_eq!(captures.looks.due(), ms(510));
        // A look that took long (an app slow to answer) is not repeated at once.
        captures.looks.looked(ms(510), ms(1510), Look::Changed);
        assert_eq!(captures.looks.due(), ms(2510));
        captures.looks.command_ran(ms(1600));
        assert_eq!(captures.looks.due(), ms(1650));
        captures.looks.command_ran(ms(1640));
        assert_eq!(captures.looks.due(), ms(1650), "never later than it was due");
    }

    #[test]
    fn a_command_brings_the_next_look_forward() {
        let (mut c, mut brain, grabs) = flaky(&[]);
        c.capture_once().unwrap();
        let cmd = json!({"cmds": [{"cmd_id": "c_1", "line": "click 10 10", "frame_seq": 1}]});
        brain
            .send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 9, &cmd))
            .unwrap();
        task(&mut brain, "active");
        task(&mut brain, "done");
        // 60 ms pass between any two readings of the clock: without the
        // command the first look would come at 250 ms, after the task ended.
        assert_eq!(wait(&mut c, Duration::from_secs(60), ticking(60)), Ok(()));
        assert_eq!(c.results.len(), 1);
        assert_eq!(*grabs.borrow(), 2);
    }

    /// The session keeps its newest 1000 results: a command after that many
    /// still brings the next look forward, and the printout says what it lacks.
    #[test]
    fn a_long_run_still_looks_after_each_command_and_says_what_it_dropped() {
        let (mut c, mut brain, grabs) = flaky(&[]);
        c.capture_once().unwrap();
        let cmds = |from: usize, n: usize| {
            let one = |i| json!({"cmd_id": format!("c_{i}"), "line": "click 10 10", "frame_seq": 1});
            json!({"cmds": (from..from + n).map(one).collect::<Vec<_>>()})
        };
        brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 9, &cmds(0, 1000))).unwrap();
        c.pump(Duration::from_secs(5)).unwrap();
        assert_eq!((c.results.len(), c.dropped()), (1000, (0, 0)));
        brain.send_text(encode(ev::COMMANDS, Some("s_1"), 1.0, 10, &cmds(1000, 1))).unwrap();
        task(&mut brain, "active");
        task(&mut brain, "done");
        assert_eq!(wait(&mut c, Duration::from_secs(60), ticking(60)), Ok(()));
        assert_eq!((c.results.len(), c.dropped()), (1000, (1, 0)));
        assert_eq!(*grabs.borrow(), 2, "looked right after it");
    }

    /// A brain that asks about one step of the first request, and ends the
    /// task half a second after the answer, which its thread returns.
    fn asking_brain() -> (String, std::thread::JoinHandle<bool>) {
        use tungstenite::Message;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}{}", listener.local_addr().unwrap(), crate::protocol::SESSION_PATH);
        let brain = std::thread::spawn(move || {
            let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            let say = |ws: &mut tungstenite::WebSocket<_>, kind: &str, data: &serde_json::Value| {
                ws.send(Message::text(encode(kind, Some("s_1"), 1.0, 1, data))).unwrap()
            };
            say(&mut ws, ev::SESSION_CREATED, &json!({"session": "s_1", "brain": "test"}));
            loop {
                let Message::Text(text) = ws.read().unwrap() else { continue };
                let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                if v["type"] == ev::INPUT_TEXT_APPEND {
                    let asked = json!({"confirm_id": "k", "cmd_id": "c_1", "summary": "click 1 1", "countdown_s": 60});
                    say(&mut ws, ev::SAY, &json!({"text": "before"}));
                    say(&mut ws, ev::CONFIRM_REQUEST, &asked);
                    say(&mut ws, ev::SAY, &json!({"text": "during"}));
                } else if v["type"] == ev::CONFIRM_REPLY {
                    std::thread::sleep(Duration::from_millis(500));
                    say(&mut ws, ev::TASK_UPDATED, &json!({"task_id": 1, "state": "done", "title": "test"}));
                    while ws.read().is_ok() {} // until the client has gone
                    return v["data"]["approved"] == true;
                }
            }
        });
        (url, brain)
    }

    #[test]
    fn waiting_for_an_answer_does_not_use_up_the_task_time() {
        let run = |confirmer: Option<Confirmer>| {
            let (url, brain) = asking_brain();
            let a = parse_args(&s(&["--fake", "--brain", &url, "--text", "hi", "--seconds", "1"])).unwrap();
            let ran = run_asking("test", &a, fakes::backends(None).0, RunHooks::fake(), confirmer, |_| ());
            (ran, brain.join().unwrap())
        };
        let slow = |answer: bool| -> Option<Confirmer> {
            Some(Box::new(move |r, _| {
                assert_eq!(r.summary, "click 1 1");
                std::thread::sleep(Duration::from_secs(2));
                answer
            }))
        };
        assert_eq!(run(slow(true)), (Ok(Ended::Done), true));
        assert_eq!(run(slow(false)), (Ok(Ended::Done), false));
        assert_eq!(run(None), (Ok(Ended::Done), false), "nobody to ask: refused");
    }

    fn failure(outcome: Outcome) -> (Kind, String) {
        let f = outcome.unwrap_err();
        (f.kind, f.why)
    }

    fn event(brain: &mut MemTransport, kind: &str, data: serde_json::Value) {
        brain.send_text(encode(kind, Some("s_1"), 1.0, 50, &data)).unwrap();
    }

    fn until_the_end(c: &mut Client<MemTransport>, asked: &Asked, step: u64) -> Outcome {
        wait_for_task(c, Duration::MAX, asked, ticking(step), &mut |_| ())
    }

    #[test]
    fn without_seconds_a_run_lasts_until_the_task_ends() {
        assert_eq!(parse_args(&s(&["--text", "hi"])).unwrap().seconds, None);
        assert_eq!(parse_args(&s(&["--text", "hi", "--seconds", "7"])).unwrap().seconds, Some(7));
        let (mut c, mut brain, _) = flaky(&[]);
        // Hours of work: a word from the brain now and then, and the end.
        for _ in 0..40 {
            task(&mut brain, "active");
        }
        task(&mut brain, "done");
        assert_eq!(until_the_end(&mut c, &Asked::default(), 200_000), Ok(Ended::Done));
    }

    /// A brain whose model thinks for longer than the limit answers the pings,
    /// and its task ends well. One that hangs ends a run without a cap.
    #[test]
    fn a_silent_brain_ends_a_run_without_a_cap() {
        for hangs in [false, true] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("ws://{}{}", listener.local_addr().unwrap(), crate::protocol::SESSION_PATH);
            let (over, wait) = std::sync::mpsc::channel::<()>();
            let brain = std::thread::spawn(move || {
                use tungstenite::Message;
                let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
                let said = |ws: &mut tungstenite::WebSocket<std::net::TcpStream>, kind: &str, data| {
                    ws.send(Message::text(encode(kind, Some("s_1"), 1.0, 1, &data))).unwrap()
                };
                ws.read().unwrap();
                said(&mut ws, ev::SESSION_CREATED, json!({"session": "s_1", "brain": "test"}));
                said(&mut ws, ev::TASK_UPDATED, json!({"task_id": 1, "state": "active", "title": "test"}));
                ws.get_ref().set_read_timeout(Some(Duration::from_millis(20))).unwrap();
                let began = Instant::now();
                while began.elapsed() < Duration::from_secs(if hangs { 2 } else { 6 }) {
                    let _ = ws.read(); // answers the pings
                }
                if !hangs {
                    said(&mut ws, ev::TASK_UPDATED, json!({"task_id": 1, "state": "done", "title": "test"}));
                }
                let _ = wait.recv(); // connected, and reads no more
            });
            let a = parse_args(&s(&["--fake", "--brain", &url, "--text", "hi"])).unwrap();
            let pings = Pings { every: Duration::from_millis(200), limit: Duration::from_secs(3) };
            let ran = run_watched("test", &a, fakes::backends(None).0, RunHooks::fake(), None, |_| (), pings);
            drop(over);
            brain.join().unwrap();
            if hangs {
                assert_eq!(failure(ran), (Kind::Silent, "the brain stopped answering".into()));
            } else {
                assert_eq!(ran, Ok(Ended::Done));
            }
        }
    }

    #[test]
    fn an_error_before_any_task_ends_the_run_with_its_reason() {
        let no_key = json!({"code": "missing_key", "message": "No key for OpenAI."});
        let (mut c, mut brain, _) = flaky(&[]);
        event(&mut brain, ev::ERROR, no_key.clone());
        let ended = failure(until_the_end(&mut c, &Asked::default(), 500));
        assert_eq!(ended, (Kind::Error, "the brain did not take the request: No key for OpenAI.".into()));
        // With a task the error is news of that task: its end follows.
        for (end, outcome) in [
            ("done", Ok(Ended::Done)),
            ("stopped", Err(Failure::new(Kind::Stopped, "task stopped: No key for OpenAI."))),
        ] {
            for error_first in [false, true] {
                let (mut c, mut brain, _) = flaky(&[]);
                if error_first {
                    event(&mut brain, ev::ERROR, no_key.clone());
                }
                task(&mut brain, "active");
                if !error_first {
                    event(&mut brain, ev::ERROR, no_key.clone());
                }
                task(&mut brain, end);
                assert_eq!(until_the_end(&mut c, &Asked::default(), 1000), outcome, "{error_first}");
            }
        }
    }

    fn task_of(brain: &mut MemTransport, id: u32, state: &str) {
        event(brain, ev::TASK_UPDATED, json!({"task_id": id, "state": state, "title": "test"}));
    }

    #[test]
    fn only_the_requests_own_task_ends_the_run() {
        // The model adds a task and finishes it; the request's own goes on.
        for (sub, end, outcome) in [
            ("done", "done", Ok(Ended::Done)),
            ("stopped", "done", Ok(Ended::Done)),
            ("done", "stopped", Err(Failure::new(Kind::Stopped, "task stopped"))),
        ] {
            let (mut c, mut brain, _) = flaky(&[]);
            task_of(&mut brain, 7, "active");
            task_of(&mut brain, 8, "queued");
            task_of(&mut brain, 8, sub);
            event(&mut brain, ev::SAY, json!({"text": "still at it"}));
            task_of(&mut brain, 7, end);
            assert_eq!(until_the_end(&mut c, &Asked::default(), 100), outcome, "{sub} {end}");
            assert_eq!(c.said, ["still at it"]);
        }
        // The request's own is done first: what the model left open does not matter.
        let (mut c, mut brain, _) = flaky(&[]);
        for (id, state) in [(7, "active"), (8, "queued"), (7, "done"), (8, "stopped")] {
            task_of(&mut brain, id, state);
        }
        assert_eq!(until_the_end(&mut c, &Asked::default(), 100), Ok(Ended::Done));
    }

    /// The model may call the request's task done and go on working.
    #[test]
    fn a_task_called_done_while_the_brain_works_does_not_end_the_run() {
        let (mut c, mut brain, _) = flaky(&[]);
        let label = |brain: &mut MemTransport, l: &str| event(brain, ev::LABEL_UPDATED, json!({"label": l}));
        task_of(&mut brain, 7, "active");
        label(&mut brain, "Thinking");
        task_of(&mut brain, 7, "done");
        label(&mut brain, "Working");
        event(&mut brain, ev::SAY, json!({"text": "still at it"}));
        label(&mut brain, "Listening");
        assert_eq!(until_the_end(&mut c, &Asked::default(), 100), Ok(Ended::Done));
        assert_eq!(c.said, ["still at it"]);
        // A stop then: the label comes first, the word about the task after it.
        for idle in ["Paused", "Listening"] {
            let (mut c, mut brain, _) = flaky(&[]);
            task_of(&mut brain, 7, "active");
            label(&mut brain, "Working");
            task_of(&mut brain, 7, "done");
            label(&mut brain, idle);
            task_of(&mut brain, 7, "stopped");
            assert_eq!(failure(until_the_end(&mut c, &Asked::default(), 20)).0, Kind::Stopped, "{idle}");
        }
    }

    /// The brain tells a done task again when it gets a note, and it may get
    /// two: what the model said, and that lines written twice ran once.
    #[test]
    fn a_done_task_told_again_with_two_notes_is_done_once() {
        for noted_early in [false, true] {
            let (mut c, mut brain, _) = flaky(&[]);
            let label = |brain: &mut MemTransport, l: &str| event(brain, ev::LABEL_UPDATED, json!({"label": l}));
            let done = |brain: &mut MemTransport, notes: &[&str]| {
                event(brain, ev::TASK_UPDATED, json!({"task_id": 7, "state": "done", "title": "test", "notes": notes}));
            };
            task_of(&mut brain, 7, "active");
            label(&mut brain, "Working");
            if noted_early {
                // The model called it done and went on.
                done(&mut brain, &[]);
                event(&mut brain, ev::SAY, json!({"text": "still at it"}));
            }
            done(&mut brain, &["Moved twice.", "(the actions it wrote a second time were not run again)"]);
            label(&mut brain, "Listening");
            assert_eq!(until_the_end(&mut c, &Asked::default(), 100), Ok(Ended::Done), "{noted_early}");
            assert_eq!(c.said.len(), usize::from(noted_early), "nothing before the end is lost");
        }
    }

    /// The task was to close the app. The brain calls it done, but its model
    /// takes longer for its last words than the run waits after the app.
    #[test]
    fn a_done_task_that_closed_the_app_is_done() {
        let (transport, mut brain) = mem_pair();
        let (backends, h) = fakes::backends(Some(FAKE_TARGET));
        let mut c = Client::new(private_scope(), transport, backends);
        c.capture_once().unwrap();
        task_of(&mut brain, 7, "active");
        event(&mut brain, ev::LABEL_UPDATED, json!({"label": "Working"}));
        task_of(&mut brain, 7, "done");
        h.alive.borrow_mut().clear();
        assert_eq!(until_the_end(&mut c, &Asked::default(), 1000), Ok(Ended::Done));
    }

    fn private_scope() -> ClientConfig {
        let mut cfg = ClientConfig::new("test");
        cfg.scope = CaptureScope::Private { display: 1, binding: FAKE_TARGET, name: "Fixture".into() };
        cfg
    }

    #[test]
    fn a_stopped_connection_check_did_not_pass() {
        let (url, _brain) = asking_brain();
        let a = parse_args(&s(&["--fake", "--brain", &url])).unwrap();
        let hooks = RunHooks::fake();
        hooks.stop.raise();
        assert_eq!(run_asking("test", &a, fakes::backends(None).0, hooks, None, |_| ()), Ok(Ended::ByPerson));
    }

    /// Ctrl+C, or output that nobody reads: the brain is told, and nothing stays held.
    #[test]
    fn a_raised_stop_ends_the_run_like_esc_twice() {
        let (url, brain) = asking_brain();
        let a = parse_args(&s(&["--fake", "--brain", &url, "--text", "hi"])).unwrap();
        let hooks = RunHooks::fake();
        let (stop, mut out) = (hooks.stop.clone(), Vec::new());
        let confirmer: Confirmer = Box::new(|_, stopped| {
            assert!(stopped(), "a question sees it at once");
            true
        });
        let ran = run_asking("test", &a, fakes::backends(None).0, hooks, Some(confirmer), |l| {
            if l == "say: before" {
                stop.raise();
            }
            out.push(l);
        });
        assert_eq!(ran, Ok(Ended::ByPerson));
        assert_eq!(out.last().unwrap(), "stopped by you");
        drop(brain); // it may have had no answer
    }

    #[test]
    fn a_task_that_ends_at_a_refused_step_says_so() {
        for (answer, more, kind) in [(false, false, Kind::Refused), (true, false, Kind::Stopped), (false, true, Kind::Stopped)] {
            let (mut c, mut brain, _) = flaky(&[]);
            c.capture_once().unwrap();
            let asked = Asked::default();
            asked.refused.set(!answer);
            task(&mut brain, "active");
            event(&mut brain, ev::CONFIRM_REQUEST, json!({"confirm_id": "k", "cmd_id": "c_1", "summary": "press #1", "countdown_s": 60}));
            if more {
                // It went on another way after the no.
                event(&mut brain, ev::COMMANDS, json!({"cmds": [{"cmd_id": "c_2", "line": "click 10 10", "frame_seq": 1}]}));
            }
            event(&mut brain, ev::ERROR, json!({"code": "denied", "message": "Task stopped: command failed or denied"}));
            task(&mut brain, "stopped");
            let (ended, why) = failure(until_the_end(&mut c, &asked, 1));
            assert_eq!(ended, kind, "{why}");
            let says = if kind == Kind::Refused { "task stopped: a step got no yes: " } else { "task stopped: " };
            assert_eq!(why, format!("{says}command failed or denied"));
        }
    }

    #[test]
    fn each_end_has_its_exit_code() {
        let failed = |kind| Err(Failure::new(kind, "why"));
        assert_eq!(exit_code(Ok(Ended::Done)), 0);
        assert_eq!(exit_code(failed(Kind::Error)), 1);
        assert_eq!(exit_code(Ok(Ended::ByPerson)), 3); // 2: bad arguments
        assert_eq!(exit_code(failed(Kind::Refused)), 4);
        assert_eq!(exit_code(failed(Kind::Stopped)), 5);
        assert_eq!(exit_code(failed(Kind::TimeOver)), 6);
        assert_eq!(exit_code(failed(Kind::Silent)), 7);
    }

    #[test]
    fn lines_are_printed_as_they_come() {
        let (mut c, mut brain, _) = flaky(&[]);
        c.capture_once().unwrap();
        let cmd = |n: u32| json!({"cmds": [{"cmd_id": format!("c_{n}"), "line": "click 10 10", "frame_seq": 1}]});
        event(&mut brain, ev::SAY, json!({"text": "one"}));
        event(&mut brain, ev::COMMANDS, cmd(1));
        event(&mut brain, ev::SAY, json!({"text": "two"}));
        let (mut lines, mut calls) = (Lines::default(), Vec::new());
        // The task has not ended: the time is over first.
        let over = wait_for_task(&mut c, Duration::from_secs(3), &Asked::default(), ticking(100), &mut |c| {
            let new = lines.new_ones(c);
            if !new.is_empty() {
                calls.push(new);
            }
        });
        assert_eq!(failure(over).0, Kind::TimeOver);
        assert_eq!(calls, [["say: one"], ["c_1 ok=true "], ["say: two"]], "one call each, in their order");
        assert!(lines.new_ones(&c).is_empty(), "each once");
        // More in one batch than the session keeps.
        let many: Vec<_> = (0..1002).map(|i| json!({"cmd_id": format!("d_{i}"), "line": "click 10 10", "frame_seq": 1})).collect();
        event(&mut brain, ev::COMMANDS, json!({"cmds": many}));
        c.pump(Duration::from_secs(5)).unwrap();
        let new = lines.new_ones(&c);
        assert_eq!((new.len(), new[0].as_str()), (1001, "earlier output is not shown: 2 result(s), 0 sentence(s)"));
    }

    /// What came before a question is on the screen before it, and nothing
    /// comes between it and its answer.
    #[test]
    fn no_line_is_printed_while_a_question_waits() {
        let order = Rc::new(RefCell::new(Vec::new()));
        let (url, brain) = asking_brain();
        let a = parse_args(&s(&["--fake", "--brain", &url, "--text", "hi"])).unwrap();
        let (asked, printed) = (order.clone(), order.clone());
        let confirmer: Confirmer = Box::new(move |_, _| {
            asked.borrow_mut().push("question".to_string());
            std::thread::sleep(Duration::from_millis(500)); // "during" arrives meanwhile
            asked.borrow_mut().push("answer".to_string());
            true
        });
        let ran = run_asking("test", &a, fakes::backends(None).0, RunHooks::fake(), Some(confirmer), |l| printed.borrow_mut().push(l));
        assert_eq!(ran, Ok(Ended::Done));
        assert!(brain.join().unwrap());
        assert_eq!(order.borrow()[1..], ["say: before", "question", "answer", "say: during"]);
    }

    #[test]
    fn background_without_an_app_is_refused_at_start() {
        let e = parse_args(&s(&["--mode", "background", "--text", "hi"])).unwrap_err();
        assert_eq!(e, "Background needs one app: add --private NAME");
        for mode in ["dry-run", "guide"] {
            assert!(parse_args(&s(&["--mode", mode, "--text", "hi"])).is_ok());
        }
    }

    #[test]
    fn dry_run_is_the_default_and_drive_is_refused() {
        let a = parse_args(&s(&["--fake", "--text", "hi"])).unwrap();
        assert_eq!(
            (a.mode, a.fake, a.brain.as_str()),
            (Mode::DryRun, true, DEFAULT_BRAIN_URL)
        );
        assert!(parse_args(&s(&["--text", "  "])).is_err());
        assert!(parse_args(&s(&["--mode", "drive"])).is_err());
        assert!(parse_args(&s(&["--mode"])).is_err());
        assert!(parse_args(&s(&["--bogus"])).is_err());
        assert_eq!(
            parse_args(&s(&["--mode", "background", "--private", "FixtureApp"]))
                .unwrap()
                .private
                .as_deref(),
            Some("FixtureApp")
        );
    }
}
