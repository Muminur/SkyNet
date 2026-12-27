//! Drive mode's consent. In Drive the agent posts real mouse and keyboard
//! input, so choosing it (the popover's mode switch, the tray's Mode menu)
//! asks first. Accepting stores this version in Settings; Settings can take
//! it back. Without it Drive stays refused: the settings fall back to
//! dry-run and the session refuses every drive command (`check_mode`).

use crate::Settings;

/// A later version with new facts asks again.
pub const VERSION: u32 = 1;

/// Where Drive sits in the mode switch and the tray menu (`settings::MODES`).
pub const INDEX: usize = 3;

pub const TITLE: &str = "Allow Drive mode?";

/// What Drive does and how to stop it, in plain words (after the Mac app).
pub const POINTS: &[&str] = &[
    "In Drive, SkyNet uses your real mouse and keyboard: it moves the pointer, clicks and types in the window in \
     front, as if you did.",
    "Move the mouse, click or press a key (Esc too) and SkyNet stops what it is doing and lets go of any key or \
     button it holds. You have control back at once.",
    "Press Esc twice, or Stop, to stop everything.",
    "Confirmations still apply: before sending, deleting, paying or entering credentials, SkyNet asks. Waiting out \
     the countdown means no.",
    "You can turn Drive off any time in Settings.",
];

/// Has the user accepted the current version?
pub fn allowed(accepted: u32) -> bool {
    accepted >= VERSION
}

/// Whether this key (Slint's text of it) closes the consent dialog, as Not
/// now. None of them allows Drive: an Enter meant for another window may land
/// here. (Tab to the button, then Space or Enter, is a choice.)
pub fn closes(key: &str) -> bool {
    key == "\u{1b}"
}

/// What choosing a mode does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Use it now.
    Switch,
    /// Drive without consent: show the consent dialog; the mode stays as it was.
    AskConsent,
}

pub fn choose(s: &Settings, mode: &str) -> Choice {
    if mode == "drive" && !allowed(s.drive_consent) {
        Choice::AskConsent
    } else {
        Choice::Switch
    }
}

/// What Settings' "Allow Drive mode" toggle does when saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    Unchanged,
    /// Turned on without consent: show the consent dialog.
    AskConsent,
    /// Turned off: forget the consent (and leave Drive if it is on).
    Revoke,
}

pub fn toggled(s: &Settings, on: bool) -> Toggle {
    match (allowed(s.drive_consent), on) {
        (false, true) => Toggle::AskConsent,
        (true, false) => Toggle::Revoke,
        _ => Toggle::Unchanged,
    }
}

impl Settings {
    /// The user accepted the consent dialog; `switch` also turns Drive on
    /// (it was chosen in the mode switch, not in Settings).
    pub fn allow_drive(&mut self, switch: bool) {
        self.drive_consent = VERSION;
        if switch {
            self.mode = "drive".into();
        }
    }

    /// Consent taken back: Drive is off, the mode falls back to dry-run.
    pub fn revoke_drive(&mut self) {
        self.drive_consent = 0;
        if self.mode == "drive" {
            self.mode = "dry-run".into();
        }
    }

    /// Drive only with the consent of this version.
    pub fn drive_allowed(&self) -> bool {
        allowed(self.drive_consent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::MODES;

    #[test]
    fn no_key_allows_drive_and_esc_closes_the_dialog() {
        assert!(closes("\u{1b}"));
        for key in ["\n", "\r", " ", "\t", "y", ""] {
            assert!(!closes(key), "{key:?}");
        }
    }

    #[test]
    fn drive_asks_first_and_other_modes_switch() {
        let s = Settings::default();
        assert_eq!(MODES[INDEX], "drive");
        assert_eq!(choose(&s, "drive"), Choice::AskConsent);
        for m in ["dry-run", "background", "guide"] {
            assert_eq!(choose(&s, m), Choice::Switch, "{m}");
        }
        let ok = Settings { drive_consent: VERSION, ..Settings::default() };
        assert_eq!(choose(&ok, "drive"), Choice::Switch);
        let old = Settings { drive_consent: VERSION - 1, ..Settings::default() };
        assert_eq!(choose(&old, "drive"), Choice::AskConsent, "an older consent asks again");
    }

    #[test]
    fn allow_and_revoke() {
        let mut s = Settings { mode: "background".into(), ..Settings::default() };
        s.allow_drive(false);
        assert!(s.drive_allowed());
        assert_eq!(s.mode, "background", "allowed in Settings: the mode stays");
        s.allow_drive(true);
        assert_eq!(s.mode, "drive");
        s.revoke_drive();
        assert!(!s.drive_allowed());
        assert_eq!(s.mode, "dry-run", "never left in Drive without consent");
        s.mode = "guide".into();
        s.allow_drive(false);
        s.revoke_drive();
        assert_eq!(s.mode, "guide", "other modes stay");
    }

    #[test]
    fn the_settings_toggle() {
        let mut s = Settings::default();
        assert_eq!(toggled(&s, false), Toggle::Unchanged);
        assert_eq!(toggled(&s, true), Toggle::AskConsent, "turning it on still shows the consent");
        s.allow_drive(false);
        assert_eq!(toggled(&s, true), Toggle::Unchanged);
        assert_eq!(toggled(&s, false), Toggle::Revoke);
    }

    #[test]
    fn the_words_say_how_to_stop() {
        let all = POINTS.join(" ");
        for must in ["mouse", "keyboard", "Esc", "Move the mouse", "Confirmations still apply", "Settings"] {
            assert!(all.contains(must), "{must}");
        }
    }
}
