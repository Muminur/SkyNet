//! The one-time disclosure shown before anything is shared. Accepting it
//! stores its version in Settings; a later version with new facts asks again.

pub const VERSION: u32 = 1;

pub const TITLE: &str = "Before SkyNet starts";

/// What leaves this computer, and how to stop it, in plain words.
pub const POINTS: &[&str] = &[
    "While a request runs, SkyNet shares your screen (or, in Private mode, only the app you pick) and what you type \
     with the model you choose in Settings. Windows draws a yellow border around what is shared.",
    "Your API keys stay in Windows Credential Manager. Only the SkyNet brain on this computer receives them, when it \
     starts.",
    "Dry-run is the default: SkyNet plans and shows what it would do, and clicks or types nothing.",
    "Background acts only in the app you pick, without moving your pointer. Guide only points and explains.",
    "Before sending, deleting, paying or entering credentials, SkyNet asks. Waiting out the countdown means no.",
    "Press Esc twice, or Stop, to stop everything at once.",
];

/// Does the user still need to see it?
pub fn needed(accepted: u32) -> bool {
    accepted < VERSION
}

#[cfg(test)]
mod tests {
    #[test]
    fn asks_once_per_version() {
        assert!(super::needed(0));
        assert!(!super::needed(super::VERSION));
    }
}
