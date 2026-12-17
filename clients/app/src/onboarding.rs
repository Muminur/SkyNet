//! First-run onboarding: Welcome, what is sent (the disclosure), the model
//! and its key, voice, then launch at login and Try it. This decides which
//! step comes next, what each one needs and what it saves; `ui.rs` draws it.
//! Finishing stores [`VERSION`], so a later onboarding with new steps runs
//! again. Keys go straight to the key store and are never kept or shown.

use std::path::Path;

use crate::Settings;
use crate::disclosure;
use crate::login::{self, RunKey};
use crate::secrets::{KeyStore, check_key};

/// Raise it when the steps change enough to show them again.
pub const VERSION: u32 = 1;

/// On-device speech to text, the voice step's default.
pub const STT_LOCAL: &str = "parakeet:v3";

/// The push-to-talk keys, shown on the voice step.
pub const TALK_KEYS: [&str; 2] = ["Ctrl", "Space"];

/// Does this user still need onboarding (or a disclosure it carries)?
pub fn needed(s: &Settings) -> bool {
    s.onboarding < VERSION || disclosure::needed(s.disclosure)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Welcome,
    Share,
    Model,
    Voice,
    Finish,
}

impl Step {
    pub const ALL: [Step; 5] = [Step::Welcome, Step::Share, Step::Model, Step::Voice, Step::Finish];

    pub fn index(self) -> usize {
        Step::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn title(self) -> &'static str {
        match self {
            Step::Welcome => "Welcome to SkyNet",
            Step::Share => "What is sent, and to whom",
            Step::Model => "Pick your model",
            Step::Voice => "Talk to it",
            Step::Finish => "All set",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Step::Welcome => {
                "Ask in plain words. SkyNet looks at your screen, plans the steps and shows them; it acts only in \
                 the mode you pick, and asks before anything that matters."
            }
            Step::Share => "Nothing leaves your computer until you agree.",
            Step::Model => "It plans every step. Your key stays in Windows Credential Manager.",
            Step::Voice => "Pick how your voice becomes text. Answers appear written on screen.",
            Step::Finish => "SkyNet lives in the tray, by the clock. Dry-run is on, so nothing is clicked yet.",
        }
    }

    /// The primary button's words.
    pub fn primary(self) -> &'static str {
        match self {
            Step::Welcome => "Get started",
            Step::Share => "I understand",
            Step::Finish => "Try it",
            _ => "Continue",
        }
    }
}

/// A model provider the model step offers.
pub struct Provider {
    pub label: &'static str,
    /// The planner, `vendor:model`.
    pub planner: &'static str,
    /// The key's environment name (one of `secrets::KEYS`), if it needs one.
    pub env: Option<&'static str>,
    /// How its keys start: a format check only, nothing is sent anywhere.
    pub prefix: &'static str,
    /// Where to get a key, plain words.
    pub hint: &'static str,
}

pub const PROVIDERS: &[Provider] = &[
    Provider {
        label: "OpenRouter",
        planner: "openrouter:google/gemini-3.1-flash-lite",
        env: Some("OPENROUTER_API_KEY"),
        prefix: "sk-or-",
        hint: "One key for many models: openrouter.ai/keys",
    },
    Provider {
        label: "OpenAI",
        planner: "openai:gpt-6-luna",
        env: Some("OPENAI_API_KEY"),
        prefix: "sk-",
        hint: "Get one at platform.openai.com/api-keys",
    },
    Provider {
        label: "Anthropic",
        planner: "anthropic:claude-haiku-5-5",
        env: Some("ANTHROPIC_API_KEY"),
        prefix: "sk-ant-",
        hint: "Get one at console.anthropic.com/settings/keys",
    },
    Provider {
        label: "Gemini",
        planner: "gemini:gemini-3.1-flash-lite",
        env: Some("GEMINI_API_KEY"),
        prefix: "AIza",
        hint: "Get one at aistudio.google.com/apikey",
    },
    Provider {
        label: "DeepSeek",
        planner: "deepseek:deepseek-flash",
        env: Some("DEEPSEEK_API_KEY"),
        prefix: "sk-",
        hint: "Get one at platform.deepseek.com/api_keys",
    },
    Provider {
        label: "Demo",
        planner: "fake:demo",
        env: None,
        prefix: "",
        hint: "A scripted model for a first look: no key, no network. It never acts.",
    },
];

fn vendor(planner: &str) -> &str {
    planner.split(':').next().unwrap_or("").trim()
}

/// A pasted key, checked for its shape only (never sent anywhere to test it).
/// Errors never repeat the key.
pub fn check_format(p: &Provider, key: &str) -> Result<String, String> {
    let k = check_key(key)?;
    if !k.starts_with(p.prefix) {
        return Err(format!("{} keys start with \"{}\". Check that the whole key was pasted.", p.label, p.prefix));
    }
    if k.len() < p.prefix.len() + 16 {
        return Err("That key looks too short. Check that the whole key was pasted.".into());
    }
    Ok(k)
}

/// How the voice step's choices map to `Settings::stt`.
pub const VOICES: [&str; 2] = ["On this computer (Parakeet)", "No voice"];

/// What closing setup early does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    /// Nothing was agreed yet: quit, nothing was shared.
    Quit,
    /// The disclosure stands: close setup and keep the current settings.
    Close,
}

/// One run of onboarding. No `Debug`: it holds a pasted key until it is saved.
pub struct Flow {
    pub step: Step,
    /// Index into [`PROVIDERS`].
    pub provider: usize,
    /// The pasted key, until Continue saves it.
    pub key: String,
    /// Index into [`VOICES`].
    pub voice: usize,
    pub at_login: bool,
    /// Skip was chosen on the model step: no key now.
    pub skipped_key: bool,
}

impl Flow {
    /// Start over from the current settings (a first run, or Run setup again).
    pub fn new(s: &Settings) -> Flow {
        let have = vendor(&s.provider);
        // The Demo is where a fresh install starts; offer a real model first.
        let provider = PROVIDERS
            .iter()
            .position(|p| p.env.is_some() && vendor(p.planner) == have)
            .unwrap_or(0);
        Flow {
            step: Step::Welcome,
            provider,
            key: String::new(),
            voice: if s.stt.trim().is_empty() && s.onboarding > 0 { 1 } else { 0 },
            at_login: s.launch_at_login,
            skipped_key: false,
        }
    }

    pub fn chosen(&self) -> &'static Provider {
        &PROVIDERS[self.provider.min(PROVIDERS.len() - 1)]
    }

    pub fn pick_provider(&mut self, i: usize) {
        if i < PROVIDERS.len() && i != self.provider {
            self.provider = i;
            self.key.clear();
            self.skipped_key = false;
        }
    }

    /// Is the chosen provider's key already in the store?
    pub fn key_saved(&self, keys: &dyn KeyStore) -> bool {
        match self.chosen().env {
            Some(env) => keys.get(env).ok().flatten().is_some_and(|v| !v.is_empty()),
            None => true,
        }
    }

    /// The line under the key field.
    pub fn key_note(&self, keys: &dyn KeyStore) -> String {
        let p = self.chosen();
        match p.env {
            None => p.hint.to_string(),
            Some(_) if self.key_saved(keys) => {
                format!("A {} key is already saved. Paste a new one to replace it, or continue.", p.label)
            }
            Some(env) => format!("{}. Kept as SkyNet/{env} in Windows Credential Manager.", p.hint),
        }
    }

    /// Can the model step offer "Skip, I'll add it in Settings"?
    pub fn can_skip_key(&self) -> bool {
        self.step == Step::Model && self.chosen().env.is_some()
    }

    pub fn can_go_back(&self) -> bool {
        self.step != Step::Welcome
    }

    pub fn back(&mut self) {
        if let Some(i) = self.step.index().checked_sub(1) {
            self.step = Step::ALL[i];
        }
    }

    /// Continue: check what this step needs and keep what it gives. The
    /// disclosure is accepted on its own step (in `s`, for the caller to
    /// save); a pasted key goes to `keys` and is dropped from memory. On the
    /// last step this does nothing: [`Flow::finish`] ends it.
    pub fn next(&mut self, s: &mut Settings, keys: &dyn KeyStore) -> Result<(), String> {
        match self.step {
            Step::Share => s.disclosure = disclosure::VERSION,
            Step::Model => {
                let p = self.chosen();
                if let Some(env) = p.env {
                    if !self.key.trim().is_empty() {
                        let k = check_format(p, &self.key)?;
                        keys.set(env, &k)?;
                        self.key.clear();
                    } else if !self.key_saved(keys) {
                        return Err(format!("Paste your {} key, or skip and add it later in Settings.", p.label));
                    }
                }
                self.skipped_key = false;
            }
            Step::Finish => return Ok(()),
            _ => {}
        }
        self.step = Step::ALL[self.step.index() + 1];
        Ok(())
    }

    /// "Skip, I'll add it in Settings": no key now, on to Voice.
    pub fn skip_key(&mut self) {
        if self.can_skip_key() {
            self.key.clear();
            self.skipped_key = true;
            self.step = Step::Voice;
        }
    }

    /// The planner to keep: the chosen one when it can run (its key is
    /// saved, or it needs none), else what was there. A model already set for
    /// the same vendor (say a bigger one) stays.
    pub fn planner(&self, s: &Settings, keys: &dyn KeyStore) -> String {
        let p = self.chosen();
        if !self.key_saved(keys) {
            return s.provider.clone();
        }
        if vendor(&s.provider) == vendor(p.planner) { s.provider.clone() } else { p.planner.to_string() }
    }

    /// Try it: save everything, mark onboarding done and match the login
    /// item to the toggle. The settings are saved even if the login item fails.
    pub fn finish(
        &mut self,
        s: &mut Settings,
        path: &Path,
        keys: &dyn KeyStore,
        run: &dyn RunKey,
        exe: &Path,
    ) -> Result<(), String> {
        s.provider = self.planner(s, keys);
        s.stt = if self.voice == 0 { STT_LOCAL.to_string() } else { String::new() };
        s.launch_at_login = self.at_login;
        s.disclosure = s.disclosure.max(disclosure::VERSION);
        s.onboarding = VERSION;
        self.key.clear();
        let saved = s.save(path);
        let login = login::apply(run, self.at_login, exe);
        saved.and(login)
    }

    /// Esc or the close box, after the user confirmed.
    pub fn leave(&mut self, s: &Settings) -> Leave {
        self.key.clear();
        if disclosure::needed(s.disclosure) { Leave::Quit } else { Leave::Close }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use super::*;
    use crate::secrets::{KEYS, MemoryStore};

    #[derive(Default)]
    struct FakeRun(RefCell<Option<String>>);

    impl RunKey for FakeRun {
        fn get(&self) -> Result<Option<String>, String> {
            Ok(self.0.borrow().clone())
        }
        fn set(&self, c: &str) -> Result<(), String> {
            *self.0.borrow_mut() = Some(c.into());
            Ok(())
        }
        fn delete(&self) -> Result<(), String> {
            *self.0.borrow_mut() = None;
            Ok(())
        }
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("skynet-app-onboarding-{name}-{}", std::process::id())).join("settings.json")
    }

    const EXE: &str = r"C:\Program Files\SkyNet\skynet.exe";

    #[test]
    fn runs_until_this_version_is_finished() {
        let mut s = Settings::default();
        assert!(needed(&s), "first run");
        s.onboarding = VERSION;
        assert!(needed(&s), "the disclosure is part of it");
        s.disclosure = disclosure::VERSION;
        assert!(!needed(&s));
        s.onboarding = VERSION - 1;
        assert!(needed(&s), "a newer onboarding runs again");
    }

    #[test]
    fn steps_go_forward_and_back_in_order() {
        let (mut s, keys) = (Settings::default(), MemoryStore::default());
        let mut f = Flow::new(&s);
        assert!(!f.can_go_back());
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Share);
        assert_eq!(s.disclosure, 0, "seeing the disclosure is not agreeing");
        f.next(&mut s, &keys).unwrap();
        assert_eq!((f.step, s.disclosure), (Step::Model, disclosure::VERSION));
        f.back();
        assert_eq!(f.step, Step::Share);
        f.next(&mut s, &keys).unwrap();
        f.pick_provider(PROVIDERS.len() - 1); // the Demo needs no key
        f.next(&mut s, &keys).unwrap();
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Finish);
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Finish, "the last step ends only through finish");
        assert_eq!(Step::ALL.iter().map(|s| s.primary()).collect::<Vec<_>>()[..2], ["Get started", "I understand"]);
    }

    #[test]
    fn the_model_step_needs_a_key_or_a_skip() {
        let (mut s, keys) = (Settings::default(), MemoryStore::default());
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        assert_eq!(f.chosen().label, "OpenRouter", "a fresh install is offered a real model first");
        let e = f.next(&mut s, &keys).unwrap_err();
        assert!(e.contains("skip"), "{e}");
        f.key = "sk-wrong-prefix-0123456789abcdef".into();
        let e = f.next(&mut s, &keys).unwrap_err();
        assert!(!e.contains("0123456789"), "errors never repeat the key: {e}");
        assert_eq!(f.step, Step::Model);
        assert!(keys.env().unwrap().is_empty(), "nothing saved on a bad format");
        f.key = "  sk-or-v1-0123456789abcdef0123  ".into();
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Voice);
        assert!(f.key.is_empty(), "the pasted key leaves memory once saved");
        assert_eq!(keys.get("OPENROUTER_API_KEY").unwrap().as_deref(), Some("sk-or-v1-0123456789abcdef0123"));
        f.back();
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Voice, "a saved key lets Continue through");
        f.back();
        f.pick_provider(1);
        assert!(f.key_note(&keys).contains("SkyNet/OPENAI_API_KEY"));
        f.skip_key();
        assert_eq!((f.step, f.skipped_key), (Step::Voice, true));
    }

    #[test]
    fn formats_are_checked_offline() {
        let by = |l: &str| PROVIDERS.iter().find(|p| p.label == l).unwrap();
        assert!(check_format(by("Anthropic"), "sk-ant-api03-abcdefghijklmnop").is_ok());
        assert!(check_format(by("Anthropic"), "sk-proj-abcdefghijklmnopqrst").is_err());
        assert!(check_format(by("Gemini"), "AIzaSyA-abcdefghijklmnopq").is_ok());
        assert!(check_format(by("OpenAI"), "sk-short").is_err());
        assert!(check_format(by("OpenAI"), "").is_err());
        assert!(check_format(by("OpenAI"), "sk-proj abc def ghi jkl mno pqr").is_err());
        for p in PROVIDERS {
            assert!(p.env.is_none_or(|e| KEYS.iter().any(|(_, k)| *k == e)), "{} is a Settings key", p.label);
        }
    }

    #[test]
    fn finishing_saves_the_choices_and_the_version() {
        let path = temp("finish");
        let (mut s, keys, run) = (Settings::default(), MemoryStore::default(), FakeRun::default());
        let mut f = Flow::new(&s);
        for _ in 0..2 {
            f.next(&mut s, &keys).unwrap();
        }
        f.pick_provider(2);
        f.key = "sk-ant-api03-abcdefghijklmnop".into();
        f.next(&mut s, &keys).unwrap();
        f.next(&mut s, &keys).unwrap();
        f.at_login = true;
        f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.provider, "anthropic:claude-haiku-5-5");
        assert_eq!(back.stt, STT_LOCAL, "on-device speech by default");
        assert_eq!((back.onboarding, back.disclosure, back.launch_at_login), (VERSION, disclosure::VERSION, true));
        assert!(run.0.borrow().as_deref().is_some_and(|c| c.ends_with("--tray")));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-ant"), "keys never reach the settings file");
        assert!(!needed(&back));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_skipped_key_keeps_the_model_that_runs() {
        let path = temp("skip");
        let (mut s, keys, run) = (Settings::default(), MemoryStore::default(), FakeRun(RefCell::new(Some("old".into()))));
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        f.skip_key();
        f.voice = 1;
        f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!(back.provider, "fake:demo", "no key: the Demo stays until one is added in Settings");
        assert_eq!(back.stt, "", "no voice");
        assert!(run.0.borrow().is_none(), "launch at login off removes the login item");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn running_again_starts_from_the_settings() {
        let keys = MemoryStore::default();
        keys.set("ANTHROPIC_API_KEY", "sk-ant-api03-abcdefghijklmnop").unwrap();
        let s = Settings {
            provider: "anthropic:claude-sonnet-5-5".into(),
            stt: String::new(),
            onboarding: VERSION,
            disclosure: disclosure::VERSION,
            launch_at_login: true,
            ..Settings::default()
        };
        let f = Flow::new(&s);
        assert_eq!((f.step, f.chosen().label, f.voice, f.at_login), (Step::Welcome, "Anthropic", 1, true));
        assert_eq!(f.planner(&s, &keys), "anthropic:claude-sonnet-5-5", "the bigger model stays");
        assert!(f.key_note(&keys).contains("already saved"));
    }

    #[test]
    fn leaving_quits_only_before_the_disclosure() {
        let mut s = Settings::default();
        let mut f = Flow::new(&s);
        f.key = "sk-or-v1-0123456789abcdef0123".into();
        assert_eq!(f.leave(&s), Leave::Quit);
        assert!(f.key.is_empty());
        s.disclosure = disclosure::VERSION;
        assert_eq!(f.leave(&s), Leave::Close);
    }
}
