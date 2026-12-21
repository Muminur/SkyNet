//! Is anybody at this PC? Kept from the messages Windows sends to a window
//! (`win::lockwatch`), OS-neutral and tested anywhere.

/// `WM_WTSSESSION_CHANGE` and its `wParam`s.
pub const SESSION_CHANGE: u32 = 0x02B1;
const CONSOLE_CONNECT: usize = 1;
const CONSOLE_DISCONNECT: usize = 2;
const REMOTE_CONNECT: usize = 3;
const REMOTE_DISCONNECT: usize = 4;
const LOCK: usize = 7;
const UNLOCK: usize = 8;

/// `WM_POWERBROADCAST` and its `wParam`s.
pub const POWER: u32 = 0x0218;
const SUSPEND: usize = 4;
const RESUME_SUSPEND: usize = 7;
const RESUME_AUTOMATIC: usize = 18;

/// Locked, left (another user, a closed remote desktop) or asleep.
#[derive(Debug, Default)]
pub struct Away {
    locked: bool,
    left: bool,
    asleep: bool,
}

impl Away {
    /// One window message: whether the PC is away now, when that changed.
    pub fn message(&mut self, msg: u32, wparam: usize) -> Option<bool> {
        let before = self.away();
        match (msg, wparam) {
            (SESSION_CHANGE, LOCK) => self.locked = true,
            (SESSION_CHANGE, UNLOCK) => self.locked = false,
            (SESSION_CHANGE, CONSOLE_DISCONNECT | REMOTE_DISCONNECT) => self.left = true,
            (SESSION_CHANGE, CONSOLE_CONNECT | REMOTE_CONNECT) => self.left = false,
            (POWER, SUSPEND) => self.asleep = true,
            (POWER, RESUME_SUSPEND | RESUME_AUTOMATIC) => self.asleep = false,
            _ => {}
        }
        (self.away() != before).then(|| self.away())
    }

    fn away(&self) -> bool {
        self.locked || self.left || self.asleep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_or_asleep_is_away_until_both_end() {
        let mut a = Away::default();
        assert_eq!(a.message(SESSION_CHANGE, LOCK), Some(true));
        assert_eq!(a.message(POWER, SUSPEND), None, "away already");
        assert_eq!(a.message(POWER, RESUME_AUTOMATIC), None, "awake, still locked");
        assert_eq!(a.message(SESSION_CHANGE, UNLOCK), Some(false));
        assert_eq!(a.message(POWER, SUSPEND), Some(true), "sleep without a lock");
        assert_eq!(a.message(POWER, RESUME_AUTOMATIC), Some(false));
        assert_eq!(a.message(POWER, RESUME_SUSPEND), None);
        assert_eq!(a.message(SESSION_CHANGE, REMOTE_DISCONNECT), Some(true));
        assert_eq!(a.message(SESSION_CHANGE, REMOTE_CONNECT), Some(false));
        assert_eq!(a.message(POWER, 10), None, "the battery");
        assert_eq!(a.message(0x000F, LOCK), None, "another message");
    }
}
