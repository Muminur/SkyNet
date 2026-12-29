//! Low-level keyboard and mouse hook data to the core's user events, pure.
//! The real monitor (`win::monitor`) installs WH_KEYBOARD_LL and WH_MOUSE_LL
//! on a thread of its own, never swallows an event (always CallNextHookEx),
//! and feeds these to the session: Esc twice stops everything, other user
//! input while the agent works takes over.
//!
//! The agent's own SendInput records carry `EVENT_TAG` in dwExtraInfo, so the
//! arbiter ignores them. Input injected by any other program has another tag
//! and counts as the user's, which is the safe side. Background mode posts
//! window messages that never pass through these hooks.

use std::collections::VecDeque;
use std::time::Duration;

use skynet_client_core::safety::{UserEvent, UserEventKind};

pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSKEYUP: u32 = 0x0105;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_XBUTTONDOWN: u32 = 0x020B;
pub const WM_XBUTTONUP: u32 = 0x020C;
pub const WM_MOUSEHWHEEL: u32 = 0x020E;
pub const VK_ESCAPE: u32 = 0x1B;

/// What a GetMessageW return value means for a message loop: a message to
/// dispatch (non-zero), WM_QUIT (0), or an error (-1). Treating -1 as a
/// message, as `BOOL::as_bool` does, spins the loop forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pumped {
    Message,
    Quit,
    Failed,
}

pub fn pumped(get_message: i32) -> Pumped {
    match get_message {
        0 => Pumped::Quit,
        -1 => Pumped::Failed,
        _ => Pumped::Message,
    }
}

/// A hook that is put in anew every so often. Windows takes one away that
/// answered too late (a PC short of memory, or just awake) and tells nobody
/// (LowLevelKeyboardProc's documentation), and then Esc twice would not be
/// seen. The one before stays in for one more round: a key on its way to it
/// when the new one is put in still arrives. Both see a key meanwhile
/// ([`Once`]).
///
/// The app's talk key hook (`hotkey.rs`) follows the same rule.
pub struct Renewed<H> {
    now: H,
    before: Option<H>,
    failed: u32,
}

/// How often a hook is put in anew.
pub const RENEW: Duration = Duration::from_secs(15);

impl<H> Renewed<H> {
    /// So many failures to renew it in a row count as a lost hook.
    const MOST_FAILED: u32 = 3;

    pub fn new(hook: H) -> Renewed<H> {
        Renewed { now: hook, before: None, failed: 0 }
    }

    /// `set` puts a new hook in, `unset` takes one out. False: it has failed
    /// too often, so the hook in place may be gone too.
    pub fn renew(&mut self, set: impl FnOnce() -> Option<H>, unset: impl FnOnce(H)) -> bool {
        let Some(new) = set() else {
            self.failed += 1;
            return self.failed < Self::MOST_FAILED;
        };
        self.failed = 0;
        if let Some(old) = self.before.replace(std::mem::replace(&mut self.now, new)) {
            unset(old);
        }
        true
    }

    /// The hooks that are in place.
    pub fn end(self) -> impl Iterator<Item = H> {
        std::iter::once(self.now).chain(self.before)
    }
}

/// What a keyboard event says, for [`Once`]: its message; key, scan code, flags
/// and time; tag.
pub type KeyEvent = (usize, [u32; 4], usize);

/// One event that passes two hooks of this thread counts once. The second
/// usually gets it inside the first one's CallNextHookEx, but it may also come
/// later, after other events, when a hook of another thread sits between the
/// two and is slow. An event is told from others by all it says, its time
/// included: a key does not go down twice in one tick of the clock. `A` is
/// what the hook answered to it, which the second time is the same.
#[derive(Debug, Default)]
pub struct Once<E, A = ()>(VecDeque<(E, A)>);

impl<E: PartialEq, A: Copy> Once<E, A> {
    /// So many events are remembered.
    const LAST: usize = 64;

    pub const fn new() -> Once<E, A> {
        Once(VecDeque::new())
    }

    /// What was answered to `event`; None: it is a new one.
    pub fn answer(&self, event: &E) -> Option<A> {
        self.0.iter().find(|(e, _)| e == event).map(|(_, a)| *a)
    }

    pub fn answered(&mut self, event: E, answer: A) {
        self.0.truncate(Self::LAST - 1);
        self.0.push_front((event, answer));
    }
}

impl<E: PartialEq> Once<E> {
    /// Whether `event` is a new one.
    pub fn is_new(&mut self, event: E) -> bool {
        let new = self.answer(&event).is_none();
        if new {
            self.answered(event, ());
        }
        new
    }
}

/// When the hook thread dies, Esc twice can no longer be seen: the session
/// stops as if the user pressed it (fail-safe), and the run ends.
pub fn hooks_lost(t: f64) -> [UserEvent; 2] {
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    [esc(t), esc(t + 0.01)]
}

/// Input that stops a typed line in drive mode: a key or button press or a
/// scroll by the user, not the agent's own tagged input. Releases and plain
/// pointer moves do not count.
pub fn counts_as_user_input(e: &UserEvent) -> bool {
    e.tag != skynet_client_core::safety::EVENT_TAG
        && matches!(
            e.kind,
            UserEventKind::KeyDown { .. } | UserEventKind::MouseDown | UserEventKind::Scroll
        )
}

/// KBDLLHOOKSTRUCT fields to an event. `extra` is dwExtraInfo.
pub fn keyboard(wparam: u32, vk: u32, extra: usize, t: f64) -> Option<UserEvent> {
    let kind = match wparam {
        WM_KEYDOWN | WM_SYSKEYDOWN => UserEventKind::KeyDown {
            escape: vk == VK_ESCAPE,
        },
        WM_KEYUP | WM_SYSKEYUP => UserEventKind::KeyUp,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        tag: extra as i64,
        t,
    })
}

/// MSLLHOOKSTRUCT fields to an event. `extra` is dwExtraInfo.
pub fn mouse(wparam: u32, extra: usize, t: f64) -> Option<UserEvent> {
    let kind = match wparam {
        WM_MOUSEMOVE => UserEventKind::MouseMove,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => UserEventKind::MouseDown,
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => UserEventKind::MouseUp,
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => UserEventKind::Scroll,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        tag: extra as i64,
        t,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::EXTRA_INFO;
    use skynet_client_core::safety::{Decision, InputArbiter};

    #[test]
    fn user_escape_twice_kills_and_agent_input_is_ignored() {
        let mut a = InputArbiter::new();
        let esc = |t| keyboard(WM_KEYDOWN, VK_ESCAPE, 0, t).unwrap();
        assert_eq!(a.observe(esc(0.0), true), Decision::Interrupt);
        assert_eq!(a.observe(esc(0.4), true), Decision::KillAll);
        // The agent's own Esc (tagged) never counts toward Esc twice.
        let mut a = InputArbiter::new();
        let ours = |t| keyboard(WM_KEYDOWN, VK_ESCAPE, EXTRA_INFO, t).unwrap();
        assert_eq!(a.observe(ours(0.0), true), Decision::Ignore);
        assert_eq!(a.observe(ours(0.1), true), Decision::Ignore);
        assert!(!a.kill.stopped());
    }

    #[test]
    fn a_failed_message_loop_stops_instead_of_spinning() {
        assert_eq!(pumped(1), Pumped::Message);
        assert_eq!(pumped(0), Pumped::Quit);
        assert_eq!(pumped(-1), Pumped::Failed, "-1 is an error, not a message");
        let mut a = InputArbiter::new();
        let d: Vec<Decision> = hooks_lost(5.0).into_iter().map(|e| a.observe(e, false)).collect();
        assert_eq!(d.last(), Some(&Decision::KillAll), "losing the hooks stops the session");
    }

    #[test]
    fn a_renewed_hook_is_never_out_and_one_that_cannot_be_renewed_is_lost() {
        let mut inside = vec![0];
        let mut hook = Renewed::new(0);
        for new in 1..5 {
            let mut out = None;
            inside.push(new);
            assert!(hook.renew(|| Some(new), |old| out = Some(old)));
            inside.retain(|h| Some(*h) != out);
            assert_eq!(inside, [new - 1, new], "the one before is still in");
        }
        let fail = |hook: &mut Renewed<i32>| hook.renew(|| None, |_| panic!("nothing is taken out"));
        assert!(fail(&mut hook) && fail(&mut hook));
        assert!(hook.renew(|| Some(5), |_| {}), "it works again, and counts anew");
        assert!(fail(&mut hook) && fail(&mut hook) && !fail(&mut hook));
        assert_eq!(hook.end().collect::<Vec<_>>(), [5, 4]);
    }

    #[test]
    fn an_event_that_passes_two_hooks_counts_once() {
        // What happened, and when. The older hook gets the first Esc only after
        // it came up again, as a slow hook between the two lets it: it is no
        // second press.
        let (down, up) = (("esc down", 10), ("esc up", 90));
        let mut once: Once<(&str, i32)> = Once::new();
        let seen: Vec<_> = [down, up, up, down, ("esc down", 400), ("esc down", 400)]
            .into_iter()
            .filter(|e| once.is_new(*e))
            .collect();
        assert_eq!(seen, [down, up, ("esc down", 400)]);
        for i in 0..1000 {
            assert!(once.is_new(("move", i)));
        }
        assert!(once.0.len() <= Once::<(&str, i32)>::LAST);
        // The talk key was kept from the app: the older hook keeps it too.
        let mut once: Once<i32, bool> = Once::new();
        once.answered(1, true);
        assert_eq!((once.answer(&1), once.answer(&2)), (Some(true), None));
    }

    #[test]
    fn user_clicks_take_over_and_unknown_messages_are_skipped() {
        let mut a = InputArbiter::new();
        assert_eq!(
            a.observe(mouse(WM_LBUTTONDOWN, 0, 1.0).unwrap(), true),
            Decision::Interrupt
        );
        assert_eq!(
            a.observe(mouse(WM_LBUTTONDOWN, EXTRA_INFO, 1.1).unwrap(), true),
            Decision::Ignore
        );
        assert_eq!(
            keyboard(WM_SYSKEYDOWN, 0x12, 0, 0.0).unwrap().kind,
            UserEventKind::KeyDown { escape: false }
        );
        assert_eq!(mouse(WM_MOUSEHWHEEL, 0, 0.0).unwrap().kind, UserEventKind::Scroll);
        assert!(mouse(0x0999, 0, 0.0).is_none());
        assert!(keyboard(0x0999, VK_ESCAPE, 0, 0.0).is_none());
    }

    #[test]
    fn only_the_users_presses_and_scrolls_stop_a_typed_line() {
        let user = |e: Option<UserEvent>| counts_as_user_input(&e.unwrap());
        assert!(user(keyboard(WM_KEYDOWN, VK_ESCAPE, 0, 0.0)));
        assert!(user(keyboard(WM_SYSKEYDOWN, 0x12, 0, 0.0)));
        assert!(user(mouse(WM_RBUTTONDOWN, 0, 0.0)));
        assert!(user(mouse(WM_MOUSEWHEEL, 0, 0.0)));
        // The agent's own typing is tagged and never stops itself.
        assert!(!user(keyboard(WM_KEYDOWN, 0x41, EXTRA_INFO, 0.0)));
        assert!(!user(mouse(WM_LBUTTONDOWN, EXTRA_INFO, 0.0)));
        // Releases and a bumped mouse do not count.
        assert!(!user(keyboard(WM_KEYUP, 0x10, 0, 0.0)));
        assert!(!user(mouse(WM_LBUTTONUP, 0, 0.0)));
        assert!(!user(mouse(WM_MOUSEMOVE, 0, 0.0)));
    }
}
