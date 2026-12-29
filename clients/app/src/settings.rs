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
    /// Setup's model step was passed, so `provider` was chosen: setup that
    /// comes back shows it, also when it is the Demo.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub provider_chosen: bool,
    /// Setup's Voice step was passed, so `stt` was chosen: setup that comes
    /// back shows it, also when it is the default.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stt_chosen: bool,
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
    /// With speech to text on this computer, Live may still send the
    /// microphone and screen to Google (Gemini Live) or OpenAI (OpenAI
    /// Realtime): each company only with its own permission.
    #[serde(default)]
    pub allow_gemini_live: bool,
    #[serde(default)]
    pub allow_openai_live: bool,
    /// The person chose the Live model (Settings > Voice, or agreed to use
    /// one when turning Live on): it no longer follows the planner. None in
    /// a file from before this setting (`live_explicit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_chosen: Option<bool>,
    /// The companies the person agreed to for Live (`live::Company::id`:
    /// "gemini", "openai"): Live starts with one of them only. Agreed by
    /// saying Use when asked first (`live::start`); a file from before this
    /// setting counts a company whose Live permission was on (`load`).
    #[serde(default)]
    pub live_agreed: Vec<String>,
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

/// The companies agreed to for Live, as the brain reads them: comma-separated
/// ids ("gemini", "openai"), possibly none.
pub const LIVE_AGREED_ENV: &str = "SKYNET_LIVE_AGREED";

impl Default for Settings {
    fn default() -> Self {
        Settings {
            provider: "fake:demo".into(),
            decider: "local".into(),
            stt: "openai:gpt-4o-mini-transcribe".into(),
            provider_chosen: false,
            stt_chosen: false,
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
            allow_openai_live: false,
            live_chosen: None,
            live_agreed: Vec::new(),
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
        Settings::load_noting(path).map(|(s, _)| s)
    }

    /// `load`, and what the person is told once about the file: a Live model
    /// in it SkyNet cannot run is replaced by the default, which is not
    /// recorded as their choice (`live_chosen`), and the note says which one
    /// is selected.
    pub fn load_noting(path: &Path) -> Result<(Settings, Option<String>), String> {
        match std::fs::read(path) {
            Ok(bytes) => Settings::understand(path, &bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((Settings::default(), None)),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    /// `load_noting` for what was read from `path`: an error is about what
    /// the file says, never about reading it.
    fn understand(path: &Path, bytes: &[u8]) -> Result<(Settings, Option<String>), String> {
        let text = std::str::from_utf8(bytes).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let cannot = |e: serde_json::Error| format!("cannot read {}: {e}", path.display());
        let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(cannot)?;
        let migrate = v.get("live_agreed").is_none();
        let mut s: Settings = serde_json::from_value(v).map_err(cannot)?;
        if migrate {
            // A file from before Live asked per company: only a company
            // whose Live permission the person turned on counts as agreed.
            for c in [crate::live::Company::Gemini, crate::live::Company::OpenAi] {
                if c.allowed(&s) {
                    s.agree_live(c);
                }
            }
        }
        let named = s.live_provider.trim().to_string();
        let unsupported = !named.is_empty() && crate::live::provider(&named) != named;
        let mut s = s.clamped();
        let note = unsupported.then(|| {
            s.live_chosen = Some(false);
            let named: String = named.chars().take(60).collect();
            let label = crate::live::Company::of(&s.live_provider).map_or("The offline try-out", |c| c.label());
            format!(
                "The Live model in settings.json ({named}) is not supported. {label} ({}) is selected; choose \
                 another in Settings > Voice.",
                s.live_provider
            )
        });
        Ok((s, note))
    }

    /// `load_noting` for the start of the app: a file that cannot be
    /// understood is set aside (renamed, never deleted) and the defaults are
    /// used, so the disclosure and every consent are asked again. The third
    /// value says so, for the person. A file that is there and cannot be
    /// read (in use, no permission) is an error: it may be a good one.
    #[allow(clippy::type_complexity)]
    pub fn load_or_set_aside(path: &Path) -> Result<(Settings, Option<String>, Option<String>), String> {
        // Another program (a backup, a virus scanner) may hold it for a moment.
        let mut tries = 0;
        let bytes = loop {
            match std::fs::read(path) {
                Ok(b) => break b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Settings::default(), None, None)),
                Err(e) => {
                    tries += 1;
                    if tries == 5 {
                        return Err(format!("cannot read {}: {e}", path.display()));
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        };
        // What was read, not the file again: it may be held by now, and a good
        // file must never be taken for a broken one.
        let why = match Settings::understand(path, &bytes) {
            Ok((s, note)) => return Ok((s, note, None)),
            Err(why) => why,
        };
        let aside = (1..)
            .map(|n| path.with_file_name(if n == 1 { "settings.broken.json".into() } else { format!("settings.broken-{n}.json") }))
            .find(|p| !p.exists())
            .unwrap_or_else(|| path.with_extension("broken"));
        std::fs::rename(path, &aside).map_err(|e| format!("{why}; and it could not be set aside: {e}"))?;
        crate::applog::line(&format!("settings set aside as {}: {why}", aside.display()));
        let told = format!(
            "SkyNet could not read its settings file, so it starts with the default settings and asks for your \
             agreement again. Your saved keys are not affected.\n\nThe old file was kept as {}.",
            aside.display()
        );
        Ok((Settings::default(), None, Some(told)))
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
        env.push(("SKYNET_ALLOW_OPENAI_LIVE".into(), if self.allow_openai_live { "1" } else { "0" }.into()));
        // The companies agreed to for Live: the brain starts Live with no other.
        let agreed: Vec<&str> = [crate::live::Company::Gemini, crate::live::Company::OpenAi]
            .into_iter()
            .filter(|c| self.live_agreed_to(*c))
            .map(crate::live::Company::id)
            .collect();
        env.push((LIVE_AGREED_ENV.into(), agreed.join(",")));
        env
    }

    /// The person chose the Live model, so it no longer follows the planner.
    /// A file from before this was kept: a Live model other than the default
    /// was chosen, the untouched default was not.
    pub fn live_explicit(&self) -> bool {
        self.live_chosen.unwrap_or_else(|| crate::live::provider(&self.live_provider) != crate::live::DEFAULT_PROVIDER)
    }

    /// The person picked `spec` to plan. Until they choose the Live model
    /// themselves, Live follows to the same company (Gemini, OpenAI); any
    /// other planner leaves it as it is.
    /// While Live is on or comes back after the restart (`live_active`,
    /// `live::Switch::active`), the Live model never moves: Live never
    /// switches company by itself. Following agrees to nothing: turning Live
    /// on with a company not agreed to asks first (`live::start`).
    pub fn pick_planner(&mut self, spec: &str, live_active: bool) {
        self.provider = spec.trim().to_string();
        if live_active || self.live_explicit() {
            return;
        }
        let company = match crate::providers::key_vendor(&self.provider).as_deref() {
            Some("gemini") => crate::live::Company::Gemini,
            Some("openai") => crate::live::Company::OpenAi,
            _ => return,
        };
        self.live_provider = company.spec().to_string();
        self.live_chosen = Some(false);
    }

    /// A key for `env` was just saved (Settings > Models or Voice), with
    /// `shown` in the window's planner field. While the Demo is still the
    /// planner, saved and shown, the person adding a key wants to use it:
    /// that provider's model is picked (Live may follow). A Demo picked in
    /// the window but not saved yet is a choice of its own and stays. True
    /// when the planner changed.
    pub fn key_saved(&mut self, env: &str, shown: &str, live_active: bool) -> bool {
        let demo = crate::onboarding::DEMO;
        if self.provider.trim() != demo || shown.trim() != demo {
            return false;
        }
        match crate::providers::planner_for_key(env) {
            Some(spec) => {
                self.pick_planner(spec, live_active);
                true
            }
            None => false,
        }
    }

    /// The person agreed to `c` for Live (its own agreement: the other
    /// company's never counts).
    pub fn live_agreed_to(&self, c: crate::live::Company) -> bool {
        self.live_agreed.iter().any(|id| id == c.id())
    }

    /// The person agreed to `c` for Live (and to it only).
    pub fn agree_live(&mut self, c: crate::live::Company) {
        if !self.live_agreed_to(c) {
            self.live_agreed.push(c.id().to_string());
        }
    }

    /// The person took their agreement to `c` for Live back: the next
    /// start with it asks again.
    pub fn forget_live(&mut self, c: crate::live::Company) {
        self.live_agreed.retain(|id| id != c.id());
    }

    /// Settings > Voice's "Ask again before using Live": every agreement goes.
    pub fn ask_live_again(&mut self) {
        self.live_agreed.clear();
    }

    /// Settings > Voice's permissions as saved; one turned from on to off
    /// also takes that company's agreement back (`forget_live`).
    pub fn set_live_allowed(&mut self, gemini: bool, openai: bool) {
        use crate::live::Company;
        for (c, on) in [(Company::Gemini, gemini), (Company::OpenAi, openai)] {
            if c.allowed(self) && !on {
                self.forget_live(c);
            }
            c.set_allowed(self, on);
        }
    }

    /// The person chose the Live model.
    pub fn choose_live(&mut self, spec: &str) {
        self.live_provider = crate::live::provider(spec);
        self.live_chosen = Some(true);
    }

    /// What Settings says after a save, `before` being the settings it
    /// replaced. A session starts again only when something it uses changed,
    /// and after a running task (`changes.rs`); the brain's process is
    /// restarted only when what it reads at start changed (`brain_env`):
    /// `Supervisor::ensure` keeps a running brain whose environment is the
    /// same.
    pub fn saved_note(&self, before: &Settings) -> &'static str {
        if self.brain_env() == before.brain_env() {
            "Saved. The new settings apply now."
        } else {
            "Saved. SkyNet reconnects with the new settings."
        }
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

    /// A Live model in settings.json that SkyNet cannot run (hand-edited, or
    /// from another build): the default is selected, not as the person's own
    /// choice, and they are told once which one.
    #[test]
    fn an_unsupported_live_model_in_the_file_is_replaced_and_said() {
        let dir = std::env::temp_dir().join(format!("skynet-settings-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"live_provider": "acme-live:x1", "live_chosen": true, "live_agreed": []}"#).unwrap();
        let (s, note) = Settings::load_noting(&path).unwrap();
        assert_eq!(s.live_provider, crate::live::DEFAULT_PROVIDER);
        assert_eq!(s.live_chosen, Some(false), "not recorded as the person's choice");
        assert!(!s.live_explicit());
        let note = note.expect("said once");
        assert!(note.contains("acme-live:x1") && note.contains("not supported") && note.contains("Gemini Live"), "{note}");
        assert_eq!(Settings::load(&path).unwrap(), s, "load is the same settings");
        // A model SkyNet runs: nothing to say, the choice kept.
        std::fs::write(&path, r#"{"live_provider": "openai-realtime:gpt-realtime-2.1", "live_chosen": true, "live_agreed": []}"#).unwrap();
        let (s, note) = Settings::load_noting(&path).unwrap();
        assert_eq!((s.live_chosen, note), (Some(true), None));
        let _ = std::fs::remove_dir_all(&dir);
    }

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
        let mut s = Settings {
            countdown_s: 99,
            mode: "drive".into(),
            provider: "openrouter:google/gemini-3.1-flash-lite".into(),
            ..Settings::default()
        };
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
    fn a_broken_file_is_kept_aside_and_nothing_counts_as_agreed() {
        let dir = std::env::temp_dir().join(format!("skynet-app-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let start = || Settings::load_or_set_aside(&path).unwrap();
        assert_eq!(start(), (Settings::default(), None, None), "a first run");
        // Cut short by a crash or a full disk, with consents in it.
        let broken = "{\"mode\": \"drive\", \"disclosure\": 9, \"drive_consent\": 9, \"live_agreed\": [\"openai\"";
        for name in ["settings.broken.json", "settings.broken-2.json"] {
            std::fs::write(&path, broken).unwrap();
            let (s, _, told) = start();
            assert_eq!(s, Settings::default());
            assert_eq!((s.disclosure, s.drive_consent, s.onboarding), (0, 0, 0), "asked again");
            assert!(s.live_agreed.is_empty() && s.mode == "dry-run");
            assert!(told.unwrap().contains(name));
            assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), broken, "kept as it was");
            assert!(!path.exists());
        }
        // Not text at all.
        std::fs::write(&path, [0xFF, 0xFE, 0x00]).unwrap();
        assert!(start().2.is_some());
        // There, but not a file that can be read: an error, nothing is moved.
        std::fs::create_dir(&path).unwrap();
        assert!(Settings::load_or_set_aside(&path).is_err());
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_live_company_has_its_own_consent() {
        let s = Settings::default();
        assert!(!s.allow_openai_live, "off until allowed");
        assert!(s.brain_env().contains(&("SKYNET_ALLOW_OPENAI_LIVE".into(), "0".into())));
        assert!(s.brain_env().contains(&("SKYNET_ALLOW_GEMINI_LIVE".into(), "0".into())));
        let openai = Settings { allow_openai_live: true, ..Settings::default() };
        assert!(openai.brain_env().contains(&("SKYNET_ALLOW_OPENAI_LIVE".into(), "1".into())));
        assert!(openai.brain_env().contains(&("SKYNET_ALLOW_GEMINI_LIVE".into(), "0".into())), "never the other's");
        let gemini = Settings { allow_gemini_live: true, ..Settings::default() };
        assert!(gemini.brain_env().contains(&("SKYNET_ALLOW_GEMINI_LIVE".into(), "1".into())));
        assert!(gemini.brain_env().contains(&("SKYNET_ALLOW_OPENAI_LIVE".into(), "0".into())));
        // A file from before loads unchanged: Gemini's consent keeps its meaning.
        let dir = std::env::temp_dir().join(format!("skynet-app-live-consent-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "{\"allow_gemini_live\": true, \"live_provider\": \"gemini-live:gemini-4-live\"}").unwrap();
        let old = Settings::load(&path).unwrap();
        assert!(old.allow_gemini_live && !old.allow_openai_live);
        assert_eq!(old.live_provider, crate::live::DEFAULT_PROVIDER);
        openai.save(&path).unwrap();
        assert!(Settings::load(&path).unwrap().allow_openai_live, "round trip");
        let _ = std::fs::remove_dir_all(dir);
    }

    const GEMINI_PLANNER: &str = "gemini:gemini-3.1-flash-lite";
    const OPENAI_PLANNER: &str = "openai:gpt-6-luna";
    const GEMINI_LIVE: &str = "gemini-live:gemini-4-live";
    const OPENAI_LIVE: &str = "openai-realtime:gpt-realtime-2.1";
    const DEMO_PLANNER: &str = "fake:demo";

    /// Picking a planner brings Live along to the same company, until the
    /// person chooses the Live model themselves: a deliberate mix stays.
    #[test]
    fn the_live_model_follows_the_planner_until_chosen() {
        let mut s = Settings::default();
        assert!(!s.live_explicit(), "a fresh install has not chosen");
        s.pick_planner(OPENAI_PLANNER, false);
        assert_eq!((s.provider.as_str(), s.live_provider.as_str()), (OPENAI_PLANNER, OPENAI_LIVE));
        assert!(!s.live_explicit(), "following is not choosing");
        s.pick_planner(GEMINI_PLANNER, false);
        assert_eq!(s.live_provider, GEMINI_LIVE);
        for other in ["anthropic:claude-haiku-5-5", "openrouter:google/gemini-3.1-flash-lite", "chatgpt:default", "fake:demo"] {
            s.pick_planner(other, false);
            assert_eq!(s.live_provider, GEMINI_LIVE, "{other}: Live stays as it was");
        }
        // Chosen: OpenAI plans, Gemini is Live, and that is kept.
        s.choose_live(GEMINI_LIVE);
        assert!(s.live_explicit());
        s.pick_planner(OPENAI_PLANNER, false);
        assert_eq!((s.provider.as_str(), s.live_provider.as_str()), (OPENAI_PLANNER, GEMINI_LIVE));
        // The choice is remembered across a save.
        let dir = std::env::temp_dir().join(format!("skynet-app-live-follow-{}", std::process::id()));
        let path = dir.join("settings.json");
        s.save(&path).unwrap();
        let mut back = Settings::load(&path).unwrap();
        assert!(back.live_explicit());
        back.pick_planner(GEMINI_PLANNER, false);
        back.pick_planner(OPENAI_PLANNER, false);
        assert_eq!(back.live_provider, GEMINI_LIVE);
        // A file from before this setting: a Live model other than the
        // default was chosen; the untouched default was not.
        std::fs::write(&path, format!("{{\"live_provider\": \"{OPENAI_LIVE}\"}}")).unwrap();
        assert!(Settings::load(&path).unwrap().live_explicit());
        std::fs::write(&path, "{\"provider\": \"openai:gpt-6-luna\"}").unwrap();
        let old = Settings::load(&path).unwrap();
        assert!(!old.live_explicit());
        assert_eq!(old.live_provider, GEMINI_LIVE, "loading never rewrites the Live model");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// While Live is on (or coming back after a restart), neither a new
    /// planner nor a saved key moves the Live model; following agrees to
    /// nothing, on or off.
    #[test]
    fn the_live_model_never_follows_while_live_is_on() {
        use crate::live::Company;
        let mut s = Settings::default();
        s.pick_planner(OPENAI_PLANNER, true);
        assert_eq!((s.provider.as_str(), s.live_provider.as_str()), (OPENAI_PLANNER, GEMINI_LIVE));
        assert!(!s.live_explicit(), "still not chosen: it may follow once Live is off");
        s.pick_planner(OPENAI_PLANNER, false);
        assert_eq!(s.live_provider, OPENAI_LIVE);
        assert!(s.live_agreed.is_empty(), "following agrees to nothing");
        let mut s = Settings::default();
        assert!(s.key_saved("OPENAI_API_KEY", DEMO_PLANNER, true), "the planner still leaves the Demo");
        assert_eq!((s.provider.as_str(), s.live_provider.as_str()), (OPENAI_PLANNER, GEMINI_LIVE));
        assert!(!s.live_agreed_to(Company::OpenAi) && !s.live_agreed_to(Company::Gemini));
    }

    /// Agreement to a company for Live is kept per company; a file from
    /// before it counts only a company whose Live permission was on.
    #[test]
    fn live_agreement_is_per_company_and_old_files_migrate() {
        use crate::live::Company;
        let dir = std::env::temp_dir().join(format!("skynet-app-live-agreed-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Settings::default();
        assert!(!s.live_agreed_to(Company::Gemini) && !s.live_agreed_to(Company::OpenAi), "a fresh install agreed to none");
        s.agree_live(Company::OpenAi);
        s.agree_live(Company::OpenAi);
        assert_eq!(s.live_agreed, ["openai"], "once");
        assert!(!s.live_agreed_to(Company::Gemini));
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s, "round trip");
        // Files from before: only a permission that was on is agreement.
        for (file, gemini, openai) in [
            ("{\"allow_gemini_live\": true}", true, false),
            ("{\"allow_openai_live\": true, \"live_provider\": \"openai-realtime:gpt-realtime-2.1\"}", false, true),
            ("{\"allow_gemini_live\": true, \"allow_openai_live\": true}", true, true),
            ("{\"live_provider\": \"openai-realtime:gpt-realtime-2.1\", \"live_chosen\": true}", false, false),
            ("{\"provider\": \"gemini:gemini-3.1-flash-lite\"}", false, false),
        ] {
            std::fs::write(&path, file).unwrap();
            let old = Settings::load(&path).unwrap();
            assert_eq!((old.live_agreed_to(Company::Gemini), old.live_agreed_to(Company::OpenAi)), (gemini, openai), "{file}");
        }
        // A file that has the setting is taken as it is.
        std::fs::write(&path, "{\"allow_gemini_live\": true, \"live_agreed\": []}").unwrap();
        assert!(!Settings::load(&path).unwrap().live_agreed_to(Company::Gemini));
        std::fs::write(&path, "{\"live_agreed\": [\"gemini\", \"qwen\"]}").unwrap();
        let back = Settings::load(&path).unwrap();
        assert!(back.live_agreed_to(Company::Gemini) && !back.live_agreed_to(Company::OpenAi));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The brain is told which companies were agreed to (SKYNET_LIVE_AGREED,
    /// always set, known ids only, Gemini first). An agreement can be taken
    /// back: by turning the company's permission off, or all at once.
    #[test]
    fn live_agreement_reaches_the_brain_and_can_be_taken_back() {
        use crate::live::Company;
        let agreed = |s: &Settings| s.brain_env().into_iter().find(|(k, _)| k == LIVE_AGREED_ENV).map(|(_, v)| v);
        let mut s = Settings::default();
        assert_eq!(agreed(&s).as_deref(), Some(""), "set even when none");
        s.agree_live(Company::OpenAi);
        assert_eq!(agreed(&s).as_deref(), Some("openai"));
        s.agree_live(Company::Gemini);
        assert_eq!(agreed(&s).as_deref(), Some("gemini,openai"), "Gemini first");
        s.live_agreed.push("qwen".into());
        assert_eq!(agreed(&s).as_deref(), Some("gemini,openai"), "known ids only");
        s.forget_live(Company::Gemini);
        assert!(!s.live_agreed_to(Company::Gemini) && s.live_agreed_to(Company::OpenAi));
        assert_eq!(agreed(&s).as_deref(), Some("openai"));
        // Settings > Voice: a permission turned off takes that company's agreement back.
        let mut s = Settings { allow_gemini_live: true, allow_openai_live: true, ..Settings::default() };
        s.agree_live(Company::Gemini);
        s.agree_live(Company::OpenAi);
        s.set_live_allowed(false, true);
        assert!(!s.allow_gemini_live && s.allow_openai_live);
        assert!(!s.live_agreed_to(Company::Gemini) && s.live_agreed_to(Company::OpenAi));
        // A permission that was off already (speech in the cloud) takes nothing back.
        let mut s = Settings::default();
        s.agree_live(Company::OpenAi);
        s.set_live_allowed(false, false);
        assert!(s.live_agreed_to(Company::OpenAi));
        s.set_live_allowed(true, false);
        assert!(s.allow_gemini_live && !s.live_agreed_to(Company::Gemini), "a permission is no agreement");
        // "Ask again before using Live": every agreement goes.
        s.agree_live(Company::Gemini);
        s.ask_live_again();
        assert!(s.live_agreed.is_empty());
        assert_eq!(agreed(&s).as_deref(), Some(""));
        // Agreeing or taking it back restarts the brain with the new list.
        let mut after = Settings::default();
        after.agree_live(Company::Gemini);
        assert_eq!(after.saved_note(&Settings::default()), "Saved. SkyNet reconnects with the new settings.");
    }

    /// Gemini and OpenAI each for planning and for Live, in every mix: each
    /// saves, loads back and starts the brain with what was picked.
    #[test]
    fn every_planner_and_live_mix_reaches_the_brain() {
        let dir = std::env::temp_dir().join(format!("skynet-app-live-mix-{}", std::process::id()));
        let path = dir.join("settings.json");
        use crate::secrets::KeyStore;
        let keys = crate::secrets::MemoryStore::default();
        keys.set("GEMINI_API_KEY", "AIzaSyFAKE-0123456789abcdefghij").unwrap();
        keys.set("OPENAI_API_KEY", "sk-proj-FAKE0123456789abcdefghij").unwrap();
        for (planner, live) in
            [(GEMINI_PLANNER, GEMINI_LIVE), (OPENAI_PLANNER, OPENAI_LIVE), (OPENAI_PLANNER, GEMINI_LIVE), (GEMINI_PLANNER, OPENAI_LIVE)]
        {
            let mut s = Settings::default();
            s.pick_planner(planner, false);
            if s.live_provider != live {
                s.choose_live(live);
            }
            s.save(&path).unwrap();
            let back = Settings::load(&path).unwrap();
            assert_eq!(back, s, "{planner} + {live}");
            let env = crate::brain_env(&back, &keys).unwrap();
            let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
            assert_eq!(get("SKYNET_PROVIDER"), Some(planner));
            assert_eq!(get("SKYNET_LIVE_PROVIDER"), Some(live));
            assert!(get("GEMINI_API_KEY").is_some() && get("OPENAI_API_KEY").is_some(), "both keys go to the brain");
            assert_eq!(crate::live::Company::of(live).map(|c| c.key_env()), Some(if live == GEMINI_LIVE { "GEMINI_API_KEY" } else { "OPENAI_API_KEY" }));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A key saved while the Demo plans: that provider's model is picked.
    #[test]
    fn a_key_saved_on_the_demo_picks_its_model() {
        const DEMO: &str = "fake:demo";
        let mut s = Settings::default();
        assert_eq!(s.provider, DEMO);
        assert!(s.key_saved("OPENAI_API_KEY", DEMO, false));
        assert_eq!((s.provider.as_str(), s.live_provider.as_str()), (OPENAI_PLANNER, OPENAI_LIVE), "Live follows, not chosen yet");
        assert!(!s.key_saved("GEMINI_API_KEY", OPENAI_PLANNER, false), "a real model is never replaced");
        assert_eq!(s.provider, OPENAI_PLANNER);
        for (env, planner) in [
            ("GEMINI_API_KEY", GEMINI_PLANNER),
            ("ANTHROPIC_API_KEY", "anthropic:claude-haiku-5-5"),
            ("OPENROUTER_API_KEY", "openrouter:google/gemini-3.1-flash-lite"),
            ("GROQ_API_KEY", crate::providers::GROQ_PLANNER),
            ("DEEPSEEK_API_KEY", "deepseek:deepseek-flash"),
        ] {
            let mut s = Settings::default();
            assert!(s.key_saved(env, DEMO, false), "{env}");
            assert_eq!(s.provider, planner);
        }
        // A key that plans nothing (speech, the safety checker), or whose model
        // the picker does not offer (Mistral), changes nothing.
        let mut s = Settings::default();
        for env in ["MISTRAL_API_KEY", "DEEPGRAM_API_KEY", "TYPESAFE_API_KEY", "DASHSCOPE_API_KEY", "NOPE"] {
            assert!(!s.key_saved(env, DEMO, false), "{env}");
            assert_eq!(s.provider, DEMO);
        }
        // The Demo picked again in the window (not saved yet): it stays.
        let mut s = Settings { provider: OPENAI_PLANNER.into(), ..Settings::default() };
        assert!(!s.key_saved("GEMINI_API_KEY", DEMO, false));
        assert_eq!(s.provider, OPENAI_PLANNER);
        // Live chosen by the person stays when the planner moves.
        let mut s = Settings::default();
        s.choose_live(GEMINI_LIVE);
        assert!(s.key_saved("OPENAI_API_KEY", " fake:demo ", false));
        assert_eq!((s.provider.as_str(), s.live_provider.as_str()), (OPENAI_PLANNER, GEMINI_LIVE));
    }

    /// Save may start a new session, but the brain's process restarts only
    /// when its environment changed (`Supervisor::ensure`): the note must not
    /// promise a restart that does not happen.
    #[test]
    fn the_save_note_says_whether_the_brain_restarts() {
        const RESTARTS: &str = "Saved. SkyNet reconnects with the new settings.";
        let keys = crate::secrets::MemoryStore::default();
        // What the supervisor compares (with the exe and the log it never changes here).
        let env = |s: &Settings| crate::brain_env(s, &keys).unwrap();
        let before = Settings::default();
        type Change = fn(&mut Settings);
        let changes: [(&str, Change, bool); 15] = [
            ("the model", |s| s.provider = "openai:gpt-6-luna".into(), true),
            ("the safety checker", |s| s.decider = "openai:gpt-6-luna".into(), true),
            ("speech to text", |s| s.stt = "groq:whisper-large-v3-turbo".into(), true),
            ("confirmations", |s| s.confirmations = !s.confirmations, true),
            ("the Live model", |s| s.live_provider = "openai-realtime:gpt-realtime-2.1".into(), true),
            ("Gemini Live", |s| s.allow_gemini_live = true, true),
            ("OpenAI Realtime", |s| s.allow_openai_live = true, true),
            ("the countdown", |s| s.countdown_s = 9, false),
            ("the theme", |s| s.theme = "dark".into(), false),
            ("the microphone", |s| s.mic_device = "{0.0.1.00000000}.{abc}".into(), false),
            ("spoken replies", |s| s.speak_replies = true, false),
            ("Memory", |s| s.memory = false, false),
            ("launch at login", |s| s.launch_at_login = true, false),
            ("the mode", |s| s.mode = "background".into(), false),
            ("the app", |s| s.app = "notepad".into(), false),
        ];
        for (what, change, restarts) in changes {
            let mut after = before.clone();
            change(&mut after);
            let after = after.clamped();
            assert_eq!(env(&before) != env(&after), restarts, "{what}: only these reach the brain's environment");
            assert_eq!(after.saved_note(&before) == RESTARTS, restarts, "{what}: {}", after.saved_note(&before));
        }
        // Nothing changed: nothing restarts, and it says so.
        assert_eq!(before.saved_note(&before), "Saved. The new settings apply now.");
        // Several at once: one restart is enough to say so.
        let both = Settings { theme: "dark".into(), provider: "openai:gpt-6-luna".into(), ..before.clone() };
        assert_eq!(both.saved_note(&before), RESTARTS);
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
