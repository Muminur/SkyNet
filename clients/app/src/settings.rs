//! The app's settings (`%APPDATA%\SkyNet\settings.json`): the model, the
//! mode, the Private-mode app, confirmations, the disclosure and the
//! onboarding the user finished, and launch at login. Keys never live here (`secrets.rs`).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::paths::write_atomic;

/// The modes the popover offers. Drive waits for its consent flow (Phase 4).
pub const MODES: [&str; 3] = ["dry-run", "background", "guide"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The planner, `vendor:model` (`fake:demo` runs with no key).
    pub provider: String,
    /// The safety checker (`local` needs no key).
    pub decider: String,
    /// Speech to text, for the brain's voice paths (empty: no voice).
    pub stt: String,
    pub mode: String,
    /// Private mode: share and act on this app only (Background needs one).
    pub app: String,
    /// Ask before sending, deleting, paying or entering credentials.
    pub confirmations: bool,
    /// Seconds the confirm pill waits before answering no (1 to 10).
    pub countdown_s: u32,
    /// The disclosure version the user accepted (0: not yet).
    pub disclosure: u32,
    /// The onboarding version the user finished (0: not yet).
    pub onboarding: u32,
    pub launch_at_login: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            provider: "fake:demo".into(),
            decider: "local".into(),
            stt: "openai:gpt-4o-mini-transcribe".into(),
            mode: "dry-run".into(),
            app: String::new(),
            confirmations: true,
            countdown_s: 3,
            disclosure: 0,
            onboarding: 0,
            launch_at_login: false,
        }
    }
}

impl Settings {
    /// Read the file; a missing file gives the defaults, a broken one an error.
    pub fn load(path: &Path) -> Result<Settings, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let s: Settings = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                Ok(s.clamped())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&self.clone().clamped()).map_err(|e| e.to_string())?;
        write_atomic(path, &text)
    }

    /// Values a hand-edited file may have pushed out of range, put back.
    pub fn clamped(mut self) -> Settings {
        self.countdown_s = self.countdown_s.clamp(1, 10);
        if !MODES.contains(&self.mode.as_str()) {
            self.mode = "dry-run".into();
        }
        if self.provider.trim().is_empty() {
            self.provider = Settings::default().provider;
        }
        if self.decider.trim().is_empty() {
            self.decider = Settings::default().decider;
        }
        self
    }

    /// The brain's settings as its environment (SKYNET_*). Keys come separately.
    pub fn brain_env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            ("SKYNET_PROVIDER".into(), self.provider.clone()),
            ("SKYNET_DECIDER".into(), self.decider.clone()),
        ];
        if !self.stt.trim().is_empty() {
            env.push(("SKYNET_STT".into(), self.stt.trim().to_string()));
        }
        env.push(("SKYNET_CONFIRMATIONS".into(), if self.confirmations { "1" } else { "0" }.into()));
        env
    }

    /// Why the current mode cannot start, if it cannot.
    pub fn mode_problem(&self) -> Option<String> {
        (self.mode == "background" && self.app.trim().is_empty())
            .then(|| "Background acts in one app: pick the app first.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_round_trip_and_clamp() {
        let dir = std::env::temp_dir().join(format!("skynet-app-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());
        let mut s = Settings::default();
        s.countdown_s = 99;
        s.mode = "drive".into();
        s.provider = "openrouter:google/gemini-3.1-flash-lite".into();
        s.save(&path).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!((back.countdown_s, back.mode.as_str()), (10, "dry-run"), "drive waits for its consent flow");
        assert_eq!(back.provider, "openrouter:google/gemini-3.1-flash-lite");
        std::fs::write(&path, "{\"countdown_s\": 0, \"unknown\": 1}").unwrap();
        assert_eq!(Settings::load(&path).unwrap().countdown_s, 1, "older and newer files still load");
        std::fs::write(&path, "{nope").unwrap();
        assert!(Settings::load(&path).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn background_needs_an_app() {
        let mut s = Settings { mode: "background".into(), ..Settings::default() };
        assert!(s.mode_problem().is_some());
        s.app = "Notepad".into();
        assert!(s.mode_problem().is_none());
        assert!(s.brain_env().contains(&("SKYNET_PROVIDER".into(), "fake:demo".into())));
    }

    #[test]
    fn speech_and_onboarding_round_trip() {
        let dir = std::env::temp_dir().join(format!("skynet-app-settings-stt-{}", std::process::id()));
        let path = dir.join("settings.json");
        let s = Settings { stt: "parakeet:v3".into(), onboarding: 1, ..Settings::default() };
        s.save(&path).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!((back.stt.as_str(), back.onboarding), ("parakeet:v3", 1));
        assert!(back.brain_env().contains(&("SKYNET_STT".into(), "parakeet:v3".into())));
        let off = Settings { stt: String::new(), ..back };
        off.save(&path).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!(back.stt, "", "no voice stays no voice");
        assert!(!back.brain_env().iter().any(|(k, _)| k == "SKYNET_STT"), "no voice: the brain keeps its own default");
        std::fs::write(&path, "{\"disclosure\": 1}").unwrap();
        assert_eq!(Settings::load(&path).unwrap().onboarding, 0, "a file from before onboarding runs it");
        let _ = std::fs::remove_dir_all(dir);
    }
}
