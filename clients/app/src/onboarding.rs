//! First-run onboarding: Welcome, what is sent (the disclosure), the model
//! and its key (agents already signed in on this PC first, the Demo for no
//! key yet), voice, then launch at login and Try it (one dry run on this
//! screen). This decides which step comes next, what each one needs and what
//! it saves; `ui.rs` draws it. Finishing stores [`VERSION`], so a later
//! onboarding with new steps runs again. Keys go straight to the key store and
//! are never kept or shown.

use std::path::{Path, PathBuf};

use crate::Settings;
use crate::accounts::{self, Account, Cli, Route};
use crate::disclosure;
use crate::login::{self, RunKey};
use crate::providers::{self, KeyKind};
use crate::secrets::KeyStore;
use crate::session::Event;
use crate::speech_model::{self, LocalModel};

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
            Step::Share => "Nothing leaves this PC until you agree.",
            Step::Model => "It plans every step. Your key stays in Windows Credential Manager.",
            Step::Voice => {
                "Pick how your voice becomes text. Answers appear on screen; Settings > Voice can read them \
                 aloud."
            }
            Step::Finish => {
                "SkyNet lives in the tray, by the clock. Try it once here: a dry run on this screen that plans and \
                 clicks nothing."
            }
        }
    }

    /// The primary button's words.
    pub fn primary(self) -> &'static str {
        match self {
            Step::Welcome => "Get started",
            Step::Share => "I understand",
            Step::Finish => "Done",
            _ => "Continue",
        }
    }
}

/// A model provider the model step offers. Its key, if any, comes from
/// the provider table (`providers::key_for`).
pub struct Provider {
    pub label: &'static str,
    /// The planner, `vendor:model`.
    pub planner: &'static str,
    /// What the step says without a key (the Demo, the ChatGPT plan).
    pub hint: &'static str,
}

impl Provider {
    /// The key it needs, if any.
    pub fn key(&self) -> Option<&'static KeyKind> {
        providers::key_for(self.planner)
    }

    /// The key's environment name (one of `providers::KEYS`), if it needs one.
    pub fn env(&self) -> Option<&'static str> {
        self.key().map(|k| k.env)
    }

    /// Where to get a key, or what it is without one.
    pub fn hint(&self) -> &'static str {
        self.key().map_or(self.hint, |k| k.hint)
    }
}

pub const PROVIDERS: &[Provider] = &[
    Provider { label: "OpenRouter", planner: "openrouter:google/gemini-3.1-flash-lite", hint: "" },
    Provider { label: "OpenAI", planner: "openai:gpt-6-luna", hint: "" },
    Provider { label: "Anthropic", planner: "anthropic:claude-haiku-5-5", hint: "" },
    Provider { label: "Gemini", planner: "gemini:gemini-3.1-flash-lite", hint: "" },
    Provider { label: "DeepSeek", planner: "deepseek:deepseek-flash", hint: "" },
    Provider { label: "Groq", planner: providers::GROQ_PLANNER, hint: "" },
    Provider {
        label: "Demo",
        planner: DEMO,
        hint: "Demo model, for no key yet: scripted, no network. It shows a plan and where it would act, and \
               never acts. Pick a real model to get work done.",
    },
];

/// The model Settings has that is none of [`PROVIDERS`] (Ollama, one typed by
/// hand): setup run again shows it as it is and keeps it unless the person
/// picks another here.
const KEPT: Provider = Provider {
    label: "the model you use now",
    planner: "",
    hint: "SkyNet keeps the model you use now. Pick a provider here only to change it.",
};

/// `Flow::provider` for [`KEPT`], and `Flow::voice` for a speech to text that
/// is none of [`VOICES`] (Whisper, one typed by hand).
const KEPT_PROVIDER: usize = PROVIDERS.len();
const KEPT_VOICE: usize = VOICES.len();

/// Where each tab of a switch starts, as fractions of its width
/// (`labels.len() + 1` numbers, 0.0 to 1.0): a longer label gets a wider tab.
/// Seven equal tabs in the model step were too narrow for "OpenRouter" (it
/// showed "OpenRou…"), while "Groq" and "Demo" had room to spare.
pub fn tab_edges(labels: &[&str]) -> Vec<f32> {
    if labels.is_empty() {
        return vec![];
    }
    // The text plus a little room on both sides, whatever its length.
    let weight = |l: &&str| l.chars().count() as f32 + 3.0;
    let total: f32 = labels.iter().map(weight).sum();
    let mut edges = vec![0.0];
    let mut so_far = 0.0;
    for l in labels {
        so_far += weight(l);
        edges.push(so_far / total);
    }
    edges[labels.len()] = 1.0;
    edges
}

/// The brain's scripted model: works with no key and sends nothing.
pub const DEMO: &str = "fake:demo";

/// The ChatGPT plan through a signed-in Codex CLI: offered only when
/// `codex login status` says ChatGPT (no key; the CLI keeps its sign-in).
pub const CHATGPT: Provider = Provider {
    label: "ChatGPT plan",
    planner: "chatgpt:default",
    hint: "Your ChatGPT plan through the Codex CLI signed in on this PC. No API key.",
};

fn vendor(planner: &str) -> &str {
    planner.split(':').next().unwrap_or("").trim()
}

fn is_chatgpt(planner: &str) -> bool {
    matches!(vendor(planner).to_ascii_lowercase().as_str(), "chatgpt" | "codex")
}

/// Why Try it cannot plan with these settings, in plain words; None when it
/// can (the Demo, a model whose key is saved, or one that needs no key).
pub fn try_blocker(s: &Settings, keys: &dyn KeyStore) -> Option<String> {
    let v = vendor(&s.provider).to_ascii_lowercase();
    if v.is_empty() {
        return Some(
            "No model is picked, so there is nothing to plan with. Go Back to Pick your model, or use the Demo \
             (no key yet)."
                .into(),
        );
    }
    let v = match v.as_str() {
        "claude" => "anthropic",
        "google" => "gemini",
        "openai-responses" => "openai",
        other => other,
    };
    let p = PROVIDERS.iter().find(|p| p.env().is_some() && vendor(p.planner) == v)?;
    let saved = p.env().is_some_and(|env| keys.get(env).ok().flatten().is_some_and(|k| !k.is_empty()));
    (!saved).then(|| {
        format!(
            "No {} key is saved, so there is no model to plan with. Go Back and paste one, or pick the Demo \
             (no key yet) to see a plan.",
            p.label
        )
    })
}

/// What Try it asks, in dry-run: nothing is clicked or typed.
pub const TRY_TEXT: &str =
    "Find the most obvious button on screen and say what it does. Dry run: do not change anything.";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TrialState {
    #[default]
    Idle,
    Running,
    Done,
    Failed(String),
}

/// Try it: one dry-run task through the session, followed by its events.
#[derive(Debug, Clone, Default)]
pub struct Trial {
    pub state: TrialState,
    /// The command lines the brain planned (nothing was clicked).
    pub planned: Vec<String>,
    /// What the model said, if anything.
    pub said: String,
    task: Option<String>,
    /// The dry-run session has started (its empty task list came): events
    /// from the one it replaced, ending, do not count.
    fresh: bool,
}

impl Trial {
    pub fn running(&self) -> bool {
        self.state == TrialState::Running
    }

    /// Start one, if it can run with `s` (already saved): true means send it
    /// (a dry-run session, then [`TRY_TEXT`]). Otherwise it explains why.
    pub fn start(&mut self, s: &Settings, keys: &dyn KeyStore) -> bool {
        if self.running() {
            return false;
        }
        *self = Trial::default();
        if let Some(why) = try_blocker(s, keys) {
            self.state = TrialState::Failed(why);
            return false;
        }
        self.state = TrialState::Running;
        true
    }

    /// A session event. True when the run just ended: time to connect again
    /// in the mode the user picked.
    pub fn on_event(&mut self, e: &Event) -> bool {
        if !self.running() {
            return false;
        }
        if !self.fresh {
            match e {
                Event::Tasks(rows) if rows.is_empty() => self.fresh = true,
                Event::Error(m) => {
                    self.state = TrialState::Failed(m.clone());
                    return true;
                }
                _ => {}
            }
            return false;
        }
        let end = match e {
            Event::Planned(lines) => {
                let room = 50usize.saturating_sub(self.planned.len());
                let lines = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).take(room);
                self.planned.extend(lines.map(String::from));
                None
            }
            Event::Said(t) => {
                self.said = t.trim().to_string();
                None
            }
            Event::Error(m) | Event::Disconnected(m) => Some(TrialState::Failed(m.clone())),
            Event::Tasks(rows) => {
                if self.task.is_none() {
                    self.task = rows.iter().find(|r| r.state == "active").map(|r| r.id.clone());
                }
                match rows.iter().find(|r| Some(&r.id) == self.task.as_ref()).map(|r| r.state.as_str()) {
                    Some("done") => Some(TrialState::Done),
                    Some("stopped" | "failed") => {
                        Some(TrialState::Failed("The dry run stopped before it finished.".into()))
                    }
                    _ => None,
                }
            }
            Event::Label(l) if l == "Stopped" => Some(TrialState::Failed("Stopped. Nothing was clicked.".into())),
            // The task ended without a task row we saw finish.
            Event::Label(l)
                if matches!(l.as_str(), "Paused" | "Listening") && (self.task.is_some() || !self.planned.is_empty()) =>
            {
                Some(TrialState::Done)
            }
            _ => None,
        };
        match end {
            Some(state) => {
                self.state = state;
                true
            }
            None => false,
        }
    }

    /// The line under Try it.
    pub fn line(&self) -> String {
        let n = self.planned.len();
        let steps = format!("{n} step{}", if n == 1 { "" } else { "s" });
        match &self.state {
            TrialState::Idle => String::new(),
            TrialState::Running if n == 0 => "Planning on your screen. Nothing is clicked.".into(),
            TrialState::Running => format!("Planning: {steps} so far. Nothing is clicked."),
            TrialState::Done => {
                let head = if n == 0 {
                    "Done. Nothing was planned, and nothing was clicked.".to_string()
                } else {
                    format!("Planned {steps}. Nothing was clicked.")
                };
                if self.said.is_empty() { head } else { format!("{head} It said: {}", self.said) }
            }
            TrialState::Failed(why) => why.clone(),
        }
    }
}

/// An agent card on the model step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCard {
    pub cli: Cli,
    pub name: &'static str,
    pub line: &'static str,
    pub button: &'static str,
    pub selected: bool,
}

/// A pasted key, checked for its shape only (Test key is its own button).
/// Errors never repeat the key.
pub fn check_format(p: &Provider, key: &str) -> Result<String, String> {
    match p.key() {
        Some(k) => providers::check_format(k, key),
        None => crate::secrets::check_key(key),
    }
}

/// The voice step's choices: (label, `Settings::stt`). On this PC
/// first; the cloud ones need their key, asked for right there.
pub const VOICES: [(&str, &str); 5] = [
    ("On this PC", STT_LOCAL),
    ("Groq", "groq:whisper-large-v3-turbo"),
    ("OpenAI", "openai:gpt-4o-mini-transcribe"),
    ("Gemini", "gemini:gemini-3.5-flash-lite"),
    ("No voice", ""),
];

/// "No voice" on the voice step.
pub const NO_VOICE: usize = VOICES.len() - 1;

/// What the voice step says under the choice.
pub fn voice_note(i: usize) -> &'static str {
    match VOICES.get(i).map(|v| v.1) {
        Some(STT_LOCAL) => "Parakeet v3 turns your voice into text on this PC. The audio is not sent anywhere.",
        None => "SkyNet keeps the speech to text you use now. Pick one here only to change it.",
        Some("") => "SkyNet does not listen. Turn voice on later in Settings > Voice.",
        Some(_) => "Your voice goes to this cloud service and comes back as the request. It needs its key, below.",
    }
}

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
    /// Index into [`PROVIDERS`], or `KEPT_PROVIDER`.
    pub provider: usize,
    /// The pasted key, until Continue saves it.
    pub key: String,
    /// Index into [`VOICES`], or `KEPT_VOICE`.
    pub voice: usize,
    pub at_login: bool,
    /// Skip was chosen on the model step: no key now.
    pub skipped_key: bool,
    /// The ChatGPT plan is chosen (over [`PROVIDERS`]).
    pub chatgpt: bool,
    /// Agent CLIs signed in on this PC; None while they are asked.
    pub agents: Option<Vec<(Cli, Account)>>,
    pub trial: Trial,
    /// Live is on (or comes back after a restart) as setup finishes: the
    /// Live model then stays as it is (`Settings::pick_planner`). The app
    /// sets it before `next` and `finish`.
    pub live_active: bool,
}

impl Flow {
    /// Start over from the current settings (a first run, or Run setup again).
    pub fn new(s: &Settings) -> Flow {
        let have = vendor(&s.provider);
        let first = s.onboarding == 0;
        // The Demo is where a fresh install starts: offer a real model first,
        // unless setup was closed early after the Demo was picked. Any other
        // model in Settings was chosen: it shows as it is.
        let offer = first && !s.provider_chosen;
        let provider = PROVIDERS
            .iter()
            .position(|p| vendor(p.planner) == have && (p.env().is_some() || !offer))
            .unwrap_or(if have.is_empty() || (offer && s.provider.trim() == DEMO) { 0 } else { KEPT_PROVIDER });
        Flow {
            step: Step::Welcome,
            provider,
            key: String::new(),
            // A first run offers voice on this PC; a run again, or one after
            // setup was closed early, keeps the choice.
            voice: if first && !s.stt_chosen { 0 } else { VOICES.iter().position(|v| v.1 == s.stt.trim()).unwrap_or(KEPT_VOICE) },
            at_login: s.launch_at_login,
            skipped_key: false,
            chatgpt: is_chatgpt(&s.provider),
            agents: None,
            trial: Trial::default(),
            live_active: false,
        }
    }

    pub fn chosen(&self) -> &'static Provider {
        if self.chatgpt {
            return &CHATGPT;
        }
        PROVIDERS.get(self.provider).unwrap_or(&KEPT)
    }

    /// The provider switch's selection (-1: the ChatGPT plan, or a kept model
    /// of Settings' own, which are not on it).
    pub fn provider_index(&self) -> i32 {
        if self.chatgpt || self.provider >= PROVIDERS.len() { -1 } else { self.provider as i32 }
    }

    /// The voice switch's selection (-1: the kept one, which is not on it).
    pub fn voice_index(&self) -> i32 {
        if self.voice < VOICES.len() { self.voice as i32 } else { -1 }
    }

    /// What the voice switch shows, read back (-1: nothing was picked on it).
    pub fn pick_voice(&mut self, i: i32) {
        if let Some(i) = usize::try_from(i).ok().filter(|i| *i < VOICES.len()) {
            self.voice = i;
        }
    }

    pub fn pick_provider(&mut self, i: usize) {
        if i < PROVIDERS.len() && (i != self.provider || self.chatgpt) {
            self.provider = i;
            self.chatgpt = false;
            self.key.clear();
            self.skipped_key = false;
        }
    }

    /// "No key yet? Use the Demo".
    pub fn use_demo(&mut self) {
        if let Some(i) = PROVIDERS.iter().position(|p| p.planner == DEMO) {
            self.pick_provider(i);
        }
    }

    pub fn demo_chosen(&self) -> bool {
        self.chosen().planner == DEMO
    }

    /// The cards under "Signed in on this PC": signed-in CLIs only.
    pub fn agent_cards(&self) -> Vec<AgentCard> {
        let found = self.agents.as_deref().unwrap_or(&[]);
        accounts::signed_in(found)
            .into_iter()
            .map(|cli| AgentCard {
                cli,
                name: cli.account(),
                line: cli.card_line(),
                button: cli.button(),
                selected: match cli.route() {
                    Route::ChatGpt => self.chatgpt,
                    Route::Key(label) => !self.chatgpt && self.chosen().label == label,
                },
            })
            .collect()
    }

    /// The line where the cards go: still asking, or nothing found.
    pub fn agents_note(&self) -> &'static str {
        match &self.agents {
            None => "Looking for agents signed in on this PC...",
            Some(found) if accounts::signed_in(found).is_empty() => {
                "No signed-in agent found on this PC. Pick a provider below."
            }
            Some(_) => "",
        }
    }

    /// A card's button: the ChatGPT plan, or the provider whose key it needs.
    /// Only a CLI that said it is signed in counts.
    pub fn use_agent(&mut self, cli: Cli) {
        if !accounts::signed_in(self.agents.as_deref().unwrap_or(&[])).contains(&cli) {
            return;
        }
        match cli.route() {
            Route::ChatGpt => {
                self.chatgpt = true;
                self.key.clear();
                self.skipped_key = false;
            }
            Route::Key(label) => {
                if let Some(i) = PROVIDERS.iter().position(|p| p.label == label) {
                    self.pick_provider(i);
                }
            }
        }
    }

    /// Is the chosen provider's key already in the store?
    pub fn key_saved(&self, keys: &dyn KeyStore) -> bool {
        match self.chosen().env() {
            Some(env) => keys.get(env).ok().flatten().is_some_and(|v| !v.is_empty()),
            None => true,
        }
    }

    /// The line under the key field.
    pub fn key_note(&self, keys: &dyn KeyStore) -> String {
        let p = self.chosen();
        match p.env() {
            None => p.hint().to_string(),
            Some(_) if self.key_saved(keys) => {
                let a = if article(p.label) == "an" { "An" } else { "A" };
                format!("{a} {} key is already saved. Replace it, or continue.", p.label)
            }
            Some(env) => format!("{}. Kept as SkyNet/{env} in Windows Credential Manager.", p.hint()),
        }
    }

    /// Can the model step offer "Skip, I'll add it in Settings"?
    pub fn can_skip_key(&self) -> bool {
        self.step == Step::Model && self.chosen().env().is_some()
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
    /// save); a pasted key goes to `keys` and is dropped from memory. In a
    /// first run the model and the voice go to `s` with their own step, so
    /// closing setup early loses neither; run again, `s` stays as it is until
    /// the end (`leave_note` says so). On the last step this does nothing:
    /// [`Flow::finish`] ends it.
    pub fn next(&mut self, s: &mut Settings, keys: &dyn KeyStore) -> Result<(), String> {
        match self.step {
            Step::Share => s.disclosure = disclosure::VERSION,
            Step::Model => {
                let p = self.chosen();
                if let Some(env) = p.env() {
                    if !self.key.trim().is_empty() {
                        let k = check_format(p, &self.key)?;
                        keys.set(env, &k)?;
                        self.key.clear();
                    } else if !self.key_saved(keys) {
                        return Err(format!("Paste your {} key, or skip and add it later in Settings.", p.label));
                    }
                }
                self.skipped_key = false;
                if s.onboarding < VERSION {
                    self.keep_model(s, keys);
                }
            }
            // A cloud voice's key, pasted and not saved yet. None pasted: it
            // can still be added in Settings.
            Step::Voice => {
                if let Some(k) = VOICES.get(self.voice).and_then(|v| providers::key_for(v.1))
                    && !self.key.trim().is_empty()
                {
                    let key = providers::check_format(k, &self.key)?;
                    keys.set(k.env, &key)?;
                }
                self.key.clear();
                if s.onboarding < VERSION {
                    self.keep_voice(s);
                }
            }
            Step::Finish => return Ok(()),
            _ => {}
        }
        self.step = Step::ALL[self.step.index() + 1];
        Ok(())
    }

    fn keep_model(&self, s: &mut Settings, keys: &dyn KeyStore) {
        // Live follows to the same company, unless the person chose it.
        let planner = self.planner(s, keys);
        s.pick_planner(&planner, self.live_active);
        s.provider_chosen = true;
    }

    fn keep_voice(&self, s: &mut Settings) {
        if let Some((_, stt)) = VOICES.get(self.voice) {
            s.stt = stt.to_string();
        }
        s.stt_chosen = true;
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
        if p.planner.is_empty() || !self.key_saved(keys) {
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
        self.keep_model(s, keys);
        self.keep_voice(s);
        s.launch_at_login = self.at_login;
        s.disclosure = s.disclosure.max(disclosure::VERSION);
        s.onboarding = VERSION;
        self.key.clear();
        let saved = s.save(path);
        let login = login::apply(run, self.at_login, exe);
        saved.and(login)
    }

    /// What closing setup now means, asked before it closes. `download`: the
    /// speech model that closing it starts to download ([`left_download`]).
    pub fn leave_note(&self, s: &Settings, download: Option<&LocalModel>) -> String {
        if disclosure::needed(s.disclosure) {
            "Nothing has been shared. SkyNet quits, and setup comes back next time.".into()
        } else if s.onboarding < VERSION {
            let model = download.map(|m| format!(" and downloads its speech model (about {})", m.size));
            format!("SkyNet starts with what you chose so far{}. Setup comes back next time.", model.unwrap_or_default())
        } else if self.trial.state != TrialState::Idle {
            "Your choices are saved, and setup is finished.".into() // Try it saved them
        } else {
            "Your settings stay as they were.".into()
        }
    }

    /// Esc or the close box, after the user confirmed.
    pub fn leave(&mut self, s: &Settings) -> Leave {
        self.key.clear();
        if disclosure::needed(s.disclosure) { Leave::Quit } else { Leave::Close }
    }
}

/// The speech model to download when setup is closed early: voice on this PC
/// was picked (the voice step was passed) and its model is not here yet.
pub fn left_download(s: &Settings, models: impl FnOnce() -> PathBuf) -> Option<&'static LocalModel> {
    if !s.stt_chosen || s.onboarding >= VERSION || disclosure::needed(s.disclosure) {
        return None;
    }
    speech_model::after_setup(&s.stt, &models())
}

/// "a" or "an" before `word`, by its sound: "an Anthropic key", "an
/// OpenAI key", "a Gemini key", "a European", "an MCP server", "a USB key".
pub fn article(word: &str) -> &'static str {
    let w = word.trim();
    let lower = w.to_lowercase();
    let first = lower.chars().next().unwrap_or('x');
    // An initialism is read letter by letter: "an MCP", "an SDK", "a USB".
    let letters = w.chars().take(2).filter(|c| c.is_ascii_uppercase()).count() == 2 || w.chars().count() == 1;
    if letters && w.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return if "aefhilmnorsx".contains(first) { "an" } else { "a" };
    }
    // Vowels that sound like "you" or "w", and a silent h.
    if ["uni", "use", "usu", "uti", "ura", "eu", "one", "once"].iter().any(|p| lower.starts_with(p)) {
        return "a";
    }
    if ["hour", "honest", "honor", "honour", "heir"].iter().any(|p| lower.starts_with(p)) {
        return "an";
    }
    if "aeiou".contains(first) { "an" } else { "a" }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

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

    /// The model step's switch is 536px wide in the 600px window (a 3px
    /// margin inside each end), its labels 13px semibold with 4px of room
    /// each side: about 7.6px a letter, "OpenRouter" about 76px.
    const SWITCH_W: f32 = 536.0 - 6.0;
    const LETTER_W: f32 = 7.6;
    const SIDES: f32 = 8.0;

    #[test]
    fn every_provider_tab_has_room_for_its_label() {
        let labels: Vec<&str> = PROVIDERS.iter().map(|p| p.label).collect();
        // Equal tabs were the defect: the longest label did not fit its share.
        let equal = SWITCH_W / labels.len() as f32 - SIDES;
        let longest = labels.iter().map(|l| l.chars().count()).max().unwrap() as f32;
        assert!(equal < longest * LETTER_W, "equal tabs leave {equal}px: the test no longer shows the cut-off");

        let edges = tab_edges(&labels);
        assert_eq!(edges.len(), labels.len() + 1);
        assert_eq!((edges[0], edges[labels.len()]), (0.0, 1.0));
        assert!(edges.windows(2).all(|w| w[0] < w[1]), "tabs run left to right, none empty: {edges:?}");
        for (l, w) in labels.iter().zip(edges.windows(2)) {
            let room = (w[1] - w[0]) * SWITCH_W - SIDES;
            assert!(room >= l.chars().count() as f32 * LETTER_W, "{l} gets {room}px");
        }
        // The longer the label, the wider its tab; the same length, the same tab.
        let width = |l: &str| {
            let i = labels.iter().position(|x| *x == l).unwrap();
            edges[i + 1] - edges[i]
        };
        assert!(width("OpenRouter") > width("Anthropic") && width("Anthropic") > width("Groq"));
        assert!((width("Groq") - width("Demo")).abs() < 1e-5);
        assert!((width("OpenAI") - width("Gemini")).abs() < 1e-5);
        // No labels, no edges: the switch keeps equal tabs.
        assert!(tab_edges(&[]).is_empty());
        assert_eq!(tab_edges(&["Only"]), vec![0.0, 1.0]);
    }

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
        assert_eq!(Step::Finish.primary(), "Done", "Try it is its own button on the last step");
    }

    /// Try it finishes setup: leaving after it must not say that setup
    /// comes back, nor that nothing changed.
    #[test]
    fn leaving_says_what_happens_next() {
        let (mut s, keys) = (Settings::default(), MemoryStore::default());
        let mut f = Flow::new(&s);
        assert!(f.leave_note(&s, None).contains("quits"));
        s.disclosure = disclosure::VERSION;
        assert!(f.leave_note(&s, None).contains("comes back"));
        f.use_demo();
        let path = temp("leave-note");
        f.finish(&mut s, &path, &keys, &FakeRun::default(), Path::new(EXE)).unwrap();
        assert!(f.trial.start(&s, &keys));
        assert!(!f.leave_note(&s, None).contains("comes back") && f.leave_note(&s, None).contains("saved"));
        assert_eq!(Flow::new(&s).leave_note(&s, None), "Your settings stay as they were.", "run again, nothing done yet");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Setup closed early keeps what its steps gave, and still comes back.
    #[test]
    fn closing_setup_early_keeps_what_was_chosen() {
        let (mut s, keys) = (Settings { disclosure: disclosure::VERSION, ..Settings::default() }, MemoryStore::default());
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        f.pick_provider(2);
        f.key = "sk-ant-api03-abcdefghijklmnop".into();
        f.next(&mut s, &keys).unwrap();
        assert_eq!(s.provider, "anthropic:claude-haiku-5-5");
        assert!(f.leave_note(&s, None).contains("what you chose so far"));
        f.pick_voice(1); // Groq
        f.next(&mut s, &keys).unwrap();
        assert_eq!(s.stt, VOICES[1].1);
        assert_eq!(f.leave(&s), Leave::Close);
        assert!(needed(&s), "setup comes back");
        for (i, (_, stt)) in VOICES.iter().enumerate() {
            s.stt = stt.to_string();
            let again = Flow::new(&s);
            assert_eq!((again.chosen().label, again.voice), ("Anthropic", i), "with the same choices");
        }
        // Going back and choosing another counts, too: the Demo is shown as
        // the choice it is, also from the settings file.
        f.step = Step::Model;
        f.use_demo();
        f.next(&mut s, &keys).unwrap();
        assert_eq!(s.provider, DEMO);
        let s: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        let again = Flow::new(&s);
        assert!(needed(&s) && again.demo_chosen() && again.provider_index() >= 0);
    }

    /// Leaving after the voice step with voice on this PC starts a big
    /// download: the question says so.
    #[test]
    fn leaving_says_that_a_speech_model_is_downloaded() {
        let root = temp("left-download").with_file_name("models"); // not there
        let (mut s, keys) = (Settings { disclosure: disclosure::VERSION, ..Settings::default() }, MemoryStore::default());
        let mut f = Flow { step: Step::Voice, ..Flow::new(&s) };
        assert!(left_download(&s, || unreachable!()).is_none(), "not chosen yet");
        f.next(&mut s, &keys).unwrap();
        let m = left_download(&s, || root.clone());
        let note = f.leave_note(&s, m);
        assert!(note.contains("downloads its speech model (about 670 MB)"), "{note}");
        f.step = Step::Voice;
        f.pick_voice(1); // Groq
        f.next(&mut s, &keys).unwrap();
        assert!(left_download(&s, || root.clone()).is_none());
        // A finished setup, run again and closed, starts none.
        (s.stt, s.onboarding) = (STT_LOCAL.into(), VERSION);
        assert!(left_download(&s, || unreachable!()).is_none());
    }

    /// "Your settings stay as they were" is true for setup run again.
    #[test]
    fn closing_setup_run_again_changes_nothing() {
        let keys = MemoryStore::default();
        let mut s = Settings { onboarding: VERSION, disclosure: disclosure::VERSION, ..Settings::default() };
        s.provider = "openai:gpt-6-luna".into();
        let before = s.clone();
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        f.use_demo();
        f.next(&mut s, &keys).unwrap();
        f.pick_voice(1);
        f.next(&mut s, &keys).unwrap();
        assert_eq!((f.step, s == before), (Step::Finish, true));
        assert_eq!(f.leave_note(&s, None), "Your settings stay as they were.");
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
            assert!(p.env().is_none_or(|e| KEYS.iter().any(|k| k.env == e)), "{} is a Settings key", p.label);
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
        f.voice = NO_VOICE;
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
        assert_eq!((f.step, f.chosen().label, f.voice, f.at_login), (Step::Welcome, "Anthropic", NO_VOICE, true));
        assert_eq!(f.planner(&s, &keys), "anthropic:claude-sonnet-5-5", "the bigger model stays");
        assert!(f.key_note(&keys).starts_with("An Anthropic key is already saved."), "{}", f.key_note(&keys));
    }

    /// "Run setup again", Continue to the end with nothing picked: a model and
    /// a speech to text the steps do not offer stay as they were.
    #[test]
    fn running_again_changes_only_what_is_picked() {
        let path = temp("again");
        let (keys, run) = (MemoryStore::default(), FakeRun::default());
        keys.set("OPENROUTER_API_KEY", "sk-or-v1-0123456789abcdef0123").unwrap();
        let through = |s: &mut Settings, pick: &dyn Fn(&mut Flow)| {
            let mut f = Flow { step: Step::Model, ..Flow::new(s) };
            pick(&mut f);
            f.next(s, &keys).unwrap();
            // The window's own indexes, read back as the app does.
            f.pick_voice(f.voice_index());
            f.next(s, &keys).unwrap();
            f.finish(s, &path, &keys, &run, Path::new(EXE)).unwrap();
        };
        for (provider, stt) in [
            ("ollama:qwen3-vl:8b", "whisper:small"),
            ("mistral:large", "canary:180m-flash"),
            (DEMO, ""),
            ("chatgpt:default", STT_LOCAL),
        ] {
            let mut s = Settings { provider: provider.into(), stt: stt.into(), onboarding: VERSION, ..Settings::default() };
            through(&mut s, &|_| {});
            assert_eq!((s.provider.as_str(), s.stt.as_str()), (provider, stt), "nothing was picked");
            through(&mut s, &|f| {
                f.pick_provider(0);
                f.voice = NO_VOICE;
            });
            assert_eq!((s.provider.as_str(), s.stt.as_str()), (PROVIDERS[0].planner, ""), "picked: both change");
        }
        // The steps say what stays, and show nothing as selected.
        let kept = Settings { provider: "ollama:x".into(), stt: "whisper:small".into(), onboarding: VERSION, ..Settings::default() };
        let mut f = Flow { step: Step::Model, ..Flow::new(&kept) };
        assert_eq!((f.provider_index(), f.voice_index()), (-1, -1));
        assert!(f.key_note(&keys).contains("keeps the model") && !f.can_skip_key());
        assert!(voice_note(f.voice).contains("keeps the speech to text"));
        f.pick_provider(0);
        assert_eq!(f.provider_index(), 0);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Continue saves a voice key that was pasted, or says why not.
    #[test]
    fn continue_saves_a_pasted_voice_key() {
        let (mut s, keys) = (Settings::default(), MemoryStore::default());
        let mut f = Flow { step: Step::Voice, ..Flow::new(&s) };
        f.pick_voice(1); // Groq
        f.key = "sk-not-a-groq-key-0123456789abcdef".into();
        let e = f.next(&mut s, &keys).unwrap_err();
        assert!(e.contains("gsk_") && !e.contains("0123456789"), "{e}");
        assert_eq!(f.step, Step::Voice);
        f.key = format!("gsk_{}", "x".repeat(52));
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Finish);
        assert!(f.key.is_empty() && keys.get("GROQ_API_KEY").unwrap().is_some());
        // Nothing pasted, or a voice with no key: on it goes.
        for (voice, key) in [(2, ""), (0, "left over"), (NO_VOICE as i32, "")] {
            let mut f = Flow { step: Step::Voice, ..Flow::new(&s) };
            f.pick_voice(voice);
            f.key = key.into();
            f.next(&mut s, &keys).unwrap();
            assert_eq!((f.step, f.key.as_str()), (Step::Finish, ""));
        }
        assert!(keys.get("OPENAI_API_KEY").unwrap().is_none());
    }

    #[test]
    fn a_or_an_by_the_sound() {
        for (word, a) in [
            ("Anthropic", "an"),
            ("OpenAI", "an"),
            ("OpenRouter", "an"),
            ("Gemini", "a"),
            ("DeepSeek", "a"),
            ("ChatGPT plan", "a"),
            ("Demo", "a"),
            ("European", "a"),
            ("Unicode", "a"),
            ("umbrella", "an"),
            ("hour", "an"),
            ("MCP", "an"),
            ("USB", "a"),
            ("SDK", "an"),
            ("Groq", "a"),
        ] {
            assert_eq!(article(word), a, "{word}");
        }
        for p in PROVIDERS {
            let a = article(p.label);
            assert_eq!(a == "an", "AEIOU".contains(&p.label[..1]), "{}", p.label);
        }
    }

    #[test]
    fn the_demo_needs_no_key_and_says_so() {
        let path = temp("demo");
        let (mut s, keys, run) = (Settings::default(), MemoryStore::default(), FakeRun::default());
        s.provider = "openai:gpt-6-luna".into();
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        assert!(!f.demo_chosen());
        f.key = "sk-proj-0123456789abcdef".into();
        f.use_demo();
        assert!(f.demo_chosen() && f.key.is_empty(), "a pasted key is dropped");
        assert!(!f.can_skip_key(), "nothing to skip");
        assert!(f.key_note(&keys).contains("no key yet") && f.key_note(&keys).contains("never acts"));
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Voice, "the Demo passes without a key");
        f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
        assert_eq!(Settings::load(&path).unwrap().provider, DEMO, "the brain's scripted model");
        assert_eq!(try_blocker(&s, &keys), None, "Try it runs on the Demo");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    fn found(list: &[(Cli, Account)]) -> Option<Vec<(Cli, Account)>> {
        Some(list.to_vec())
    }

    #[test]
    fn signed_in_agents_come_first_and_lead_where_they_may() {
        let (s, keys) = (Settings::default(), MemoryStore::default());
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        assert!(f.agents_note().contains("Looking"), "asked off the UI thread; the step shows meanwhile");
        assert!(f.agent_cards().is_empty());
        f.agents = found(&[(Cli::Codex, Account::Missing), (Cli::Claude, Account::TimedOut)]);
        assert!(f.agents_note().contains("No signed-in agent"));
        f.use_agent(Cli::Codex);
        assert!(!f.chatgpt, "only a CLI that said it is signed in counts");

        f.agents = found(&[
            (Cli::Codex, Account::SignedIn),
            (Cli::Claude, Account::SignedIn),
            (Cli::Antigravity, Account::SignedOut),
        ]);
        assert_eq!(f.agents_note(), "");
        let cards = f.agent_cards();
        assert_eq!(cards.iter().map(|c| c.button).collect::<Vec<_>>(), ["Use ChatGPT", "Add Anthropic key"]);
        assert!(cards.iter().all(|c| !c.selected));

        // Claude Code signed in: an Anthropic key, never the Claude plan.
        f.use_agent(Cli::Claude);
        assert_eq!((f.chosen().label, f.chosen().env()), ("Anthropic", Some("ANTHROPIC_API_KEY")));
        assert!(f.agent_cards()[1].selected);
        assert!(f.next(&mut s.clone(), &keys).is_err(), "it still needs the key");

        // ChatGPT through Codex: the chatgpt: provider, no key.
        f.use_agent(Cli::Codex);
        assert_eq!((f.chosen().planner, f.provider_index()), ("chatgpt:default", -1));
        assert!(f.agent_cards()[0].selected && !f.can_skip_key());
        assert_eq!(f.planner(&s, &keys), "chatgpt:default");
        let mut s2 = s.clone();
        f.next(&mut s2, &keys).unwrap();
        assert_eq!(f.step, Step::Voice);
        f.back();
        f.pick_provider(f.provider);
        assert!(!f.chatgpt, "picking on the switch leaves the plan, even the same index");

        // Running again keeps the plan chosen.
        let again = Flow::new(&Settings { provider: "chatgpt:default".into(), ..Settings::default() });
        assert!(again.chatgpt);
    }

    #[test]
    fn try_it_explains_when_there_is_no_model() {
        let keys = MemoryStore::default();
        let s = |p: &str| Settings { provider: p.into(), ..Settings::default() };
        assert!(try_blocker(&s(""), &keys).unwrap().contains("Demo"));
        let why = try_blocker(&s("anthropic:claude-haiku-5-5"), &keys).unwrap();
        assert!(why.contains("No Anthropic key") && why.contains("Demo"), "{why}");
        assert!(try_blocker(&s("claude:x"), &keys).unwrap().contains("Anthropic"), "aliases count");
        assert!(try_blocker(&s("google:x"), &keys).unwrap().contains("Gemini"));
        keys.set("ANTHROPIC_API_KEY", "sk-ant-api03-abcdefghijklmnop").unwrap();
        assert_eq!(try_blocker(&s("anthropic:claude-haiku-5-5"), &keys), None);
        assert_eq!(try_blocker(&s(DEMO), &keys), None);
        assert_eq!(try_blocker(&s("ollama:qwen3-vl:8b"), &keys), None, "no key needed");
        assert_eq!(try_blocker(&s("chatgpt:default"), &keys), None, "the CLI keeps its own sign-in");

        let mut t = Trial::default();
        assert!(!t.start(&s("openai:gpt-6-luna"), &keys), "nothing is sent");
        assert!(t.line().contains("No OpenAI key"));
        assert!(!t.on_event(&Event::Planned(vec!["click 1 2".into()])), "not running: ignored");
        assert!(t.planned.is_empty());
    }

    fn rows(state: &str) -> Event {
        let row = crate::session::TaskRow { id: "1".into(), title: "Find the button".into(), state: state.into() };
        Event::Tasks(vec![row])
    }

    #[test]
    fn try_it_shows_the_planned_steps() {
        let keys = MemoryStore::default();
        let s = Settings::default();
        let mut t = Trial::default();
        assert!(t.start(&s, &keys), "the Demo can run");
        assert!(!t.start(&s, &keys), "one at a time");
        assert!(t.line().contains("Planning on your screen"));
        let old = Event::Disconnected("brain closed the session".into());
        assert!(!t.on_event(&old), "the session it replaces ending does not count");
        assert!(!t.on_event(&rows("done")));
        assert!(!t.on_event(&Event::Tasks(vec![])), "the dry-run session starts");
        assert!(!t.on_event(&Event::Connected { brain: "skynet".into() }));
        assert!(!t.on_event(&Event::Label("Listening".into())), "a label before any work does not end it");
        assert!(!t.on_event(&rows("active")));
        assert!(!t.on_event(&Event::Planned(vec!["move 400 300".into(), " ".into(), "click 400 300".into()])));
        assert!(!t.on_event(&Event::Said("That is the Start button.".into())));
        assert!(t.line().contains("2 steps so far"));
        assert!(t.on_event(&rows("done")), "the task is done: back to the user's mode");
        assert_eq!(t.state, TrialState::Done);
        assert_eq!(t.planned, ["move 400 300", "click 400 300"]);
        assert_eq!(t.line(), "Planned 2 steps. Nothing was clicked. It said: That is the Start button.");
        assert!(!t.on_event(&Event::Planned(vec!["click 1 1".into()])), "nothing after the end");

        // A brain error, a stop, or the session ending: it explains.
        assert!(t.start(&s, &keys));
        assert!(t.planned.is_empty() && t.said.is_empty(), "a new run starts clean");
        assert!(t.on_event(&Event::Error("provider \"chatgpt\" is not in the SkyNet Rust brain yet".into())));
        assert!(t.line().contains("not in the SkyNet Rust brain"), "an error counts at once");
        assert!(t.start(&s, &keys));
        assert!(!t.on_event(&Event::Tasks(vec![])));
        assert!(t.on_event(&Event::Disconnected("no brain".into())), "once started, the session ending counts");
        assert!(t.start(&s, &keys));
        assert!(!t.on_event(&Event::Tasks(vec![])));
        assert!(t.on_event(&Event::Label("Stopped".into())));
        assert!(t.line().starts_with("Stopped"));
        assert!(t.start(&s, &keys));
        assert!(!t.on_event(&Event::Tasks(vec![])));
        assert!(!t.on_event(&rows("active")));
        assert!(t.on_event(&rows("stopped")));
        assert!(t.line().contains("stopped before it finished"));
        assert!(t.start(&s, &keys));
        assert!(!t.on_event(&Event::Tasks(vec![])));
        assert!(!t.on_event(&Event::Planned(vec!["click 5 5".into()])));
        assert!(t.on_event(&Event::Label("Paused".into())), "the task ended without a row");
        assert_eq!(t.line(), "Planned 1 step. Nothing was clicked.");
    }

    #[test]
    fn groq_is_offered_for_the_model_and_the_voice() {
        let path = temp("groq");
        let (mut s, keys, run) = (Settings::default(), MemoryStore::default(), FakeRun::default());
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        f.pick_provider(PROVIDERS.iter().position(|p| p.label == "Groq").unwrap());
        assert_eq!(f.chosen().env(), Some("GROQ_API_KEY"));
        assert!(f.key_note(&keys).contains("console.groq.com") && f.key_note(&keys).contains("SkyNet/GROQ_API_KEY"));
        f.key = "sk-not-a-groq-key-0123456789abcdef".into();
        assert!(f.next(&mut s, &keys).unwrap_err().contains("gsk_"));
        f.key = format!("gsk_{}", "x".repeat(52));
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Voice);
        f.voice = VOICES.iter().position(|v| v.0 == "Groq").unwrap();
        assert!(voice_note(f.voice).contains("key"));
        f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!(back.provider, providers::GROQ_PLANNER);
        assert_eq!(back.stt, "groq:whisper-large-v3-turbo");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("gsk_"), "keys never reach the settings file");
        assert_eq!(Flow::new(&back).voice, f.voice, "running again keeps the cloud voice");
        assert_eq!(Flow::new(&Settings::default()).voice, 0, "a first run offers voice on this PC");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_key_saved_in_setup_keeps_the_demo() {
        // The Demo was chosen on the model step; the voice step's key row
        // saves an OpenAI key for speech. The screen goes to no company the
        // person did not pick as the model: the Demo stays, and the speech
        // choice too.
        let path = temp("demo-key");
        let (mut s, keys, run) = (Settings::default(), MemoryStore::default(), FakeRun::default());
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        f.use_demo();
        f.next(&mut s, &keys).unwrap();
        assert_eq!(f.step, Step::Voice);
        f.voice = VOICES.iter().position(|v| v.0 == "OpenAI").unwrap();
        let mut st = crate::providers::Statuses::default();
        crate::providers::save("OPENAI_API_KEY", "sk-proj-0123456789abcdefFAKE", &keys, &mut st).unwrap();
        assert!(f.demo_chosen(), "a saved key never replaces the Demo");
        f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!(back.provider, DEMO);
        assert_eq!(back.stt, "openai:gpt-4o-mini-transcribe");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Setup's model brings Live to the same company (Gemini or OpenAI),
    /// unless the person chose the Live model before.
    #[test]
    fn setup_brings_live_along_with_the_model() {
        let path = temp("live-follows");
        let run = FakeRun::default();
        let keys = MemoryStore::default();
        keys.set("GEMINI_API_KEY", "AIzaSyA-abcdefghijklmnopq").unwrap();
        keys.set("OPENAI_API_KEY", "sk-proj-0123456789abcdefFAKE").unwrap();
        for (label, planner, live) in [
            ("Gemini", "gemini:gemini-3.1-flash-lite", "gemini-live:gemini-4-live"),
            ("OpenAI", "openai:gpt-6-luna", "openai-realtime:gpt-realtime-2.1"),
        ] {
            let mut s = Settings::default();
            let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
            f.pick_provider(PROVIDERS.iter().position(|p| p.label == label).unwrap());
            f.next(&mut s, &keys).unwrap();
            f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
            let back = Settings::load(&path).unwrap();
            assert_eq!((back.provider.as_str(), back.live_provider.as_str()), (planner, live), "{label}");
            // Running setup again with the other company: Live follows again.
            let other = if label == "Gemini" { "OpenAI" } else { "Gemini" };
            let mut s = back;
            let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
            f.pick_provider(PROVIDERS.iter().position(|p| p.label == other).unwrap());
            f.next(&mut s, &keys).unwrap();
            f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
            assert_ne!(Settings::load(&path).unwrap().live_provider, live, "{label} then {other}");
        }
        // OpenAI to plan, Gemini Live chosen in Settings: setup keeps the mix.
        let mut s = Settings::default();
        s.choose_live("gemini-live:gemini-4-live");
        let mut f = Flow { step: Step::Model, ..Flow::new(&s) };
        f.pick_provider(PROVIDERS.iter().position(|p| p.label == "OpenAI").unwrap());
        f.next(&mut s, &keys).unwrap();
        f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!((back.provider.as_str(), back.live_provider.as_str()), ("openai:gpt-6-luna", "gemini-live:gemini-4-live"));
        // Setup run again while Live is on: the Live model stays where it runs.
        let mut s = Settings::default();
        let mut f = Flow { step: Step::Model, live_active: true, ..Flow::new(&s) };
        f.pick_provider(PROVIDERS.iter().position(|p| p.label == "OpenAI").unwrap());
        f.next(&mut s, &keys).unwrap();
        f.finish(&mut s, &path, &keys, &run, Path::new(EXE)).unwrap();
        let back = Settings::load(&path).unwrap();
        assert_eq!((back.provider.as_str(), back.live_provider.as_str()), ("openai:gpt-6-luna", "gemini-live:gemini-4-live"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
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
