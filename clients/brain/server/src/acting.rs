//! One agent acts on this computer at a time (`safety/acting.py`).
//!
//! A run that posts input (any session outside Dry-run and Guide) holds an
//! exclusive lock on a file at a fixed path in the user's home, whatever the
//! data folder says: `~/.skynet/acting.lock`. Another run that would act
//! while it is held refuses to start. The lock belongs to the open file
//! (`File::try_lock`: flock on Unix, LockFileEx on Windows), so a run that
//! crashes lets go at once, and two sessions in one brain exclude each other
//! like two processes do.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::PathBuf;

pub const FILE_NAME: &str = "acting.lock";
pub const MESSAGE: &str =
    "Another SkyNet agent is acting on this computer. Stop it first (Esc twice, or Stop in the app), then try again.";

/// Why a run may not act.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentActing {
    /// Another run holds the lock (`agent_acting`).
    Held,
    /// The lock file cannot be opened (`acting_lock`): the run refuses.
    Unavailable(String),
}

impl AgentActing {
    pub fn code(&self) -> &'static str {
        match self {
            AgentActing::Held => "agent_acting",
            AgentActing::Unavailable(_) => "acting_lock",
        }
    }

    pub fn message(&self) -> String {
        match self {
            AgentActing::Held => MESSAGE.into(),
            AgentActing::Unavailable(why) => format!(
                "SkyNet cannot create its acting lock ({why}), so it will not act. Check that your home folder is \
                 writable, then try again."
            ),
        }
    }
}

/// Held while it lives; dropping it lets go.
#[derive(Debug)]
pub struct ActingLock {
    _file: File,
}

/// Fixed per user: a run cannot pick another lock with a data folder.
pub fn lock_path() -> PathBuf {
    crate::config::home().join(".skynet").join(FILE_NAME)
}

/// In this crate's own tests, which post nothing: never the lock of the
/// person's SkyNet, and one for each test (as in `tests/conftest.py`).
#[cfg(test)]
pub fn acquire() -> Result<ActingLock, AgentActing> {
    let dir = std::env::temp_dir().join(format!("skynet-acting-{}", crate::ids::hex128()));
    let lock = acquire_at(&dir.join(FILE_NAME));
    let _ = std::fs::remove_dir_all(dir);
    lock
}

/// Take the acting lock, or say at once why not.
#[cfg(not(test))]
pub fn acquire() -> Result<ActingLock, AgentActing> {
    acquire_at(&lock_path())
}

/// `acquire` on another path (tests).
pub fn acquire_at(path: &std::path::Path) -> Result<ActingLock, AgentActing> {
    let open = || -> std::io::Result<File> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path)
    };
    let file = open().map_err(|e| AgentActing::Unavailable(format!("{}", e.kind())))?;
    #[allow(clippy::incompatible_msrv)]
    match file.try_lock() {
        Ok(()) => Ok(ActingLock { _file: file }),
        Err(TryLockError::WouldBlock) => Err(AgentActing::Held),
        Err(TryLockError::Error(e)) => Err(AgentActing::Unavailable(format!("{}", e.kind()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_holder_at_a_time() {
        let path = std::env::temp_dir().join(format!("skynet-acting-{}", crate::ids::hex128())).join(FILE_NAME);
        let first = acquire_at(&path).expect("the lock is free");
        assert_eq!(acquire_at(&path).unwrap_err(), AgentActing::Held);
        drop(first);
        let again = acquire_at(&path).expect("free again once dropped");
        drop(again);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        assert_eq!(AgentActing::Held.code(), "agent_acting");
    }
}
