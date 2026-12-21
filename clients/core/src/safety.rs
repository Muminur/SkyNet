//! Client-side safety: Esc twice stops everything, user input interrupts the
//! agent, the session mode gates every command, and confirmations default to
//! deny. Mirrors `KillSwitch` and `InputArbiter` in the Swift client.

use crate::protocol::Mode;

/// Tag put on every input event the agent posts, so the monitor can tell agent
/// input from the user's. Same value as the Python core and the Swift client.
pub const EVENT_TAG: i64 = 0x05C7_D1FE;

#[derive(Debug, Clone, Default)]
pub struct KillSwitch {
    window_s: f64,
    last_escape: Option<f64>,
    reason: Option<String>,
}

impl KillSwitch {
    pub fn new() -> Self {
        KillSwitch {
            window_s: 1.0,
            last_escape: None,
            reason: None,
        }
    }
    pub fn stopped(&self) -> bool {
        self.reason.is_some()
    }
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
    /// Returns true when this Esc is the second within the window.
    pub fn on_escape(&mut self, t: f64) -> bool {
        if let Some(last) = self.last_escape
            && t - last >= 0.0
            && t - last <= self.window_s
        {
            self.trigger("Esc pressed twice");
            self.last_escape = None;
            return true;
        }
        self.last_escape = Some(t);
        false
    }
    pub fn trigger(&mut self, why: &str) {
        if self.reason.is_none() {
            self.reason = Some(why.to_string());
        }
    }
    pub fn reset(&mut self) {
        self.reason = None;
        self.last_escape = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserEventKind {
    KeyDown { escape: bool },
    KeyUp,
    MouseDown,
    MouseUp,
    MouseMove,
    Scroll,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UserEvent {
    pub kind: UserEventKind,
    /// The tag the OS reports for the event (`EVENT_TAG` for agent input).
    pub tag: i64,
    pub t: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Ignore,
    /// The user took over: NACK pending commands, release held input.
    Interrupt,
    /// Esc twice: stop everything, end Live, release everything.
    KillAll,
}

#[derive(Debug, Clone, Default)]
pub struct InputArbiter {
    pub kill: KillSwitch,
    moves: Vec<f64>,
}

impl InputArbiter {
    pub fn new() -> Self {
        InputArbiter {
            kill: KillSwitch::new(),
            moves: Vec::new(),
        }
    }
    pub fn observe(&mut self, e: UserEvent, agent_busy: bool) -> Decision {
        if e.tag == EVENT_TAG {
            return Decision::Ignore;
        }
        if let UserEventKind::KeyDown { escape: true } = e.kind {
            if self.kill.on_escape(e.t) {
                return Decision::KillAll;
            }
            return if agent_busy {
                Decision::Interrupt
            } else {
                Decision::Ignore
            };
        }
        if !agent_busy {
            return Decision::Ignore;
        }
        match e.kind {
            UserEventKind::KeyDown { .. } | UserEventKind::MouseDown | UserEventKind::Scroll => Decision::Interrupt,
            UserEventKind::MouseMove => {
                self.moves.retain(|t| e.t - t <= 0.25);
                self.moves.push(e.t);
                if self.moves.len() >= 3 {
                    Decision::Interrupt
                } else {
                    Decision::Ignore
                }
            }
            UserEventKind::KeyUp | UserEventKind::MouseUp => Decision::Ignore,
        }
    }
}

/// The person's Stop, raised by the UI at once and looked at between the
/// lines of a batch and inside a line that takes long (the input backends'
/// typing loops), so Stop does not wait for the line in progress. The
/// session clears it when it handles the stop (`Client::cancel`).
#[derive(Debug, Clone, Default)]
pub struct StopFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl StopFlag {
    pub fn raise(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn clear(&self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn raised(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The error of a line the person's Stop ended, or that never ran for it.
pub const STOPPED_BY_USER: &str = "bad_command: stopped by the user";

/// Tells a key press of Esc from the repeats of an Esc that is held down
/// (the system sends more key-downs until it comes up): holding Esc is one
/// press, not "Esc twice".
#[derive(Debug, Clone, Default)]
pub struct EscHold {
    /// When the last key-down of an Esc that has not come up was seen.
    down: Option<f64>,
}

impl EscHold {
    /// The longest wait before a held key repeats (Windows' slowest
    /// setting is about 1 s). A key-down later than this after the last one
    /// is a new press even with no key-up seen: the key came up while another
    /// desktop (the lock screen, UAC) had the keyboard.
    const REPEAT_S: f64 = 1.2;


    /// `e` as the arbiter should see it. A repeat of a held Esc becomes an
    /// ordinary key press: it still counts as the user's input, but never
    /// toward Esc twice. `escape`: `e` is the Esc key, down or up.
    pub fn filter(&mut self, mut e: UserEvent, escape: bool) -> UserEvent {
        if !escape || e.tag == EVENT_TAG {
            return e;
        }
        match e.kind {
            UserEventKind::KeyDown { .. } => {
                if self.down.replace(e.t).is_some_and(|last| (0.0..=Self::REPEAT_S).contains(&(e.t - last))) {
                    e.kind = UserEventKind::KeyDown { escape: false };
                }
            }
            UserEventKind::KeyUp => self.down = None,
            _ => {}
        }
        e
    }
}

/// What a client answers to `confirm.request`: a client without UI denies
/// (or, by choice, approves); an app asks the user (`Client::set_confirmer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfirmPolicy {
    #[default]
    Deny,
    Approve,
    /// Ask the confirmer; without one, deny.
    Ask,
}

/// The refusal of a line that would type keys or text into a password field
/// the user did not confirm it for (the wire contract's constant).
pub use crate::protocol::SECURE_FIELD_KEYS;

/// A line that sends keys or text to whatever has the keyboard focus: a key
/// going down, or typed text. Key ups alone (letting go of a held key) and
/// pointer events are not.
pub fn enters_keys(events: &[crate::plan::PlannedEvent]) -> bool {
    use crate::plan::PlannedEvent;
    events
        .iter()
        .any(|e| matches!(e, PlannedEvent::KeyDown { .. } | PlannedEvent::Unicode { .. }))
}

/// [`enters_keys`] for a command line, before it runs: `type`, `type #N`
/// (text into an element), `press` and chords, `hold` of a key, and their
/// aliases. Pointer lines, `release`, `wait`, element presses and lines that
/// do not parse (they never post anything) do not. Key and text events do not
/// depend on the frame, so any mapping tells.
pub fn line_enters_keys(line: &str) -> bool {
    use crate::lines::{Line, parse};
    match parse(line) {
        Ok(Line::TypeElement { .. }) => true,
        Ok(l) => {
            let any = crate::plan::Mapping { region: [0.0, 0.0, 1.0, 1.0], frame: [1, 1] };
            crate::plan::plan(&l, &any).is_ok_and(|events| enters_keys(&events))
        }
        Err(_) => false,
    }
}

/// The client refused a line because its keys or text would reach a
/// password field, or it could not check: [`SECURE_FIELD_KEYS`],
/// [`SECURE_FIELD_UNCHECKED`], or the element refusal of the same family
/// ([`crate::protocol::SECURE_FIELD_ELEMENT`]). The protocol's own test.
pub fn secure_refusal(error: &str) -> bool {
    crate::protocol::secure_refusal(error)
}

pub use crate::protocol::{FocusKind, NOT_SECURE_FIELD, SECURE_FIELD_UNCHECKED};

/// The input backends' floor, whatever the brain decided, for the focus keys
/// would reach (`kind`) and the brain's `secure_ok` (`confirmed`, the user's
/// yes in the pill):
/// - a password field takes them only when confirmed ([`SECURE_FIELD_KEYS`]);
/// - a focus that could not be checked counts as one, with its own refusal
///   so the pill can say so ([`SECURE_FIELD_UNCHECKED`]);
/// - a line confirmed for a password field is never typed into a field
///   known not to be one ([`NOT_SECURE_FIELD`]): the focus moved meanwhile.
pub fn secure_entry(kind: FocusKind, confirmed: bool) -> Result<(), String> {
    match (kind, confirmed) {
        (FocusKind::Password, false) => Err(SECURE_FIELD_KEYS.into()),
        (FocusKind::Unknown, false) => Err(SECURE_FIELD_UNCHECKED.into()),
        (FocusKind::Plain, true) => Err(NOT_SECURE_FIELD.into()),
        (FocusKind::Plain, false) | (FocusKind::Password | FocusKind::Unknown, true) => Ok(()),
    }
}

/// The parts of typed text the floor checks one by one, in order: each
/// ends after a run of Tab and line-break characters ('\t', '\n', '\r'),
/// which may move the focus to another field. "user\tpassword" is
/// `["user\t", "password"]`; CR LF is never split. Their concatenation is
/// the text.
pub fn segments(text: &str) -> Vec<&str> {
    let moves = |c: char| matches!(c, '\t' | '\n' | '\r');
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev_moves = false;
    for (i, c) in text.char_indices() {
        if prev_moves && !moves(c) {
            out.push(&text[start..i]);
            start = i;
        }
        prev_moves = moves(c);
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// May a command with `cmd_mode` run in a session in `session_mode`?
/// Err is the `bad_command` reason sent back.
pub fn check_mode(session_mode: Mode, cmd_mode: Option<Mode>, drive_consent: bool, bound: bool) -> Result<(), String> {
    if let Some(m) = cmd_mode
        && m != session_mode
    {
        return Err(format!(
            "bad_command: mode {} in a {} session",
            m.as_str(),
            session_mode.as_str()
        ));
    }
    match session_mode {
        Mode::DryRun => Ok(()),
        // Defense in depth: the brain never sends acting lines in guide, and
        // the client refuses them anyway (like the Swift Executor).
        Mode::Guide => Err("bad_command: guide mode never acts".into()),
        Mode::Background if !bound => Err("no_target_app".into()),
        Mode::Background => Ok(()),
        Mode::Drive if !drive_consent => Err("bad_command: drive needs consent".into()),
        Mode::Drive => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(escape: bool, t: f64) -> UserEvent {
        UserEvent {
            kind: UserEventKind::KeyDown { escape },
            tag: 0,
            t,
        }
    }

    #[test]
    fn escape_twice_within_a_second_kills() {
        let mut a = InputArbiter::new();
        assert_eq!(a.observe(key(true, 0.0), false), Decision::Ignore);
        assert_eq!(a.observe(key(true, 1.5), false), Decision::Ignore); // too slow: starts again
        assert_eq!(a.observe(key(true, 2.2), true), Decision::KillAll);
        assert!(a.kill.stopped());
    }

    #[test]
    fn holding_escape_is_one_press() {
        let up = |t| UserEvent { kind: UserEventKind::KeyUp, tag: 0, t };
        let (mut hold, mut a) = (EscHold::default(), InputArbiter::new());
        let mut down = |hold: &mut EscHold, t: f64| a.observe(hold.filter(key(true, t), true), true);
        assert_eq!(down(&mut hold, 0.0), Decision::Interrupt);
        for i in 0..60 {
            let d = down(&mut hold, 0.5 + f64::from(i) * 0.033);
            assert_eq!(d, Decision::Interrupt, "a repeat takes over like any key, and never kills");
        }
        hold.filter(up(2.5), true);
        assert_eq!(down(&mut hold, 2.6), Decision::Interrupt, "a new press: the first of two");
        hold.filter(up(2.7), true);
        assert_eq!(down(&mut hold, 2.9), Decision::KillAll, "pressed twice");

        // The key-up never came (it went to the lock screen): the next press is one.
        let mut hold = EscHold::default();
        assert_eq!(hold.filter(key(true, 0.0), true).kind, UserEventKind::KeyDown { escape: true });
        assert_eq!(hold.filter(key(true, 30.0), true).kind, UserEventKind::KeyDown { escape: true });
        // The agent's own Esc and other keys change nothing.
        let ours = UserEvent { tag: EVENT_TAG, ..key(true, 30.1) };
        assert_eq!(hold.filter(ours, true), ours);
        assert_eq!(hold.filter(up(30.2), false), up(30.2));
        assert_eq!(hold.filter(key(true, 30.3), true).kind, UserEventKind::KeyDown { escape: false }, "still held");
    }

    #[test]
    fn agent_input_is_ignored_and_user_input_interrupts() {
        let mut a = InputArbiter::new();
        let ours = UserEvent {
            kind: UserEventKind::MouseDown,
            tag: EVENT_TAG,
            t: 0.0,
        };
        assert_eq!(a.observe(ours, true), Decision::Ignore);
        assert_eq!(
            a.observe(
                UserEvent {
                    kind: UserEventKind::MouseDown,
                    tag: 0,
                    t: 0.1
                },
                true
            ),
            Decision::Interrupt
        );
        assert_eq!(a.observe(key(false, 0.2), false), Decision::Ignore);
        let mv = |t| UserEvent {
            kind: UserEventKind::MouseMove,
            tag: 0,
            t,
        };
        assert_eq!(a.observe(mv(1.0), true), Decision::Ignore);
        assert_eq!(a.observe(mv(1.1), true), Decision::Ignore);
        assert_eq!(a.observe(mv(1.2), true), Decision::Interrupt);
    }

    #[test]
    fn modes_gate_commands() {
        assert!(check_mode(Mode::DryRun, Some(Mode::DryRun), false, false).is_ok());
        assert!(check_mode(Mode::DryRun, Some(Mode::Drive), true, true).is_err());
        assert_eq!(
            check_mode(Mode::Background, None, false, false),
            Err("no_target_app".into())
        );
        assert!(check_mode(Mode::Drive, None, false, true).is_err());
        assert!(check_mode(Mode::Drive, None, true, false).is_ok());
        assert!(
            check_mode(Mode::Guide, None, true, true).is_err(),
            "guide never acts, even bound and consented"
        );
        assert!(check_mode(Mode::Guide, Some(Mode::Guide), true, true).is_err());
        assert_eq!(ConfirmPolicy::default(), ConfirmPolicy::Deny);
    }

    #[test]
    fn keys_reach_a_password_field_only_when_the_user_confirmed_it() {
        use crate::lines::Button;
        use crate::plan::PlannedEvent;
        use FocusKind::{Password, Plain, Unknown};
        assert_eq!(secure_entry(Password, false), Err(SECURE_FIELD_KEYS.to_string()));
        assert_eq!(secure_entry(Unknown, false), Err(SECURE_FIELD_UNCHECKED.to_string()));
        assert!(secure_entry(Plain, false).is_ok(), "an ordinary field needs nothing more");
        assert!(secure_entry(Password, true).is_ok(), "confirmed in the pill");
        assert!(secure_entry(Unknown, true).is_ok(), "confirmed under \"could not check\"");
        // A yes for a password field is no yes for a field that is not one:
        // the text would be typed in clear where the focus went meanwhile.
        assert_eq!(secure_entry(Plain, true), Err(NOT_SECURE_FIELD.to_string()));
        for e in [SECURE_FIELD_KEYS, SECURE_FIELD_UNCHECKED] {
            assert!(secure_refusal(e), "{e}");
        }
        assert!(!secure_refusal(NOT_SECURE_FIELD), "not a refusal the user is asked about");
        assert!(SECURE_FIELD_KEYS.starts_with("bad_command: secure text fields are never"));
        let key = |k: &str| PlannedEvent::KeyDown { key: k.into() };
        let text = PlannedEvent::Unicode { text: "pw".into() };
        assert!(enters_keys(&[text]));
        assert!(enters_keys(&[key("tab"), PlannedEvent::KeyUp { key: "tab".into() }]));
        // Letting go of a held key, and the pointer, type nothing.
        assert!(!enters_keys(&[PlannedEvent::KeyUp { key: "shift".into() }]));
        let click = [
            PlannedEvent::MouseMove { x: 1.0, y: 1.0 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        assert!(!enters_keys(&click), "clicking a password field stays allowed");
        assert!(!enters_keys(&[]));
    }

    /// The same notion for a command line, before it runs: what an app may
    /// not show or keep until it knows where the keys went.
    #[test]
    fn lines_that_enter_keys() {
        for line in [
            "type \"hunter2\"",
            "type: \"hunter2\"",
            "write \"hunter2\"",
            "type #12 \"hunter2\"",
            "press h",
            "press ctrl+v",
            "key return",
            "hold shift",
            "hold 7",
        ] {
            assert!(line_enters_keys(line), "{line}");
        }
        for line in [
            "click 10 20",
            "double 5 5",
            "move 1 1",
            "drag 1 1 2 2",
            "scroll 1 1 0 3",
            "release shift",
            "release all",
            "hold mouse",
            "wait 500",
            "press #4",
            "focus #4",
            "open \"notepad\"",
            "say \"hi\"",
            "frobnicate 1 2",
            "",
        ] {
            assert!(!line_enters_keys(line), "{line}");
        }
        assert!(secure_refusal(SECURE_FIELD_KEYS));
        assert!(secure_refusal("bad_command: secure text fields are never read or typed by element"));
        assert!(!secure_refusal("bad_command: stopped by the user"));
        assert!(!secure_refusal("input: blocked part way (fake)"));
    }

    /// The parts of typed text the floor checks one by one: each ends after
    /// a run of Tab and line-break characters, which may move the focus. The
    /// brain cuts the remainder of a refused line at the same places.
    #[test]
    fn typed_text_is_checked_again_after_every_tab_and_line_break() {
        let cases: [(&str, &[&str]); 9] = [
            ("user\tpassword", &["user\t", "password"]),
            ("a\r\nb", &["a\r\n", "b"]),
            ("a\n\n\tb\rc", &["a\n\n\t", "b\r", "c"]),
            ("\tx", &["\t", "x"]),
            ("hunter2", &["hunter2"]),
            ("x\n", &["x\n"]),
            ("\n", &["\n"]),
            ("é\t😀", &["é\t", "😀"]),
            ("", &[]),
        ];
        for (text, want) in cases {
            assert_eq!(segments(text), want, "{text:?}");
            assert_eq!(segments(text).concat(), text, "nothing is lost: {text:?}");
        }
    }
}
