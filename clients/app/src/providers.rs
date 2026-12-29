//! Every provider SkyNet's pickers offer, and the key each one needs: the
//! one table the key rows, Credential Manager (`secrets.rs`) and the brain's
//! environment are driven by. A key's `env` is the variable the brain reads
//! (`brain/server/src/config.rs` DEFAULT_KEY_ENVS, the same names as
//! `src/skynet/config.py` and the Mac's Keychain accounts); a brain test
//! (`tests/app_keys.rs`) checks they agree.
//!
//! Also here: the pickers' choices (Settings > Models and Voice, setup's
//! model and voice steps), the masked preview of a saved key, and Test key
//! (one GET of the provider's models list; nothing is billed). A key is never
//! logged, shown or kept beyond the call that needs it.

use crate::secrets::KeyStore;

/// How a provider's API takes its key on the Test key request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    /// `Authorization: Bearer <key>`.
    Bearer,
    /// Anthropic: `x-api-key` and `anthropic-version`.
    Anthropic,
    /// Gemini: `x-goog-api-key`.
    Google,
    /// Deepgram: `Authorization: Token <key>`.
    Token,
}

/// One key SkyNet can keep.
#[derive(Debug, PartialEq, Eq)]
pub struct KeyKind {
    /// How the app names it: "Groq".
    pub label: &'static str,
    /// The brain's vendor whose key it is (`config.rs` key_vendor).
    pub vendor: &'static str,
    /// The environment variable the brain reads, and the Credential Manager
    /// name (`SkyNet/<env>`).
    pub env: &'static str,
    /// Other names the brain also reads for it (never written by the app).
    pub also: &'static [&'static str],
    /// How its keys start, longest first ("" none known): the format check
    /// and the masked preview.
    pub prefixes: &'static [&'static str],
    /// Test key: a GET that lists models (or describes the key), and how
    /// the key goes with it. None: no such request; the key is checked on
    /// first use.
    pub check: Option<(&'static str, Auth)>,
    /// Where to get one, plain words.
    pub hint: &'static str,
}

/// Every key the app can keep, in Settings' order.
pub const KEYS: &[KeyKind] = &[
    KeyKind {
        label: "OpenRouter",
        vendor: "openrouter",
        env: "OPENROUTER_API_KEY",
        also: &[],
        prefixes: &["sk-or-v1-", "sk-or-"],
        check: Some(("https://openrouter.ai/api/v1/key", Auth::Bearer)),
        hint: "One key for many models: openrouter.ai/keys",
    },
    KeyKind {
        label: "OpenAI",
        vendor: "openai",
        env: "OPENAI_API_KEY",
        also: &[],
        prefixes: &["sk-proj-", "sk-"],
        check: Some(("https://api.openai.com/v1/models", Auth::Bearer)),
        hint: "Get one at platform.openai.com/api-keys",
    },
    KeyKind {
        label: "Anthropic",
        vendor: "anthropic",
        env: "ANTHROPIC_API_KEY",
        also: &["CLAUDE_API_KEY"],
        prefixes: &["sk-ant-"],
        check: Some(("https://api.anthropic.com/v1/models", Auth::Anthropic)),
        hint: "Get one at console.anthropic.com/settings/keys",
    },
    KeyKind {
        label: "Gemini",
        vendor: "gemini",
        env: "GEMINI_API_KEY",
        also: &["GOOGLE_API_KEY"],
        // Google AI Studio's keys: "AIza...", and the newer "AQ.Ab8R...".
        prefixes: &["AIza", "AQ."],
        check: Some(("https://generativelanguage.googleapis.com/v1beta/models", Auth::Google)),
        hint: "Get one at aistudio.google.com/apikey",
    },
    KeyKind {
        label: "DeepSeek",
        vendor: "deepseek",
        env: "DEEPSEEK_API_KEY",
        also: &[],
        prefixes: &["sk-"],
        check: Some(("https://api.deepseek.com/models", Auth::Bearer)),
        hint: "Get one at platform.deepseek.com/api_keys",
    },
    KeyKind {
        label: "Groq",
        vendor: "groq",
        env: "GROQ_API_KEY",
        also: &[],
        prefixes: &["gsk_"],
        check: Some(("https://api.groq.com/openai/v1/models", Auth::Bearer)),
        hint: "Get one at console.groq.com/keys",
    },
    KeyKind {
        label: "Mistral",
        vendor: "mistral",
        env: "MISTRAL_API_KEY",
        also: &[],
        prefixes: &[],
        check: Some(("https://api.mistral.ai/v1/models", Auth::Bearer)),
        hint: "Get one at console.mistral.ai/api-keys",
    },
    KeyKind {
        label: "Vercel AI Gateway",
        vendor: "vercel",
        env: "AI_GATEWAY_API_KEY",
        also: &[],
        prefixes: &[],
        check: None,
        hint: "One key for many labs' models: vercel.com/ai-gateway",
    },
    KeyKind {
        label: "TypeSafe",
        vendor: "typesafe",
        env: "TYPESAFE_API_KEY",
        also: &[],
        prefixes: &[],
        check: None,
        hint: "For the Jev safety checker: typesafe.ai",
    },
    KeyKind {
        label: "Deepgram",
        vendor: "deepgram",
        env: "DEEPGRAM_API_KEY",
        also: &[],
        prefixes: &[],
        check: Some(("https://api.deepgram.com/v1/projects", Auth::Token)),
        hint: "Get one at console.deepgram.com",
    },
    KeyKind {
        label: "DashScope (Qwen)",
        vendor: "dashscope",
        env: "DASHSCOPE_API_KEY",
        also: &[],
        prefixes: &["sk-"],
        check: None,
        hint: "Alibaba Cloud Model Studio: dashscope.console.aliyun.com",
    },
    KeyKind {
        label: "OpenAI-compatible server",
        vendor: "openai-compatible",
        env: "OPENAI_COMPATIBLE_API_KEY",
        also: &[],
        prefixes: &[],
        check: None,
        hint: "Only if your own server asks for one (SKYNET_OPENAI_COMPATIBLE_BASE_URL)",
    },
];

pub fn by_env(env: &str) -> Option<&'static KeyKind> {
    KEYS.iter().find(|k| k.env == env)
}

/// The vendor whose key a spec reads (`config.rs` key_vendor): None when it
/// needs no key (on this computer, a local server, the ChatGPT plan, the Demo).
pub fn key_vendor(spec: &str) -> Option<String> {
    let (vendor, rest) = spec.trim().split_once(':').unwrap_or((spec.trim(), ""));
    let vendor = vendor.trim().to_ascii_lowercase();
    let rest = rest.trim();
    Some(
        match vendor.as_str() {
            "" | "local" | "heuristic" | "none" | "fake" | "nemotron" | "ollama" | "lmstudio" | "vllm"
            | "openai-compatible" | "whisper-local" | "chatgpt" | "codex" | "parakeet" | "canary" | "whisper" => {
                return None;
            }
            "structured" => return key_vendor(rest),
            "jev" | "typesafe" if rest.starts_with("openrouter:") => "openrouter",
            "openai-decisions" | "decisions" | "openai-responses" | "openai-realtime" | "realtime" => "openai",
            "jev" => "typesafe",
            "claude" => "anthropic",
            "google" | "gemini-live" | "gemini-computer-use" => "gemini",
            "qwen" | "qwen-omni" => "dashscope",
            other => other,
        }
        .to_string(),
    )
}

/// The key a spec needs, if it needs one SkyNet can keep.
pub fn key_for(spec: &str) -> Option<&'static KeyKind> {
    let v = key_vendor(spec)?;
    KEYS.iter().find(|k| k.vendor == v)
}

// ------------------------------------------------------------------ pickers

/// One row of a picker: what it says, and the spec it stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    pub label: &'static str,
    pub spec: &'static str,
}

const fn c(label: &'static str, spec: &'static str) -> Choice {
    Choice { label, spec }
}

/// The Groq planner the app offers (`provider.rs` GROQ_DEFAULT_MODEL in the
/// brain): Groq's vision model, from console.groq.com/docs/vision.
pub const GROQ_PLANNER: &str = "groq:qwen/qwen3.8-27b";

/// Settings > Models > Planner. `mistral:<model>` is typed under Custom: no
/// real Mistral account has tried it yet.
pub const PLANNERS: &[Choice] = &[
    c("OpenRouter", "openrouter:google/gemini-3.1-flash-lite"),
    c("OpenAI", "openai:gpt-6-luna"),
    c("Anthropic", "anthropic:claude-haiku-5-5"),
    c("Gemini", "gemini:gemini-3.1-flash-lite"),
    c("DeepSeek", "deepseek:deepseek-flash"),
    c("Groq", GROQ_PLANNER),
    c("Ollama on this PC (no key)", "ollama:qwen3-vl:8b"),
    c("ChatGPT plan (Codex CLI, no key)", "chatgpt:default"),
    c("Demo (no key, never acts)", "fake:demo"),
];

/// Settings > Models > Safety checker.
pub const DECIDERS: &[Choice] = &[
    c("On this PC (no key)", "local"),
    c("OpenAI Decisions", "openai"),
    c("Jev through OpenRouter", "jev:openrouter:typesafe/jev-1.14"),
    c("Jev (TypeSafe)", "jev"),
];

/// Settings > Voice > Live model. Live runs only on these realtime models.
pub const LIVE: &[Choice] = &[
    c("Gemini Live", "gemini-live:gemini-4-live"),
    c("OpenAI Realtime", "openai-realtime:gpt-realtime-2.1"),
    c("Offline try-out (no key)", "fake:fixture"),
];

/// What the Live key row says, whatever the model: Live needs a realtime
/// voice model, which Anthropic does not offer in SkyNet.
pub const LIVE_NOTE: &str = "Live needs a Gemini or OpenAI key. Anthropic keys can't run Live.";

/// The planner Settings offers for a key (`PLANNERS`): None for a key that
/// plans nothing (speech, the safety checker, Live only).
pub fn planner_for_key(env: &str) -> Option<&'static str> {
    PLANNERS.iter().find(|c| key_for(c.spec).is_some_and(|k| k.env == env)).map(|c| c.spec)
}

/// Where `spec` sits in `choices`: the same spec, else the first of its
/// vendor; `choices.len()` (the "Custom" row) when none matches.
pub fn index_of(choices: &[Choice], spec: &str) -> usize {
    let spec = spec.trim();
    let vendor = |s: &str| s.split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
    choices
        .iter()
        .position(|c| c.spec == spec)
        .or_else(|| (!spec.is_empty()).then(|| choices.iter().position(|c| vendor(c.spec) == vendor(spec))).flatten())
        .unwrap_or(choices.len())
}

/// The picker's rows: the choices, then "Custom" for any other spec.
pub fn rows(choices: &[Choice]) -> Vec<String> {
    choices.iter().map(|c| c.label.to_string()).chain(["Custom (type it below)".to_string()]).collect()
}

/// The spec after picking row `i` with `current` in the field: the
/// current one when it is already that vendor (a bigger model stays).
pub fn picked(choices: &[Choice], i: usize, current: &str) -> String {
    match choices.get(i) {
        Some(c) if index_of(choices, current) == i => {
            if current.trim().is_empty() { c.spec.to_string() } else { current.trim().to_string() }
        }
        Some(c) => c.spec.to_string(),
        None => current.trim().to_string(),
    }
}

// ------------------------------------------------------------------ the key row

/// A saved key as the row shows it: the known prefix, dots, the last four.
/// A key under 12 characters is only dots; an unknown prefix shows none;
/// the prefix shows only when at least 12 characters follow it.
pub fn mask(kind: Option<&KeyKind>, key: &str) -> String {
    const DOTS: &str = "••••••••";
    let key = key.trim();
    let n = key.chars().count();
    if n < 12 {
        return DOTS.into();
    }
    let prefix = kind
        .and_then(|k| k.prefixes.iter().find(|p| !p.is_empty() && key.starts_with(*p)))
        .filter(|p| n >= p.chars().count() + 12)
        .copied()
        .unwrap_or("");
    let last: String = key.chars().skip(n - 4).collect();
    format!("{prefix}{DOTS}{last}")
}

/// What a key row shows, as `ui.rs` draws it (`KeyRowData`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    /// The provider needs a key: draw the row.
    pub shown: bool,
    pub label: String,
    pub env: String,
    pub saved: bool,
    /// The masked preview of the saved key ("" when none).
    pub preview: String,
    /// The last Test key worked.
    pub tested: bool,
    pub status: String,
    pub can_test: bool,
    pub hint: String,
}

/// The last Test key or save per key name, for the row's status line.
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub text: String,
    /// The saved key itself was tested and works (never a pasted one).
    pub tested: bool,
    /// The Test key still on its way (0: none), see [`test_ended`].
    pub run: u64,
}

pub type Statuses = std::collections::BTreeMap<String, Status>;

/// A Test key starts: the row says so. The number goes to [`test_ended`].
pub fn test_started(env: &str, statuses: &mut Statuses) -> u64 {
    static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    statuses.insert(env.into(), Status { text: "Testing…".into(), tested: false, run });
    run
}

/// The answer to Test key `run`. Dropped when the row moved on meanwhile
/// (Replace, Cancel, a save, a removal, another test): it is about a key
/// that is no longer the one shown. `value`: what was tested, "" for the saved
/// key; only that one is ever marked Tested.
pub fn test_ended(env: &str, run: u64, value: &str, v: &Verdict, statuses: &mut Statuses) {
    if statuses.get(env).is_some_and(|s| s.run == run) {
        let tested = v.ok && value.trim().is_empty();
        statuses.insert(env.into(), Status { text: v.text.clone(), tested, run: 0 });
    }
}

/// Replace or Cancel on a key row: what was said about the other key goes.
pub fn forget_status(env: &str, statuses: &mut Statuses) {
    statuses.remove(env);
}

/// The row for a key (None: the provider needs none, so no row).
pub fn row(kind: Option<&'static KeyKind>, keys: &dyn KeyStore, statuses: &Statuses) -> Row {
    let Some(k) = kind else { return Row::default() };
    let saved = keys.get(k.env).ok().flatten().filter(|v| !v.trim().is_empty());
    let st = statuses.get(k.env).cloned().unwrap_or_default();
    Row {
        shown: true,
        label: k.label.into(),
        env: k.env.into(),
        preview: saved.as_deref().map(|v| mask(Some(k), v)).unwrap_or_default(),
        saved: saved.is_some(),
        tested: st.tested && saved.is_some(),
        status: st.text,
        can_test: k.check.is_some(),
        hint: format!("{}. Kept as SkyNet/{} in Windows Credential Manager.", k.hint, k.env),
    }
}

/// The row for whatever key `spec` needs.
pub fn row_for(spec: &str, keys: &dyn KeyStore, statuses: &Statuses) -> Row {
    row(key_for(spec), keys, statuses)
}

/// The prefixes that mark one provider's keys and no other's: a key that
/// starts with one is refused on a row that does not list it.
pub const FOREIGN_PREFIXES: &[&str] = &["AIza", "AQ.", "sk-ant-", "sk-or-", "sk-proj-", "gsk_"];

/// A pasted key, checked for its shape only. Errors never repeat the key.
pub fn check_format(k: &KeyKind, key: &str) -> Result<String, String> {
    let v = crate::secrets::check_key(key)?;
    // Another provider's own key (a Gemini key in the Deepgram row, an
    // Anthropic one in OpenAI's "sk-" row): never kept or sent here. An
    // OpenAI project key is taken in the OpenAI-compatible server's row: a
    // gateway that passes requests on to OpenAI may take one.
    let passes_on = |p: &str| k.env == "OPENAI_COMPATIBLE_API_KEY" && p == "sk-proj-";
    if let Some(p) =
        FOREIGN_PREFIXES.iter().find(|p| v.starts_with(**p) && !k.prefixes.iter().any(|q| q.starts_with(**p)) && !passes_on(p))
    {
        let owner = KEYS.iter().find(|o| o.prefixes.iter().any(|q| q.starts_with(p))).map_or("another provider", |o| o.label);
        let a = |l: &str| crate::onboarding::article(l);
        return Err(format!(
            "That looks like {} {owner} key, not {} {} key. Paste it in the {owner} row.",
            a(owner),
            a(k.label),
            k.label
        ));
    }
    if !k.prefixes.is_empty() && !k.prefixes.iter().any(|p| v.starts_with(p)) {
        // Each family of keys once: "sk-" for "sk-proj-" and "sk-", both
        // "AIza" and "AQ." for Gemini.
        let families: Vec<String> = k
            .prefixes
            .iter()
            .filter(|p| !k.prefixes.iter().any(|q| q != *p && p.starts_with(q)))
            .map(|p| format!("\"{p}\""))
            .collect();
        return Err(format!(
            "{} keys start with {}. Check that the whole key was pasted.",
            k.label,
            families.join(" or ")
        ));
    }
    // At least 16 characters after its family's prefix.
    if v.len() < k.prefixes.iter().filter(|p| v.starts_with(*p)).map(|p| p.len()).min().unwrap_or(0) + 16 {
        return Err("That key looks too short. Check that the whole key was pasted.".into());
    }
    Ok(v)
}

/// Save a pasted key (format first) and say so on its row.
pub fn save(env: &str, value: &str, keys: &dyn KeyStore, statuses: &mut Statuses) -> Result<(), String> {
    let r = match by_env(env) {
        Some(k) => check_format(k, value).and_then(|v| keys.set(env, &v)),
        None => Err("Unknown key.".into()),
    };
    let text = match &r {
        Ok(()) => "Saved in Windows Credential Manager.".to_string(),
        Err(e) => e.clone(),
    };
    statuses.insert(env.into(), Status { text, ..Status::default() });
    r
}

/// "Save settings" with keys pasted but not saved yet, `(env, value)` per
/// row ("" for none): all of them are saved, or, when one is not a key its row
/// takes, none is and the note for the window says which (its row says why).
/// How many were saved.
pub fn save_pasted(pasted: &[(String, String)], keys: &dyn KeyStore, statuses: &mut Statuses) -> Result<usize, String> {
    let waiting: Vec<&(String, String)> = pasted.iter().filter(|(_, v)| !v.trim().is_empty()).collect();
    let refused = |env: &str| {
        let label = by_env(env).map_or("pasted", |k| k.label);
        format!("Nothing was saved: check the {label} key you pasted.")
    };
    for (env, value) in &waiting {
        if let Some(e) = by_env(env).and_then(|k| check_format(k, value).err()) {
            statuses.insert(env.clone(), Status { text: e, ..Status::default() });
            return Err(refused(env));
        }
    }
    for (env, value) in &waiting {
        // (Windows refused: a key before it may be saved already.)
        let label = by_env(env).map_or("pasted", |k| k.label);
        save(env, value, keys, statuses).map_err(|_| format!("The {label} key could not be saved, nor the settings."))?;
    }
    Ok(waiting.len())
}

/// Remove a saved key; the row asks for a new one again.
pub fn remove(env: &str, keys: &dyn KeyStore, statuses: &mut Statuses) -> Result<(), String> {
    let r = keys.delete(env);
    let text = match &r {
        Ok(()) => "Removed.".to_string(),
        Err(e) => e.clone(),
    };
    statuses.insert(env.into(), Status { text, ..Status::default() });
    r
}

// ------------------------------------------------------------------ Test key

/// Why a Test key request got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetFail {
    Timeout,
    Tls,
    Unreachable,
}

/// One GET with these headers, the status back. The app's is WinHTTP
/// (`update_win.rs`) with a short timeout; tests use a fake.
pub trait Probe {
    fn status(&self, url: &str, headers: &[(&'static str, String)]) -> Result<u16, NetFail>;
}

/// The request Test key sends: the URL and its headers (the key in one).
pub fn request(k: &KeyKind, key: &str) -> Option<(&'static str, Vec<(&'static str, String)>)> {
    let (url, auth) = k.check?;
    let key = key.trim();
    let headers = match auth {
        Auth::Bearer => vec![("Authorization", format!("Bearer {key}"))],
        Auth::Token => vec![("Authorization", format!("Token {key}"))],
        Auth::Anthropic => vec![("x-api-key", key.to_string()), ("anthropic-version", "2023-06-01".into())],
        Auth::Google => vec![("x-goog-api-key", key.to_string())],
    };
    Some((url, headers))
}

/// The outcome of Test key: did the provider take it, and the plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub ok: bool,
    pub text: String,
}

/// Test key: one GET of the provider's models list. `value` is the pasted
/// key, or "" for the saved one. The words never hold the key.
pub fn test(env: &str, value: &str, keys: &dyn KeyStore, probe: &dyn Probe) -> Verdict {
    let no = |t: String| Verdict { ok: false, text: t };
    let Some(k) = by_env(env) else { return no("Unknown key.".into()) };
    let key = if value.trim().is_empty() {
        match keys.get(env) {
            Ok(Some(v)) if !v.trim().is_empty() => v,
            _ => return no("Paste a key first.".into()),
        }
    } else {
        // The same shape check as Save: a key of another provider (or a
        // cut-off one) is never sent to this one.
        match check_format(k, value) {
            Ok(v) => v,
            Err(e) => return no(e),
        }
    };
    let Some((url, headers)) = request(k, &key) else {
        return no(format!("{} keys can't be tested here; SkyNet checks it on first use.", k.label));
    };
    let who = k.label;
    match probe.status(url, &headers) {
        Ok(200..=299) => Verdict { ok: true, text: format!("The key works: {who} accepted it.") },
        // OpenAI: a key made with restricted permissions. It is a real one.
        Ok(403) if k.vendor == "openai" => Verdict {
            ok: true,
            text: format!(
                "{who} knows this key, but it may not list models. Whether it may use the one you picked shows on first use."
            ),
        },
        Ok(401 | 403) => no(format!("{who} refused this key. Check it and paste it again.")),
        Ok(400) if k.vendor == "gemini" => no(format!("{who} refused this key. Check it and paste it again.")),
        Ok(402 | 429) => Verdict {
            ok: true,
            text: format!("{who} accepted the key, but says it is over its limit or out of credit."),
        },
        Ok(s) => no(format!("{who} answered HTTP {s}. Try again later.")),
        Err(NetFail::Timeout) => no(format!("No answer from {who} in time. Check the connection and try again.")),
        Err(NetFail::Tls) => no(format!("Could not open a secure connection to {who}.")),
        Err(NetFail::Unreachable) => no(format!("Could not reach {who}. Check the connection and try again.")),
    }
}

/// Take the keys of `KEYS` out of what a brain inherits from this app's own
/// environment: a key removed in Settings must not go on working because the
/// PC also has it as an environment variable. Call it before adding the
/// saved ones.
pub fn forget_inherited(cmd: &mut std::process::Command) {
    for name in KEYS.iter().flat_map(|k| std::iter::once(&k.env).chain(k.also)) {
        cmd.env_remove(name);
    }
}

/// The app.log line for a Test key: the provider and the outcome, never
/// the key.
pub fn log_line(env: &str, v: &Verdict) -> String {
    let label = by_env(env).map_or("unknown", |k| k.label);
    format!("key test {label}: {}", if v.ok { "accepted" } else { "not accepted" })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::onboarding;
    use crate::secrets::MemoryStore;
    use crate::speech_model::STT_CHOICES;

    /// Shaped like a Groq key (56 characters), and fake.
    fn fake_groq() -> String {
        format!("gsk_{}3XHH", "x".repeat(48))
    }

    #[test]
    fn every_picker_shows_a_key_row_exactly_when_its_provider_needs_a_key() {
        // Every option of every picker, with the key it needs, written out
        // by hand: a picker option added without its line here fails.
        let want: &[(&str, &str, Option<&str>)] = &[
            ("planner", "OpenRouter", Some("OPENROUTER_API_KEY")),
            ("planner", "OpenAI", Some("OPENAI_API_KEY")),
            ("planner", "Anthropic", Some("ANTHROPIC_API_KEY")),
            ("planner", "Gemini", Some("GEMINI_API_KEY")),
            ("planner", "DeepSeek", Some("DEEPSEEK_API_KEY")),
            ("planner", "Groq", Some("GROQ_API_KEY")),
            ("planner", "Ollama on this PC (no key)", None),
            ("planner", "ChatGPT plan (Codex CLI, no key)", None),
            ("planner", "Demo (no key, never acts)", None),
            ("decider", "On this PC (no key)", None),
            ("decider", "OpenAI Decisions", Some("OPENAI_API_KEY")),
            ("decider", "Jev through OpenRouter", Some("OPENROUTER_API_KEY")),
            ("decider", "Jev (TypeSafe)", Some("TYPESAFE_API_KEY")),
            ("live", "Gemini Live", Some("GEMINI_API_KEY")),
            ("live", "OpenAI Realtime", Some("OPENAI_API_KEY")),
            ("live", "Offline try-out (no key)", None),
            ("stt", "On this PC (Parakeet)", None),
            ("stt", "On this PC (Whisper small)", None),
            ("stt", "OpenAI (cloud, needs its key)", Some("OPENAI_API_KEY")),
            ("stt", "Gemini (cloud, needs its key)", Some("GEMINI_API_KEY")),
            ("stt", "Groq (cloud, needs its key)", Some("GROQ_API_KEY")),
            ("stt", "No voice", None),
            ("setup model", "OpenRouter", Some("OPENROUTER_API_KEY")),
            ("setup model", "OpenAI", Some("OPENAI_API_KEY")),
            ("setup model", "Anthropic", Some("ANTHROPIC_API_KEY")),
            ("setup model", "Gemini", Some("GEMINI_API_KEY")),
            ("setup model", "DeepSeek", Some("DEEPSEEK_API_KEY")),
            ("setup model", "Groq", Some("GROQ_API_KEY")),
            ("setup model", "Demo", None),
            ("setup model", "ChatGPT plan", None),
            ("setup voice", "On this PC", None),
            ("setup voice", "Groq", Some("GROQ_API_KEY")),
            ("setup voice", "OpenAI", Some("OPENAI_API_KEY")),
            ("setup voice", "Gemini", Some("GEMINI_API_KEY")),
            ("setup voice", "No voice", None),
        ];
        let mut all: Vec<(&str, &str, &str)> = vec![];
        all.extend(PLANNERS.iter().map(|c| ("planner", c.label, c.spec)));
        all.extend(DECIDERS.iter().map(|c| ("decider", c.label, c.spec)));
        all.extend(LIVE.iter().map(|c| ("live", c.label, c.spec)));
        all.extend(STT_CHOICES.iter().map(|(l, s)| ("stt", *l, *s)));
        all.extend(onboarding::PROVIDERS.iter().map(|p| ("setup model", p.label, p.planner)));
        all.push(("setup model", onboarding::CHATGPT.label, onboarding::CHATGPT.planner));
        all.extend(onboarding::VOICES.iter().map(|(l, s)| ("setup voice", *l, *s)));
        assert_eq!(all.len(), want.len(), "every option has its line");

        let keys = MemoryStore::default();
        for (picker, label, spec) in all {
            let (_, _, env) = want.iter().find(|(p, l, _)| *p == picker && *l == label).unwrap_or_else(|| {
                panic!("{picker} offers {label:?} ({spec}) with no line in this test")
            });
            let r = row_for(spec, &keys, &Statuses::default());
            assert_eq!(r.shown, env.is_some(), "{picker} / {label}: a key row exactly when it needs a key");
            assert_eq!(r.env, env.unwrap_or_default(), "{picker} / {label}");
        }
        // Every setup provider's key is a key Settings keeps.
        for p in onboarding::PROVIDERS {
            assert_eq!(p.env(), key_for(p.planner).map(|k| k.env), "{}", p.label);
        }
    }

    #[test]
    fn spec_names_read_the_keys_the_brain_reads() {
        for (spec, env) in [
            ("groq:qwen/qwen3.8-27b", Some("GROQ_API_KEY")),
            ("groq:whisper-large-v3-turbo", Some("GROQ_API_KEY")),
            ("claude:x", Some("ANTHROPIC_API_KEY")),
            ("google:x", Some("GEMINI_API_KEY")),
            ("structured:groq:m", Some("GROQ_API_KEY")),
            ("openai-responses:gpt", Some("OPENAI_API_KEY")),
            ("vercel:google/gemini", Some("AI_GATEWAY_API_KEY")),
            ("deepgram:nova", Some("DEEPGRAM_API_KEY")),
            ("qwen-omni:x", Some("DASHSCOPE_API_KEY")),
            ("whisper-local", None),
            ("lmstudio:x", None),
            ("", None),
            ("mistral:x", Some("MISTRAL_API_KEY")),
            ("structured:mistral:x", Some("MISTRAL_API_KEY")),
            ("unknown-lab:x", None),
        ] {
            assert_eq!(key_for(spec).map(|k| k.env), env, "{spec}");
        }
        let mut envs: Vec<&str> = KEYS.iter().map(|k| k.env).collect();
        envs.sort();
        envs.dedup();
        assert_eq!(envs.len(), KEYS.len(), "one row per key");
    }

    #[test]
    fn pickers_keep_a_custom_model() {
        assert_eq!(index_of(PLANNERS, GROQ_PLANNER), 5);
        assert_eq!(index_of(PLANNERS, "anthropic:claude-sonnet-5-5"), 2, "the vendor's row");
        assert_eq!(index_of(PLANNERS, "mistral:x"), PLANNERS.len(), "Custom");
        assert_eq!(picked(PLANNERS, 2, "anthropic:claude-sonnet-5-5"), "anthropic:claude-sonnet-5-5");
        assert_eq!(picked(PLANNERS, 5, "anthropic:claude-sonnet-5-5"), GROQ_PLANNER);
        assert_eq!(picked(PLANNERS, PLANNERS.len(), "mistral:x"), "mistral:x");
        assert_eq!(rows(LIVE).len(), LIVE.len() + 1);
        assert_eq!(index_of(DECIDERS, "local"), 0);
    }

    #[test]
    fn the_mask_shows_a_known_prefix_and_four_characters() {
        let groq = by_env("GROQ_API_KEY");
        assert_eq!(mask(groq, &fake_groq()), "gsk_••••••••3XHH");
        assert_eq!(mask(by_env("ANTHROPIC_API_KEY"), "sk-ant-api03-xxxxxxxxxxxxxxxxa1B2"), "sk-ant-••••••••a1B2");
        assert_eq!(mask(by_env("OPENAI_API_KEY"), "sk-proj-xxxxxxxxxxxxxxxxWXYZ"), "sk-proj-••••••••WXYZ");
        assert_eq!(mask(groq, "gsk_short"), "••••••••", "under 12: only dots");
        assert_eq!(mask(groq, "gsk_1234567"), "••••••••");
        assert_eq!(mask(groq, "abcdefghijklmnop"), "••••••••mnop", "an unknown prefix shows none");
        assert_eq!(mask(None, "gsk_xxxxxxxxxxxxxxxxxxxx"), "••••••••xxxx", "no provider: no prefix");
        assert_eq!(mask(groq, "gsk_xxxxxxx9876"), "••••••••9876", "the prefix only with 12 more after it");
        assert_eq!(mask(groq, "gsk_xxxxxxxx9876"), "gsk_••••••••9876");
        assert_eq!(mask(by_env("AI_GATEWAY_API_KEY"), "vck_xxxxxxxxxxxxxxxx1234"), "••••••••1234");
        assert_eq!(mask(by_env("MISTRAL_API_KEY"), &"k3yF".repeat(8)), "••••••••k3yF");
        for k in KEYS {
            let shown = mask(Some(k), &fake_groq());
            assert!(shown.chars().filter(|c| c.is_ascii_alphanumeric()).count() <= 8, "{shown}");
        }
    }

    #[test]
    fn the_row_switches_on_save_and_remove() {
        let keys = MemoryStore::default();
        let mut st = Statuses::default();
        let r = row_for("groq:whisper-large-v3-turbo", &keys, &st);
        assert!(r.shown && !r.saved && r.preview.is_empty() && r.can_test);
        assert_eq!((r.label.as_str(), r.env.as_str()), ("Groq", "GROQ_API_KEY"));
        assert!(r.hint.contains("SkyNet/GROQ_API_KEY"));

        let e = save("GROQ_API_KEY", "sk-wrong-xxxxxxxxxxxxxxxxxxxxxxxx", &keys, &mut st).unwrap_err();
        assert!(e.contains("gsk_") && !e.contains("xxxx"), "errors never repeat the key: {e}");
        assert!(!row_for("groq:m", &keys, &st).saved);

        save("GROQ_API_KEY", &format!("  {} ", fake_groq()), &keys, &mut st).unwrap();
        let r = row_for("groq:m", &keys, &st);
        assert!(r.saved && !r.tested);
        assert_eq!(r.preview, "gsk_••••••••3XHH");
        assert_eq!(r.status, "Saved in Windows Credential Manager.");
        assert_eq!(keys.get("GROQ_API_KEY").unwrap().as_deref(), Some(fake_groq().as_str()));

        st.insert("GROQ_API_KEY".into(), Status { text: "ok".into(), tested: true, ..Status::default() });
        assert!(row_for("groq:m", &keys, &st).tested, "Tested after a test that worked");

        remove("GROQ_API_KEY", &keys, &mut st).unwrap();
        let r = row_for("groq:m", &keys, &st);
        assert!(r.shown && !r.saved && !r.tested && r.preview.is_empty(), "the input comes back");
        assert!(keys.get("GROQ_API_KEY").unwrap().is_none());
        assert!(!row_for("fake:demo", &keys, &st).shown);
    }

    /// Tested is said of the saved key only, and an answer that comes after
    /// the row moved on (Replace, Cancel, a save) is about another key.
    #[test]
    fn a_test_counts_only_for_the_key_it_tested() {
        let keys = MemoryStore::default();
        let mut st = Statuses::default();
        save("GROQ_API_KEY", &fake_groq(), &keys, &mut st).unwrap();
        let works = Verdict { ok: true, text: "The key works: Groq accepted it.".into() };
        // A pasted replacement that works says nothing about the saved key.
        let run = test_started("GROQ_API_KEY", &mut st);
        assert_eq!(row_for("groq:m", &keys, &st).status, "Testing…");
        test_ended("GROQ_API_KEY", run, "gsk_other", &works, &mut st);
        let r = row_for("groq:m", &keys, &st);
        assert!(!r.tested && r.status == works.text);
        // Cancel: its line goes, and so does an answer still on its way.
        let run = test_started("GROQ_API_KEY", &mut st);
        forget_status("GROQ_API_KEY", &mut st);
        test_ended("GROQ_API_KEY", run, "gsk_other", &works, &mut st);
        assert_eq!(row_for("groq:m", &keys, &st).status, "");
        // Saved while the old key's test runs: the answer is not the new key's.
        let run = test_started("GROQ_API_KEY", &mut st);
        save("GROQ_API_KEY", &fake_groq(), &keys, &mut st).unwrap();
        test_ended("GROQ_API_KEY", run, "", &works, &mut st);
        assert!(!row_for("groq:m", &keys, &st).tested);
        // The saved key itself.
        let run = test_started("GROQ_API_KEY", &mut st);
        test_ended("GROQ_API_KEY", run, "", &works, &mut st);
        assert!(row_for("groq:m", &keys, &st).tested);
    }

    #[test]
    fn save_settings_takes_the_pasted_keys_or_says_which_is_wrong() {
        let keys = MemoryStore::default();
        let mut st = Statuses::default();
        let row = |e: &str, v: &str| (e.to_string(), v.to_string());
        assert_eq!(save_pasted(&[row("GROQ_API_KEY", ""), row("", " ")], &keys, &mut st), Ok(0));
        let bad = [row("GROQ_API_KEY", &fake_groq()), row("ANTHROPIC_API_KEY", "gsk_xxxxxxxxxxxxxxxxxxxxxxxx")];
        let e = save_pasted(&bad, &keys, &mut st).unwrap_err();
        assert_eq!(e, "Nothing was saved: check the Anthropic key you pasted.");
        assert!(keys.env().unwrap().is_empty(), "none is kept when one is wrong");
        assert!(row_for("anthropic:m", &keys, &st).status.contains("Groq"), "its row says why");
        let good = [row("GROQ_API_KEY", &fake_groq()), row("ANTHROPIC_API_KEY", "")];
        assert_eq!(save_pasted(&good, &keys, &mut st), Ok(1));
        assert!(row_for("groq:m", &keys, &st).saved);
    }

    /// Google AI Studio's newer keys start "AQ." (as "AQ.Ab8R..."), the
    /// older ones "AIza": both are Gemini keys, and no other provider's.
    #[test]
    fn gemini_keys_in_the_new_format() {
        let gemini = by_env("GEMINI_API_KEY").unwrap();
        let new = "AQ.Ab8RN6FAKEfake0123456789abcdefWXYZ";
        assert_eq!(check_format(gemini, new).as_deref(), Ok(new));
        assert_eq!(check_format(gemini, &format!("  {new} ")).as_deref(), Ok(new), "pasted with spaces");
        assert!(check_format(gemini, "AIzaSyA-abcdefghijklmnopq").is_ok(), "the older format still works");
        for bad in ["", "   ", "AQ.", "AQ.Ab8R", "AQ.Ab8RN6FAKE012", "AQ.Ab8R N6FAKE 0123456789abcdef", "aq.ab8rn6fake0123456789abcdef"] {
            assert!(check_format(gemini, bad).is_err(), "{bad:?}");
        }
        let e = check_format(gemini, "abc-0123456789abcdefghijkl").unwrap_err();
        assert_eq!(e, "Gemini keys start with \"AIza\" or \"AQ.\". Check that the whole key was pasted.");
        assert!(!e.contains("0123"), "errors never repeat the key: {e}");
        let e = check_format(gemini, "sk-proj-0123456789abcdefghijkl").unwrap_err();
        assert_eq!(e, "That looks like an OpenAI key, not a Gemini key. Paste it in the OpenAI row.");
        assert!(!e.contains("0123"), "errors never repeat the key: {e}");
        // No other provider takes it for one of its own.
        for k in KEYS.iter().filter(|k| k.env != gemini.env && !k.prefixes.is_empty()) {
            assert!(check_format(k, new).is_err(), "{} takes an AQ. key", k.label);
        }
        // Saved and shown like the older keys: the prefix, dots, the last four.
        assert_eq!(mask(Some(gemini), new), "AQ.••••••••WXYZ");
        let keys = MemoryStore::default();
        let mut st = Statuses::default();
        save("GEMINI_API_KEY", new, &keys, &mut st).unwrap();
        assert_eq!(row_for("gemini-live:gemini-4-live", &keys, &st).preview, "AQ.••••••••WXYZ");
        // Test key sends it the same way.
        let p = FakeProbe(Ok(200), RefCell::default());
        assert!(test("GEMINI_API_KEY", new, &keys, &p).ok);
        assert_eq!(p.1.borrow()[0].1, [("x-goog-api-key", new.to_string())]);
        // Memory never keeps one either.
        assert!(crate::memory::looks_secret(new));
    }

    /// A key that carries another provider's own prefix is refused on every
    /// row that does not list it, prefix-less rows included; each row still
    /// takes its own keys, and a bare "sk-" key still fits the rows that take
    /// "sk-" or have no prefix.
    #[test]
    fn a_key_of_another_provider_is_refused_on_every_row() {
        let body = "Ab8RN6FAKEfake0123456789abcdefWXYZ";
        for k in KEYS {
            for p in FOREIGN_PREFIXES {
                let key = format!("{p}{body}");
                let own = k.prefixes.iter().any(|q| q.starts_with(p)) || (k.env == "OPENAI_COMPATIBLE_API_KEY" && *p == "sk-proj-");
                let r = check_format(k, &key);
                assert_eq!(r.is_ok(), own, "{} with a {p} key: {r:?}", k.label);
                if let Err(e) = r {
                    assert!(!e.contains("FAKE") && !e.contains("WXYZ"), "errors never repeat the key: {e}");
                }
            }
            let bare = format!("sk-{body}");
            let takes_sk = k.prefixes.is_empty() || k.prefixes.contains(&"sk-");
            assert_eq!(check_format(k, &bare).is_ok(), takes_sk, "{} with a bare sk- key", k.label);
            // An OpenAI project key only where "sk-proj-" is listed (not a bare "sk-" row, not a row
            // with no prefix), and in the OpenAI-compatible server's row: a gateway that passes
            // requests on to OpenAI may take one.
            let project = format!("sk-proj-{body}");
            let r = check_format(k, &project);
            let takes_project = k.prefixes.contains(&"sk-proj-") || k.env == "OPENAI_COMPATIBLE_API_KEY";
            assert_eq!(r.is_ok(), takes_project, "{} with an sk-proj- key: {r:?}", k.label);
        }
        // That row still refuses every other provider's own key.
        let compatible = by_env("OPENAI_COMPATIBLE_API_KEY").unwrap();
        for p in FOREIGN_PREFIXES.iter().filter(|p| **p != "sk-proj-") {
            assert!(check_format(compatible, &format!("{p}{body}")).is_err(), "OpenAI-compatible with a {p} key");
        }
        let e = check_format(by_env("DEEPGRAM_API_KEY").unwrap(), &format!("AQ.{body}")).unwrap_err();
        assert_eq!(e, "That looks like a Gemini key, not a Deepgram key. Paste it in the Gemini row.");
        let e = check_format(by_env("OPENAI_API_KEY").unwrap(), &format!("sk-ant-{body}")).unwrap_err();
        assert_eq!(e, "That looks like an Anthropic key, not an OpenAI key. Paste it in the Anthropic row.");
    }

    /// Test key applies the same shape check as Save: a key of another
    /// provider never reaches this row's provider.
    #[test]
    fn test_key_checks_the_shape_before_sending() {
        let keys = MemoryStore::default();
        for (env, key) in [
            ("OPENAI_API_KEY", "AIzaSyA-abcdefghijklmnopqrstuv"),
            ("DEEPGRAM_API_KEY", "sk-ant-api03-abcdefghijklmnopqrstuv"),
            ("GROQ_API_KEY", "sk-proj-abcdefghijklmnopqrstuv"),
            ("OPENAI_API_KEY", "sk-short"),
        ] {
            let p = FakeProbe(Ok(200), RefCell::default());
            let v = test(env, key, &keys, &p);
            assert!(!v.ok, "{env}: {v:?}");
            assert!(p.1.borrow().is_empty(), "{env}: the key was sent");
        }
    }

    /// Records each request; answers with a fixed status.
    #[allow(clippy::type_complexity)]
    struct FakeProbe(Result<u16, NetFail>, RefCell<Vec<(String, Vec<(&'static str, String)>)>>);

    impl Probe for FakeProbe {
        fn status(&self, url: &str, headers: &[(&'static str, String)]) -> Result<u16, NetFail> {
            self.1.borrow_mut().push((url.into(), headers.to_vec()));
            self.0
        }
    }

    #[test]
    fn test_key_asks_the_models_list_and_never_repeats_the_key() {
        let keys = MemoryStore::default();
        let p = FakeProbe(Ok(200), RefCell::default());
        let v = test("GROQ_API_KEY", &fake_groq(), &keys, &p);
        assert!(v.ok, "{v:?}");
        let (url, headers) = p.1.borrow()[0].clone();
        assert_eq!(url, "https://api.groq.com/openai/v1/models");
        assert_eq!(headers, [("Authorization", format!("Bearer {}", fake_groq()))]);

        assert_eq!(test("GROQ_API_KEY", "", &keys, &p).text, "Paste a key first.");
        keys.set("GROQ_API_KEY", &fake_groq()).unwrap();
        assert!(test("GROQ_API_KEY", "", &keys, &p).ok, "the saved key");

        let a = FakeProbe(Ok(401), RefCell::default());
        let v = test("ANTHROPIC_API_KEY", "sk-ant-xxxxxxxxxxxxxxxxxxxxxxxx", &keys, &a);
        assert!(!v.ok && v.text.contains("refused"));
        assert_eq!(a.1.borrow()[0].1[0].0, "x-api-key");
        let mi = FakeProbe(Ok(200), RefCell::default());
        assert!(test("MISTRAL_API_KEY", &"k3yF".repeat(8), &keys, &mi).ok);
        assert_eq!(mi.1.borrow()[0].0, "https://api.mistral.ai/v1/models");
        assert_eq!(mi.1.borrow()[0].1, [("Authorization", format!("Bearer {}", "k3yF".repeat(8)))]);
        let limited = FakeProbe(Ok(403), RefCell::default());
        let v = test("OPENAI_API_KEY", "sk-proj-xxxxxxxxxxxxxxxxxxxxxxxx", &keys, &limited);
        assert!(v.ok && v.text.contains("may not list models"), "{}", v.text);
        assert!(!test("GROQ_API_KEY", &fake_groq(), &keys, &limited).ok);
        let g = FakeProbe(Ok(400), RefCell::default());
        assert!(!test("GEMINI_API_KEY", "AIzaxxxxxxxxxxxxxxxxxxxx", &keys, &g).ok, "Gemini says 400 for a bad key");
        assert_eq!(g.1.borrow()[0].1[0].0, "x-goog-api-key");
        let busy = FakeProbe(Ok(429), RefCell::default());
        assert!(test("GROQ_API_KEY", &fake_groq(), &keys, &busy).text.contains("limit"));
        let down = FakeProbe(Err(NetFail::Timeout), RefCell::default());
        assert!(test("GROQ_API_KEY", &fake_groq(), &keys, &down).text.contains("No answer"));
        let none = FakeProbe(Ok(200), RefCell::default());
        let v = test("AI_GATEWAY_API_KEY", "vck_xxxxxxxxxxxxxxxxxxxx", &keys, &none);
        assert!(!v.ok && none.1.borrow().is_empty(), "no request without a check endpoint");

        for status in [Ok(200), Ok(401), Ok(400), Ok(429), Ok(500), Err(NetFail::Tls), Err(NetFail::Unreachable)] {
            let p = FakeProbe(status, RefCell::default());
            for k in KEYS {
                let v = test(k.env, &fake_groq(), &keys, &p);
                assert!(!v.text.contains("xxxx") && !v.text.contains("3XHH"), "{}: {}", k.label, v.text);
                let line = log_line(k.env, &v);
                assert!(!line.contains("xxxx") && !line.contains("3XHH"), "{line}");
            }
        }
    }
}
