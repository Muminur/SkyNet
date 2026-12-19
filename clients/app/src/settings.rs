//! The app's settings (`%APPDATA%\SkyNet\settings.json`): the model, the
//! mode, the Private-mode app and its monitor, confirmations, voice, the
//! disclosure, the Drive consent and the onboarding the user accepted or
//! finished, launch at login, Memory and the theme. Keys never live here
//! (`secrets.rs`).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::paths::write_atomic;

/// The modes the popover offers, in its order. Drive needs consent first
/// (`drive.rs`).
pub const MODES: [&str; 4] = ["dry-run", "background", "guide", "drive"];

/// Settings > Appearance, in its order: follow Windows, or always light or dark.
pub const THEMES: [&str; 3] = ["system", "light", "dark"];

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
    /// Private mode's monitor, by its stable key (`displays::Monitor::key`);
    /// empty: follow the app to whichever monitor it is on.
    pub private_monitor: String,
    /// That monitor's name, shown while it is not connected.
    pub private_monitor_name: String,
    /// Ask before sending, deleting, paying or entering credentials.
    pub confirmations: bool,
    /// Seconds the confirm pill waits before answering no (1 to 10).
    pub countdown_s: u32,
    /// The disclosure version the user accepted (0: not yet).
    pub disclosure: u32,
    /// The Drive consent version the user accepted (0: not yet, or taken back).
    pub drive_consent: u32,
    /// The onboarding version the user finished (0: not yet).
    pub onboarding: u32,
    pub launch_at_login: bool,
    /// Say replies with the voice Windows has.
    pub speak_replies: bool,
    /// The microphone's endpoint id (empty: the Windows default).
    pub mic_device: String,
    /// Live mode's model, `vendor:model` (`live::provider`).
    pub live_provider: String,
    #[serde(default)]
    pub allow_gemini_live: bool,
    /// Memory: remember recent tasks and stated preferences for the planner.
    pub memory: bool,
    /// Ask GitHub for a signed newer release at most once a day (off: only
    /// "Check now" in Settings > Updates).
    pub update_auto_check: bool,
    /// Offer GitHub pre-releases too (settings.json only).
    pub update_prereleases: bool,
    /// When updates were last checked, Unix seconds (0: never).
    pub update_last_check: u64,
    /// The look of every window: "system" (follow Windows), "light" or "dark".
    pub theme: String,
    /// The global shortcut that shows or hides SkyNet (`shortcut::parse`).
    pub show_hotkey: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            provider: "fake:demo".into(),
            decider: "local".into(),
            stt: "openai:gpt-4o-mini-transcribe".into(),
            mode: "dry-run".into(),
            app: String::new(),
            private_monitor: String::new(),
            private_monitor_name: String::new(),
            confirmations: true,
            countdown_s: 3,
            disclosure: 0,
            drive_consent: 0,
            onboarding: 0,
            launch_at_login: false,
            speak_replies: false,
            mic_device: String::new(),
            live_provider: crate::live::DEFAULT_PROVIDER.into(),
            allow_gemini_live: false,
            memory: true,
            update_auto_check: false,
            update_prereleases: false,
            update_last_check: 0,
            theme: "system".into(),
            show_hotkey: crate::shortcut::DEFAULT.into(),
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
        // Drive only with the current consent: a hand-edited file cannot skip it.
        if !MODES.contains(&self.mode.as_str()) || (self.mode == "drive" && !self.drive_allowed()) {
            self.mode = "dry-run".into();
        }
        if self.provider.trim().is_empty() {
            self.provider = Settings::default().provider;
        }
        if self.decider.trim().is_empty() {
            self.decider = Settings::default().decider;
        }
        self.live_provider = crate::live::provider(&self.live_provider);
        if !THEMES.contains(&self.theme.as_str()) {
            self.theme = "system".into();
        }
        self
    }

    /// Where the theme sits in Settings > Appearance.
    pub fn theme_index(&self) -> usize {
        THEMES.iter().position(|t| *t == self.theme).unwrap_or(0)
    }

    /// Dark or light windows, given whether Windows' apps are dark now.
    pub fn dark(&self, windows_dark: bool) -> bool {
        match self.theme.as_str() {
            "light" => false,
            "dark" => true,
            _ => windows_dark,
        }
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
        env.push(("SKYNET_LIVE_PROVIDER".into(), crate::live::provider(&self.live_provider)));
        env.push(("SKYNET_ALLOW_GEMINI_LIVE".into(), if self.allow_gemini_live { "1" } else { "0" }.into()));
        env
    }

    /// Where the mode sits in the mode switch and the tray menu.
    pub fn mode_index(&self) -> usize {
        MODES.iter().position(|m| *m == self.mode).unwrap_or(0)
    }

    /// The saved target at start, on a mode switch and on Refresh: only a
    /// name that cannot be an app's (empty, a path) is cleared. An app that is
    /// closed or minimized right now stays chosen: the session says to open
    /// it, and binds it once it is there. True when a target remains.
    pub fn keep_target(&mut self) -> bool {
        let name = self.app.trim();
        if is_app_name(name) {
            self.app = name.to_owned();
            return true;
        }
        self.app.clear();
        false
    }

    /// The person picked `name` in the Background picker ("" is "Choose an
    /// open app…"). `find` binds the running app (Err says why it cannot).
    /// Taken: the target is `name` and Background is on. Refused: nothing
    /// changes (the previous choice stays) and the reason names the app.
    pub fn pick_target(&mut self, name: &str, find: impl FnOnce(&str) -> Result<(), String>) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            self.mode = "background".into();
            self.app.clear();
            return Ok(());
        }
        if !is_app_name(name) {
            return Err(format!("{name} isn't an app name. Choose an open app from the list."));
        }
        find(name).map_err(|why| crate::explain::cannot_pick(name, &why))?;
        self.mode = "background".into();
        self.app = name.to_owned();
        Ok(())
    }

    /// Why the current mode cannot start, if it cannot.
    pub fn mode_problem(&self) -> Option<String> {
        (self.mode == "background" && self.app.trim().is_empty())
            .then(|| "Choose an open app before starting Live or sending a Background command.".to_string())
    }
}

/// An executable's name as the picker lists it, not a path.
fn is_app_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', ':'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_target_is_kept_while_the_app_is_closed_or_minimized() {
        let mut s = Settings { mode: "background".into(), app: " Notepad ".into(), ..Settings::default() };
        assert!(s.keep_target(), "visibility is not asked: closed or minimized, it stays chosen");
        assert_eq!((s.mode.as_str(), s.app.as_str()), ("background", "Notepad"));
        assert!(s.mode_problem().is_none());
        for bad in ["", "  ", "open /Notepad", "C:\\Windows\\notepad.exe"] {
            s.app = bad.into();
            assert!(!s.keep_target(), "{bad:?} is no app name");
            assert!(s.app.is_empty());
            assert_eq!(s.mode, "background", "the mode is never changed for the person");
            assert!(s.mode_problem().is_some());
        }
    }

    #[test]
    fn a_pick_is_bound_or_refused_with_the_reason() {
        let mut s = Settings { mode: "background".into(), app: "Notepad".into(), ..Settings::default() };
        // A minimized app binds like any other (find_target takes it).
        assert_eq!(s.pick_target(" Calc ", |n| if n == "Calc" { Ok(()) } else { Err("no".into()) }), Ok(()));
        assert_eq!(s.app, "Calc");
        // Refused: the previous choice stays, and the person is told why.
        let why = s.pick_target("Paint", |_| Err("no open window of an app named \"Paint\"; start it first".into()));
        let why = why.unwrap_err();
        assert!(why.starts_with("SkyNet can't work in Paint"), "{why}");
        assert!(why.contains("start it first"), "{why}");
        assert_eq!(s.app, "Calc");
        let why = s.pick_target("open /x", |_| Ok(())).unwrap_err();
        assert!(why.contains("isn't an app name"), "{why}");
        assert_eq!(s.app, "Calc");
        // The first row clears the choice: Background waits for one.
        assert_eq!(s.pick_target("", |_| panic!("nothing to bind")), Ok(()));
        assert!(s.app.is_empty() && s.mode == "background");
        assert!(s.mode_problem().is_some());
    }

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
        assert_eq!((back.countdown_s, back.mode.as_str()), (10, "dry-run"), "drive without consent is dry-run");
        assert_eq!(back.provider, "openrouter:google/gemini-3.1-flash-lite");
        s.allow_drive(true);
        s.save(&path).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!((back.mode.as_str(), back.drive_consent), ("drive", crate::drive::VERSION), "consent is kept");
        std::fs::write(&path, "{\"mode\": \"drive\", \"drive_consent\": 0}").unwrap();
        assert_eq!(Settings::load(&path).unwrap().mode, "dry-run", "a hand-edited file cannot skip the consent");
        std::fs::write(&path, "{\"countdown_s\": 0, \"unknown\": 1}").unwrap();
        assert_eq!(Settings::load(&path).unwrap().countdown_s, 1, "older and newer files still load");
        assert!(Settings::load(&path).unwrap().memory, "Memory is on unless turned off, as on the Mac");
        assert!(!Settings::load(&path).unwrap().update_auto_check, "no update request unless turned on");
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
    fn the_private_monitor_round_trips() {
        let dir = std::env::temp_dir().join(format!("skynet-app-monitor-{}", std::process::id()));
        let path = dir.join("settings.json");
        let s = Settings {
            private_monitor: r"\\?\DISPLAY#DELA0F4#5&1&UID4353".into(),
            private_monitor_name: "DELL P2419H".into(),
            ..Settings::default()
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);
        // A file from before the setting existed: follow the app.
        std::fs::write(&path, "{\"app\": \"Notepad\"}").unwrap();
        let old = Settings::load(&path).unwrap();
        assert_eq!((old.app.as_str(), old.private_monitor.as_str()), ("Notepad", ""));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_theme_round_trips_and_follows_windows() {
        let dir = std::env::temp_dir().join(format!("skynet-app-theme-{}", std::process::id()));
        let path = dir.join("settings.json");
        assert_eq!(Settings::default().theme, "system", "System by default");
        for (i, t) in THEMES.iter().enumerate() {
            let s = Settings { theme: (*t).into(), ..Settings::default() };
            s.save(&path).unwrap();
            let back = Settings::load(&path).unwrap();
            assert_eq!(back, s);
            assert_eq!(back.theme_index(), i);
        }
        std::fs::write(&path, "{\"memory\": false}").unwrap();
        assert_eq!(Settings::load(&path).unwrap().theme, "system", "a file from before follows Windows");
        std::fs::write(&path, "{\"theme\": \"purple\"}").unwrap();
        assert_eq!(Settings::load(&path).unwrap().theme, "system", "an unknown theme follows Windows");
        let system = Settings::default();
        assert!(system.dark(true) && !system.dark(false), "System follows Windows");
        let light = Settings { theme: "light".into(), ..Settings::default() };
        assert!(!light.dark(true) && !light.dark(false));
        let dark = Settings { theme: "dark".into(), ..Settings::default() };
        assert!(dark.dark(true) && dark.dark(false));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn background_needs_an_app() {
        let mut s = Settings { mode: "background".into(), ..Settings::default() };
        assert!(s.mode_problem().is_some());
        s.app = "Notepad".into();
        assert!(s.mode_problem().is_none());
        assert_eq!(s.mode_index(), 1);
        assert!(s.brain_env().contains(&("SKYNET_PROVIDER".into(), "fake:demo".into())));
    }

    #[test]
    fn the_live_model_reaches_the_brain() {
        let s = Settings { live_provider: "openai-realtime:gpt-realtime-2.1".into(), ..Settings::default() };
        assert!(s.brain_env().contains(&("SKYNET_LIVE_PROVIDER".into(), "openai-realtime:gpt-realtime-2.1".into())));
        let odd = Settings { live_provider: "qwen-omni:x".into(), ..Settings::default() }.clamped();
        assert_eq!(odd.live_provider, crate::live::DEFAULT_PROVIDER, "one the app does not start: the default");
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
