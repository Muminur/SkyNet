//! When a change (Settings, a key, the mode, Background's app) reaches the
//! running session. A new session ends what the old one is doing, so:
//!
//! - nothing is started before the disclosure is accepted;
//! - a change the session does not use (the theme, launch at login) starts
//!   nothing;
//! - while a task runs, a change waits until the task ends or is stopped;
//! - except one that takes something away from SkyNet (a less powerful mode,
//!   confirmations turned on, a key in use removed, Live's permission taken
//!   back while Live is on): that one applies at once and ends the task, so
//!   SkyNet never goes on against what the person just said.
//!
//! `main.rs` tells it the session's events and starts the sessions.

use std::time::{Duration, Instant};

use crate::live::Company;
use crate::pill::Pill;
use crate::session::{Event, Target};
use crate::{Settings, disclosure, history, providers, targets};

/// What a session was started with (`used`): the brain's environment, the
/// target, and Live's model with its permission while Live is on.
type Used<'a> = (Vec<(String, String)>, Target, Option<(&'a str, bool)>);

/// After the task ended, how long its last reports get before the waiting
/// change starts a new session.
pub const SETTLE: Duration = Duration::from_secs(1);

/// After Stop, how long the brain gets to say the task stopped. A brain that
/// does not answer never keeps a change waiting.
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// A request just sent counts as running this long, until the brain says so.
pub const ASKED: Duration = Duration::from_secs(15);

/// Asked, talked or Live before the disclosure is accepted.
pub const SETUP_FIRST: &str = "Finish setup first. SkyNet shares nothing until you have agreed to what it shares.";

/// Asked, talked or Live while a change waits for the running task.
pub const WAITS_FIRST: &str =
    "Your last change starts when the running task ends, so nothing new is sent before that. Press Stop to end the task now.";

/// Asked while the brain is not there: the request stays in the ask field.
pub const NOT_SENT: &str =
    "SkyNet is not connected to its brain right now, so your request was not sent. Try again in a moment.";

/// Asked while SkyNet's brain starts for the first time: it stays there too.
pub const STARTING: &str = "SkyNet is still starting, so your request was not sent. Try again in a moment.";

/// Try it while a task runs: it would end that task.
pub const TRY_LATER: &str = "SkyNet is working on a task. Wait for it or press Stop, then try it.";

/// What changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why<'a> {
    /// Settings or the mode: compared with what the session runs with.
    Saved,
    /// Background's app was picked, maybe the same one again: the session
    /// binds the instance that runs now.
    AppPicked,
    KeySaved,
    /// The key with this environment name was removed.
    KeyRemoved(&'a str),
}

/// What happens with a change.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// The disclosure is not accepted: open setup, start nothing.
    Setup,
    /// Nothing the session uses changed: it goes on as it is.
    Keep,
    /// Start a session with it. `stopped`: this ends a running task, and what
    /// the person is told about it.
    Now { stopped: Option<String> },
    /// It starts when the running task ends (`Changes::due`), and what the
    /// person is told.
    Wait(String),
}

impl Step {
    /// What the person is told about it, if anything.
    pub fn note(&self) -> Option<&str> {
        match self {
            Step::Setup => Some("SkyNet starts once setup is finished."),
            Step::Wait(note) | Step::Now { stopped: Some(note) } => Some(note),
            Step::Keep | Step::Now { stopped: None } => None,
        }
    }

    /// Ends the running task when this change does, as the person's Stop
    /// would: before the new session is asked for, since the session's thread
    /// takes no command while it works through a batch. The new session
    /// starts with the stop cleared (`session::run`, `Cmd::Prepare`).
    pub fn end_task(&self, pill: &Pill) {
        if matches!(self, Step::Now { stopped: Some(_) }) {
            pill.stop();
        }
    }
}

#[derive(Debug, Default)]
pub struct Changes {
    /// What the session was started with.
    running: Option<Settings>,
    /// It has no connection (`offline`), or Background's app is not there.
    down: bool,
    offline: bool,
    /// The brain has answered since SkyNet started.
    met: bool,
    busy: bool,
    asked: Option<Instant>,
    /// When the last task ended.
    ended: Option<Instant>,
    stopped: Option<Instant>,
    /// A key changed or the app was picked since the session started: the
    /// same settings start a new one all the same.
    again: bool,
    /// The app was picked: the new session binds it afresh.
    picked: bool,
    waiting: Option<Settings>,
    /// What the person was told about the last change that waited.
    note: String,
}

impl Changes {
    /// The settings are `s` now, because of `why`; `live`: Live is on.
    pub fn change(&mut self, s: &Settings, why: Why, live: bool, now: Instant) -> Step {
        if disclosure::needed(s.disclosure) {
            self.waiting = None;
            return Step::Setup;
        }
        self.again |= why != Why::Saved;
        self.picked |= why == Why::AppPicked;
        let Some(running) = self.running.as_ref() else { return Step::Now { stopped: None } };
        if !self.again && !self.down && used(running, live) == used(s, live) {
            self.waiting = None; // changed back before it was applied
            return Step::Keep;
        }
        if !self.working(now) {
            return Step::Now { stopped: None };
        }
        if withdraws(running, s, why, live) {
            return Step::Now { stopped: Some(stopped_note(running, s)) };
        }
        let note = waits_note(running, s);
        self.waiting = Some(s.clone());
        self.note = note.clone();
        Step::Wait(note)
    }

    /// `message` without what it says about waiting, once that is over.
    pub fn after_wait(&self, message: &str) -> String {
        message.lines().filter(|l| *l != self.note && *l != WAITS_FIRST).collect::<Vec<_>>().join("\n")
    }

    /// A key was saved in setup, which starts the session when it closes.
    pub fn key_changed(&mut self) {
        self.again = true;
    }

    /// A session was started (setup, run again, may be changing it).
    pub fn has_session(&self) -> bool {
        self.running.is_some()
    }

    /// A session with `s` is being started. True when Background's app was
    /// picked since the last one: it is bound afresh (`Binding::forget`).
    pub fn started(&mut self, s: &Settings) -> bool {
        let picked = self.picked;
        // (Offline until it is there again: a request is not lost meanwhile.)
        let (offline, met) = (self.offline, self.met);
        *self = Changes { running: Some(s.clone()), offline, met, ..Changes::default() };
        picked
    }

    /// A request was sent to the session.
    pub fn asked(&mut self, now: Instant) {
        self.asked = Some(now);
        self.stopped = None;
    }

    /// The request turned out not to be one (a tap of the talk keys).
    pub fn not_asked(&mut self) {
        self.asked = None;
    }

    /// A task runs, or a request was just sent.
    pub fn working(&self, now: Instant) -> bool {
        self.busy || self.asked.is_some_and(|at| now.duration_since(at) < ASKED)
    }

    /// The session has no brain right now.
    pub fn offline(&self) -> bool {
        self.offline || !self.met
    }

    /// Why a request would be lost now, if so: no brain to take it, or its
    /// very first start is still on its way (and may fail).
    pub fn not_sent(&self) -> Option<&'static str> {
        self.offline().then_some(if self.offline { NOT_SENT } else { STARTING })
    }

    /// Why nothing may be sent under `s` now, if so.
    pub fn blocked(&self, s: &Settings, now: Instant) -> Option<&'static str> {
        if disclosure::needed(s.disclosure) {
            return Some(SETUP_FIRST);
        }
        (self.waiting.is_some() && self.working(now)).then_some(WAITS_FIRST)
    }

    /// The waiting change, once the task it waited for is over. `at_once`: a
    /// new request comes, so without the pause after the task (`SETTLE`).
    pub fn due(&mut self, now: Instant, at_once: bool) -> Option<Settings> {
        self.waiting.as_ref()?;
        let since = |at: Option<Instant>, wait| at.is_none_or(|at| now.duration_since(at) >= wait);
        let over = if self.working(now) {
            self.stopped.is_some() && since(self.stopped, STOP_GRACE)
        } else {
            at_once || since(self.ended, SETTLE)
        };
        if over { self.waiting.take() } else { None }
    }

    /// The session's events: is it there, and does it work on something?
    pub fn on_event(&mut self, e: &Event, now: Instant) {
        self.met |= matches!(e, Event::Connected { .. } | Event::TargetMissing { .. });
        match e {
            Event::Connected { .. } => {
                // (A request sent meanwhile waited for this: it runs now.)
                (self.down, self.offline, self.busy) = (false, false, false);
            }
            Event::Disconnected(_) => {
                (self.down, self.offline) = (true, true);
                self.set_busy(false, now);
            }
            Event::TargetMissing { .. } => {
                (self.down, self.offline) = (true, false);
                self.set_busy(false, now);
            }
            Event::Tasks(rows) => {
                if rows.iter().any(|r| r.state == "active") {
                    self.set_busy(true, now);
                } else if self.busy {
                    self.set_busy(false, now);
                }
            }
            // The brain's own words for working and idle. Only these: a task
            // the model left open must not count as running for ever.
            Event::Label(l) => match l.as_str() {
                "Thinking" | "Working" | "Acting" | "Waiting for you" => self.set_busy(true, now),
                "Listening" | "Paused" | "Stopped" => self.set_busy(false, now),
                _ => {}
            },
            Event::Stopped => self.stopped = Some(now),
            Event::Error(_) | Event::Note(_) | Event::NotSent(_) => self.asked = None,
            _ => {}
        }
    }

    fn set_busy(&mut self, busy: bool, now: Instant) {
        if self.working(now) && !busy {
            self.ended = Some(now);
        }
        if busy && !self.busy && self.asked.is_none() {
            self.stopped = None; // something new since that Stop
        }
        self.asked = None;
        self.busy = busy;
    }
}

/// What the session and its brain are started with, keys aside. Live is
/// started with the microphone and whether it speaks, too.
fn used(s: &Settings, live: bool) -> Used<'_> {
    let mut t = Target::for_settings(s, String::new());
    // Drive's consent matters to a session in Drive only.
    t.drive_consent &= s.mode == "drive";
    (s.brain_env(), t, live.then_some((s.mic_device.as_str(), s.speak_replies)))
}

/// How much SkyNet may do under `s`: nothing without Background's app, a plan,
/// drawings, one app, everything.
fn power(s: &Settings) -> usize {
    match s.mode.as_str() {
        "drive" if s.drive_allowed() => 4,
        "background" if s.mode_problem().is_none() => 3,
        "guide" => 2,
        "background" => 0,
        _ => 1,
    }
}

/// The change takes something away from the running session: it cannot wait.
fn withdraws(running: &Settings, s: &Settings, why: Why, live: bool) -> bool {
    let key_in_use = match why {
        Why::KeyRemoved(env) => [&running.provider, &running.decider, &running.stt, &running.live_provider]
            .into_iter()
            .any(|spec| providers::key_for(spec).is_some_and(|k| k.env == env)),
        _ => false,
    };
    let live_taken_back = live
        && Company::of(&running.live_provider).is_some_and(|c| {
            (running.live_agreed_to(c) && !s.live_agreed_to(c)) || (c.allowed(running) && !c.allowed(s))
        });
    power(s) < power(running) || (s.confirmations && !running.confirmations) || key_in_use || live_taken_back
}

fn waits_note(running: &Settings, s: &Settings) -> String {
    if running.mode != s.mode {
        format!(
            "The running task goes on in {}. {} starts when it ends, or when you press Stop.",
            history::mode_word(&running.mode),
            history::mode_word(&s.mode)
        )
    } else if s.mode == "background" && running.app != s.app {
        format!(
            "The running task goes on in {}. SkyNet moves to {} when it ends, or when you press Stop.",
            targets::label(&running.app),
            targets::label(&s.app)
        )
    } else {
        "SkyNet is working on a task. This change starts when the task ends, or when you press Stop.".into()
    }
}

fn stopped_note(running: &Settings, s: &Settings) -> String {
    if running.mode != s.mode {
        format!("The running task was stopped: SkyNet is in {} now.", history::mode_word(&s.mode))
    } else {
        "The running task was stopped, so this change applies now.".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::TaskRow;

    fn in_mode(mode: &str) -> Settings {
        Settings {
            disclosure: disclosure::VERSION,
            drive_consent: crate::drive::VERSION,
            mode: mode.into(),
            app: "notepad".into(),
            ..Settings::default()
        }
    }

    fn tasks(state: &str) -> Event {
        Event::Tasks(vec![TaskRow { id: "1".into(), title: "t".into(), state: state.into() }])
    }

    /// A connected session with `s`, working on a task.
    fn working(s: &Settings, now: Instant) -> Changes {
        let mut c = Changes::default();
        c.started(s);
        c.on_event(&Event::Connected { brain: "b".into() }, now);
        c.on_event(&tasks("active"), now);
        c
    }

    fn stops(step: &Step) -> bool {
        matches!(step, Step::Now { stopped: Some(_) })
    }

    #[test]
    fn nothing_starts_or_is_sent_before_the_disclosure_is_accepted() {
        let (mut c, now) = (Changes::default(), Instant::now());
        let fresh = Settings::default();
        for why in [Why::Saved, Why::AppPicked, Why::KeySaved, Why::KeyRemoved("OPENAI_API_KEY")] {
            assert_eq!(c.change(&fresh, why, false, now), Step::Setup, "{why:?}");
        }
        assert_eq!(c.blocked(&fresh, now), Some(SETUP_FIRST));
        let agreed = in_mode("dry-run");
        assert_eq!(c.change(&agreed, Why::Saved, false, now), Step::Now { stopped: None });
        assert_eq!(c.blocked(&agreed, now), None);
    }

    #[test]
    fn what_the_session_does_not_use_starts_nothing() {
        let now = Instant::now();
        let s = in_mode("background");
        for busy in [false, true] {
            let mut c = working(&s, now);
            if !busy {
                c.on_event(&tasks("done"), now);
            }
            let other = Settings {
                theme: "dark".into(),
                mic_device: "{x}".into(),
                speak_replies: true,
                memory: false,
                launch_at_login: true,
                update_auto_check: true,
                drive_consent: 0,
                ..s.clone()
            };
            assert_eq!(c.change(&other, Why::Saved, false, now), Step::Keep, "busy: {busy}");
        }
        // Live on: it opened that microphone, and was told whether to speak.
        for changed in [Settings { mic_device: "{x}".into(), ..s.clone() }, Settings { speak_replies: true, ..s.clone() }] {
            let mut c = working(&s, now);
            c.on_event(&tasks("done"), now);
            assert_eq!(c.change(&changed, Why::Saved, true, now), Step::Now { stopped: None });
        }
        // What it does use starts a new one, at once while nothing runs.
        for changed in [
            Settings { provider: "openai:gpt-6-luna".into(), ..s.clone() },
            Settings { countdown_s: 9, ..s.clone() },
            Settings { app: "calc".into(), ..s.clone() },
            in_mode("drive"),
        ] {
            let mut c = working(&s, now);
            c.on_event(&tasks("done"), now);
            assert_eq!(c.change(&changed, Why::Saved, false, now), Step::Now { stopped: None });
        }
    }

    #[test]
    fn a_change_waits_for_the_running_task_and_then_applies_once() {
        let t0 = Instant::now();
        let mut c = working(&in_mode("dry-run"), t0);
        let next = in_mode("drive");
        let step = c.change(&next, Why::Saved, false, t0);
        let Step::Wait(note) = step else { panic!("{step:?}") };
        assert!(note.contains("goes on in Dry-run") && note.contains("Drive") && note.contains("Stop"), "{note}");
        assert_eq!(c.due(t0 + 60 * SETTLE, false), None, "however long the task takes");
        // What is asked now would run under the old settings.
        assert_eq!(c.blocked(&next, t0), Some(WAITS_FIRST));
        let t1 = t0 + Duration::from_secs(5);
        c.on_event(&tasks("done"), t1);
        assert_eq!(c.blocked(&next, t1), None);
        assert_eq!(c.due(t1, false), None, "the task's last reports first");
        assert_eq!(c.due(t1 + SETTLE, false), Some(next.clone()));
        assert_eq!(c.due(t1 + SETTLE, false), None);
        assert_eq!(c.after_wait(&note), "");
        assert_eq!(c.after_wait(&format!("The model timed out.\n{note}")), "The model timed out.");
        c.started(&next);
        assert_eq!(c.change(&next, Why::Saved, false, t1), Step::Keep);
    }

    #[test]
    fn a_new_request_after_the_task_applies_the_change_first() {
        let t = Instant::now();
        let mut c = working(&in_mode("background"), t);
        let next = Settings { app: "calc".into(), ..in_mode("background") };
        let step = c.change(&next, Why::AppPicked, false, t);
        assert!(matches!(&step, Step::Wait(n) if n.contains("Stop")), "{step:?}");
        assert_eq!(c.due(t, true), None, "never under a running task");
        c.on_event(&tasks("done"), t);
        assert_eq!(c.due(t, true), Some(next.clone()));
        assert!(c.started(&next), "the picked app is bound afresh");
        assert!(!c.started(&next));
    }

    #[test]
    fn a_change_taken_back_before_it_applied_is_dropped() {
        let t = Instant::now();
        let mut c = working(&in_mode("dry-run"), t);
        let step = c.change(&in_mode("drive"), Why::Saved, false, t);
        let note = step.note().unwrap().to_string();
        assert!(matches!(step, Step::Wait(_)));
        assert_eq!(c.change(&in_mode("dry-run"), Why::Saved, false, t), Step::Keep);
        // Nothing waits any more, so the popover does not say so either.
        assert_eq!(c.after_wait(&format!("Opened the file.\n{note}\n{WAITS_FIRST}")), "Opened the file.");
        c.on_event(&tasks("done"), t);
        assert_eq!(c.due(t + SETTLE, false), None);
        // A key saved meanwhile is not dropped with it: the brain has the old one.
        let mut c = working(&in_mode("dry-run"), t);
        assert!(matches!(c.change(&in_mode("dry-run"), Why::KeySaved, false, t), Step::Wait(_)));
        assert!(matches!(c.change(&in_mode("dry-run"), Why::Saved, false, t), Step::Wait(_)));
    }

    #[test]
    fn a_less_powerful_mode_applies_at_once() {
        let t = Instant::now();
        let order = ["dry-run", "guide", "background", "drive"];
        for (i, from) in order.iter().enumerate() {
            for (j, to) in order.iter().enumerate() {
                let step = working(&in_mode(from), t).change(&in_mode(to), Why::Saved, false, t);
                match j.cmp(&i) {
                    std::cmp::Ordering::Less => assert!(stops(&step), "{from} to {to}: {step:?}"),
                    std::cmp::Ordering::Equal => assert_eq!(step, Step::Keep),
                    std::cmp::Ordering::Greater => assert!(matches!(step, Step::Wait(_)), "{from} to {to}: {step:?}"),
                }
            }
        }
        // Background without its app: SkyNet may work nowhere.
        let none = Settings { app: String::new(), ..in_mode("background") };
        assert!(stops(&working(&in_mode("background"), t).change(&none, Why::AppPicked, false, t)));
        // Drive's consent taken back (Settings then falls back to Dry-run).
        let mut back = in_mode("drive");
        back.revoke_drive();
        assert!(stops(&working(&in_mode("drive"), t).change(&back, Why::Saved, false, t)));
    }

    #[test]
    fn what_is_taken_away_applies_at_once() {
        let t = Instant::now();
        let mut s = Settings { confirmations: false, provider: "openai:gpt-6-luna".into(), ..in_mode("drive") };
        s.live_provider = Company::Gemini.spec().into();
        s.agree_live(Company::Gemini);
        s.allow_gemini_live = true;
        let ask = Settings { confirmations: true, ..s.clone() };
        assert!(stops(&working(&s, t).change(&ask, Why::Saved, false, t)), "asks before the next step");
        assert!(matches!(working(&ask, t).change(&s, Why::Saved, false, t), Step::Wait(_)), "turned off can wait");
        assert!(stops(&working(&s, t).change(&s, Why::KeyRemoved("OPENAI_API_KEY"), false, t)));
        assert!(matches!(working(&s, t).change(&s, Why::KeyRemoved("GROQ_API_KEY"), false, t), Step::Wait(_)));
        // Live's permission: at once while Live streams to that company.
        let mut off = s.clone();
        off.set_live_allowed(false, false);
        let mut again = s.clone();
        again.ask_live_again();
        for taken in [off, again] {
            assert!(stops(&working(&s, t).change(&taken, Why::Saved, true, t)));
            assert!(matches!(working(&s, t).change(&taken, Why::Saved, false, t), Step::Wait(_)));
        }
    }

    /// Stop always lets the change through, whatever the brain answers.
    #[test]
    fn a_brain_that_does_not_answer_stop_keeps_nothing_waiting() {
        let t = Instant::now();
        let mut c = working(&in_mode("dry-run"), t);
        let next = in_mode("drive");
        c.change(&next, Why::Saved, false, t);
        c.on_event(&Event::Stopped, t);
        assert_eq!(c.due(t, false), None);
        assert_eq!(c.due(t + STOP_GRACE, false), Some(next));
    }

    #[test]
    fn a_request_just_sent_counts_as_running_for_a_while() {
        let t = Instant::now();
        let mut c = Changes::default();
        c.started(&in_mode("dry-run"));
        c.on_event(&Event::Connected { brain: "b".into() }, t);
        c.asked(t);
        assert!(c.working(t) && !c.working(t + ASKED));
        c.on_event(&Event::Error("No speech heard".into()), t);
        assert!(!c.working(t), "refused: nothing runs");
    }

    #[test]
    fn a_request_sent_while_connecting_still_counts() {
        let t = Instant::now();
        let mut c = Changes::default();
        c.started(&in_mode("dry-run"));
        c.asked(t);
        c.on_event(&Event::Tasks(vec![]), t);
        c.on_event(&Event::Connected { brain: "b".into() }, t);
        assert!(matches!(c.change(&in_mode("drive"), Why::Saved, false, t), Step::Wait(_)));
    }

    #[test]
    fn the_brains_idle_word_ends_a_task_left_open() {
        let t = Instant::now();
        let mut c = working(&in_mode("dry-run"), t);
        c.on_event(&Event::Label("Waiting for you".into()), t);
        assert!(c.working(t));
        c.on_event(&Event::Label("Listening".into()), t);
        assert!(!c.working(t));
        c.on_event(&tasks("queued"), t);
        assert!(!c.working(t), "queued only: nothing runs");
    }

    /// The very first start may take long, and may fail: a request sent into
    /// it would be gone.
    #[test]
    fn nothing_is_sent_before_the_brain_first_answers() {
        let (mut c, t) = (Changes::default(), Instant::now());
        assert_eq!(c.not_sent(), Some(STARTING));
        c.started(&in_mode("dry-run"));
        assert_eq!(c.not_sent(), Some(STARTING));
        c.on_event(&Event::Disconnected("no".into()), t);
        assert_eq!(c.not_sent(), Some(NOT_SENT));
        c.on_event(&Event::Connected { brain: "b".into() }, t);
        assert_eq!(c.not_sent(), None);
        // A new session on a brain that is there: requests queue behind it.
        c.started(&in_mode("guide"));
        assert_eq!(c.not_sent(), None);
    }

    /// Without a connection, Save tries again even with nothing changed.
    #[test]
    fn a_session_that_is_down_is_started_again() {
        let t = Instant::now();
        let s = in_mode("background");
        let missing = Event::TargetMissing { app: "notepad".into(), why: "closed".into() };
        for (down, offline) in [(Event::Disconnected("lost".into()), true), (missing, false)] {
            let mut c = working(&s, t);
            c.on_event(&down, t);
            assert_eq!((c.offline(), c.not_sent()), (offline, offline.then_some(NOT_SENT)));
            assert_eq!(c.change(&s, Why::Saved, false, t), Step::Now { stopped: None });
            c.started(&s);
            assert_eq!(c.offline(), offline, "starting it again is not being there");
            c.on_event(&Event::Connected { brain: "b".into() }, t);
            assert!(!c.offline());
            assert_eq!(c.change(&s, Why::Saved, false, t), Step::Keep);
        }
    }
}
