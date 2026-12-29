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
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::backend::Backends;
use crate::fakes;
use crate::looks::Looks;
use crate::privacy::{CaptureScope, TargetBinding, private_display};
use crate::protocol::{BrainEvent, DEFAULT_BRAIN_URL, Mode};
use crate::safety::ConfirmPolicy;
use crate::session::{Client, ClientConfig, Confirmer, UserMonitor};
use crate::transport::{Transport, WsTransport};

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub brain: String,
    pub text: Option<String>,
    pub mode: Mode,
    pub private: Option<String>,
    pub fake: bool,
    pub seconds: u64,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        brain: DEFAULT_BRAIN_URL.into(),
        text: None,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: 30,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--brain" => a.brain = value()?,
            "--text" => a.text = Some(value()?),
            "--mode" => a.mode = Mode::parse(&value()?).ok_or("mode is dry-run, background, guide or drive")?,
            "--private" => a.private = Some(value()?),
            "--seconds" => a.seconds = value()?.parse().map_err(|_| "seconds must be a number")?,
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

/// The binaries' exit code for a run: 0 when the task finished (or there was
/// no task, only a connection check), 1 with the reason on stderr otherwise.
/// Lines already went to stdout, so a failed task still shows its results.
pub fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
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
}

impl RunHooks {
    /// The hooks of a `--fake` run: the fake target and no user input.
    pub fn fake() -> Self {
        RunHooks {
            target: FAKE_TARGET,
            user_events: Box::new(Vec::new),
        }
    }
}

/// Connect, send one request, answer the brain until the task ends or time is up.
/// A timeout or a task the brain stopped is an error; its lines are dropped
/// (the binaries use [`run_with_output`], which prints them first).
pub fn run(client_name: &str, a: &Args, backends: Backends) -> Result<Vec<String>, String> {
    run_with(client_name, a, backends, RunHooks::fake())
}

/// [`run`] with a real target and a user-input monitor.
pub fn run_with(client_name: &str, a: &Args, backends: Backends, hooks: RunHooks) -> Result<Vec<String>, String> {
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
) -> Result<(), String> {
    run_asking(client_name, a, backends, hooks, None, output)
}

/// [`run_with_output`] with someone to ask: `confirmer` answers each step the
/// brain wants a yes for (None: every one is refused). The time a question
/// waits is the person's and does not count as the run's.
pub fn run_asking(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    confirmer: Option<Confirmer>,
    mut output: impl FnMut(String),
) -> Result<(), String> {
    // Don't submit a task the client would abandon at once.
    if a.text.is_some() && a.seconds == 0 {
        return Err(TASK_TIMEOUT.into());
    }
    let mut cfg = ClientConfig::new(client_name);
    cfg.mode = a.mode;
    if confirmer.is_some() {
        cfg.confirm = ConfirmPolicy::Ask;
    }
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
    let t = WsTransport::connect(&a.brain, Duration::from_secs(5))?;
    let mut c = Client::new(cfg, t, backends);
    c.set_user_monitor(hooks.user_events);
    let waited = Rc::new(Cell::new(Duration::ZERO));
    if let Some(mut confirmer) = confirmer {
        let waited = waited.clone();
        c.set_confirmer(Box::new(move |request, stop| {
            let asked = Instant::now();
            let approved = confirmer(request, stop);
            waited.set(waited.get() + asked.elapsed());
            approved
        }));
    }
    let created = c.start(Duration::from_secs(5))?;
    output(format!("session {} with {}", created.session, created.brain));
    let outcome = ask(&mut c, a.text.as_deref(), Duration::from_secs(a.seconds), &waited)?;
    // Exit: let go of anything the agent still holds (the Drop does it too,
    // for error paths; this one reports what was released).
    let released = c.release_input();
    // The session keeps the newest ones only.
    let (results, said) = c.dropped();
    if results > 0 || said > 0 {
        output(format!("earlier output is not shown: {results} result(s), {said} sentence(s)"));
    }
    for r in &c.results {
        output(format!(
            "{} ok={} {}",
            r.cmd_id,
            r.ok,
            r.error.as_deref().unwrap_or_default()
        ));
    }
    for s in &c.said {
        output(format!("say: {s}"));
    }
    if c.stopped() {
        output("stopped: Esc pressed twice".into());
    }
    if !released.is_empty() {
        output(format!("released: {}", released.join(", ")));
    }
    outcome
}

/// Send the request with the first picture, and wait for its task. The outer
/// error: the request did not go out. `waited`: how long questions have waited
/// for the person so far; it does not use up `budget`.
fn ask<T: Transport>(
    c: &mut Client<T>,
    text: Option<&str>,
    budget: Duration,
    waited: &Cell<Duration>,
) -> Result<Result<(), String>, String> {
    let start = Instant::now();
    first_frame(c, || start.elapsed())?;
    // A stop ends the look it falls into, which is no failure of the look.
    c.poll_user()?;
    match text {
        None => Ok(Ok(())), // a connection check
        Some(_) if c.stopped() => Ok(Ok(())), // Esc twice before the request went out
        Some(text) => {
            c.send_text(text)?;
            let (start, before) = (Instant::now(), waited.get());
            let ran = || start.elapsed().saturating_sub(waited.get().saturating_sub(before));
            Ok(wait_for_task(c, budget, ran))
        }
    }
}

/// Answer the brain until the task ends. `Ok` when it is done or the user
/// pressed Esc twice (their own stop, reported as a line); an error when the
/// brain stopped it or `budget` ran out. Polls take the remaining budget, so a
/// huge `--seconds` never overflows an `Instant`. When the app of Private mode
/// exits, the task may have been to close it: the brain gets [`AFTER_CLOSE`]
/// to say so, and nothing is looked at any more.
fn wait_for_task<T: Transport>(
    c: &mut Client<T>,
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
) -> Result<(), String> {
    let mut captures = Captures::default();
    // When the app was found to have exited.
    let mut closed: Option<Duration> = None;
    loop {
        let now = elapsed();
        if now >= budget {
            break;
        }
        c.poll_user()?;
        if c.stopped() {
            return Ok(());
        }
        let done = c.results_mark();
        let wait = if closed.is_some() { PUMP.min(budget - now) } else { captures.wait(now, budget) };
        let event = c.pump(wait)?;
        if c.stopped() {
            return Ok(()); // Esc twice while a batch ran
        }
        if let Some(BrainEvent::TaskUpdated(t)) = event {
            match t.state.as_str() {
                "done" => return Ok(()),
                "stopped" => return Err("task stopped".into()),
                _ => {}
            }
        }
        // A read can cross both the refresh interval and the task timeout.
        let now = elapsed();
        if now >= budget {
            break;
        }
        if let Some(since) = closed {
            if now.saturating_sub(since) >= AFTER_CLOSE {
                break;
            }
            continue;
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
    Err(if closed.is_some() { TARGET_CLOSED } else { TASK_TIMEOUT }.into())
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
            let outcome = wait_for_task(&mut c, budget, || clock.next().unwrap_or(budget));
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
            wait_for_task(&mut c, Duration::from_secs(60), ticking(300)),
            Ok(())
        );
        assert!(*grabs.borrow() >= 2, "looked again after the failure");
        assert_eq!(c.log.iter().filter(|l| l.contains("the window moved")).count(), 1);
    }

    #[test]
    fn a_screen_that_stays_unreadable_ends_the_run_after_a_while() {
        let (mut c, _brain, grabs) = flaky(&["no window"; 1000]);
        let e = wait_for_task(&mut c, Duration::from_secs(600), ticking(300)).unwrap_err();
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
            wait_for_task(&mut c, Duration::from_secs(600), ticking(300)),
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
            let outcome = ask(&mut c, Some("open the file"), Duration::from_millis(1), &Cell::default()).unwrap();
            assert_eq!(outcome, if stops { Ok(()) } else { Err(TASK_TIMEOUT.into()) });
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
            let ended = wait_for_task(&mut c, Duration::from_secs(30), ticking(300));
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
            let ended = wait_for_task(&mut c, Duration::from_secs(60), || {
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
        assert_eq!(wait_for_task(&mut c, Duration::from_secs(60), ticking(60)), Ok(()));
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
        assert_eq!(wait_for_task(&mut c, Duration::from_secs(60), ticking(60)), Ok(()));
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
                    say(&mut ws, ev::CONFIRM_REQUEST, &asked);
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
        assert_eq!(run(slow(true)), (Ok(()), true));
        assert_eq!(run(slow(false)), (Ok(()), false));
        assert_eq!(run(None), (Ok(()), false), "nobody to ask: refused");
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
