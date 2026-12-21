//! Live mode, OS-neutral and tested with fakes: what the session asked the
//! brain for against the brain's live.state (`Link`), the popover's switch
//! (`Switch`), the transcript of the last few turns (`Transcript`) and the
//! Live model the app may start (`provider`). `main.rs` draws them and
//! opens the microphone.

use std::collections::VecDeque;
use std::time::Instant;

use crate::session::Event;

/// The brain's own default Live model.
pub const DEFAULT_PROVIDER: &str = "gemini-live:gemini-4-live";

/// Vendors the app starts Live with (`fake`: offline, for trying it out).
const VENDORS: [&str; 6] = ["gemini-live", "gemini", "openai-realtime", "realtime", "openai", "fake"];

/// `spec` when the app may start it, else the default.
pub fn provider(spec: &str) -> String {
    let spec = spec.trim();
    let vendor = spec.split(':').next().unwrap_or_default().to_ascii_lowercase();
    if VENDORS.contains(&vendor.as_str()) { spec.to_string() } else { DEFAULT_PROVIDER.to_string() }
}

/// A Live model typed or picked in Settings > Voice, as Save keeps it: one
/// the app starts (`provider` would keep it), else why nothing is saved.
pub fn check_provider(spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    if !spec.is_empty() && provider(spec) == spec {
        return Ok(spec.to_string());
    }
    Err("SkyNet can't run Live with that model. Live models start with gemini-live:, openai-realtime: or fake: (the \
         offline try-out). Nothing was saved."
        .into())
}

/// The key a Live model needs (its Credential Manager name), or None when it
/// needs none (the offline fake).
/// From the provider table (`providers::key_for`), as the Live key row is.
pub fn key_for(spec: &str) -> Option<&'static str> {
    crate::providers::key_for(&provider(spec)).map(|k| k.env)
}

/// The company a Live model sends the microphone and screen to. Each has
/// its own permission while speech to text stays on this computer, as the
/// brain reads them (`SKYNET_ALLOW_GEMINI_LIVE`, `SKYNET_ALLOW_OPENAI_LIVE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Company {
    Gemini,
    OpenAi,
}

impl Company {
    /// By the Live model's vendor, as the brain reads it: `gemini-live` and
    /// `gemini` are Gemini; `openai-realtime`, `realtime` and `openai` are
    /// OpenAI; anything else (the offline try-out) is neither.
    pub fn of(spec: &str) -> Option<Company> {
        let vendor = spec.trim().split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
        match vendor.as_str() {
            "gemini-live" | "gemini" => Some(Company::Gemini),
            "openai-realtime" | "realtime" | "openai" => Some(Company::OpenAi),
            _ => None,
        }
    }

    /// The brain's short name for it (`live.state` detail), as
    /// `Settings::live_agreed` keeps it.
    pub fn id(self) -> &'static str {
        match self {
            Company::Gemini => "gemini",
            Company::OpenAi => "openai",
        }
    }

    /// The brain's short name for it (`live.state` detail).
    pub fn from_id(id: &str) -> Option<Company> {
        match id.trim() {
            "gemini" => Some(Company::Gemini),
            "openai" => Some(Company::OpenAi),
            _ => None,
        }
    }

    /// What Settings > Voice calls it.
    pub fn label(self) -> &'static str {
        match self {
            Company::Gemini => "Gemini Live",
            Company::OpenAi => "OpenAI Realtime",
        }
    }

    /// Who receives the microphone and the screen.
    pub fn receiver(self) -> &'static str {
        match self {
            Company::Gemini => "Google",
            Company::OpenAi => "OpenAI",
        }
    }

    /// Its Live model in Settings > Voice's picker (`providers::LIVE`).
    pub fn spec(self) -> &'static str {
        let label = self.label();
        crate::providers::LIVE.iter().find(|c| c.label == label).map_or(DEFAULT_PROVIDER, |c| c.spec)
    }

    /// The key it needs (its Credential Manager name).
    pub fn key_env(self) -> &'static str {
        match self {
            Company::Gemini => "GEMINI_API_KEY",
            Company::OpenAi => "OPENAI_API_KEY",
        }
    }

    pub fn other(self) -> Company {
        match self {
            Company::Gemini => Company::OpenAi,
            Company::OpenAi => Company::Gemini,
        }
    }

    /// Settings > Voice's permission, as the toggle says it.
    pub fn allow_label(self) -> String {
        format!("Allow {} with local push-to-talk", self.label())
    }

    /// Its own permission (the other company's never counts).
    pub fn allowed(self, s: &crate::Settings) -> bool {
        match self {
            Company::Gemini => s.allow_gemini_live,
            Company::OpenAi => s.allow_openai_live,
        }
    }

    pub fn set_allowed(self, s: &mut crate::Settings, on: bool) {
        match self {
            Company::Gemini => s.allow_gemini_live = on,
            Company::OpenAi => s.allow_openai_live = on,
        }
    }
}

/// Speech to text on this computer (the brain's `voice_stays_local`): Live
/// then needs the company's own permission.
pub fn local_speech(stt: &str) -> bool {
    let vendor = stt.trim().split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
    vendor == "whisper-local" || crate::speech_model::model(stt).is_some()
}

/// What turning Live on does with the saved keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// The Live model has its key (or needs none): ask the brain.
    Go,
    /// No key for it, but the other company has one: ask first whether to
    /// use that one (`text`), never switch without asking.
    Ask { company: Company, text: String },
    /// No key for either: say which keys would work, and where they go.
    NoKey(String),
    /// The offline try-out outside Dry-run: Live stays off, and why.
    DryRunOnly(String),
}

/// The person turning Live on with `s`, `has` telling which keys are saved.
/// Live goes only to a company they agreed to (`Settings::live_agreed`):
/// one with its key but not agreed to is asked about first, wherever speech
/// to text runs. The offline try-out sends nothing away and just starts, in
/// Dry-run only (`Start::DryRunOnly` elsewhere).
pub fn start(s: &crate::Settings, has: impl Fn(&str) -> bool) -> Start {
    let spec = provider(&s.live_provider);
    let try_out = spec.split(':').next().unwrap_or_default().trim().eq_ignore_ascii_case("fake");
    if try_out && s.mode != "dry-run" {
        // Its script was chosen by no model: it never acts in a real app.
        return Start::DryRunOnly(TRY_OUT_DRY_RUN_ONLY.into());
    }
    let Some(key) = key_for(&spec) else { return Start::Go };
    if has(key) {
        return match Company::of(&spec).filter(|c| !s.live_agreed_to(*c)) {
            Some(c) => Start::Ask { company: c, text: ask_text(c, local_speech(&s.stt)) },
            None => Start::Go,
        };
    }
    match Company::of(&spec).map(Company::other).filter(|o| has(o.key_env())) {
        Some(other) => Start::Ask { company: other, text: ask_text(other, local_speech(&s.stt)) },
        None => Start::NoKey(NO_LIVE_KEY.into()),
    }
}

/// The offline try-out outside Dry-run (`Start::DryRunOnly`).
pub const TRY_OUT_DRY_RUN_ONLY: &str = "The offline try-out runs in Dry-run only: its fixed script of clicks and typing \
                                        never acts in your apps. Switch to Dry-run to try it, or choose a Live model in \
                                        Settings > Voice.";

/// Neither Live company has a key.
const NO_LIVE_KEY: &str = "Live needs a Gemini API key (for Gemini Live) or an OpenAI API key (for OpenAI Realtime). \
                           Add one in Settings > Models, then turn Live on again.";

/// Who else sees the screen while Live acts: Live's tools plan and check
/// each step with the planner and the safety checker.
const ALSO_SEE: &str = "While Live acts, the planner and safety-checker models you chose also see the screen.";

/// The question before Live uses `c` instead of the chosen one.
fn ask_text(c: Company, local: bool) -> String {
    let (label, who) = (c.label(), c.receiver());
    let mut text = format!("Use {label} for Live? Live sends your microphone and screen to {who} while it is on. {ALSO_SEE}");
    if local {
        text.push_str(&format!(" Your speech to text stays on this PC, so this also allows {label} with local push-to-talk."));
    }
    text
}

/// The person agreed to use `c` for Live (`Start::Ask`): it is agreed to
/// (`Settings::agree_live`) and becomes the Live model they chose (one of
/// its own models already chosen stays), and with speech on this computer
/// it is allowed too. Only this company: the other one's agreement and
/// permission stay as they were.
pub fn agree(s: &mut crate::Settings, c: Company) {
    if Company::of(&s.live_provider) == Some(c) {
        s.live_chosen = Some(true);
    } else {
        s.choose_live(c.spec());
    }
    s.agree_live(c);
    if local_speech(&s.stt) {
        c.set_allowed(s, true);
    }
}

/// What a restart does with Live that ran with `was` now that the settings
/// are `now`: it comes back only with the same company, agreed to (or the
/// offline try-out again); otherwise it stays off and says so.
pub fn resume(was: &str, now: &crate::Settings) -> Resumed {
    let spec = provider(&now.live_provider);
    let same = match (Company::of(was), Company::of(&spec)) {
        (Some(a), Some(b)) => a == b && now.live_agreed_to(b),
        (None, None) => provider(was) == spec,
        _ => false,
    };
    if same {
        return Resumed::Again;
    }
    let label = match Company::of(&spec) {
        Some(c) => c.label().to_string(),
        None => crate::providers::LIVE.iter().find(|c| c.spec == spec).map_or(spec.clone(), |c| c.label.to_string()),
    };
    Resumed::Off(format!("Live is off: the Live model is now {label}. Turn Live on to use it."))
}

/// The person answered the ask-first question about `c` (`Start::Ask`):
/// Use (`use_it`) agrees (`agree`); Cancel changes nothing. True when Live
/// is to start now.
pub fn answered(s: &mut crate::Settings, c: Company, use_it: bool) -> bool {
    if use_it {
        agree(s, c);
    }
    use_it
}

/// `answered`, then the settings saved with `save`: Ok(Some(settings)) when
/// Live is to start on them, Ok(None) on Cancel. When they cannot be saved,
/// the settings go back to what they were (nothing agreed, the Live model
/// unchanged) and the error says why.
pub fn use_answer(
    s: &mut crate::Settings,
    c: Company,
    use_it: bool,
    save: impl FnOnce(&crate::Settings) -> Result<(), String>,
) -> Result<Option<crate::Settings>, String> {
    let before = s.clone();
    if !answered(s, c, use_it) {
        return Ok(None);
    }
    match save(s) {
        Ok(()) => Ok(Some(s.clone())),
        Err(e) => {
            *s = before;
            Err(e)
        }
    }
}

/// Settings > Voice's Live model picker: each choice with whether its key
/// is saved, then "Custom".
pub fn picker_rows(has: impl Fn(&str) -> bool) -> Vec<String> {
    let mut rows = crate::providers::rows(crate::providers::LIVE);
    for (row, choice) in rows.iter_mut().zip(crate::providers::LIVE) {
        if let Some(key) = key_for(choice.spec) {
            row.push_str(if has(key) { " · key saved" } else { " · no key" });
        }
    }
    rows
}

/// What Settings > Voice says about the Live model `spec`: the company it
/// sends to ("gemini", "openai", or "" for neither), the one permission
/// toggle's words, the line beside it naming who receives the microphone
/// and the screen, and the hint under the picker.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VoiceTexts {
    pub company: &'static str,
    pub allow: String,
    pub allow_note: String,
    pub help: String,
}

pub fn voice_texts(spec: &str) -> VoiceTexts {
    const STREAMS: &str = "Live streams your voice and the screen to this model and answers in its own voice when Speak \
                           replies is on. Gemini Live, OpenAI Realtime, or the offline try-out.";
    // The brain's FakeBackend: it listens for the end of speech, then calls
    // a fixed script of tools; it sends no audio and reaches no provider.
    const TRY_OUT: &str = "The offline try-out runs on this PC with no key: it notices when you stop talking, then runs \
                           a fixed script of clicks and typing. It has no voice, and no Live provider is contacted.";
    let Some(c) = Company::of(spec) else {
        let fake = spec.trim().split(':').next().unwrap_or_default().trim().eq_ignore_ascii_case("fake");
        let help = format!("{} {ALSO_SEE}", if fake { TRY_OUT } else { STREAMS });
        return VoiceTexts { help, ..VoiceTexts::default() };
    };
    let help = match c {
        Company::Gemini => format!(
            "{STREAMS} {ALSO_SEE} Live needs a Gemini API key from Google AI Studio (aistudio.google.com/apikey). A \
             Google AI Pro or Ultra subscription can't be signed in here. On Google's free tier, Google may use the \
             data to improve its products."
        ),
        Company::OpenAi => format!("{STREAMS} {ALSO_SEE}"),
    };
    VoiceTexts {
        company: match c {
            Company::Gemini => "gemini",
            Company::OpenAi => "openai",
        },
        allow: c.allow_label(),
        allow_note: format!(
            "With speech to text on this PC, Live stays off until you allow it here. While Live is on, it sends your \
             microphone and screen to {}.",
            c.receiver()
        ),
        help,
    }
}

/// Where the person can fix what stopped Live or a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fix {
    /// Settings > Voice (Live's permission).
    Voice,
    /// Settings > Models (keys, the planner).
    Models,
}

/// What the popover says when the brain refused Live (`live.state` off with
/// `code`, `detail` and its `error` text), and where to fix it.
pub fn refused(code: Option<&str>, detail: Option<&str>, error: &str) -> (String, Option<Fix>) {
    let detail = detail.unwrap_or_default().trim();
    match code.map(str::trim) {
        Some("live_needs_consent") => match Company::from_id(detail) {
            // Not agreed to in the app (SKYNET_LIVE_AGREED), whatever speech
            // to text runs on: the question, not the permission, is missing.
            // The brain's local-speech refusal starts "Local speech".
            Some(c) if !error.trim_start().starts_with("Local speech") => (
                format!(
                    "{} is off until you agree to it: turn Live on and choose Use when SkyNet asks. Live then sends \
                     your microphone and screen to {} while it is on.",
                    c.label(),
                    c.receiver()
                ),
                None,
            ),
            Some(c) => (
                format!(
                    "Your speech to text stays on this PC, so {} is off until you allow it: Settings > Voice > {}. \
                     Live then sends your microphone and screen to {} while it is on.",
                    c.label(),
                    c.allow_label(),
                    c.receiver()
                ),
                Some(Fix::Voice),
            ),
            None => (error.to_string(), Some(Fix::Voice)),
        },
        Some("missing_key") => {
            let key = match crate::providers::by_env(detail) {
                Some(k) if k.env == Company::Gemini.key_env() => "a Gemini API key from Google AI Studio".to_string(),
                Some(k) => format!("{} {} API key", crate::onboarding::article(k.label), k.label),
                None => "an API key".to_string(),
            };
            (format!("Live needs {key}. Add it in Settings > Models, then turn Live on again."), Some(Fix::Models))
        }
        Some(c) if !c.is_empty() => (error.to_string(), None),
        // An older brain says it in words only.
        _ if error.starts_with("Local speech") => (error.to_string(), Some(Fix::Voice)),
        _ if error.contains("API key") => (error.to_string(), Some(Fix::Models)),
        _ => (error.to_string(), None),
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::Settings;

    const GEMINI: &str = "GEMINI_API_KEY";
    const OPENAI: &str = "OPENAI_API_KEY";

    #[test]
    fn live_says_which_key_it_needs() {
        assert_eq!(key_for("gemini-live:gemini-4-live"), Some("GEMINI_API_KEY"));
        assert_eq!(key_for("openai-realtime:gpt-realtime"), Some("OPENAI_API_KEY"));
        assert_eq!(key_for("fake:fixture"), None, "the offline model needs no key");
    }

    #[test]
    fn the_companies_as_the_brain_names_them() {
        for v in ["gemini-live:gemini-4-live", "gemini:x", " Gemini-Live:y "] {
            assert_eq!(Company::of(v), Some(Company::Gemini), "{v}");
        }
        for v in ["openai-realtime:gpt-realtime-2.1", "realtime:x", "openai:y"] {
            assert_eq!(Company::of(v), Some(Company::OpenAi), "{v}");
        }
        assert_eq!(Company::of("fake:fixture"), None);
        assert_eq!(Company::of("qwen-omni:x"), None);
        assert_eq!((Company::from_id("gemini"), Company::from_id("openai"), Company::from_id("qwen")), (Some(Company::Gemini), Some(Company::OpenAi), None));
        assert_eq!(Company::Gemini.allow_label(), "Allow Gemini Live with local push-to-talk");
        assert_eq!(Company::OpenAi.allow_label(), "Allow OpenAI Realtime with local push-to-talk");
        assert_eq!((Company::Gemini.receiver(), Company::OpenAi.receiver()), ("Google", "OpenAI"));
        assert_eq!((Company::Gemini.key_env(), Company::OpenAi.key_env()), (GEMINI, OPENAI));
        assert_eq!(Company::Gemini.other(), Company::OpenAi);
        // Each one's spec is a row of the picker, and its own company.
        for c in [Company::Gemini, Company::OpenAi] {
            assert!(crate::providers::LIVE.iter().any(|r| r.spec == c.spec()), "{c:?}");
            assert_eq!(Company::of(c.spec()), Some(c));
            assert_eq!(key_for(c.spec()), Some(c.key_env()));
        }
        // Each permission is its own.
        let mut s = Settings::default();
        Company::OpenAi.set_allowed(&mut s, true);
        assert!(s.allow_openai_live && !s.allow_gemini_live);
        assert!(Company::OpenAi.allowed(&s) && !Company::Gemini.allowed(&s));
        Company::Gemini.set_allowed(&mut s, true);
        Company::OpenAi.set_allowed(&mut s, false);
        assert!(!s.allow_openai_live && s.allow_gemini_live);
        assert!(local_speech("parakeet:v3") && local_speech("whisper:small") && local_speech("whisper-local:whisper-1"));
        assert!(!local_speech("openai:gpt-4o-mini-transcribe") && !local_speech(""));
    }

    fn with(live: &str, stt: &str) -> Settings {
        Settings { live_provider: live.into(), stt: stt.into(), ..Settings::default() }
    }

    /// `with`, the companies in `agreed` agreed to for Live.
    fn agreed(live: &str, stt: &str, agreed: &[Company]) -> Settings {
        let mut s = with(live, stt);
        for c in agreed {
            s.agree_live(*c);
        }
        s
    }

    #[test]
    fn turning_live_on_with_its_own_key_just_starts() {
        let both = |k: &str| k == GEMINI || k == OPENAI;
        assert_eq!(start(&agreed(Company::Gemini.spec(), "", &[Company::Gemini]), both), Start::Go);
        assert_eq!(start(&agreed(Company::OpenAi.spec(), "", &[Company::OpenAi]), |k| k == OPENAI), Start::Go);
        assert_eq!(start(&with("fake:fixture", ""), |_| false), Start::Go, "the offline try-out needs no key and sends nothing away");
    }

    /// The offline try-out runs a fixed script of clicks and typing that no
    /// model chose: outside Dry-run Live stays off, and the person is told why.
    #[test]
    fn the_offline_try_out_starts_in_dry_run_only() {
        for mode in ["background", "drive"] {
            let s = Settings { mode: mode.into(), ..with("fake:fixture", "") };
            assert_eq!(start(&s, |_| true), Start::DryRunOnly(TRY_OUT_DRY_RUN_ONLY.into()), "{mode}");
        }
        assert!(TRY_OUT_DRY_RUN_ONLY.contains("Dry-run"));
        let s = Settings { mode: "background".into(), ..agreed(Company::Gemini.spec(), "", &[Company::Gemini]) };
        assert_eq!(start(&s, |k| k == GEMINI), Start::Go, "a Live model acts in any mode");
    }

    /// Use with settings that cannot be saved: nothing stays agreed in
    /// memory either, and Live does not start; Cancel saves nothing.
    #[test]
    fn use_with_a_failed_save_leaves_the_settings_as_they_were() {
        let s = with(Company::OpenAi.spec(), "parakeet:v3");
        let mut kept = s.clone();
        let r = use_answer(&mut kept, Company::OpenAi, true, |_| Err("cannot write settings.json".into()));
        assert_eq!(r, Err("cannot write settings.json".into()));
        assert_eq!(kept, s, "restored");
        assert!(!kept.live_agreed_to(Company::OpenAi));
        let r = use_answer(&mut kept, Company::OpenAi, false, |_| panic!("Cancel saves nothing"));
        assert_eq!((r, &kept), (Ok(None), &s));
        let r = use_answer(&mut kept, Company::OpenAi, true, |saved| {
            assert!(saved.live_agreed_to(Company::OpenAi), "saves the agreement");
            Ok(())
        });
        assert_eq!(r, Ok(Some(kept.clone())));
        assert!(kept.live_agreed_to(Company::OpenAi));
    }

    /// The owner's rule: Live never starts with a company the person has
    /// not agreed to, wherever speech to text runs and with its key saved.
    #[test]
    fn turning_on_a_company_not_agreed_to_asks_first() {
        let both = |k: &str| k == GEMINI || k == OPENAI;
        for (stt, local) in [("openai:gpt-4o-mini-transcribe", false), ("parakeet:v3", true)] {
            let s = with(Company::Gemini.spec(), stt);
            let before = s.clone();
            let Start::Ask { company, text } = start(&s, both) else { panic!("{stt}: asks") };
            assert_eq!(company, Company::Gemini, "the chosen company, its key saved");
            let mut said = "Use Gemini Live for Live? Live sends your microphone and screen to Google while it is on. \
                            While Live acts, the planner and safety-checker models you chose also see the screen."
                .to_string();
            if local {
                said.push_str(" Your speech to text stays on this PC, so this also allows Gemini Live with local push-to-talk.");
            }
            assert_eq!(text, said);
            // Cancel: nothing changes, Live stays off.
            let mut cancelled = s.clone();
            assert!(!answered(&mut cancelled, company, false));
            assert_eq!(cancelled, before);
            assert_eq!(start(&cancelled, both), start(&before, both), "asked again next time");
            // Use: that company is agreed, the Live model stays, Live starts.
            let mut used = s.clone();
            assert!(answered(&mut used, company, true));
            assert!(used.live_agreed_to(Company::Gemini));
            assert!(!used.live_agreed_to(Company::OpenAi), "never the other company");
            assert_eq!(used.live_provider, s.live_provider);
            assert_eq!(used.allow_gemini_live, local, "local speech: its permission too, as before");
            assert!(!used.allow_openai_live);
            assert_eq!(start(&used, both), Start::Go);
            // Agreement for Gemini never covers OpenAI.
            used.choose_live(Company::OpenAi.spec());
            let Start::Ask { company, .. } = start(&used, both) else { panic!("asks for OpenAI") };
            assert_eq!(company, Company::OpenAi);
        }
        // A custom model of the agreed company keeps its spec when agreed.
        let mut s = with("gemini-live:gemini-5-live-exp", "");
        agree(&mut s, Company::Gemini);
        assert_eq!(s.live_provider, "gemini-live:gemini-5-live-exp");
        assert!(s.live_agreed_to(Company::Gemini));
    }

    /// The owner's bug: Live asked for a Gemini key with an OpenAI key
    /// saved. It asks to use OpenAI instead, and never switches silently.
    #[test]
    fn with_only_the_other_companys_key_it_asks_first() {
        let only_openai = |k: &str| k == OPENAI;
        let Start::Ask { company, text } = start(&with(crate::live::DEFAULT_PROVIDER, "openai:gpt-4o-mini-transcribe"), only_openai) else {
            panic!("asks")
        };
        assert_eq!(company, Company::OpenAi);
        assert_eq!(
            text,
            "Use OpenAI Realtime for Live? Live sends your microphone and screen to OpenAI while it is on. \
             While Live acts, the planner and safety-checker models you chose also see the screen."
        );
        let Start::Ask { company, text } = start(&with(Company::OpenAi.spec(), ""), |k| k == GEMINI) else { panic!("asks") };
        assert_eq!(company, Company::Gemini);
        assert_eq!(
            text,
            "Use Gemini Live for Live? Live sends your microphone and screen to Google while it is on. \
             While Live acts, the planner and safety-checker models you chose also see the screen."
        );
        // Speech on this computer: agreeing also allows it, and it says so.
        let Start::Ask { text, .. } = start(&with(crate::live::DEFAULT_PROVIDER, "parakeet:v3"), only_openai) else { panic!("asks") };
        assert_eq!(
            text,
            "Use OpenAI Realtime for Live? Live sends your microphone and screen to OpenAI while it is on. \
             While Live acts, the planner and safety-checker models you chose also see the screen. \
             Your speech to text stays on this PC, so this also allows OpenAI Realtime with local push-to-talk."
        );
    }

    #[test]
    fn agreeing_allows_that_company_only() {
        let mut s = with(crate::live::DEFAULT_PROVIDER, "parakeet:v3");
        agree(&mut s, Company::OpenAi);
        assert_eq!(s.live_provider, Company::OpenAi.spec());
        assert!(s.allow_openai_live && !s.allow_gemini_live, "OpenAI's own permission, never Google's");
        assert!(s.live_agreed_to(Company::OpenAi) && !s.live_agreed_to(Company::Gemini));
        assert!(s.live_explicit(), "a choice the planner no longer moves");
        // Speech in the cloud: no permission is needed or set; the agreement is.
        let mut s = with(Company::OpenAi.spec(), "openai:gpt-4o-mini-transcribe");
        agree(&mut s, Company::Gemini);
        assert_eq!(s.live_provider, Company::Gemini.spec());
        assert!(!s.allow_gemini_live && !s.allow_openai_live);
        assert!(s.live_agreed_to(Company::Gemini) && !s.live_agreed_to(Company::OpenAi));
    }

    #[test]
    fn with_no_key_it_names_both_and_where_they_go() {
        for live in [Company::Gemini.spec(), Company::OpenAi.spec()] {
            let Start::NoKey(why) = start(&with(live, ""), |k| k == "ANTHROPIC_API_KEY") else { panic!("{live}") };
            assert_eq!(
                why,
                "Live needs a Gemini API key (for Gemini Live) or an OpenAI API key (for OpenAI Realtime). Add one in \
                 Settings > Models, then turn Live on again."
            );
            assert!(!why.contains("  "), "no stray spaces: {why}");
        }
    }

    #[test]
    fn the_live_picker_shows_each_keys_status() {
        assert_eq!(
            picker_rows(|k| k == OPENAI),
            ["Gemini Live · no key", "OpenAI Realtime · key saved", "Offline try-out (no key)", "Custom (type it below)"]
        );
        assert_eq!(picker_rows(|_| true)[0], "Gemini Live · key saved");
        assert_eq!(picker_rows(|_| true).len(), crate::providers::LIVE.len() + 1, "the rows stay where the picker counts them");
    }

    #[test]
    fn settings_voice_names_who_receives_live() {
        let g = voice_texts(Company::Gemini.spec());
        assert_eq!(g.company, "gemini");
        assert_eq!(g.allow, "Allow Gemini Live with local push-to-talk");
        assert_eq!(
            g.allow_note,
            "With speech to text on this PC, Live stays off until you allow it here. While Live is on, it sends your \
             microphone and screen to Google."
        );
        assert!(g.help.contains("Live needs a Gemini API key from Google AI Studio"), "{}", g.help);
        assert!(g.help.contains("A Google AI Pro or Ultra subscription can't be signed in here"), "{}", g.help);
        assert!(g.help.contains("On Google's free tier, Google may use the data to improve its products"), "{}", g.help);
        let o = voice_texts(" openai-realtime:gpt-realtime-2.1 ");
        assert_eq!(o.company, "openai");
        assert_eq!(o.allow, "Allow OpenAI Realtime with local push-to-talk");
        assert!(o.allow_note.ends_with("sends your microphone and screen to OpenAI."), "{}", o.allow_note);
        assert!(!o.help.contains("Google"), "{}", o.help);
        let f = voice_texts("fake:fixture");
        assert_eq!((f.company, f.allow.as_str(), f.allow_note.as_str()), ("", "", ""), "the offline try-out sends nothing");
        // The try-out has no voice (the brain's FakeBackend sends no audio)
        // and talks to no Live provider.
        assert_eq!(
            f.help,
            "The offline try-out runs on this PC with no key: it notices when you stop talking, then runs a fixed \
             script of clicks and typing. It has no voice, and no Live provider is contacted. While Live acts, the \
             planner and safety-checker models you chose also see the screen."
        );
        let other = voice_texts("qwen-omni:x");
        assert!(!other.help.contains("try-out runs"), "{}", other.help);
        for t in [g, o, f, other] {
            assert!(!t.help.is_empty() && !t.help.contains("  ") && !t.allow_note.contains("  "));
            assert!(t.help.contains("the planner and safety-checker models you chose also see the screen"), "{}", t.help);
        }
    }

    /// Save takes only a Live model the app can start; anything else is
    /// refused with the ones it takes, never replaced by another company's.
    #[test]
    fn only_a_live_model_the_app_starts_is_saved() {
        for ok in ["gemini-live:gemini-4-live", " openai-realtime:gpt-realtime-2.1 ", "fake:fixture", "realtime:x", "gemini:y", "openai:z"] {
            assert_eq!(check_provider(ok), Ok(ok.trim().to_string()), "{ok}");
        }
        for bad in ["qwen-omni:qwen3.8-omni-flash-realtime", "", "  ", "anthropic:x"] {
            assert_eq!(
                check_provider(bad),
                Err("SkyNet can't run Live with that model. Live models start with gemini-live:, openai-realtime: or \
                     fake: (the offline try-out). Nothing was saved."
                    .to_string()),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn the_brains_refusals_say_what_to_do() {
        let (t, fix) = refused(Some("live_needs_consent"), Some("openai"), "Local speech blocks OpenAI Realtime until you allow it");
        assert_eq!(
            t,
            "Your speech to text stays on this PC, so OpenAI Realtime is off until you allow it: Settings > Voice > \
             Allow OpenAI Realtime with local push-to-talk. Live then sends your microphone and screen to OpenAI while it is on."
        );
        assert_eq!(fix, Some(Fix::Voice));
        let (t, fix) = refused(Some("live_needs_consent"), Some("gemini"), "Local speech blocks Gemini Live until you allow it");
        assert!(t.contains("Allow Gemini Live with local push-to-talk") && t.contains("to Google"), "{t}");
        assert_eq!(fix, Some(Fix::Voice));
        // Not agreed to (whatever speech to text runs on): the permission
        // toggle is not the cause, the question is.
        let (t, fix) = refused(Some("live_needs_consent"), Some("openai"), "OpenAI Realtime was not agreed to in the app");
        assert_eq!(
            t,
            "OpenAI Realtime is off until you agree to it: turn Live on and choose Use when SkyNet asks. Live then \
             sends your microphone and screen to OpenAI while it is on."
        );
        assert_eq!(fix, None);
        // A vendor with no permission of its own: the brain's words.
        let brain = "Local speech blocks this Live provider (qwen): only Gemini Live and OpenAI Realtime can be allowed";
        assert_eq!(refused(Some("live_needs_consent"), Some("qwen"), brain), (brain.to_string(), Some(Fix::Voice)));
        let (t, fix) = refused(Some("missing_key"), Some("OPENAI_API_KEY"), "ProviderError: no OpenAI API key");
        assert_eq!(t, "Live needs an OpenAI API key. Add it in Settings > Models, then turn Live on again.");
        assert_eq!(fix, Some(Fix::Models));
        let (t, _) = refused(Some("missing_key"), Some("GEMINI_API_KEY"), "x");
        assert_eq!(t, "Live needs a Gemini API key from Google AI Studio. Add it in Settings > Models, then turn Live on again.");
        let (t, fix) = refused(Some("missing_key"), Some("DASHSCOPE_API_KEY"), "x");
        assert_eq!(t, "Live needs a DashScope (Qwen) API key. Add it in Settings > Models, then turn Live on again.");
        assert_eq!(fix, Some(Fix::Models));
        // Unknown codes, and none at all: the brain's words as they came.
        assert_eq!(refused(Some("something_new"), Some("y"), "live session closed"), ("live session closed".into(), None));
        assert_eq!(refused(None, None, "live session closed"), ("live session closed".into(), None));
        // An older brain without codes: told by its words.
        let old = "Local speech is on. In Settings > Voice, allow Gemini Live to share audio and screen while Live is on.";
        assert_eq!(refused(None, None, old), (old.to_string(), Some(Fix::Voice)));
        let old_key = "ProviderError: no Gemini API key (set GEMINI_API_KEY)";
        assert_eq!(refused(None, None, old_key), (old_key.to_string(), Some(Fix::Models)));
    }
}

/// The session's side of Live: what it asked the brain for, and which
/// live.state replies are echoes of a request since overtaken (on, off, on
/// again quickly: the brain answers on, off, on).
#[derive(Debug, Default)]
pub struct Link {
    want: bool,
    /// When Live last ended.
    ended: Option<Instant>,
}

impl Link {
    pub fn on(&self) -> bool {
        self.want
    }

    /// The app asks for `on`: true when the brain must be told.
    pub fn ask(&mut self, on: bool) -> bool {
        let changed = self.want != on;
        if changed && !on {
            self.ended = Some(Instant::now());
        }
        self.want = on;
        changed
    }

    /// Live ends without asking the brain (Stop, Esc twice, a new session,
    /// the connection lost, quit): true when it was on.
    pub fn end(&mut self) -> bool {
        self.ask(false)
    }

    /// Microphone audio right after Live ended is Live's, still on its way
    /// before the app closed the stream: dropped, so it never starts a push
    /// to talk. A push to talk sends nothing for its first `MIN_HOLD`.
    pub fn drops_audio(&self) -> bool {
        !self.want && self.ended.is_some_and(|t| t.elapsed() < crate::voice::MIN_HOLD)
    }

    /// A live.state: what to tell the app, or None for an echo. Off with a
    /// reason (refused, failed, closed by the provider) always ends Live;
    /// off without one only answers a live.stop, so while Live is wanted it
    /// is an earlier stop's echo and the start after it answers next.
    pub fn state(&mut self, on: bool, error: Option<String>) -> Option<(bool, Option<String>)> {
        match (self.want, on) {
            (true, true) => Some((true, None)),
            (true, false) if error.is_some() => {
                self.end();
                Some((false, error))
            }
            (false, false) if error.is_some() => Some((false, error)),
            _ => None,
        }
    }
}

/// The popover's Live switch, which the person flips and the session's
/// events turn off. Setting it from here never counts as a flip, so the
/// brain's echo cannot loop back into a request.
#[derive(Debug, Default)]
pub struct Switch {
    on: bool,
    resume: bool,
    /// The Live model Live was started with, while it is on or resuming.
    running: Option<String>,
    /// Said once the new session is up, when Live did not come back.
    note: Option<String>,
}

/// What the new session after a restart does with Live (`Switch::resumes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resumed {
    /// Nothing to do: Live was off, or this is not that session.
    No,
    /// Live starts again, as it was.
    Again,
    /// Live stays off, and the popover says why.
    Off(String),
}

impl Switch {
    pub fn on(&self) -> bool {
        self.on
    }

    /// Live is on, or comes back once the brain has restarted: the Live
    /// model must not move under it (`Settings::pick_planner`).
    pub fn active(&self) -> bool {
        self.on || self.resume
    }

    /// Live was started with the Live model `spec` (the brain was asked).
    pub fn started_with(&mut self, spec: &str) {
        self.running = Some(provider(spec));
    }

    /// The person flipped it: true when that changes anything (open or
    /// close the microphone, tell the session).
    pub fn flip(&mut self, on: bool) -> bool {
        let changed = self.on != on;
        self.on = on;
        if !on {
            self.forget();
        }
        changed
    }

    /// The brain restarts with the settings `now`: Live, if it was on (or a
    /// restart before this one decided about it), comes back once the new session is up, but
    /// only as `resume` allows; else it stays off and the new session says
    /// why. The last restart decides.
    pub fn restarting(&mut self, now: &crate::Settings) {
        if !(self.on || self.resume || self.note.is_some()) {
            return;
        }
        let was = self.running.clone().unwrap_or_default();
        match resume(&was, now) {
            Resumed::Again => (self.resume, self.note) = (true, None),
            Resumed::Off(why) => (self.resume, self.note) = (false, Some(why)),
            Resumed::No => {}
        }
    }

    /// What to do with Live once `e` is told: the new session after a
    /// restart starts it again, or says why it stays off.
    pub fn resumes(&mut self, e: &Event) -> Resumed {
        if !matches!(e, Event::Connected { .. }) {
            return Resumed::No;
        }
        if std::mem::take(&mut self.resume) {
            return Resumed::Again;
        }
        match self.note.take() {
            Some(why) => {
                self.running = None;
                Resumed::Off(why)
            }
            None => Resumed::No,
        }
    }

    /// Nothing comes back: no resume, nothing to say.
    fn forget(&mut self) {
        self.resume = false;
        self.note = None;
    }

    /// A session event: true when Live just ended (close the microphone,
    /// show the switch off).
    pub fn on_event(&mut self, e: &Event) -> bool {
        match e {
            Event::Stopped => {
                self.forget(); // a stop means off, restart or not
                std::mem::take(&mut self.on)
            }
            // A restart that ended without a session (or with Live refused)
            // forgets the resume: Live never switches itself on at some later
            // connect the person did not ask it for.
            Event::Disconnected(_) | Event::TargetMissing { .. } | Event::Live { on: false, error: Some(_) } => {
                self.forget();
                std::mem::take(&mut self.on)
            }
            Event::Live { on: false, .. } => std::mem::take(&mut self.on),
            _ => false,
        }
    }

    /// `e` says that Live is on, but the switch is off (off and on again
    /// quickly, with a refusal in between): the brain must be told to stop.
    pub fn stray(&self, e: &Event) -> bool {
        !self.on && matches!(e, Event::Live { on: true, .. })
    }

    /// Push to talk only while Live is off: Live already listens.
    pub fn allows_talk(&self) -> bool {
        !self.on
    }
}

/// What a session event does to Live after a restart (`Switch::resumes`):
/// `again` starts it again, else why it stays off, if there is something to
/// say. The switch is unlocked before `again` runs: starting Live flips the
/// switch, which takes the same lock (on the UI thread, where waiting for a
/// lock it holds itself would freeze the app for good).
pub fn after_restart(switch: &std::sync::Mutex<Switch>, e: &Event, again: impl FnOnce()) -> Option<String> {
    // A `match` on the locked switch itself would keep it locked through its arms.
    let resumed = switch.lock().unwrap_or_else(|e| e.into_inner()).resumes(e);
    match resumed {
        Resumed::Again => {
            again();
            None
        }
        Resumed::Off(why) => Some(why),
        Resumed::No => None,
    }
}

/// How many turns the popover keeps.
pub const TURNS: usize = 6;
/// How much of a turn it keeps (the end of it).
pub const CHARS: usize = 400;

/// One turn: what was heard (`user`) or what SkyNet said.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub user: bool,
    pub text: String,
    /// Final: the words will not change.
    pub done: bool,
    /// SkyNet was talked over and stopped mid-reply.
    pub cut: bool,
}

/// The last few turns of a Live conversation. Partial text is replaced by
/// later text of the same turn, then by the final; a turn ends with its
/// final, the person starting to speak (theirs) or being talked over
/// (SkyNet's).
#[derive(Debug, Default)]
pub struct Transcript {
    turns: VecDeque<(Turn, bool)>,
    /// What the person said in finals since they last started speaking: the
    /// brain's text for them grows from it.
    said: String,
}

impl Transcript {
    pub fn turns(&self) -> Vec<Turn> {
        self.turns.iter().map(|(t, _)| t.clone()).collect()
    }

    pub fn clear(&mut self) {
        self.turns.clear();
        self.said.clear();
    }

    /// A live.transcript.
    pub fn heard(&mut self, user: bool, text: &str, last: bool) {
        let full = text;
        let mut text = text;
        if user && !self.said.is_empty() && text.starts_with(self.said.as_str()) {
            text = text[self.said.len()..].trim_start();
        }
        let text = tail(text.trim(), CHARS);
        let open = self.turns.iter_mut().rev().find(|(t, open)| *open && t.user == user);
        match open {
            Some((t, open)) => {
                if !text.is_empty() || last {
                    if !text.is_empty() {
                        t.text = text;
                    }
                    t.done = last;
                    *open = !last;
                }
            }
            None if text.is_empty() => {}
            None => {
                self.turns.push_back((Turn { user, text, done: last, cut: false }, !last));
                while self.turns.len() > TURNS {
                    self.turns.pop_front();
                }
            }
        }
        if user && last && !full.trim().is_empty() {
            // The brain's next text for this speech starts with all of it.
            self.said = full.to_string();
        }
    }

    /// A live.activity: the person started speaking, or SkyNet was cut off.
    pub fn activity(&mut self, user: bool, active: bool, interrupted: bool) {
        if user && active {
            self.said.clear();
            self.seal(true, false);
        } else if !user && interrupted {
            self.seal(false, true);
        }
    }

    fn seal(&mut self, user: bool, cut: bool) {
        for (t, open) in self.turns.iter_mut().filter(|(t, open)| *open && t.user == user) {
            *open = false;
            t.done = true;
            t.cut = cut;
        }
    }
}

/// The last `n` characters of `s`.
fn tail(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_model_the_app_may_start() {
        assert_eq!(provider("openai-realtime:gpt-realtime-2.1"), "openai-realtime:gpt-realtime-2.1");
        assert_eq!(provider(" gemini-live:gemini-4-live "), "gemini-live:gemini-4-live");
        assert_eq!(provider("fake:fixture"), "fake:fixture", "offline, to try Live without a key");
        assert_eq!(provider("qwen-omni:x"), DEFAULT_PROVIDER, "untested backends stay out of the app");
        assert_eq!(provider(""), DEFAULT_PROVIDER);
    }

    /// The app froze when new settings restarted the brain while Live was on:
    /// the handler that starts Live again locks the switch too.
    #[test]
    fn live_starts_again_after_a_restart_without_holding_the_switch() {
        use std::sync::{Arc, Mutex};
        let switch: Arc<Mutex<Switch>> = Arc::default();
        {
            let mut s = switch.lock().unwrap();
            s.resume = true; // it was on when the brain restarted (`restarting`)
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let sw = switch.clone();
        std::thread::spawn(move || {
            let connected = Event::Connected { brain: "skynet/0.2".into() };
            let note = after_restart(&sw, &connected, || {
                // As the popover's `live-toggled` handler does.
                sw.lock().unwrap().flip(true);
            });
            let _ = tx.send(note);
        });
        let note = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(note, Ok(None), "the handler waits for a lock its own caller holds");
        assert!(switch.lock().unwrap().on());
    }

    #[test]
    fn the_brains_answers() {
        let mut l = Link::default();
        assert!(l.ask(true));
        assert!(!l.ask(true), "asked once");
        assert_eq!(l.state(true, None), Some((true, None)));
        assert!(l.ask(false));
        assert_eq!(l.state(false, None), None, "the echo of our own stop: nothing to show");
        assert!(!l.ask(false));
    }

    #[test]
    fn a_refusal_ends_live_with_its_reason() {
        let mut l = Link::default();
        l.ask(true);
        let e = Some("missing GEMINI_API_KEY".to_string());
        assert_eq!(l.state(false, e.clone()), Some((false, e)));
        assert!(!l.on());
        assert!(l.ask(true), "it may be tried again");
        let closed = Some("live session closed".to_string());
        assert_eq!(l.state(false, closed.clone()), Some((false, closed)), "the provider hung up");
        assert_eq!(l.state(false, Some("late".into())), Some((false, Some("late".into()))), "a reason is shown even when off");
    }

    #[test]
    fn quick_flips_settle_on_the_last_one() {
        let mut l = Link::default();
        l.ask(true);
        l.ask(false);
        l.ask(true);
        // The brain answers each in turn: on, off, on.
        assert_eq!(l.state(true, None), Some((true, None)));
        assert_eq!(l.state(false, None), None, "the stop in between, overtaken");
        assert_eq!(l.state(true, None), Some((true, None)));
        assert!(l.on());
        let mut l = Link::default();
        l.ask(true);
        l.ask(false);
        assert_eq!(l.state(true, None), None, "the start, overtaken: the stop's answer follows");
        assert_eq!(l.state(false, None), None);
        assert!(!l.on());
    }

    #[test]
    fn ending_without_the_brain() {
        let mut l = Link::default();
        assert!(!l.end(), "nothing to end");
        assert!(!l.drops_audio(), "push to talk before any Live");
        l.ask(true);
        assert!(!l.drops_audio(), "Live's own audio");
        assert!(l.end());
        assert!(!l.on());
        assert!(l.drops_audio(), "Live's last chunks, still on their way");
        std::thread::sleep(crate::voice::MIN_HOLD);
        assert!(!l.drops_audio(), "then push to talk again");
        l.ask(true);
        l.state(false, Some("closed".into()));
        assert!(l.drops_audio(), "after the brain ended it too");
    }

    const GEMINI_LIVE: &str = "gemini-live:gemini-4-live";
    const OPENAI_LIVE: &str = "openai-realtime:gpt-realtime-2.1";

    /// Settings with `live` as the Live model, speech to text in the cloud,
    /// and the companies in `agreed` agreed to for Live.
    fn live_settings(live: &str, agreed: &[Company]) -> crate::Settings {
        let mut s = crate::Settings {
            live_provider: live.into(),
            stt: "openai:gpt-4o-mini-transcribe".into(),
            ..crate::Settings::default()
        };
        for c in agreed {
            s.agree_live(*c);
        }
        s
    }

    /// The switch on, Live started with `live`.
    fn running(live: &str) -> Switch {
        let mut s = Switch::default();
        s.flip(true);
        s.started_with(live);
        s
    }

    #[test]
    fn live_comes_back_after_a_restart() {
        let connected = Event::Connected { brain: "skynet/0.2".into() };
        let now = live_settings(GEMINI_LIVE, &[Company::Gemini]);
        let mut s = Switch::default();
        s.restarting(&now);
        assert_eq!(s.resumes(&connected), Resumed::No, "it was off");
        let mut s = running(GEMINI_LIVE);
        s.restarting(&now);
        assert!(s.on_event(&Event::Live { on: false, error: None }), "the old session ends it");
        assert_eq!(s.resumes(&Event::Disconnected("restarting".into())), Resumed::No, "only the new session");
        assert_eq!(s.resumes(&connected), Resumed::Again);
        assert_eq!(s.resumes(&connected), Resumed::No, "once");
        s.flip(true);
        s.started_with(GEMINI_LIVE);
        s.restarting(&now);
        s.on_event(&Event::Stopped);
        assert_eq!(s.resumes(&connected), Resumed::No, "Stop during the restart wins");
    }

    /// Privacy: Live streams the microphone and the screen. A restart that
    /// failed must not leave it armed for some later, unrelated session.
    #[test]
    fn a_failed_restart_never_turns_live_on_later() {
        let connected = Event::Connected { brain: "skynet/0.2".into() };
        let now = live_settings(GEMINI_LIVE, &[Company::Gemini]);
        let ends = [
            Event::Disconnected("cannot reach the brain".into()),
            Event::Live { on: false, error: Some("not connected".into()) },
            Event::TargetMissing { app: "Notepad".into(), why: "it was closed".into() },
        ];
        for end in ends {
            let mut s = running(GEMINI_LIVE);
            s.restarting(&now);
            s.on_event(&Event::Live { on: false, error: None }); // the old session ends it
            s.on_event(&end);
            assert_eq!(s.resumes(&connected), Resumed::No, "after {end:?}: a later connect leaves Live off");
            assert!(!s.on() && !s.active());
        }
        // A restart that worked still brings it back.
        let mut s = running(GEMINI_LIVE);
        s.restarting(&now);
        s.on_event(&Event::Live { on: false, error: None });
        s.on_event(&Event::Tasks(vec![]));
        assert!(s.active(), "on its way back");
        assert_eq!(s.resumes(&connected), Resumed::Again);
    }

    /// A fresh install, speech to text in the cloud, Live
    /// on with Gemini. The person changes only the planner to OpenAI and
    /// saves. The Live model does not move while Live is on, nothing is
    /// agreed for them, and the restart leaves Live off with a word (the
    /// popover starts Live again only on `Resumed::Again`).
    #[test]
    fn a_new_planner_never_moves_or_restarts_live_by_itself() {
        let connected = Event::Connected { brain: "skynet/0.2".into() };
        let mut s = live_settings(GEMINI_LIVE, &[]);
        assert!(!s.live_explicit(), "a fresh install has not chosen");
        let mut switch = running(GEMINI_LIVE);
        s.pick_planner("openai:gpt-6-luna", switch.active());
        assert_eq!((s.provider.as_str(), s.live_provider.as_str()), ("openai:gpt-6-luna", GEMINI_LIVE), "Live stays as it was");
        assert!(!s.live_agreed_to(Company::OpenAi) && !s.live_agreed_to(Company::Gemini), "following agrees to nothing");
        switch.restarting(&s);
        switch.on_event(&Event::Live { on: false, error: None });
        assert_eq!(
            switch.resumes(&connected),
            Resumed::Off("Live is off: the Live model is now Gemini Live. Turn Live on to use it.".into()),
            "not agreed: no start"
        );
        assert_eq!(switch.resumes(&connected), Resumed::No, "said once");
        assert!(!switch.on() && !switch.active());
        // Live off: the planner may bring it along, still agreeing to nothing.
        s.pick_planner("gemini:gemini-3.1-flash-lite", switch.active());
        s.pick_planner("openai:gpt-6-luna", switch.active());
        assert_eq!(s.live_provider, OPENAI_LIVE);
        assert!(!s.live_agreed_to(Company::OpenAi));
        // Turning it on then asks first, key or not.
        let Start::Ask { company, .. } = start(&s, |_| true) else { panic!("asks") };
        assert_eq!(company, Company::OpenAi);
    }

    /// The same through a saved key: the Demo plans, Live is on with Gemini,
    /// an OpenAI key is saved. The planner moves to OpenAI, Live does not.
    #[test]
    fn a_saved_key_never_moves_live_while_it_is_on() {
        let connected = Event::Connected { brain: "skynet/0.2".into() };
        for agreed in [true, false] {
            let mut s = live_settings(GEMINI_LIVE, if agreed { &[Company::Gemini] } else { &[] });
            let mut switch = running(GEMINI_LIVE);
            assert!(s.key_saved("OPENAI_API_KEY", crate::onboarding::DEMO, switch.active()));
            assert_eq!((s.provider.as_str(), s.live_provider.as_str()), ("openai:gpt-6-luna", GEMINI_LIVE));
            switch.restarting(&s);
            switch.on_event(&Event::Live { on: false, error: None });
            let resumed = switch.resumes(&connected);
            if agreed {
                assert_eq!(resumed, Resumed::Again, "the same company, agreed: back as it was");
            } else {
                assert!(matches!(resumed, Resumed::Off(_)), "{resumed:?}");
            }
        }
    }

    /// A restart resumes Live only with the company that was running, and
    /// only when it is agreed; another company never, agreed or not.
    #[test]
    fn a_restart_resumes_only_the_same_agreed_company() {
        let connected = Event::Connected { brain: "skynet/0.2".into() };
        let both = [Company::Gemini, Company::OpenAi];
        let resumed = |was: &str, now: &crate::Settings| {
            let mut switch = running(was);
            switch.restarting(now);
            switch.on_event(&Event::Live { on: false, error: None });
            switch.resumes(&connected)
        };
        assert_eq!(resumed(GEMINI_LIVE, &live_settings(GEMINI_LIVE, &both)), Resumed::Again);
        assert_eq!(resumed(GEMINI_LIVE, &live_settings("gemini-live:gemini-5-live", &[Company::Gemini])), Resumed::Again, "another model, same company");
        assert_eq!(
            resumed(GEMINI_LIVE, &live_settings(OPENAI_LIVE, &both)),
            Resumed::Off("Live is off: the Live model is now OpenAI Realtime. Turn Live on to use it.".into()),
            "chosen in Settings while Live was on: never switched by itself"
        );
        assert_eq!(
            resumed(OPENAI_LIVE, &live_settings(GEMINI_LIVE, &[Company::Gemini])),
            Resumed::Off("Live is off: the Live model is now Gemini Live. Turn Live on to use it.".into())
        );
        assert!(matches!(resumed(OPENAI_LIVE, &live_settings(OPENAI_LIVE, &[Company::Gemini])), Resumed::Off(_)), "Gemini's agreement is not OpenAI's");
        assert_eq!(resumed("fake:fixture", &live_settings("fake:fixture", &[])), Resumed::Again, "the offline try-out sends nothing away");
        assert!(matches!(resumed("fake:fixture", &live_settings(GEMINI_LIVE, &both)), Resumed::Off(_)));
        // Two saves before the session is up: the last one decides.
        let mut switch = running(GEMINI_LIVE);
        switch.restarting(&live_settings(OPENAI_LIVE, &both));
        switch.on_event(&Event::Live { on: false, error: None });
        switch.restarting(&live_settings(GEMINI_LIVE, &both));
        assert_eq!(switch.resumes(&connected), Resumed::Again);
        // A failed restart forgets the word too.
        let mut switch = running(GEMINI_LIVE);
        switch.restarting(&live_settings(OPENAI_LIVE, &both));
        switch.on_event(&Event::Disconnected("cannot reach the brain".into()));
        assert_eq!(switch.resumes(&connected), Resumed::No);
    }

    #[test]
    fn the_switch() {
        let mut s = Switch::default();
        assert!(s.allows_talk());
        assert!(s.flip(true));
        assert!(!s.flip(true), "no second request");
        assert!(!s.allows_talk(), "push to talk waits while Live listens");
        assert!(!s.on_event(&Event::Live { on: true, error: None }), "the brain's echo is not a flip");
        assert!(s.on());
        assert!(!s.stray(&Event::Live { on: true, error: None }));
        assert!(s.on_event(&Event::Live { on: false, error: Some("refused".into()) }));
        assert!(!s.on());
        assert!(!s.on_event(&Event::Live { on: false, error: None }), "already off");
        assert!(s.stray(&Event::Live { on: true, error: None }), "on at the brain, off here");
        assert!(!s.stray(&Event::Live { on: false, error: None }));
        for e in [Event::Stopped, Event::Disconnected("gone".into())] {
            s.flip(true);
            assert!(s.on_event(&e), "{e:?} ends Live");
            assert!(s.allows_talk());
        }
        s.flip(true);
        assert!(!s.on_event(&Event::Said("hi".into())));
        assert!(s.flip(false));
    }

    fn rows(t: &Transcript) -> Vec<String> {
        t.turns()
            .iter()
            .map(|t| {
                let who = if t.user { "You" } else { "SkyNet" };
                let mark = if t.cut { " (cut)" } else if t.done { "" } else { " …" };
                format!("{who}: {}{mark}", t.text)
            })
            .collect()
    }

    #[test]
    fn partial_text_is_replaced_by_the_final() {
        let mut t = Transcript::default();
        t.activity(true, true, false);
        t.heard(true, "open", false);
        t.heard(true, "open note", false);
        assert_eq!(rows(&t), ["You: open note …"]);
        t.heard(true, "open notepad", true);
        t.heard(false, "Opening", false);
        t.heard(false, "Opening Notepad.", false);
        t.heard(false, "Opening Notepad.", true);
        assert_eq!(rows(&t), ["You: open notepad", "SkyNet: Opening Notepad."]);
        t.heard(false, "Done", false);
        assert_eq!(rows(&t).len(), 3, "a final ends the reply: the next one is a new turn");
    }

    #[test]
    fn the_persons_words_grow_until_they_speak_again() {
        let mut t = Transcript::default();
        t.activity(true, true, false);
        t.heard(true, "open notepad", true);
        t.heard(false, "Sure.", true);
        // The brain keeps the person's words until they start speaking again.
        t.heard(true, "open notepad and type hi", false);
        t.heard(true, "open notepad and type hi", true);
        assert_eq!(rows(&t), ["You: open notepad", "SkyNet: Sure.", "You: and type hi"]);
        t.activity(true, true, false);
        t.heard(true, "open notepad", true);
        assert_eq!(rows(&t)[3], "You: open notepad", "a new utterance starts afresh");
    }

    #[test]
    fn replies_and_speech_may_overlap() {
        let mut t = Transcript::default();
        t.heard(false, "Opening the", false);
        t.activity(true, true, false);
        t.heard(true, "wait", false);
        t.heard(false, "Opening the folder", false);
        assert_eq!(rows(&t), ["SkyNet: Opening the folder …", "You: wait …"], "each turn keeps its place");
        t.activity(false, false, true);
        t.heard(true, "wait stop", true);
        assert_eq!(rows(&t), ["SkyNet: Opening the folder (cut)", "You: wait stop"]);
        t.heard(false, "Stopped.", true);
        assert_eq!(rows(&t)[2], "SkyNet: Stopped.", "after being cut off, a new reply");
    }

    #[test]
    fn empty_text_adds_nothing() {
        let mut t = Transcript::default();
        t.heard(true, "  ", false);
        t.heard(false, "", true);
        assert!(t.turns().is_empty());
        t.heard(false, "Hello", false);
        t.heard(false, "", true);
        assert_eq!(rows(&t), ["SkyNet: Hello"], "an empty final keeps the words");
    }

    #[test]
    fn memory_is_bounded() {
        let mut t = Transcript::default();
        for i in 0..50 {
            t.activity(true, true, false);
            t.heard(true, &format!("request {i}"), true);
            t.heard(false, &format!("reply {i}"), true);
        }
        let turns = t.turns();
        assert_eq!(turns.len(), TURNS);
        assert_eq!(turns.last().unwrap().text, "reply 49");
        t.heard(false, &"é".repeat(CHARS * 3), false);
        assert_eq!(t.turns().last().unwrap().text.chars().count(), CHARS, "the end of a long turn");
        t.clear();
        assert!(t.turns().is_empty());
    }
}
