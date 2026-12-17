//! The app's settings (`%APPDATA%\SkyNet\settings.json`): the model, the
//! mode, the Private-mode app, confirmations, voice, the disclosure the
//! user accepted and launch at login. Keys never live here (`secrets.rs`).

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
    /// Speech to text, for the brain's voice paths.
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
    pub launch_at_login: bool,
    /// Say replies with the voice Windows has.
    pub speak_replies: bool,
    /// The microphone's endpoint id (empty: the Windows default).
    pub mic_device: String,
    /// Live mode's model, `vendor:model` (`live::provider`).
    pub live_provider: String,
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
            launch_at_login: false,
            speak_replies: false,
            mic_device: String::new(),
            live_provider: crate::live::DEFAULT_PROVIDER.into(),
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
        self.live_provider = crate::live::provider(&self.live_provider);
        self
    }

    /// The brain's settings as its environment (SKYNET_*). Keys come separately.
    pub fn brain_env(&self) -> Vec<(String, String)> {
        vec![
            ("SKYNET_PROVIDER".into(), self.provider.clone()),
            ("SKYNET_DECIDER".into(), self.decider.clone()),
            ("SKYNET_STT".into(), self.stt.clone()),
            ("SKYNET_CONFIRMATIONS".into(), if self.confirmations { "1" } else { "0" }.into()),
            ("SKYNET_LIVE_PROVIDER".into(), crate::live::provider(&self.live_provider)),
        ]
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
    fn voice_settings_round_trip() {
        let dir = std::env::temp_dir().join(format!("skynet-app-voice-{}", std::process::id()));
        let path = dir.join("settings.json");
        let s = Settings {
            mic_device: "{0.0.1.00000000}.{6f1a2b3c-0000-4000-8000-000000000001}".into(),
            speak_replies: true,
            ..Settings::default()
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);
        std::fs::write(&path, "{\"speak_replies\": true}").unwrap();
        let older = Settings::load(&path).unwrap();
        assert_eq!((older.mic_device.as_str(), older.speak_replies), ("", true), "a file from before keeps the default microphone");
        assert_eq!(older.live_provider, crate::live::DEFAULT_PROVIDER);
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
    fn the_live_model_reaches_the_brain() {
        let s = Settings { live_provider: "openai-realtime:gpt-realtime-2.1".into(), ..Settings::default() };
        assert!(s.brain_env().contains(&("SKYNET_LIVE_PROVIDER".into(), "openai-realtime:gpt-realtime-2.1".into())));
        let odd = Settings { live_provider: "qwen-omni:x".into(), ..Settings::default() }.clamped();
        assert_eq!(odd.live_provider, crate::live::DEFAULT_PROVIDER, "one the app does not start: the default");
    }
}
