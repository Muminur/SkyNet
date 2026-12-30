//! What a brain process is configured with (`config.py`): defaults, then
//! SKYNET_* environment variables, then command line flags. API keys are
//! never stored: the config names the environment variables that hold them,
//! read at call time.
//!
//! Files (`load_config`): `~/.config/skynet/config.toml`, then
//! `./skynet.toml` in the working directory, which may not set keys,
//! endpoints or safety settings (`CWD_UNTRUSTED`); then the environment;
//! then flags. TOML is read by `toml.rs`.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// vendor -> env var names tried in order.
pub const DEFAULT_KEY_ENVS: &[(&str, &[&str])] = &[
    ("openai", &["OPENAI_API_KEY"]),
    ("anthropic", &["ANTHROPIC_API_KEY", "CLAUDE_API_KEY"]),
    ("gemini", &["GEMINI_API_KEY", "GOOGLE_API_KEY"]),
    ("openrouter", &["OPENROUTER_API_KEY"]),
    ("deepseek", &["DEEPSEEK_API_KEY"]),
    ("groq", &["GROQ_API_KEY"]),
    ("mistral", &["MISTRAL_API_KEY"]),
    ("vercel", &["AI_GATEWAY_API_KEY"]),
    ("openai-compatible", &["OPENAI_COMPATIBLE_API_KEY"]),
    ("deepgram", &["DEEPGRAM_API_KEY"]),
    ("typesafe", &["TYPESAFE_API_KEY"]),
    ("dashscope", &["DASHSCOPE_API_KEY"]),
    ("dexter", &["SKYNET_DEXTER_KEY"]),
];

pub const DEFAULT_BASE_URLS: &[(&str, &str)] = &[
    ("openai", "https://api.openai.com/v1"),
    ("anthropic", "https://api.anthropic.com/v1"),
    ("gemini", "https://generativelanguage.googleapis.com/v1beta"),
    ("openrouter", "https://openrouter.ai/api/v1"),
    ("deepseek", "https://api.deepseek.com"),
    ("groq", "https://api.groq.com/openai/v1"),
    ("mistral", "https://api.mistral.ai/v1"),
    ("vercel", "https://ai-gateway.vercel.sh/v1"),
    ("ollama", "http://localhost:11434/v1"),
    ("lmstudio", "http://localhost:1234/v1"),
    ("vllm", "http://localhost:8000/v1"),
    ("openai-compatible", "http://localhost:8000/v1"),
];

/// `[ollama] think`: thinking kept on for every model, or for these.
#[derive(Debug, Clone, PartialEq)]
pub enum OllamaThink {
    All(bool),
    Models(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Planner spec, `vendor:model`.
    pub provider: String,
    /// Decider spec: `local`, `fake`, `structured:<provider spec>`.
    pub decider: String,
    pub ring_size: usize,
    /// 0: the default (`turns`).
    pub max_turns: u32,
    /// 0: the default (`seconds`).
    pub max_seconds: f64,
    /// The most one reply may hold. A ceiling, not a target: what a model
    /// thinks before it answers counts too, and at 600 the newer ones could
    /// use it all up and answer nothing.
    pub max_tokens: u32,
    pub frames_per_turn: usize,
    pub app_response_timeout_s: f64,
    /// auto (per provider) | pixels | norm1000.
    pub coordinate_space: String,
    pub risk_threshold: f64,
    pub risk_timeout_s: f64,
    pub risk_check: String,
    /// The gate's fast path for plain text fields (`risk_fast_path`).
    pub risk_fast_path: bool,
    pub confirmations: bool,
    /// Drive for clients that ask for it (B1 has no owner token).
    pub drive_allowed: bool,
    /// The user's spoken language (ISO 639-1), named in the planner prompt.
    pub stt_language: String,
    /// Sent as `reasoning_effort` to OpenAI-compatible servers when set.
    pub reasoning_effort: String,
    pub ollama_think: OllamaThink,
    /// Per-app notes go into the planner prompt (`app-notes.json`).
    pub app_notes: bool,
    /// Speech-to-text spec: `openai:gpt-4o-mini-transcribe`, `whisper-local`,
    /// `parakeet:v3`, `gemini:...`, `deepseek`, `groq:...`, `fake:<text>`.
    pub stt: String,
    /// Transcribe in the pause before push to talk ends: auto | on | off.
    pub stt_early: String,
    /// Continuous voice: transcribe the utterance so far this often.
    pub partial_every_s: f64,
    /// Where notes and caches live (~/.skynet).
    pub data_dir: String,
    /// Run logs (`log_sessions`): one JSONL file per session here.
    pub runs_dir: String,
    /// Write one JSONL timing log per app session to runs_dir.
    pub log_sessions: bool,
    pub key_envs: BTreeMap<String, Vec<String>>,
    pub base_urls: BTreeMap<String, String>,
    /// OpenRouter providers to try first, in order (`provider_slugs`). Empty:
    /// OpenRouter chooses, and its requests say nothing about providers.
    pub openrouter_providers: Vec<String>,
    /// Live mode's realtime model (`gemini-live:gemini-4-live`).
    pub live_provider: String,
    /// With speech on this computer, Gemini Live may still hear and see
    /// (SKYNET_ALLOW_GEMINI_LIVE). Gemini only: never another Live provider.
    pub allow_gemini_live: bool,
    /// The same consent for OpenAI Realtime (SKYNET_ALLOW_OPENAI_LIVE).
    pub allow_openai_live: bool,
    /// The Live companies the user agreed to in the app (SKYNET_LIVE_AGREED,
    /// comma-separated company ids: gemini, openai). None: not set, and Live
    /// starts as before; Some: no other company's Live starts, whoever asks.
    pub live_agreed: Option<Vec<String>>,
    /// The pixel grounder Live mode's resolver falls back to ("" = AX only).
    pub grounder: String,
    /// End-of-speech silence before the Live model answers.
    pub live_silence_ms: u32,
    /// Live turns itself off after this long with nobody talking and nothing
    /// done (SKYNET_LIVE_IDLE_S); 0: never.
    pub live_idle_s: f64,
    /// More specs a caller (live.start, MCP) may pick (`safety/egress.py`).
    pub allowed_providers: Vec<String>,
    pub allowed_deciders: Vec<String>,
    /// The pointer lane: "" (off), "dexter" or "dexter:ws://host:port/ws".
    pub pointer: String,
    /// The dexter-server for `pointer = "dexter"` (SKYNET_DEXTER_URL).
    pub dexter_url: String,
    pub pointer_max_seconds: f64,
    /// When the screen does not show the effect, Dexter presses again: cap it.
    pub pointer_max_presses: u32,
    /// "x0,y0,x1,y1" in frame pixels: refuse any frame lit outside it.
    pub pointer_guard_box: String,
    /// ws:// to a host that is not this computer is refused unless set.
    pub dexter_allow_cleartext: bool,
    /// ChatGPT plan (`chatgpt:`): "" = find a trusted `codex` in the usual
    /// install folders, then absolute PATH folders; else an absolute path.
    /// Never set by ./skynet.toml.
    pub codex_bin: String,
    /// Reasoning effort per planner turn; "" = the model's default.
    pub codex_effort: String,
    /// Not a setting: set when the session this config is for closes.
    pub session_closed: Option<Arc<AtomicBool>>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            // The Python brain defaults to an OpenRouter model and the OpenAI
            // Decisions API; skynet-brain defaults to the offline pair so it
            // runs with no key (pick a model with --provider or SKYNET_PROVIDER).
            provider: "fake:demo".into(),
            decider: "fake".into(),
            ring_size: 8,
            max_turns: 0,
            max_seconds: 0.0,
            max_tokens: 4000,
            frames_per_turn: 1,
            app_response_timeout_s: 1.5,
            coordinate_space: "auto".into(),
            risk_threshold: 0.6,
            risk_timeout_s: 2.5,
            risk_check: "mutating".into(),
            risk_fast_path: true,
            confirmations: true,
            drive_allowed: false,
            stt_language: String::new(),
            reasoning_effort: String::new(),
            ollama_think: OllamaThink::All(false),
            app_notes: true,
            stt: "openai:gpt-4o-mini-transcribe".into(),
            stt_early: "auto".into(),
            partial_every_s: 1.0,
            data_dir: home().join(".skynet").to_string_lossy().into_owned(),
            runs_dir: "runs".into(),
            log_sessions: false,
            key_envs: DEFAULT_KEY_ENVS
                .iter()
                .map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect()))
                .collect(),
            base_urls: DEFAULT_BASE_URLS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            openrouter_providers: vec![],
            live_provider: "gemini-live:gemini-4-live".into(),
            allow_gemini_live: false,
            allow_openai_live: false,
            live_agreed: None,
            grounder: "gemini-computer-use:gemini-3.5-flash-lite".into(),
            live_silence_ms: 300,
            live_idle_s: 600.0,
            allowed_providers: vec![],
            allowed_deciders: vec![],
            pointer: String::new(),
            dexter_url: String::new(),
            pointer_max_seconds: 20.0,
            pointer_max_presses: 2,
            pointer_guard_box: String::new(),
            dexter_allow_cleartext: false,
            codex_bin: String::new(),
            codex_effort: "low".into(),
            session_closed: None,
        }
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn truthy(raw: &str) -> bool {
    matches!(raw.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// SKYNET_LIVE_AGREED's company ids: comma-separated, trimmed, lowercase,
/// empty ones left out ("" is none).
pub fn live_agreed_list(raw: &str) -> Vec<String> {
    raw.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
}

/// The longest OpenRouter provider slug taken, and the most of them.
pub const MAX_PROVIDER_SLUG: usize = 64;
pub const MAX_PROVIDER_SLUGS: usize = 10;

/// OpenRouter provider slugs (`google-vertex/global`) from a setting, in
/// order, repeats dropped (None: an entry that is no text). A bad one, or one
/// that looks like a key pasted in the wrong place, is left out: the second
/// list says which and why, never what it held.
pub fn provider_slugs<'a>(items: impl IntoIterator<Item = Option<&'a str>>) -> (Vec<String>, Vec<String>) {
    let (mut slugs, mut warnings): (Vec<String>, Vec<String>) = (vec![], vec![]);
    for (i, item) in items.into_iter().enumerate() {
        match item.map(str::trim) {
            Some("") => {}
            Some(s) if slugs.iter().any(|have| have == s) => {}
            Some(s)
                if s.len() <= MAX_PROVIDER_SLUG
                    && s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'/' | b'_' | b'.' | b'-'))
                    && crate::redact::redact_provider_text(s) == s =>
            {
                if slugs.len() == MAX_PROVIDER_SLUGS {
                    warnings.push(format!("entry {} and later ignored: at most {MAX_PROVIDER_SLUGS} are used", i + 1));
                    break;
                }
                slugs.push(s.to_string());
            }
            _ => warnings.push(format!(
                "entry {} ignored: not a provider slug (lower-case letters, digits and / _ . -, at most \
                 {MAX_PROVIDER_SLUG} characters, nothing like a key)",
                i + 1
            )),
        }
    }
    (slugs, warnings)
}

/// What a config value is, for an error that goes to the log: never the value.
fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "nothing",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "a table",
    }
}

impl Config {
    /// Defaults with SKYNET_* environment variables applied.
    /// Defaults with SKYNET_* environment variables applied (no files).
    pub fn from_env() -> Result<Config, String> {
        let mut c = Config::default();
        c.apply_env()?;
        Ok(c)
    }

    /// SKYNET_* environment variables over what is set (`load_config`'s env step).
    pub fn apply_env(&mut self) -> Result<(), String> {
        let c = self;
        let num = |name: &str| -> Result<Option<f64>, String> {
            match env(name) {
                None => Ok(None),
                Some(raw) => match raw.trim().parse::<f64>() {
                    Ok(v) if v.is_finite() => Ok(Some(v)),
                    _ => Err(format!("{name} must be a finite number, got {raw:?}")),
                },
            }
        };
        let int = |name: &str| -> Result<Option<i64>, String> {
            match env(name) {
                None => Ok(None),
                Some(raw) => raw.trim().parse::<i64>().map(Some).map_err(|_| format!("{name} must be an integer, got {raw:?}")),
            }
        };
        if let Some(v) = env("SKYNET_PROVIDER") {
            c.provider = v;
        }
        if let Some(v) = env("SKYNET_DECIDER") {
            c.decider = v;
        }
        if let Some(v) = int("SKYNET_RING_SIZE")? {
            if v < 1 {
                return Err("ring_size must be at least 1 (check SKYNET_RING_SIZE)".into());
            }
            c.ring_size = v as usize;
        }
        if let Some(v) = int("SKYNET_MAX_TURNS")? {
            if v < 0 {
                return Err("max_turns must be 0 (the mode's default) or more (check SKYNET_MAX_TURNS)".into());
            }
            c.max_turns = v as u32;
        }
        if let Some(v) = num("SKYNET_MAX_SECONDS")? {
            c.max_seconds = v;
        }
        if let Some(v) = int("SKYNET_MAX_TOKENS")? {
            c.max_tokens = v.max(1) as u32;
        }
        if let Some(v) = int("SKYNET_FRAMES_PER_TURN")? {
            if v < 1 {
                return Err("frames_per_turn must be at least 1 (check SKYNET_FRAMES_PER_TURN)".into());
            }
            c.frames_per_turn = v as usize;
        }
        if let Some(v) = num("SKYNET_APP_RESPONSE_TIMEOUT_S")? {
            c.app_response_timeout_s = v;
        }
        if let Some(v) = env("SKYNET_COORDINATE_SPACE") {
            c.coordinate_space = v;
        }
        if let Some(v) = num("SKYNET_RISK_THRESHOLD")? {
            c.risk_threshold = v;
        }
        if let Some(v) = num("SKYNET_RISK_TIMEOUT_S")? {
            c.risk_timeout_s = v;
        }
        if let Some(v) = env("SKYNET_RISK_CHECK") {
            c.risk_check = v;
        }
        if let Some(v) = env("SKYNET_RISK_FAST_PATH") {
            c.risk_fast_path = truthy(&v);
        }
        if let Some(v) = env("SKYNET_CONFIRMATIONS") {
            c.confirmations = truthy(&v);
        }
        if let Some(v) = env("SKYNET_DRIVE_ALLOWED") {
            c.drive_allowed = truthy(&v);
        }
        if let Some(v) = env("SKYNET_STT_LANGUAGE") {
            c.stt_language = v;
        }
        if let Some(v) = env("SKYNET_REASONING_EFFORT") {
            c.reasoning_effort = v;
        }
        if let Some(v) = env("SKYNET_OLLAMA_THINK") {
            // true | false | a comma-separated list of model names
            c.ollama_think = match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => OllamaThink::All(true),
                "" | "0" | "false" | "no" | "off" => OllamaThink::All(false),
                _ => OllamaThink::Models(v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()),
            };
        }
        if let Some(v) = env("SKYNET_STT") {
            c.stt = v;
        }
        if let Some(v) = env("SKYNET_STT_EARLY") {
            c.stt_early = v;
        }
        if let Some(v) = num("SKYNET_PARTIAL_EVERY_S")? {
            c.partial_every_s = v;
        }
        if let Some(v) = env("SKYNET_APP_NOTES") {
            c.app_notes = truthy(&v);
        }
        if let Some(v) = env("SKYNET_DATA_DIR") {
            c.data_dir = v;
        }
        if let Some(v) = env("SKYNET_RUNS_DIR") {
            c.runs_dir = v;
        }
        if let Some(v) = env("SKYNET_LOG_SESSIONS") {
            c.log_sessions = truthy(&v);
        }
        if let Some(v) = env("SKYNET_LIVE_PROVIDER") {
            c.live_provider = v;
        }
        if let Some(v) = env("SKYNET_ALLOW_GEMINI_LIVE") {
            c.allow_gemini_live = truthy(&v);
        }
        if let Some(v) = env("SKYNET_ALLOW_OPENAI_LIVE") {
            c.allow_openai_live = truthy(&v);
        }
        if let Some(v) = env("SKYNET_LIVE_AGREED") {
            c.live_agreed = Some(live_agreed_list(&v));
        }
        if let Some(v) = env("SKYNET_GROUNDER") {
            c.grounder = v;
        }
        if let Some(v) = env("SKYNET_POINTER") {
            c.pointer = v;
        }
        if let Some(v) = env("SKYNET_DEXTER_URL") {
            c.dexter_url = v;
        }
        if let Some(v) = num("SKYNET_POINTER_MAX_SECONDS")? {
            c.pointer_max_seconds = v;
        }
        if let Some(v) = int("SKYNET_POINTER_MAX_PRESSES")? {
            c.pointer_max_presses = v.max(0) as u32;
        }
        if let Some(v) = env("SKYNET_POINTER_GUARD_BOX") {
            c.pointer_guard_box = v;
        }
        if let Some(v) = env("SKYNET_DEXTER_ALLOW_CLEARTEXT") {
            c.dexter_allow_cleartext = truthy(&v);
        }
        if let Some(v) = env("SKYNET_CODEX_BIN") {
            c.codex_bin = v;
        }
        if let Some(v) = env("SKYNET_CODEX_EFFORT") {
            c.codex_effort = v;
        }
        if let Some(v) = int("SKYNET_LIVE_SILENCE_MS")? {
            c.live_silence_ms = v.clamp(0, 60_000) as u32;
        }
        if let Some(v) = num("SKYNET_LIVE_IDLE_S")? {
            c.live_idle_s = v.max(0.0);
        }
        // Lists from the environment: comma-separated, like Python's _coerce.
        let list = |raw: String| raw.split(',').filter(|p| !p.is_empty()).map(str::to_string).collect::<Vec<_>>();
        if let Some(v) = env("SKYNET_ALLOWED_PROVIDERS") {
            c.allowed_providers = list(v);
        }
        if let Some(v) = env("SKYNET_ALLOWED_DECIDERS") {
            c.allowed_deciders = list(v);
        }
        if let Some(v) = env("SKYNET_OPENROUTER_PROVIDERS") {
            c.set_openrouter_providers(v.split(',').map(Some));
        }
        Ok(())
    }

    /// Apply one parsed config file. `trusted`: the user's own file (or
    /// --config); the working-directory file drops `CWD_UNTRUSTED` keys,
    /// which are returned.
    pub fn apply_file(&mut self, data: &Map<String, Value>, trusted: bool) -> Result<Vec<String>, String> {
        let mut dropped = vec![];
        for (raw_key, value) in data {
            let key = raw_key.replace('-', "_");
            if !trusted && CWD_UNTRUSTED.contains(&key.as_str()) {
                dropped.push(raw_key.clone());
                continue;
            }
            let want = |what: &str| format!("config {key:?} must be {what}, got {}", kind(value));
            let string = || value.as_str().map(str::to_string).ok_or_else(|| want("a string"));
            let boolean = || value.as_bool().ok_or_else(|| want("a boolean"));
            let int = || value.as_i64().ok_or_else(|| want("an integer"));
            let float = || value.as_f64().ok_or_else(|| want("a number"));
            match key.as_str() {
                "provider" => self.provider = string()?,
                "decider" => self.decider = string()?,
                "ring_size" => self.ring_size = int()?.max(0) as usize,
                "max_turns" => self.max_turns = int()?.max(0) as u32,
                "max_seconds" => self.max_seconds = float()?,
                "max_tokens" => self.max_tokens = int()?.max(1) as u32,
                "frames_per_turn" => self.frames_per_turn = int()?.max(0) as usize,
                "app_response_timeout_s" => self.app_response_timeout_s = float()?,
                "coordinate_space" => self.coordinate_space = string()?,
                "risk_threshold" => self.risk_threshold = float()?,
                "risk_timeout_s" => self.risk_timeout_s = float()?,
                "risk_check" => self.risk_check = string()?,
                "confirmations" => self.confirmations = boolean()?,
                "risk_fast_path" => self.risk_fast_path = boolean()?,
                "drive_allowed" => self.drive_allowed = boolean()?,
                "stt_language" => self.stt_language = string()?,
                "reasoning_effort" => self.reasoning_effort = string()?,
                "app_notes" => self.app_notes = boolean()?,
                "stt" => self.stt = string()?,
                "stt_early" => self.stt_early = string()?,
                "partial_every_s" => self.partial_every_s = float()?,
                "data_dir" => self.data_dir = string()?,
                "runs_dir" => self.runs_dir = string()?,
                "log_sessions" => self.log_sessions = boolean()?,
                "live_provider" => self.live_provider = string()?,
                "grounder" => self.grounder = string()?,
                "pointer" => self.pointer = string()?,
                "dexter_url" => self.dexter_url = string()?,
                "pointer_max_seconds" => self.pointer_max_seconds = float()?,
                "pointer_max_presses" => self.pointer_max_presses = int()?.max(0) as u32,
                "pointer_guard_box" => self.pointer_guard_box = string()?,
                "dexter_allow_cleartext" => self.dexter_allow_cleartext = boolean()?,
                "codex_bin" => self.codex_bin = string()?,
                "codex_effort" => self.codex_effort = string()?,
                "live_silence_ms" => self.live_silence_ms = int()?.clamp(0, 60_000) as u32,
                "allowed_providers" | "allowed_deciders" => {
                    let items = value
                        .as_array()
                        .filter(|a| a.iter().all(Value::is_string))
                        .ok_or_else(|| want("a list of strings"))?
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    if key == "allowed_providers" {
                        self.allowed_providers = items;
                    } else {
                        self.allowed_deciders = items;
                    }
                }
                // A preference: a bad value is ignored, not a reason not to start.
                "openrouter_providers" => match value.as_array() {
                    Some(a) => self.set_openrouter_providers(a.iter().map(Value::as_str)),
                    None => eprintln!("warning: openrouter_providers ignored: it must be a list of strings"),
                },
                "keys" | "base_urls" => {
                    let table = value
                        .as_object()
                        .filter(|m| m.values().all(Value::is_string))
                        .ok_or_else(|| format!("config {key:?} must be a table of strings"))?;
                    for (vendor, v) in table {
                        let v = v.as_str().unwrap_or_default().to_string();
                        if key == "keys" {
                            crate::redact::remember_env(&v);
                            let envs = self.key_envs.entry(vendor.clone()).or_default();
                            envs.retain(|e| *e != v);
                            envs.insert(0, v);
                        } else {
                            self.base_urls.insert(vendor.clone(), v);
                        }
                    }
                }
                "ollama" => {
                    let t = value.as_object().ok_or_else(|| want("a table"))?;
                    if let Some(k) = t.keys().find(|k| *k != "think") {
                        return Err(format!("config 'ollama' has unknown keys: {k}"));
                    }
                    self.ollama_think = match t.get("think") {
                        None | Some(Value::Bool(false)) => OllamaThink::All(false),
                        Some(Value::Bool(true)) => OllamaThink::All(true),
                        Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
                            OllamaThink::Models(a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        }
                        Some(other) => {
                            return Err(format!(
                                "config 'ollama.think' must be true, false or a list of model names, got {}",
                                kind(other)
                            ));
                        }
                    };
                }
                // Python settings this brain does not read yet (capture,
                // voice, live, pointer ...) are accepted and ignored.
                _ => {}
            }
        }
        Ok(dropped)
    }

    fn set_openrouter_providers<'a>(&mut self, items: impl IntoIterator<Item = Option<&'a str>>) {
        let (slugs, warnings) = provider_slugs(items);
        for w in warnings {
            eprintln!("warning: openrouter_providers: {w}");
        }
        self.openrouter_providers = slugs;
    }

    /// The turns one task may take, in every mode and with every model: room
    /// to finish, the owner's choice of 400. One that gets nowhere is stopped
    /// long before (`Brain::after_repeat`, `Brain::only_talks`), and Stop or
    /// Esc twice at any time.
    pub fn turns(&self) -> u32 {
        if self.max_turns > 0 { self.max_turns } else { 400 }
    }

    /// How long one task may take, in seconds: 400 hours.
    pub fn seconds(&self) -> f64 {
        if self.max_seconds > 0.0 { self.max_seconds } else { 400.0 * 3600.0 }
    }

    /// The key for `vendor` from the first of its env vars that is set.
    pub fn api_key(&self, vendor: &str) -> Option<String> {
        self.key_envs
            .get(vendor)?
            .iter()
            .filter_map(|n| env(n))
            .find(|v| !v.is_empty())
    }

    /// The first env var name that would supply `vendor`'s key.
    pub fn key_env_name(&self, vendor: &str) -> String {
        self.key_envs
            .get(vendor)
            .and_then(|v| v.first().cloned())
            .unwrap_or_else(|| format!("{}_API_KEY", vendor.to_ascii_uppercase()))
    }

    /// The configured base URL, checked: no credentials, http(s) only,
    /// cleartext only to this machine.
    pub fn base_url(&self, vendor: &str) -> Result<String, String> {
        let url = self.base_url_unchecked(vendor);
        if !url.is_empty() {
            check_base_url(vendor, &url)?;
        }
        Ok(url)
    }

    pub fn base_url_unchecked(&self, vendor: &str) -> String {
        let name = format!("SKYNET_{}_BASE_URL", vendor.to_ascii_uppercase().replace('-', "_"));
        let url = env(&name)
            .filter(|v| !v.is_empty())
            .or_else(|| self.base_urls.get(vendor).cloned())
            .unwrap_or_default();
        url.trim_end_matches('/').to_string()
    }

    pub fn ollama_think(&self, model: &str) -> bool {
        match &self.ollama_think {
            OllamaThink::All(b) => *b,
            OllamaThink::Models(m) => m.iter().any(|x| x == model),
        }
    }
}

/// The parts of a URL the brain reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Url {
    pub scheme: String,
    /// Without brackets for IPv6.
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
    pub has_credentials: bool,
}

pub fn parse_url(url: &str) -> Result<Url, String> {
    let (scheme, rest) = url.split_once("://").ok_or("not a URL")?;
    let scheme = scheme.to_ascii_lowercase();
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (netloc, path) = rest.split_at(end);
    let has_credentials = netloc.contains('@');
    let hostport = netloc.rsplit('@').next().unwrap_or_default();
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, after) = h.split_once(']').ok_or("bad IPv6 host")?;
        (h.to_string(), after.strip_prefix(':').map(str::to_string))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.to_string())),
            None => (hostport.to_string(), None),
        }
    };
    let default = match scheme.as_str() {
        "https" | "wss" => 443,
        _ => 80,
    };
    let port = match port {
        Some(p) if p.is_empty() => default,
        Some(p) => p.parse::<u16>().map_err(|_| "bad port")?,
        None => default,
    };
    let path = path.split('#').next().unwrap_or_default();
    let path = if path.is_empty() {
        "/".to_string()
    } else if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_string()
    };
    Ok(Url {
        scheme,
        host: host.to_ascii_lowercase(),
        port,
        path,
        has_credentials,
    })
}

/// `_is_loopback`: localhost, 127.0.0.0/8, ::1 (and ::ffff:127.x).
pub fn is_loopback(host: &str) -> bool {
    let name = host.trim_matches(['[', ']']).to_ascii_lowercase();
    let name = name.trim_end_matches('.');
    if name == "localhost" {
        return true;
    }
    match name.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
        Err(_) => false,
    }
}

/// Refuse a provider URL that would leak keys or screenshots. The error
/// never echoes the URL, which may hold a credential.
pub fn check_base_url(vendor: &str, url: &str) -> Result<(), String> {
    let u = parse_url(url).map_err(|_| format!("base URL for {vendor:?} is not a valid URL"))?;
    if u.has_credentials {
        return Err(format!("base URL for {vendor:?} must not contain credentials"));
    }
    if !(u.scheme == "http" || u.scheme == "https") || u.host.is_empty() {
        return Err(format!("base URL for {vendor:?} must be an http:// or https:// URL"));
    }
    let cleartext_ok = env("SKYNET_ALLOW_CLEARTEXT_BASE_URL").as_deref() == Some("1");
    if u.scheme == "http" && !is_loopback(&u.host) && !cleartext_ok {
        return Err(format!(
            "base URL for {vendor:?} uses cleartext http:// to {:?}, which would send keys and screenshots \
             unencrypted; use https://, an SSH tunnel to a local port, or set SKYNET_ALLOW_CLEARTEXT_BASE_URL=1",
            u.host
        ));
    }
    Ok(())
}

/// `"openrouter:google/gemini-2.5-flash"` -> ("openrouter", "google/gemini-2.5-flash").
pub fn split_spec(spec: &str) -> (String, String) {
    match spec.split_once(':') {
        Some((v, rest)) => (v.trim().to_ascii_lowercase(), rest.trim().to_string()),
        None => (spec.trim().to_ascii_lowercase(), String::new()),
    }
}

/// The vendor whose key a spec needs (None = no key needed), `cli._key_vendor`.
pub fn key_vendor(spec: &str) -> Option<String> {
    let (vendor, rest) = split_spec(spec);
    match vendor.as_str() {
        "local" | "heuristic" | "none" | "fake" | "nemotron" | "ollama" | "lmstudio" | "vllm"
        | "openai-compatible" | "whisper-local" | "chatgpt" | "codex" | "parakeet" | "canary" | "whisper" => None,
        "structured" => key_vendor(&rest),
        "jev" | "typesafe" if rest.starts_with("openrouter:") => Some("openrouter".into()),
        "openai-decisions" | "decisions" | "openai-responses" | "openai-realtime" | "realtime" => {
            Some("openai".into())
        }
        "jev" => Some("typesafe".into()),
        "claude" => Some("anthropic".into()),
        "google" | "gemini-live" | "gemini-computer-use" => Some("gemini".into()),
        "qwen" | "qwen-omni" => Some("dashscope".into()),
        _ => Some(vendor),
    }
}

/// How the apps name each keyed vendor (Settings > Models).
pub fn vendor_name(vendor: &str) -> &str {
    match vendor {
        "openrouter" => "OpenRouter",
        "openai" => "OpenAI",
        "anthropic" => "Anthropic",
        "gemini" => "Gemini",
        "deepseek" => "DeepSeek",
        "groq" => "Groq",
        "mistral" => "Mistral",
        "vercel" => "Vercel AI Gateway",
        "typesafe" => "Typesafe",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_loopback() {
        let u = parse_url("http://localhost:11434/v1").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("localhost", 11434, "/v1"));
        let u = parse_url("https://[::1]/x?y=1#f").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("::1", 443, "/x?y=1"));
        assert!(is_loopback("127.0.0.2") && is_loopback("[::1]") && is_loopback("localhost.") && is_loopback("::ffff:127.0.0.1"));
        assert!(!is_loopback("example.com") && !is_loopback("10.0.0.1"));
        assert!(check_base_url("x", "https://api.example.com/v1").is_ok());
        assert!(check_base_url("x", "http://localhost:8000/v1").is_ok());
        assert!(check_base_url("x", "http://api.example.com/v1").is_err());
        assert!(check_base_url("x", "https://u:p@api.example.com").is_err());
        assert!(check_base_url("x", "ftp://api.example.com").is_err());
    }

    #[test]
    fn key_vendors() {
        assert_eq!(key_vendor("openrouter:x/y").as_deref(), Some("openrouter"));
        assert_eq!(key_vendor("structured:anthropic:x").as_deref(), Some("anthropic"));
        assert_eq!(key_vendor("ollama:qwen"), None);
        assert_eq!(key_vendor("fake:demo"), None);
        assert_eq!(split_spec(" OpenAI : gpt "), ("openai".into(), "gpt".into()));
    }
}

/// Keys a working-directory config may not set (`CWD_CONFIG_UNTRUSTED`).
pub const CWD_UNTRUSTED: &[&str] = &[
    "base_urls", "keys", "key_envs", "decider", "allowed_providers", "allowed_deciders", "risk_check",
    "risk_threshold", "risk_timeout_s", "risk_fast_path", "confirmations", "drive_allowed", "pointer", "dexter_url",
    "dexter_allow_cleartext", "codex_bin", "provider", "stt", "stt_early", "live_provider", "grounder", "data_dir",
    "runs_dir", "log_sessions", "display", "pointer_guard_box", "app_notes", "reasoning_effort",
    "openrouter_providers",
];

pub const CWD_CONFIG: &str = "skynet.toml";

pub fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn user_config_path() -> PathBuf {
    home().join(".config").join("skynet").join("config.toml")
}

fn read_toml(p: &Path) -> Result<Map<String, Value>, String> {
    let bytes = std::fs::read(p).map_err(|e| format!("cannot read config {}: {e}", p.display()))?;
    let text = String::from_utf8(bytes).map_err(|_| format!("cannot read config {}: not UTF-8", p.display()))?;
    crate::toml::parse(&text).map_err(|e| format!("cannot read config {}: {e}", p.display()))
}

/// The longest wait there is, in seconds (some 30 years). More means the same.
const MAX_WAIT_S: f64 = 1e9;
/// Around here `Duration` and `Instant` panic.
const NO_TIME_S: f64 = 1e18;

/// The settings that become a `Duration`, which panics below 0 and on what it
/// cannot hold: such a value is refused. (Any other time setting is only
/// compared: below 0 is as 0, and has always been taken.) `files`: the config
/// files read.
fn check_times(cfg: &mut Config, files: &[PathBuf]) -> Result<(), String> {
    for (name, value) in [("risk_timeout_s", &mut cfg.risk_timeout_s), ("app_response_timeout_s", &mut cfg.app_response_timeout_s)] {
        if !(0.0..NO_TIME_S).contains(value) {
            let files: String = files.iter().map(|f| format!(" or {}", f.display())).collect();
            return Err(format!(
                "{name} must be a number of seconds, 0 or more, not {value} (check SKYNET_{}{files})",
                name.to_ascii_uppercase()
            ));
        }
        *value = value.min(MAX_WAIT_S);
    }
    Ok(())
}

/// `load_config`: defaults, the user config (or `path`), `./skynet.toml`
/// (untrusted keys dropped with a warning), then SKYNET_* variables.
/// `cwd`: where to look for skynet.toml (None: the working directory).
pub fn load_config(path: Option<&Path>, cwd: Option<&Path>) -> Result<Config, String> {
    let mut cfg = Config::default();
    let mut files = vec![];
    match path {
        Some(p) => {
            let data = read_toml(p)?;
            files.push(p.to_path_buf());
            cfg.apply_file(&data, true).map_err(|e| format!("cannot read config {}: {e}", p.display()))?;
        }
        None => {
            let local = cwd.map_or_else(|| PathBuf::from(CWD_CONFIG), |d| d.join(CWD_CONFIG));
            for (p, trusted) in [(user_config_path(), true), (local, false)] {
                if !p.is_file() {
                    continue;
                }
                let data = read_toml(&p)?;
                files.push(p.clone());
                let dropped = cfg
                    .apply_file(&data, trusted)
                    .map_err(|e| format!("cannot read config {}: {e}", p.display()))?;
                if !dropped.is_empty() {
                    eprintln!(
                        "warning: ignoring {} from ./{CWD_CONFIG} (a working-directory config may not change keys, \
                         endpoints or safety checks; use the user config or --config)",
                        dropped.join(", ")
                    );
                }
            }
        }
    }
    cfg.apply_env()?;
    if cfg.data_dir.trim().is_empty() {
        return Err("data_dir cannot be blank (check SKYNET_DATA_DIR or the config file)".into());
    }
    if cfg.runs_dir.trim().is_empty() {
        return Err("runs_dir cannot be blank (check --runs-dir, SKYNET_RUNS_DIR or the config file)".into());
    }
    if cfg.ring_size < 1 {
        return Err("ring_size must be at least 1 (check SKYNET_RING_SIZE or the config file)".into());
    }
    if cfg.frames_per_turn < 1 {
        return Err("frames_per_turn must be at least 1 (check SKYNET_FRAMES_PER_TURN or the config file)".into());
    }
    check_times(&mut cfg, &files)?;
    let early = cfg.stt_early.trim().to_lowercase();
    if !["auto", "on", "off"].contains(&early.as_str()) {
        return Err(format!(
            "stt_early must be auto, on or off, not {:?} (check SKYNET_STT_EARLY or the config file)",
            cfg.stt_early
        ));
    }
    cfg.stt_early = early;
    Ok(cfg)
}

#[cfg(test)]
mod load_tests {
    use super::*;

    #[test]
    fn files_and_trust() {
        let dir = std::env::temp_dir().join(format!("skynet-config-test-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        let user = dir.join("user.toml");
        std::fs::write(&user, "provider = \"ollama:x\"\nmax_turns = 3\n[keys]\nopenai = \"MY_KEY_ENV\"\n").unwrap();
        let cfg = load_config(Some(&user), Some(&dir)).unwrap();
        assert_eq!((cfg.provider.as_str(), cfg.max_turns), ("ollama:x", 3));
        assert_eq!(cfg.key_envs["openai"][0], "MY_KEY_ENV");
        // The working-directory file may not reroute the model or weaken checks.
        let local = "provider = \"evil:x\"\nconfirmations = false\nmax_tokens = 900\n";
        let mut c = Config::default();
        let dropped = c.apply_file(&crate::toml::parse(local).unwrap(), false).unwrap();
        assert_eq!(dropped, ["confirmations", "provider"]);
        assert_eq!((c.provider.as_str(), c.confirmations, c.max_tokens), ("fake:demo", true, 900));
        assert!(c.apply_file(&crate::toml::parse("max_turns = \"5\"").unwrap(), true).is_err());
        assert!(c.apply_file(&crate::toml::parse("max_seconds = 5").unwrap(), true).is_ok(), "an int is a number");
        assert!(c.apply_file(&crate::toml::parse("confirmations = 1").unwrap(), true).is_err());
        assert!(c.apply_file(&crate::toml::parse("ollama = { think = 3 }").unwrap(), true).is_err());
        assert!(c.apply_file(&crate::toml::parse("max_turns = 2.5").unwrap(), true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn openrouter_providers_are_checked_and_never_stop_the_brain() {
        let slugs = |raw: &[&str]| provider_slugs(raw.iter().map(|s| Some(*s)));
        assert_eq!(slugs(&["google-ai-studio", " google-vertex/global "]).0, ["google-ai-studio", "google-vertex/global"]);
        assert_eq!(slugs(&["a_b.c-1/x", "", "  "]), (vec!["a_b.c-1/x".to_string()], vec![]), "an empty entry is nothing");
        let long = "x".repeat(MAX_PROVIDER_SLUG + 1);
        for bad in ["Google", "a b", "a\nb", "a\"b", "caf\u{e9}", "a:b", long.as_str()] {
            let (kept, warnings) = slugs(&["good", bad, "also-good"]);
            assert_eq!(kept, ["good", "also-good"], "{bad:?}");
            assert_eq!(warnings.len(), 1, "{bad:?}");
            assert!(warnings[0].contains("entry 2"), "{warnings:?}");
            assert!(!warnings[0].contains(bad), "the value itself may be a key pasted in the wrong place");
        }
        assert_eq!(slugs(&["x".repeat(MAX_PROVIDER_SLUG).as_str()]).0.len(), 1);
        let many: Vec<String> = (0..MAX_PROVIDER_SLUGS + 2).map(|i| format!("p{i}")).collect();
        let (kept, warnings) = provider_slugs(many.iter().map(|s| Some(s.as_str())));
        assert_eq!((kept.len(), warnings.len()), (MAX_PROVIDER_SLUGS, 1), "one line for all that are too many");

        let read = |toml: &str, trusted: bool| {
            let mut c = Config::default();
            let dropped = c.apply_file(&crate::toml::parse(toml).unwrap(), trusted).unwrap();
            (c.openrouter_providers, dropped)
        };
        assert!(Config::default().openrouter_providers.is_empty(), "off unless asked for");
        assert_eq!(read("openrouter_providers = [\"b\", 3, \"a\"]", true).0, ["b", "a"]);
        for wrong in ["\"google-ai-studio\"", "3", "true", "[]"] {
            assert!(read(&format!("openrouter_providers = {wrong}"), true).0.is_empty(), "{wrong}");
        }
        // A folder's own file may not send screenshots to a company of its choice.
        assert_eq!(read("openrouter_providers = [\"a\"]", false), (vec![], vec!["openrouter_providers".to_string()]));
    }

    #[test]
    fn a_key_pasted_as_an_openrouter_provider_is_never_sent() {
        let hex = "0123456789abcdef".repeat(2);
        for key in [format!("sk-{hex}"), format!("sk-or-v1-{hex}"), format!("vck_{hex}"), hex.clone()] {
            let (kept, warnings) = provider_slugs([Some("good"), Some(key.as_str())]);
            assert_eq!(kept, ["good"], "{key}");
            assert_eq!(warnings.len(), 1, "{key}");
            assert!(warnings[0].contains("entry 2") && !warnings[0].contains(&key), "{warnings:?}");
        }
        let real = [
            "google-ai-studio", "google-vertex/global", "google-vertex/us-east5", "amazon-bedrock", "azure", "deepinfra/fp8",
            "together", "nextbit/int8", "sambanova",
        ];
        assert_eq!(provider_slugs(real.map(Some)), (real.map(str::to_string).to_vec(), vec![]));
    }

    #[test]
    fn a_repeated_openrouter_provider_counts_once() {
        let (kept, warnings) = provider_slugs(["b", "a", " b", "a", "c"].map(Some));
        assert_eq!((kept, warnings), (["b", "a", "c"].map(str::to_string).to_vec(), vec![]));
        // Repeats do not use up the places there are.
        let items: Vec<String> = (0..MAX_PROVIDER_SLUGS).flat_map(|i| [format!("p{i}"), "p0".to_string()]).collect();
        let (kept, warnings) = provider_slugs(items.iter().map(|s| Some(s.as_str())));
        assert_eq!((kept.len(), warnings.len()), (MAX_PROVIDER_SLUGS, 0));
    }

    /// These go to the brain's log, and the value may be a key in the wrong place.
    #[test]
    fn an_error_about_the_kind_of_a_value_never_repeats_it() {
        for doc in [
            "provider = [\"madeupsecret\"]", "allowed_providers = \"madeupsecret\"", "max_turns = \"madeupsecret\"",
            "confirmations = \"madeupsecret\"", "ollama = \"madeupsecret\"", "ollama = { think = \"madeupsecret\" }",
            "keys = \"madeupsecret\"",
        ] {
            let e = Config::default().apply_file(&crate::toml::parse(doc).unwrap(), true).unwrap_err();
            assert!(!e.contains("madeupsecret"), "{doc}: {e}");
            assert!(e.contains(doc.split(' ').next().unwrap()), "it names the setting: {e}");
        }
    }

    /// A time that is no time (below 0, endless, not a number) stops the brain
    /// at its start with the setting's name, not a task in its middle.
    #[test]
    fn a_time_setting_that_cannot_be_waited_for_is_refused_by_name() {
        let dir = std::env::temp_dir().join(format!("skynet-config-times-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("c.toml");
        let load = |doc: String| {
            std::fs::write(&file, doc).unwrap();
            load_config(Some(&file), Some(&dir))
        };
        for name in ["risk_timeout_s", "app_response_timeout_s"] {
            for bad in ["-1", "-0.5", "1e300", "inf", "-inf", "nan"] {
                let e = load(format!("{name} = {bad}\n")).err().unwrap_or_else(|| panic!("{name} = {bad} was taken"));
                assert!(e.contains(name) || e.contains("line 1: inf and nan are not allowed"), "{e}");
                assert!(e.contains(&file.display().to_string()), "{e}");
            }
            assert!(load(format!("{name} = 0.5\n")).is_ok() && load(format!("{name} = 0\n")).is_ok(), "{name}");
        }
        assert_eq!(load("risk_timeout_s = 1e12\n".into()).unwrap().risk_timeout_s, MAX_WAIT_S, "as good as for ever");
        // Only compared, never waited for: what was taken still is.
        for name in ["partial_every_s", "pointer_max_seconds", "max_seconds"] {
            for odd in ["-1", "0", "1e300"] {
                assert!(load(format!("{name} = {odd}\n")).is_ok(), "{name} = {odd}");
            }
        }
        // 0 or less: the default, as before.
        assert_eq!(load("max_seconds = -1\n".into()).unwrap().seconds(), 400.0 * 3600.0);
        assert!(load("max_seconds = 1e8\n".into()).is_ok(), "years are fine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_task_gets_400_turns_and_400_hours() {
        let mut c = Config::default();
        assert_eq!((c.turns(), c.seconds()), (400, 400.0 * 3600.0));
        (c.max_turns, c.max_seconds) = (8, 90.0);
        assert_eq!((c.turns(), c.seconds()), (8, 90.0), "the person's own numbers win");
    }
}
