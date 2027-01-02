//! `skynet-brain doctor | notes | replay | bench | run` (`cli.py`), and
//! `mcp setup`, which the Python brain does not have.
//!
//! The brain plans and checks; capturing the screen and posting input are
//! the client's (`clients/windows`). So `doctor` checks what the brain
//! needs (keys, local servers, voice, Live), `bench` times providers (the
//! client times capture), and `run` starts this brain in-process with the
//! client next to it.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::Config;
use crate::app_notes::{AppNotes, MAX_APPS, MAX_CHARS, MAX_LINES};
use crate::config::{key_vendor, split_spec};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The model `doctor --ping` tries per vendor with a key.
pub const DEFAULT_PING_MODELS: &[(&str, &str)] = &[
    ("openai", "openai:gpt-6-luna"),
    ("anthropic", "anthropic:claude-haiku-5-5"),
    ("gemini", "gemini:gemini-3.1-flash-lite"),
    ("openrouter", "openrouter:google/gemini-3.1-flash-lite"),
    ("deepseek", "deepseek:deepseek-flash"),
    ("groq", "groq:qwen/qwen3.8-27b"),
    ("mistral", "mistral:mistral-small-latest"),
];

const KEY_VENDORS: &[&str] =
    &["openai", "anthropic", "gemini", "openrouter", "deepseek", "groq", "mistral", "vercel", "openai-compatible", "typesafe", "deepgram"];
const LOCAL_SERVERS: &[(&str, &str, &str)] = &[
    ("ollama", "Ollama", "ollama serve"),
    ("lmstudio", "LM Studio", "start the server in LM Studio"),
    ("vllm", "vLLM", "vllm serve <model>"),
];

/// The env var a vendor's key came from (`Config.api_key_source`).
pub fn key_source(cfg: &Config, vendor: &str) -> Option<String> {
    cfg.key_envs.get(vendor)?.iter().find(|n| std::env::var(n).is_ok_and(|v| !v.is_empty())).cloned()
}

fn has_key(cfg: &Config, spec: &str) -> bool {
    key_vendor(spec).is_none_or(|v| cfg.api_key(&v).is_some())
}

fn key_env(cfg: &Config, vendor: &str) -> String {
    cfg.key_envs.get(vendor).and_then(|v| v.first().cloned()).unwrap_or_else(|| format!("the {vendor} key"))
}

/// `_local_server_status`.
fn local_server(cfg: &Config, vendor: &str) -> String {
    let url = match cfg.base_url(vendor) {
        Ok(u) => u,
        Err(e) => return format!("misconfigured: {e}"),
    };
    let Ok(resp) = crate::http::get(&format!("{url}/models"), &[], Some(Duration::from_millis(500))) else {
        return format!("not running ({url})");
    };
    if resp.status != 200 {
        return format!("HTTP {} ({url})", resp.status);
    }
    let body: Option<Value> = resp.bytes(1 << 20).ok().and_then(|b| serde_json::from_slice(&b).ok());
    match body.as_ref().and_then(|b| b.as_object()).and_then(|o| o.get("data")) {
        Some(Value::Null) => format!("reachable at {url} (0 models)"),
        Some(Value::Array(a)) => format!("reachable at {url} ({} models)", a.len()),
        _ => format!("unexpected response ({url})"),
    }
}

/// `models <local vendor> [--json]`: the models the server on this computer
/// says it serves. 0 listed (even none), 1 no list (not running, or not that
/// kind of server), 2 an address that cannot be used.
pub fn models_local(cfg: &Config, vendor: &str, json_out: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let name = crate::catalog::server_name(vendor);
    match crate::catalog::local(vendor, cfg) {
        Ok(list) => {
            if json_out {
                let models: Vec<Value> =
                    list.models.iter().map(|m| json!({"id": m.id, "name": m.id, "detail": m.detail})).collect();
                let _ = writeln!(out, "{}", json!({"vendor": vendor, "running": true, "url": list.address, "models": models}));
            } else if list.models.is_empty() {
                let (has, then) = if vendor == "ollama" {
                    ("has no models yet", "Pull one (ollama pull <model>)")
                } else {
                    ("serves no models yet", "Load one")
                };
                let _ = writeln!(out, "{name} is running at {} but {has}. {then}, then run this again.", list.address);
            } else {
                let count = if vendor == "ollama" { "installed" } else { "served" };
                let _ = writeln!(out, "{vendor} models (running at {}, {} {count})", list.address, list.models.len());
                for m in &list.models {
                    let _ = writeln!(out, "{vendor}:{}{}", m.id, if m.detail.is_empty() { String::new() } else { format!("  {}", m.detail) });
                }
            }
            0
        }
        Err(e @ crate::catalog::LocalError::Address(_)) => {
            let _ = writeln!(err, "{e}");
            2
        }
        Err(e) => {
            if json_out {
                let _ = writeln!(
                    out,
                    "{}",
                    json!({"vendor": vendor, "running": e.running(), "url": e.address(), "error": e.to_string(), "models": []})
                );
            } else {
                let _ = writeln!(err, "{e}");
            }
            1
        }
    }
}

/// A model that thinks first still gets to its one word.
const PING_TOKENS: u32 = 1000;

/// A tiny text request through a provider: (ok, the line doctor prints).
pub fn ping(spec: &str, cfg: &Config) -> (bool, String) {
    let run = || -> Result<(String, f64, f64), String> {
        let mut p = crate::provider::get_provider(spec, cfg)?;
        let req = crate::provider::Request {
            messages: vec![crate::provider::Message::new("user", "Reply with the single word: ok")],
            images: vec![],
            max_tokens: PING_TOKENS,
            timeout: None,
        };
        let t0 = Instant::now();
        let (mut first, mut text) = (None, String::new());
        for d in p.stream(&req)? {
            first.get_or_insert_with(|| t0.elapsed().as_secs_f64() * 1000.0);
            text.push_str(&d?.text);
        }
        Ok((text, first.unwrap_or(0.0), t0.elapsed().as_secs_f64() * 1000.0))
    };
    match run() {
        Ok((text, _, _)) if text.trim().is_empty() => (false, format!("FAIL no text returned within the {PING_TOKENS}-token ping limit")),
        Ok((text, first, total)) => {
            let reply: String = text.trim().chars().take(20).collect();
            (true, format!("ok  first token {first:.0} ms, total {total:.0} ms, reply {}", skynet_pycompat::text::repr(&reply)))
        }
        Err(e) => (false, format!("FAIL {}", e.chars().take(160).collect::<String>())),
    }
}

/// The specs `--ping` tries: the configured model for its vendor, else
/// the default one, for each vendor with a key.
pub fn ping_specs(cfg: &Config) -> Vec<String> {
    let selected = key_vendor(&cfg.provider);
    DEFAULT_PING_MODELS
        .iter()
        .filter(|(v, _)| cfg.api_key(v).is_some())
        .map(|(v, d)| if selected.as_deref() == Some(*v) { cfg.provider.clone() } else { d.to_string() })
        .collect()
}

/// (line, fix) for speech-to-text (`voice_check`). Sends no audio.
pub fn voice_check(cfg: &Config) -> (String, Option<String>) {
    let (vendor, _) = split_spec(&cfg.stt);
    let lang = if cfg.stt_language.is_empty() {
        ", language auto".to_string()
    } else {
        format!(", language {}", crate::prompt::language_name(&cfg.stt_language))
    };
    if vendor == "fake" {
        return (format!("{} (scripted, no audio is sent anywhere){lang}", cfg.stt), None);
    }
    if let Some(m) = crate::local_speech::model(&cfg.stt) {
        // Files and the runtime's presence only: checking never loads the model.
        let issue = crate::local_speech::problem(m);
        let ready = if issue.is_none() { "ready" } else { "not ready" };
        return (format!("{}, audio stays on this device: {ready}{lang}", cfg.stt), issue);
    }
    if vendor != crate::stt::LOCAL_VENDOR {
        let where_ = cfg.base_url(&vendor).ok().filter(|u| !u.is_empty()).unwrap_or(vendor.clone());
        let missing = key_vendor(&cfg.stt).is_some_and(|k| cfg.api_key(&k).is_none());
        let line = format!("{}, audio is sent to {where_}{lang}{}", cfg.stt, if missing { " (key missing)" } else { "" });
        let fix = missing.then(|| {
            let k = key_vendor(&cfg.stt).unwrap_or_default();
            format!(
                "Voice uses {}, which needs {}. Set it, or keep the voice on this computer: {ON_DEVICE_INSTALL}, then \
                 choose On this PC (Parakeet) in the SkyNet app (Settings > Voice > Speech to text) or set \
                 SKYNET_STT={}.",
                cfg.stt,
                key_env(cfg, &k),
                crate::local_speech::DEFAULT
            )
        });
        return (line, fix);
    }
    let base = cfg.base_url_unchecked(crate::stt::LOCAL_VENDOR);
    let base = if base.is_empty() { crate::stt::LOCAL_DEFAULT_URL.to_string() } else { base };
    let status = crate::stt::probe_local(&base);
    let line = format!("{}, audio stays on this computer: {status}{lang}", cfg.stt);
    if status.starts_with("answers") {
        return (line, None);
    }
    if status.starts_with("REFUSED") {
        return (
            line,
            Some(format!(
                "The local speech-to-text URL is not on this computer ({base}). Set \
                 SKYNET_WHISPER_LOCAL_BASE_URL=http://127.0.0.1:8178/v1."
            )),
        );
    }
    (
        line,
        Some(format!(
            "Voice is set to stay on this computer, but no local Whisper server answers at {base}. Start one, or use \
             the on-device model instead: {ON_DEVICE_INSTALL}, then SKYNET_STT={}.",
            crate::local_speech::DEFAULT
        )),
    )
}

/// How to get the on-device speech model the installer brings (the app's
/// "On this PC (Parakeet)").
const ON_DEVICE_INSTALL: &str = "skynet-brain speech-model install parakeet:v3";

/// The speech-to-text choice the SkyNet app saved.
#[derive(Debug, Clone, PartialEq)]
pub enum AppVoice {
    /// The app has no settings file here: nothing to say about it.
    NoSettings,
    /// What the app saved (empty: it has no voice).
    Saved(String),
    /// A settings file is there but doctor cannot tell what the app uses.
    Unknown { path: PathBuf, why: String },
}

/// The app's settings file: `%APPDATA%\SkyNet\settings.json`, or
/// `~/.skynet/app/settings.json` where there is no APPDATA (the app's own rule).
pub fn app_settings_path() -> PathBuf {
    match std::env::var_os("APPDATA") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("SkyNet").join("settings.json"),
        _ => crate::config::home().join(".skynet").join("app").join("settings.json"),
    }
}

/// Read (only) the voice the app saved in `path`.
pub fn app_voice(path: &Path) -> AppVoice {
    let unknown = |why: String| AppVoice::Unknown { path: path.to_path_buf(), why };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AppVoice::NoSettings,
        Err(e) => return unknown(format!("cannot be read: {e}")),
    };
    // Windows tools may start the file with a byte order mark.
    let Ok(settings) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else {
        return unknown("is not valid JSON".into());
    };
    match settings.get("stt") {
        Some(Value::String(s)) => AppVoice::Saved(s.trim().to_string()),
        _ => unknown("does not say which voice the app uses".into()),
    }
}

/// doctor's Live mode lines: the selected provider, its key (the variable it
/// came from, or the one to set), and with speech on this computer whether
/// that provider's own consent is given.
pub fn live_check(cfg: &Config, voice_local: bool) -> Vec<String> {
    use crate::live_backends::LiveCompany;
    let spec = if cfg.live_provider.trim().is_empty() { crate::live_backends::DEFAULT_LIVE } else { &cfg.live_provider };
    let (vendor, _) = split_spec(spec);
    if vendor == "fake" {
        return vec![format!("Live mode: {spec} (scripted, no Live provider is contacted)")];
    }
    let company = LiveCompany::of(&vendor);
    let name = company.map(|c| c.label().to_string()).unwrap_or_else(|| vendor.clone());
    let key = match key_vendor(spec) {
        None => "no key needed".to_string(),
        Some(k) => match key_source(cfg, &k) {
            Some(src) => format!("key found in ${src}"),
            None => format!("key missing ({}), Live will not start", key_env(cfg, &k)),
        },
    };
    let mut out = vec![format!("Live mode: {spec} ({name}): {key}")];
    if voice_local {
        let line = match company {
            Some(c) if c.allowed(cfg) => format!("{} is allowed ({}=1)", c.label(), c.consent_env()),
            Some(c) => format!(
                "{l} is not allowed, so Live will not start. Allow it in Settings > Voice > Allow {l} with local \
                 push-to-talk ({}=1).",
                c.consent_env(),
                l = c.label()
            ),
            None => format!("{name} cannot be allowed, so Live will not start. Choose Gemini Live or OpenAI Realtime."),
        };
        out.push(format!("  With speech on this computer: {line}"));
    }
    out
}

fn port_open(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// `doctor [--ping] [--ping-spec SPEC]...`: what the brain needs, then fixes.
pub fn doctor(cfg: &Config, ping_on: bool, ping_specs_given: &[String], out: &mut dyn Write) -> i32 {
    let mut p = |s: String| {
        let _ = writeln!(out, "{s}");
    };
    p(format!("skynet {VERSION} doctor\n"));
    p("Permissions and displays: checked by the SkyNet app, which captures the screen and posts input.".into());
    p("\nProvider keys (env var names only, values never printed):".into());
    for v in KEY_VENDORS {
        let status = match key_source(cfg, v) {
            Some(src) => format!("found in ${src}"),
            None => format!("missing ({})", cfg.key_envs.get(*v).map(|e| e.join(" | ")).unwrap_or_default()),
        };
        p(format!("  {v:<18} {status}"));
    }
    p("\nLocal OpenAI-compatible servers:".into());
    let local: Vec<(&str, String)> = LOCAL_SERVERS.iter().map(|(v, _, _)| (*v, local_server(cfg, v))).collect();
    for (v, status) in &local {
        p(format!("  {v:<18} {status}"));
    }
    // The voice the SkyNet app saved is the one it starts its brain with, so
    // that is the one checked when there is one; the brain's own setting is
    // checked when the app has none to read (and doctor says so).
    let app_voice = app_voice(&app_settings_path());
    let mut voice_cfg = cfg.clone();
    let stt_in_force = match &app_voice {
        AppVoice::Saved(s) if s.is_empty() => "off".to_string(),
        AppVoice::Saved(s) => {
            voice_cfg.stt = s.clone();
            s.clone()
        }
        _ => cfg.stt.clone(),
    };
    p(format!("\nConfigured: provider={} decider={} stt={stt_in_force}", cfg.provider, cfg.decider));
    // The brain `skynet-brain mcp` would drive (the SkyNet app's first, on
    // its own port), else the default port.
    match crate::control::discover() {
        Some(b) => p(format!(
            "Brain on 127.0.0.1:{}: running{}",
            b.ws_port,
            if b.app { " (the SkyNet app's brain)" } else { "" }
        )),
        None => {
            let up = port_open(crate::DEFAULT_PORT);
            p(format!(
                "Brain on 127.0.0.1:{}: {}",
                crate::DEFAULT_PORT,
                if up { "running" } else { "not running (start with skynet-brain)" }
            ));
        }
    }
    let mut fixes: Vec<String> = vec![];
    if ping_on {
        p("\nPing (tiny text requests, provider charges may apply):".into());
        let specs = if ping_specs_given.is_empty() { ping_specs(cfg) } else { ping_specs_given.to_vec() };
        let mut failed = vec![];
        for spec in &specs {
            let (ok, msg) = ping(spec, cfg);
            p(format!("  {spec:<40} {msg}"));
            if !ok {
                failed.push(spec.clone());
            }
        }
        if !failed.is_empty() {
            fixes.push(format!(
                "Check the ping results above for {}. Verify the model name and access.",
                failed.join(", ")
            ));
        }
    }
    let (voice_line, voice_fix) = match &app_voice {
        AppVoice::Saved(s) if s.is_empty() => {
            ("off: the SkyNet app is set to None (Settings > Speech to text)".to_string(), None)
        }
        AppVoice::Saved(_) => {
            let (line, fix) = voice_check(&voice_cfg);
            (format!("{line} (as saved in the SkyNet app)"), fix)
        }
        _ => voice_check(cfg),
    };
    p(format!("Voice (speech-to-text): {voice_line}"));
    if let AppVoice::Unknown { path, why } = &app_voice {
        p(format!(
            "  The SkyNet app's voice is not known: {} {why}. This is the brain's own setting; the app may use \
             another.",
            path.display()
        ));
    }
    let (point_line, point_fix) = crate::point::pointer_check(cfg);
    p(format!("Pointer lane: {point_line}"));
    if let Some(f) = point_fix {
        fixes.push(f);
    }
    let (plan_line, plan_fix) = crate::chatgpt::plan_check_why(cfg, crate::chatgpt::locate_for(cfg), &crate::chatgpt::run);
    p(format!("ChatGPT plan: {plan_line}"));
    // The user's ChatGPT plan is a usable model with no key.
    let plan_up = plan_line.contains("signed in with ChatGPT");
    let voice_local = stt_in_force != "off" && crate::stt::voice_stays_local(&voice_cfg);
    for line in live_check(cfg, voice_local) {
        p(line);
    }
    let keys: Vec<&str> = DEFAULT_PING_MODELS.iter().map(|(v, _)| *v).filter(|v| cfg.api_key(v).is_some()).collect();
    let local_up: Vec<&str> = local
        .iter()
        .filter(|(_, s)| s.starts_with("reachable") && !s.ends_with("(0 models)"))
        .map(|(v, _)| *v)
        .collect();
    let (vendor, _) = split_spec(&cfg.provider);
    if keys.is_empty() && local_up.is_empty() && !plan_up && vendor != "fake" {
        fixes.push(
            "No model is reachable. Set $env:OPENROUTER_API_KEY in PowerShell or start Ollama. For an offline demo \
             run skynet-brain run --provider fake:demo --text hi"
                .into(),
        );
    } else if !has_key(cfg, &cfg.provider) {
        let kv = key_vendor(&cfg.provider).unwrap_or(vendor.clone());
        let env = key_env(cfg, &kv);
        let alt = DEFAULT_PING_MODELS.iter().find(|(v, _)| keys.contains(v)).map(|(_, d)| *d);
        let hint = alt.map(|a| format!(", or use a model you have a key for: --provider {a}")).unwrap_or_default();
        fixes.push(format!(
            "The configured model {} needs {env}, which is not set. Set {env} in your environment{hint}.",
            cfg.provider
        ));
    } else if let Some((_, name, start)) = LOCAL_SERVERS.iter().find(|(v, _, _)| *v == vendor)
        && !local_up.contains(&vendor.as_str())
    {
        let where_ = cfg.base_url(&vendor).map(|u| format!(" at {u}")).unwrap_or_default();
        fixes.push(format!(
            "The configured model {} runs on {name}, which is not serving any model{where_}. Start it ({start}) and \
             load a model.",
            cfg.provider
        ));
    }
    if let Some(f) = voice_fix {
        fixes.push(f);
    }
    if let Some(f) = plan_fix {
        fixes.push(f);
    }
    if !has_key(cfg, &cfg.decider) {
        p(format!(
            "\nNote: The safety checker {} has no key, so SkyNet uses the offline 'local' checker. That works; set \
             OPENAI_API_KEY for a smarter one.",
            cfg.decider
        ));
    }
    if fixes.is_empty() {
        p("\nAll good. Try a safe dry run: skynet-brain run --text \"open the Downloads folder\"".into());
    } else {
        p(format!("\nTo fix ({}):", fixes.len()));
        for (i, f) in fixes.iter().enumerate() {
            p(format!("  {}. {f}", i + 1));
        }
    }
    0
}

/// `notes [--json] [list | add APP TEXT | replace APP OLD [NEW] | remove APP | clear]`.
pub fn notes(cfg: &Config, args: &[String], json_out: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let store = AppNotes::in_data_dir(Path::new(&cfg.data_dir));
    let cmd = args.first().map(String::as_str).unwrap_or("list");
    let arg = |i: usize| args.get(i).cloned();
    if json_out {
        let mut o = json!({"ok": true, "error": null, "app": null, "apps": {}, "enabled": cfg.app_notes});
        let r: Result<(), String> = match cmd {
            "add" => match (arg(1), arg(2)) {
                (Some(a), Some(t)) => store.add(&a, &t).map(|(app, _)| o["app"] = json!(app)),
                _ => Err("notes add needs APP and TEXT".into()),
            },
            "replace" => match (arg(1), arg(2)) {
                (Some(a), Some(old)) => store.replace(&a, &old, arg(3).as_deref()).map(|(app, _)| o["app"] = json!(app)),
                _ => Err("notes replace needs APP and OLD".into()),
            },
            "remove" => match arg(1) {
                Some(a) => store.remove(&a).map(|app| match app {
                    Some(app) => o["app"] = json!(app),
                    None => {
                        o["ok"] = json!(false);
                        o["error"] = json!(format!("no notes for {}", a.trim()));
                    }
                }),
                None => Err("notes remove needs APP".into()),
            },
            "clear" => store.clear(),
            _ => Ok(()),
        };
        if let Err(e) = r {
            o["ok"] = json!(false);
            o["error"] = json!(e);
        }
        match store.all() {
            Ok(all) => o["apps"] = Value::Object(all.into_iter().map(|(k, v)| (k, json!(v))).collect()),
            Err(e) => {
                o["ok"] = json!(false);
                if o["error"].is_null() {
                    o["error"] = json!(e);
                }
            }
        }
        // ASCII only, like Python's ensure_ascii.
        let _ = writeln!(out, "{}", ascii_json(&o));
        return if o["ok"] == true { 0 } else { 1 };
    }
    let result = match cmd {
        "add" => match (arg(1), arg(2)) {
            (Some(a), Some(t)) => store.add(&a, &t).map(|(app, lines)| {
                let _ = writeln!(out, "{app}: {} of {MAX_LINES} notes", lines.len());
                0
            }),
            _ => Err("notes add needs APP and TEXT".into()),
        },
        "replace" => match (arg(1), arg(2)) {
            (Some(a), Some(old)) => store.replace(&a, &old, arg(3).as_deref()).map(|(app, lines)| {
                let _ = writeln!(out, "{app}: {} of {MAX_LINES} notes", lines.len());
                0
            }),
            _ => Err("notes replace needs APP and OLD".into()),
        },
        "remove" => match arg(1) {
            Some(a) => store.remove(&a).map(|app| match app {
                Some(app) => {
                    let _ = writeln!(out, "removed the notes for {app}");
                    0
                }
                None => {
                    let _ = writeln!(out, "no notes for {}", a.trim());
                    1
                }
            }),
            None => Err("notes remove needs APP".into()),
        },
        "clear" => store.clear().map(|_| {
            let _ = writeln!(out, "removed all app notes");
            0
        }),
        _ => store.all().map(|all| {
            if all.is_empty() {
                let _ = writeln!(out, "no app notes yet: skynet-brain notes add <App> \"<note>\"");
            }
            for (app, lines) in &all {
                let _ = writeln!(out, "{app}:");
                for l in lines {
                    let _ = writeln!(out, "  - {l}");
                }
            }
            let _ = writeln!(
                out,
                "(up to {MAX_APPS} apps, {MAX_LINES} notes each, {MAX_CHARS} characters per note; stored in {})",
                store.path.display()
            );
            if !cfg.app_notes {
                let _ = writeln!(out, "note: app_notes is off in the config, so these are not sent to the model");
            }
            0
        }),
    };
    result.unwrap_or_else(|e| {
        let _ = writeln!(err, "error: {e}");
        2
    })
}

/// JSON with every non-ASCII character escaped (`ensure_ascii`).
pub fn ascii_json(v: &Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04x}", unit));
            }
        }
    }
    out
}

// ---------------------------------------------------------------- replay

/// One command's timing marks (`ActionTiming`).
#[derive(Debug, Clone, Default)]
pub struct Timing {
    pub turn: i64,
    pub index: i64,
    pub command: String,
    marks: [Option<f64>; 8],
}

const MARKS: [&str; 8] =
    ["frame_t", "request_t", "headers_t", "line_start_t", "line_done_t", "dispatched_t", "app_response_t", "feedback_t"];

fn ms(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    Some(((b? - a?) * 1000.0 * 10.0).round() / 10.0)
}

impl Timing {
    pub fn from_event(ev: &Value) -> Timing {
        let mut t = Timing {
            turn: ev["turn"].as_i64().unwrap_or(0),
            index: ev["index"].as_i64().unwrap_or(0),
            command: ev["command"].as_str().unwrap_or_default().to_string(),
            ..Timing::default()
        };
        for (i, k) in MARKS.iter().enumerate() {
            t.marks[i] = ev[*k].as_f64();
        }
        t
    }

    /// observation, transport, inference, line, dispatch, app_response, feedback, total.
    pub fn clocks(&self) -> [Option<f64>; 8] {
        let [frame, request, headers, start, done, dispatched, app, feedback] = self.marks;
        let headers = headers.or(request);
        [
            ms(frame, request),
            ms(request, self.marks[2]),
            ms(headers, start),
            ms(start, done),
            ms(done, dispatched),
            ms(dispatched, app),
            ms(app, feedback),
            ms(frame, dispatched),
        ]
    }
}

/// `timing_table`.
pub fn timing_table(timings: &[Timing]) -> String {
    let short = ["obs", "net", "inf", "line", "disp", "app", "fb", "total"];
    let head = format!("{:>5}  {:<34}{}", "#", "command", short.iter().map(|s| format!("{s:>7}")).collect::<String>());
    let mut rows = vec![head.clone(), "-".repeat(head.chars().count())];
    for t in timings {
        let cells: String =
            t.clocks().iter().map(|c| format!("{:>7}", c.map_or("-".to_string(), |v| format!("{v:.0}")))).collect();
        let cmd = if t.command.chars().count() <= 34 {
            t.command.clone()
        } else {
            format!("{}...", t.command.chars().take(31).collect::<String>())
        };
        rows.push(format!("{}.{:<3}  {:<34}{cells}", t.turn, t.index, cmd));
    }
    rows.join("\n")
}

/// `replay [RUN.jsonl | runs/]`: a recorded run (the Python brain's run
/// logs; this brain writes none yet) with its timing table.
pub fn replay(path: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut path = path.to_path_buf();
    if path.is_dir() {
        let latest = std::fs::read_dir(&path).ok().and_then(|d| {
            d.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl") && e.path().is_file())
                .max_by_key(|e| (e.metadata().and_then(|m| m.modified()).ok(), e.file_name()))
        });
        let Some(latest) = latest else {
            let _ = writeln!(out, "no runs in {}", path.display());
            return 1;
        };
        path = latest.path();
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            let _ = writeln!(err, "cannot replay {}: {e}", path.display());
            return 1;
        }
    };
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let (mut events, mut incomplete) = (vec![], false);
    let rows: Vec<&[u8]> = bytes.split_inclusive(|b| *b == b'\n').collect();
    for (i, row) in rows.iter().enumerate() {
        if row.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let unterminated = !row.ends_with(b"\n");
        let parsed = std::str::from_utf8(row)
            .map_err(|_| "invalid UTF-8")
            .and_then(|l| serde_json::from_str::<Value>(l).map_err(|_| "invalid JSON record"))
            .and_then(|v| if v["type"].is_string() { Ok(v) } else { Err("expected an event object with a string type") });
        match parsed {
            Ok(v) => events.push(v),
            Err(m) => {
                let msg = format!("line {}: {m}", i + 1);
                if !(unterminated && i + 1 == rows.len() && m != "expected an event object with a string type")
                    || events.is_empty()
                {
                    let _ = writeln!(err, "cannot replay {}: {msg}", path.display());
                    return 1;
                }
                incomplete = true;
                let _ = writeln!(err, "warning: {}: {msg} at the end of the log; showing complete records only", path.display());
            }
        }
    }
    let _ = writeln!(out, "replay {}", path.display());
    let mut timings = vec![];
    let s = |v: &Value| match v {
        Value::Null => "None".to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    for ev in &events {
        match ev["type"].as_str().unwrap_or_default() {
            "session" => {
                let _ = writeln!(out, "session: provider={} decider={} live={}", s(&ev["provider"]), s(&ev["decider"]), s(&ev["live"]));
            }
            "turn" => {
                let _ = writeln!(out, "[{:7.3}] turn {} frame #{}", ev["t"].as_f64().unwrap_or(0.0), s(&ev["turn"]), s(&ev["frame_seq"]));
            }
            "turn_done" => {
                for line in ev["text"].as_str().unwrap_or_default().lines().filter(|l| !l.trim().is_empty()) {
                    let _ = writeln!(out, "           | {line}");
                }
            }
            "timing" => timings.push(Timing::from_event(ev)),
            "run_done" => {
                let summary = ev.get("summary").map(s).unwrap_or_default();
                let _ = writeln!(out, "[{:7.3}] {}: {summary}", ev["t"].as_f64().unwrap_or(0.0), s(&ev["status"]));
            }
            _ => {}
        }
    }
    if !timings.is_empty() {
        let _ = writeln!(out, "\n{}", timing_table(&timings));
    }
    i32::from(incomplete)
}

// ---------------------------------------------------------------- bench

/// `bench [capture] [--provider SPEC] [--provider-n N]`: provider latency.
/// Capture is the client's (`skynet-windows bench`); `bench live` needs the
/// app's Live client, which runs on macOS only for now.
pub fn bench(cfg: &Config, target: &str, provider: Option<&str>, n: usize, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    if target == "live" {
        let _ = writeln!(err, "bench live requires the macOS app");
        return 2;
    }
    let _ = writeln!(out, "capture: timed by the client that captures the screen, not by the brain");
    if let Some(spec) = provider {
        for _ in 0..n {
            let (_, msg) = ping(spec, cfg);
            let _ = writeln!(out, "{spec}: {msg}");
        }
    }
    0
}

// ---------------------------------------------------------------- run

/// The client binary `run` starts: `--client`, SKYNET_CLIENT, or one next
/// to this program.
pub fn find_client(given: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = given.map(PathBuf::from).or_else(|| std::env::var_os("SKYNET_CLIENT").map(PathBuf::from)) {
        return Some(p);
    }
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    ["skynet-windows.exe", "skynet-windows"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

/// What `run` says with no client to start. The client is the developer one
/// (`clients/windows`), which a copy of SkyNet installed with the installer
/// does not have: the SkyNet app is what gives it tasks there.
pub const NO_CLIENT: &str = "no client found: `skynet-brain run` needs the developer client skynet-windows.exe \
    (built from clients/windows; the installer does not include it). To give SkyNet a task, use the SkyNet app. To use \
    a client of your own, pass --client PATH (or set SKYNET_CLIENT).";

pub struct RunArgs {
    pub text: String,
    pub live: bool,
    pub yes_live: bool,
    pub private: Option<String>,
    pub client: Option<String>,
    pub seconds: Option<u64>,
}

/// The typed confirmation before real input. Ok when the user typed `live`.
pub fn confirm_live(input: &mut dyn BufRead, out: &mut dyn Write) -> Result<(), String> {
    let _ = writeln!(out, "LIVE mode posts real clicks and keys on this computer. Esc twice stops it.");
    let _ = write!(out, "Type 'live' to continue: ");
    let _ = out.flush();
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(0) | Err(_) => Err("aborted: no terminal to type the confirmation in; use --yes-live to skip it".into()),
        Ok(_) if line.trim() == "live" => Ok(()),
        Ok(_) => Err("aborted".into()),
    }
}

/// `run --text T [--live --private APP [--yes-live]]`: this brain
/// in-process on a free loopback port and the client against it. Dry-run
/// unless --live; --live is Background mode (the client refuses Drive
/// until the app's consent flow exists) and needs the typed confirmation.
pub fn run(mut cfg: Config, a: RunArgs, input: &mut dyn BufRead, out: &mut dyn Write) -> i32 {
    if a.text.trim().is_empty() {
        let _ = writeln!(out, "nothing to do: pass --text");
        return 2;
    }
    if a.live && crate::provider::scripted(&cfg.provider) {
        let _ = writeln!(
            out,
            "refusing --live: {} is a scripted model that does not look at the screen, so it runs in dry-run only. \
             Pick a real model for --live.",
            cfg.provider
        );
        return 2;
    }
    if a.live && a.private.is_none() {
        // The client refuses it too; before the person types `live`.
        let _ = writeln!(out, "--live is Background mode, which needs one app: add --private APP");
        return 2;
    }
    let Some(client) = find_client(a.client.as_deref()) else {
        let _ = writeln!(out, "{NO_CLIENT}");
        return 2;
    };
    if a.live && !a.yes_live {
        if let Err(e) = confirm_live(input, out) {
            let _ = writeln!(out, "{e}");
            return 2;
        }
    }
    if !has_key(&cfg, &cfg.decider) {
        let _ = writeln!(out, "decider {}: key missing, using offline 'local' decider", cfg.decider);
        cfg.decider = "local".into();
    }
    let listener = match crate::server::bind("127.0.0.1", 0) {
        Ok(l) => l,
        Err(e) => {
            let _ = writeln!(out, "{e}");
            return 2;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let mode = if a.live { "background" } else { "dry-run" };
    let _ = writeln!(out, "skynet {VERSION} | mode={} | provider={} decider={}", if a.live { "LIVE (background)" } else { "dry-run (nothing is injected)" }, cfg.provider, cfg.decider);
    std::thread::spawn(move || crate::server::serve(listener, cfg));
    let mut cmd = std::process::Command::new(&client);
    cmd.args(["--brain", &format!("ws://127.0.0.1:{port}/v1/session"), "--text", &a.text, "--mode", mode]);
    if let Some(p) = &a.private {
        cmd.args(["--private", p]);
    }
    if let Some(s) = a.seconds {
        cmd.args(["--seconds", &s.to_string()]);
    }
    match cmd.status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            let _ = writeln!(out, "cannot start {}: {e}", client.display());
            2
        }
    }
}

// ---------------------------------------------------------------- mcp setup

/// The agents `mcp setup` knows, in the order it prints them: the name on
/// the command line, then the agent's own. `docs/other-agents.md` has a
/// section for each (`tests/test_readme_claims.py` compares the two).
pub const SETUP_AGENTS: [(&str, &str); 4] =
    [("claude-code", "Claude Code"), ("codex", "Codex"), ("muse-code", "Muse Code"), ("cursor", "Cursor")];

pub const SETUP_USAGE: &str = "usage: skynet-brain mcp setup [claude-code|codex|muse-code|cursor] [--json]";

/// Where the rest is said: what each agent can do, and how to check that it is connected.
const SETUP_PAGE: &str = "https://github.com/Muminur/SkyNet/blob/main/docs/other-agents.md";

/// Codex ends a tool call after 60 s unless its settings say more. One line
/// of `skynet_act`, or a `skynet_decide`, may take this long (`control.rs`,
/// `answer_limit`).
const CODEX_TOOL_TIMEOUT_S: u32 = 300;

/// The shell a printed command line is quoted for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shell {
    /// Windows.
    PowerShell,
    /// Everywhere else: sh, bash, zsh.
    Posix,
}

impl Shell {
    /// The shell of the system this program was built for.
    const HERE: Shell = if cfg!(windows) { Shell::PowerShell } else { Shell::Posix };

    fn name(self) -> &'static str {
        match self {
            Shell::PowerShell => "PowerShell",
            Shell::Posix => "a terminal",
        }
    }

    /// `word` as one argument in which the shell changes nothing.
    fn quote(self, word: &str) -> String {
        match self {
            // In double quotes PowerShell still reads a backtick, a `$` and a
            // double quote, and it takes three typographic quotes for one. A
            // backtick in front keeps each as it is.
            Shell::PowerShell => {
                let mut out = String::from("\"");
                for c in word.chars() {
                    if matches!(c, '`' | '$' | '"' | '\u{201c}' | '\u{201d}' | '\u{201e}') {
                        out.push('`');
                    }
                    out.push(c);
                }
                out + "\""
            }
            // In single quotes a POSIX shell reads nothing. A single quote
            // ends them, is written with a backslash, and they start again.
            Shell::Posix => format!("'{}'", word.replace('\'', r"'\''")),
        }
    }
}

/// What cmd reads instead of handing it on. When an agent's command is a batch
/// file (npm installs `claude.cmd`), cmd reads the line once more after
/// PowerShell, and Windows PowerShell 5.1 has by then taken the quotes off a
/// path without a space. `&` and the next three end the path there, or start
/// another command; `^` is dropped; `%NAME%` becomes the variable's value, in
/// quotes too, and so may `!NAME!`. No quoting is known here that is right for
/// both a batch file and a real program in every PowerShell, so such a path gets a warning and a
/// settings block instead.
const CMD_READS: [char; 7] = ['&', '|', '<', '>', '^', '%', '!'];

/// The warning for the command line of `program`, when `path` needs one.
fn command_note(program: &str, path: &str, shell: Shell) -> Option<String> {
    (shell == Shell::PowerShell && path.contains(CMD_READS)).then(|| {
        format!(
            "Do not run the command line where `{program}` is a .cmd file, as npm installs it (`Get-Command {program} -All` \
             shows its name). This program's path holds a character that means something else there (one of \
             & | < > ^ % !): the path may arrive changed, and a part of it may run as a command. Use the settings block."
        )
    })
}

/// `text` as a TOML basic string, in ASCII. A character outside ASCII is
/// written by its number (as `ascii_json` does for JSON): Windows PowerShell
/// reads a program's output through a pipe, or into a file, in the console's
/// code page, and would change it.
fn toml_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            ' '..='~' => out.push(c),
            c if (c as u32) <= 0xffff => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out + "\""
}

/// How one agent is told to start this program as its MCP server.
#[derive(Debug, Clone, PartialEq)]
struct AgentSetup {
    /// The name on the command line.
    agent: &'static str,
    /// The agent's own name.
    name: &'static str,
    /// The agent's own command that adds a server, where its documentation gives one.
    command: Option<String>,
    /// Why `command` may do harm with this path (see `CMD_READS`), or None.
    command_note: Option<String>,
    /// The agent's settings file, as its documentation names it.
    file: Option<&'static str>,
    /// What to write into that file.
    snippet: Option<String>,
    /// What else a person should know. Printed, and not in the JSON.
    notes: &'static [&'static str],
}

/// The setup of `agent`, or of every agent, with `exe` as the program to start.
fn setups(agent: Option<&str>, exe: &Path, shell: Shell) -> Result<Vec<AgentSetup>, String> {
    if let Some(asked) = agent
        && !SETUP_AGENTS.iter().any(|(known, _)| *known == asked)
    {
        let known = SETUP_AGENTS.map(|(known, _)| known).join(", ");
        return Err(format!("no setup for {asked:?}; pick one of: {known}"));
    }
    // A settings file is text: a path that is not Unicode cannot be written into it as it is.
    let path = exe.to_str().ok_or_else(|| {
        format!("this program's path is not valid Unicode, so no agent's settings can name it: {}", exe.display())
    })?;
    let word = shell.quote(path);
    // In ASCII, like the TOML: see `toml_string`.
    let json = ascii_json(&Value::String(path.to_string()));
    let entry = |nth: usize, command, file, snippet, notes| {
        let (agent, name) = SETUP_AGENTS[nth];
        AgentSetup { agent, name, command, command_note: None, file, snippet, notes }
    };
    // Claude Code and Cursor take the same block.
    let mcp_json = format!(
        "{{\n  \"mcpServers\": {{\n    \"skynet\": {{\n      \"type\": \"stdio\",\n      \"command\": {json},\n      \
         \"args\": [\"mcp\"]\n    }}\n  }}\n}}\n"
    );
    let mut list = vec![
        entry(
            0,
            Some(format!("claude mcp add --scope user skynet -- {word} mcp")),
            None,
            None,
            &["\"--scope user\" is for all your projects. Without it Claude Code adds SkyNet for the current folder only."],
        ),
        entry(
            1,
            Some(format!("codex mcp add skynet -- {word} mcp")),
            Some("~/.codex/config.toml"),
            Some(format!(
                "[mcp_servers.skynet]\ncommand = {}\nargs = [\"mcp\"]\ntool_timeout_sec = {CODEX_TOOL_TIMEOUT_S}\n",
                toml_string(path)
            )),
            &[
                "The ChatGPT desktop app and Codex's IDE extension read the same file. With CODEX_HOME set, it is \
                 config.toml in that folder.",
                "The command does not write tool_timeout_sec: add that line yourself. Without it Codex ends a tool call \
                 after 60 seconds, and some of SkyNet's take longer.",
            ],
        ),
        entry(
            2,
            None,
            Some("~/.config/muse/settings.json"),
            Some(format!(
                "{{\n  \"schema_version\": 1,\n  \"mcp_servers\": {{\n    \"skynet\": {{\n      \"transport\": \"stdio\",\n      \
                 \"command\": {json},\n      \"args\": [\"mcp\"],\n      \"mode\": \"optional\"\n    }}\n  }}\n}}\n"
            )),
            &[
                "Meta's documentation does not say where this file is on Windows. With XDG_CONFIG_HOME set it is \
                 $XDG_CONFIG_HOME/muse/settings.json.",
                "In a file that is there already, keep what it has and add \"skynet\" to its \"mcp_servers\".",
            ],
        ),
        entry(
            3,
            None,
            Some(".cursor/mcp.json"),
            Some(mcp_json.clone()),
            &[
                "That file is in a project's folder. For every project it is ~/.cursor/mcp.json.",
                "In a file that is there already, keep what it has and add \"skynet\" to its \"mcpServers\".",
            ],
        ),
    ];
    list[0].command_note = command_note("claude", path, shell);
    list[1].command_note = command_note("codex", path, shell);
    if list[0].command_note.is_some() {
        // The file Claude Code's documentation has people write themselves. It
        // says of the one behind `--scope user`, ~/.claude.json, not to.
        list[0].file = Some(".mcp.json");
        list[0].snippet = Some(mcp_json);
        list[0].notes = &[
            "\"--scope user\" is for all your projects. .mcp.json is in one project's folder, for that project, and Claude \
             Code asks you once before it uses it.",
            "In a file that is there already, keep what it has and add \"skynet\" to its \"mcpServers\".",
        ];
    }
    list.retain(|s| agent.is_none_or(|asked| asked == s.agent));
    Ok(list)
}

fn setup_text(list: &[AgentSetup], shell: Shell) -> String {
    let mut out = String::from(
        "How to connect an agent on this computer to SkyNet. This changes no file and starts no program: it only prints.\n",
    );
    for s in list {
        out.push_str(&format!("\n{} (skynet-brain mcp setup {})\n", s.name, s.agent));
        // In front of the line, so that it is read before the line is copied.
        if let Some(note) = &s.command_note {
            out.push_str(&format!("  {note}\n"));
        }
        if let Some(command) = &s.command {
            out.push_str(&format!("  Run in {}:\n    {command}\n", shell.name()));
            // The settings blocks are ASCII; a command line cannot be.
            if shell == Shell::PowerShell && !command.is_ascii() {
                out.push_str(
                    "  Copy that line from this window. Sent through a pipe or into a file, PowerShell may change its \
                     characters that are not ASCII.\n",
                );
            }
        }
        if let (Some(file), Some(snippet)) = (s.file, &s.snippet) {
            let lead = if s.command.is_some() { "Or write into" } else { "Write into" };
            out.push_str(&format!("  {lead} {file}:\n"));
            for line in snippet.lines() {
                out.push_str(&format!("    {line}\n"));
            }
        }
        for note in s.notes {
            out.push_str(&format!("  {note}\n"));
        }
    }
    out.push_str(&format!("\nWhat each agent can and cannot do, and how to check that it is connected:\n{SETUP_PAGE}"));
    out
}

/// `mcp setup [AGENT]`: what to run, or to write into the agent's settings,
/// so that an agent on this computer starts `exe` (this program) as its MCP
/// server: for `agent`, or for every agent in `SETUP_AGENTS`. It is text
/// and nothing else: no file is read or written and no program is started.
pub fn mcp_setup(agent: Option<&str>, exe: &Path) -> Result<String, String> {
    Ok(setup_text(&setups(agent, exe, Shell::HERE)?, Shell::HERE))
}

/// `mcp setup [AGENT] --json`: the same for a program, as one line of ASCII:
/// a list with one object per agent (one object when an agent is named), each
/// with `agent`, `command`, `command_note`, `file` and `snippet`. The last four
/// are a string, or null where the agent has none. With a `command_note` (the
/// command line is not safe with this path, and why) `command` is null, and
/// `file` and `snippet` are there. The SkyNet app's Settings read this: keep
/// the shape.
pub fn mcp_setup_json(agent: Option<&str>, exe: &Path) -> Result<String, String> {
    Ok(setup_json(&setups(agent, exe, Shell::HERE)?))
}

fn setup_json(list: &[AgentSetup]) -> String {
    let list: Vec<Value> = list
        .iter()
        .map(|s| {
            let command = s.command.as_ref().filter(|_| s.command_note.is_none());
            json!({"agent": s.agent, "command": command, "command_note": s.command_note, "file": s.file, "snippet": s.snippet})
        })
        .collect();
    ascii_json(&Value::Array(list))
}

/// `skynet-brain mcp setup [AGENT] [--json]`, with `exe` as this program's
/// own path. 0: printed. 2: an agent it does not know, or an argument it
/// does not take.
pub fn mcp_setup_command(args: &[String], exe: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let (mut agent, mut json_out) = (None, false);
    for arg in args {
        match arg.as_str() {
            "--help" | "-h" => {
                let _ = writeln!(out, "{SETUP_USAGE}");
                return 0;
            }
            "--json" => json_out = true,
            name if !name.starts_with('-') && agent.is_none() => agent = Some(name),
            other => {
                let _ = writeln!(err, "mcp setup does not take {other:?}\n{SETUP_USAGE}");
                return 2;
            }
        }
    }
    let printed = if json_out { mcp_setup_json(agent, exe) } else { mcp_setup(agent, exe) };
    match printed {
        Ok(text) => {
            let _ = writeln!(out, "{text}");
            0
        }
        Err(e) => {
            let _ = writeln!(err, "{e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ------------------------------------------------------------ mcp setup

    /// Where the installer puts this program for a made-up person.
    const INSTALLED: &str = r"C:\Users\ana\AppData\Local\Programs\SkyNet\skynet-brain.exe";

    /// What PowerShell passes for a word in double quotes. A backtick keeps
    /// the character after it. A `$` or a quote without one would be read
    /// instead of kept, and a backtick before anything else may be a code
    /// for another character.
    fn powershell_reads(word: &str) -> String {
        let inner = word
            .strip_prefix('"')
            .and_then(|w| w.strip_suffix('"'))
            .unwrap_or_else(|| panic!("not in double quotes: {word}"));
        let special = |c: char| matches!(c, '`' | '$' | '"' | '\u{201c}' | '\u{201d}' | '\u{201e}');
        let (mut out, mut chars) = (String::new(), inner.chars());
        while let Some(c) = chars.next() {
            match c {
                '`' => match chars.next() {
                    Some(kept) if special(kept) => out.push(kept),
                    other => panic!("a backtick before {other:?} in {word}"),
                },
                c if special(c) => panic!("PowerShell would read {c:?} in {word}"),
                c => out.push(c),
            }
        }
        out
    }

    /// What a POSIX shell passes for a word made of parts in single quotes
    /// with `\'` between them.
    fn posix_reads(word: &str) -> String {
        let (mut out, mut rest) = (String::new(), word);
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix(r"\'") {
                out.push('\'');
                rest = after;
                continue;
            }
            let quoted = rest.strip_prefix('\'').unwrap_or_else(|| panic!("text outside quotes in {word}"));
            let end = quoted.find('\'').unwrap_or_else(|| panic!("a quote is left open in {word}"));
            out.push_str(&quoted[..end]);
            rest = &quoted[end + 1..];
        }
        out
    }

    fn setup_of<'a>(list: &'a [AgentSetup], agent: &str) -> &'a AgentSetup {
        list.iter().find(|s| s.agent == agent).unwrap_or_else(|| panic!("no setup for {agent}"))
    }

    #[test]
    fn setup_prints_this_programs_own_path_for_every_agent() {
        let exe = Path::new(INSTALLED);
        let doubled = INSTALLED.replace('\\', r"\\");
        // The lines of a Windows install, as PowerShell and each agent's file take them.
        let list = setups(None, exe, Shell::PowerShell).unwrap();
        assert_eq!(list.iter().map(|s| (s.agent, s.name)).collect::<Vec<_>>(), SETUP_AGENTS);
        let claude = setup_of(&list, "claude-code");
        assert_eq!(claude.command, Some(format!("claude mcp add --scope user skynet -- \"{INSTALLED}\" mcp")));
        assert_eq!((claude.file, &claude.snippet), (None, &None));
        let codex = setup_of(&list, "codex");
        assert_eq!(codex.command, Some(format!("codex mcp add skynet -- \"{INSTALLED}\" mcp")));
        assert_eq!(codex.file, Some("~/.codex/config.toml"));
        assert_eq!(
            codex.snippet,
            Some(format!("[mcp_servers.skynet]\ncommand = \"{doubled}\"\nargs = [\"mcp\"]\ntool_timeout_sec = 300\n"))
        );
        let muse = setup_of(&list, "muse-code");
        assert_eq!((&muse.command, muse.file), (&None, Some("~/.config/muse/settings.json")));
        assert_eq!(
            serde_json::from_str::<Value>(muse.snippet.as_deref().unwrap()).unwrap(),
            json!({"schema_version": 1, "mcp_servers": {"skynet": {
                "transport": "stdio", "command": INSTALLED, "args": ["mcp"], "mode": "optional"}}})
        );
        let cursor = setup_of(&list, "cursor");
        assert_eq!((&cursor.command, cursor.file), (&None, Some(".cursor/mcp.json")));
        assert_eq!(
            serde_json::from_str::<Value>(cursor.snippet.as_deref().unwrap()).unwrap(),
            json!({"mcpServers": {"skynet": {"type": "stdio", "command": INSTALLED, "args": ["mcp"]}}})
        );

        // What a person reads: every agent by its name, with its command and its file.
        let text = mcp_setup(None, exe).unwrap();
        let here = setups(None, exe, Shell::HERE).unwrap();
        assert!(text.contains("changes no file and starts no program"), "{text}");
        for s in &here {
            assert!(text.contains(&format!("{} (skynet-brain mcp setup {})", s.name, s.agent)), "{}: {text}", s.agent);
            if let Some(command) = &s.command {
                assert!(text.lines().any(|l| l.trim() == command), "{command}\n{text}");
            }
            if let (Some(file), Some(snippet)) = (s.file, &s.snippet) {
                assert!(text.contains(&format!(" {file}")), "{file}\n{text}");
                for line in snippet.lines() {
                    assert!(text.lines().any(|l| l.trim_start() == line.trim_start()), "{line}\n{text}");
                }
            }
        }
        assert!(text.contains(&doubled) && text.contains(INSTALLED), "{text}");
        assert!(text.ends_with("/docs/other-agents.md"), "where the rest is said: {text}");

        // One agent alone: its own part, and nothing of the others.
        for (agent, name) in SETUP_AGENTS {
            let one = mcp_setup(Some(agent), exe).unwrap();
            assert!(one.contains(INSTALLED) || one.contains(&doubled), "{agent}: {one}");
            for (other, other_name) in SETUP_AGENTS {
                assert_eq!(one.contains(&format!("mcp setup {other})")), other == agent, "{agent}: {one}");
                assert_eq!(one.contains(&format!("{other_name} (")), other == agent, "{name}: {one}");
            }
        }
        let codex_alone = mcp_setup(Some("codex"), exe).unwrap();
        assert!(!codex_alone.contains("claude mcp add") && !codex_alone.contains("mcpServers"), "{codex_alone}");
        // The ChatGPT desktop app reads Codex's file, and Meta names no place for Windows.
        assert!(codex_alone.contains("ChatGPT desktop app"), "{codex_alone}");
        let muse_alone = mcp_setup(Some("muse-code"), exe).unwrap();
        assert!(muse_alone.contains("does not say where this file is on Windows"), "{muse_alone}");
        assert!(!muse_alone.contains("muse mcp add"), "Meta documents no flags for it: {muse_alone}");
    }

    #[test]
    fn a_path_with_spaces_quotes_and_backslashes_is_written_right_for_each_format() {
        // A Windows path never holds a double quote; a path elsewhere may.
        for path in [
            INSTALLED,
            r"C:\Program Files\Sky Net\skynet-brain.exe",
            r"C:\Users\a\O'Brien\it's here\skynet-brain.exe",
            r#"/opt/sky net/a "quoted" dir/back\slash/skynet-brain"#,
            r"C:\Users\a$b\$env:TEMP\$(whoami)\back`tick\`n\skynet-brain.exe",
            "C:\\Users\\a\\J\u{fc}rgen \u{201c}J\u{201d} \u{201e}x \u{2018}y\u{2019}\\skynet-brain.exe",
            "/opt/\u{65e5}\u{672c}\u{8a9e} \u{1f600}/skynet-brain",
            r"\\server\share\Sky Net\skynet-brain.exe",
            r"C:\Users\R&D\AppData\Local\Programs\SkyNet\skynet-brain.exe",
            r"C:\Users\%OS%\skynet-brain.exe",
            "/tmp/a\ttab and a\u{7f}delete/skynet-brain",
        ] {
            let exe = Path::new(path);
            for shell in [Shell::PowerShell, Shell::Posix] {
                let list = setups(None, exe, shell).unwrap();
                // Codex's TOML. The brain's own TOML reader takes one name in a header.
                let toml = setup_of(&list, "codex").snippet.clone().unwrap();
                assert!(toml.starts_with("[mcp_servers.skynet]\n"), "{toml}");
                let read = crate::toml::parse(&toml.replacen("[mcp_servers.skynet]", "[skynet]", 1)).unwrap();
                assert_eq!(
                    Value::Object(read),
                    json!({"skynet": {"command": path, "args": ["mcp"], "tool_timeout_sec": 300}}),
                    "{toml}"
                );
                // Muse Code's and Cursor's JSON.
                let muse: Value = serde_json::from_str(setup_of(&list, "muse-code").snippet.as_deref().unwrap()).unwrap();
                assert_eq!(muse["mcp_servers"]["skynet"]["command"], json!(path));
                let cursor: Value = serde_json::from_str(setup_of(&list, "cursor").snippet.as_deref().unwrap()).unwrap();
                assert_eq!(cursor["mcpServers"]["skynet"]["command"], json!(path));
                // What goes into a settings file is ASCII, whatever the path holds:
                // a pipe or a file keeps it whole in any code page.
                for s in &list {
                    assert!(s.snippet.as_deref().is_none_or(str::is_ascii), "{}: {:?}", s.agent, s.snippet);
                }
                // The command lines: the path is one word, and the shell changes nothing in it.
                for (agent, before) in
                    [("claude-code", "claude mcp add --scope user skynet -- "), ("codex", "codex mcp add skynet -- ")]
                {
                    let line = setup_of(&list, agent).command.clone().unwrap();
                    let word = line
                        .strip_prefix(before)
                        .and_then(|l| l.strip_suffix(" mcp"))
                        .unwrap_or_else(|| panic!("{agent}: {line}"));
                    let passed = match shell {
                        Shell::PowerShell => powershell_reads(word),
                        Shell::Posix => posix_reads(word),
                    };
                    assert_eq!(passed, path, "{shell:?}: {line}");
                }
            }
            // And through `--json`: the same strings after one more reading.
            let all: Value = serde_json::from_str(&mcp_setup_json(None, exe).unwrap()).unwrap();
            let here = setups(None, exe, Shell::HERE).unwrap();
            for (told, s) in all.as_array().unwrap().iter().zip(&here) {
                if told["command_note"].is_null() {
                    assert_eq!(told["command"], json!(s.command), "{path}");
                } else {
                    assert!(told["command"].is_null(), "{path}: {told}");
                }
                assert_eq!(told["snippet"], json!(s.snippet), "{path}");
            }
        }
        // The two model shells above read what they should.
        assert_eq!(powershell_reads("\"a`$b``c`\"d\""), "a$b`c\"d");
        assert_eq!(posix_reads(r"'it'\''s'"), "it's");
    }

    /// A settings block is written in ASCII. A command line cannot be, so
    /// there a path with other characters comes with a word of warning.
    #[test]
    fn a_path_outside_ascii_is_whole_in_the_blocks_and_flagged_at_the_command_lines() {
        let path = "C:\\Users\\a\\J\u{fc}rgen \u{1f600}\\skynet-brain.exe";
        let text = setup_text(&setups(None, Path::new(path), Shell::PowerShell).unwrap(), Shell::PowerShell);
        assert!(text.contains(r#"command = "C:\\Users\\a\\J\u00fcrgen \U0001f600\\skynet-brain.exe""#), "{text}");
        assert!(text.contains(r#""command": "C:\\Users\\a\\J\u00fcrgen \ud83d\ude00\\skynet-brain.exe","#), "{text}");
        assert_eq!(text.matches("Copy that line from this window.").count(), 2, "once for each command line: {text}");
        // A plain path has no such line, and neither has a command line for a POSIX shell.
        let plain = setup_text(&setups(None, Path::new(INSTALLED), Shell::PowerShell).unwrap(), Shell::PowerShell);
        assert!(!plain.contains("Copy that line"), "{plain}");
        let posix = setup_text(&setups(None, Path::new(path), Shell::Posix).unwrap(), Shell::Posix);
        assert!(!posix.contains("Copy that line"), "{posix}");
        // Codex's other place for its file is named.
        assert!(plain.contains("With CODEX_HOME set, it is config.toml in that folder."), "{plain}");
    }

    /// Where `claude` or `codex` is a batch file (npm installs one), cmd reads
    /// the line once more after PowerShell, and there a path may be cut, changed
    /// or run. Such a path comes with a warning and a way without a command line.
    #[test]
    fn a_path_that_cmd_would_read_as_more_than_a_path_is_flagged() {
        let blocks = |list: &[AgentSetup]| -> Value { serde_json::from_str(&setup_json(list)).unwrap() };
        for special in ["R&D", "a|b", "a<b", "a>b", "a^b", "%OS%", "a!b", "with a space & more"] {
            let path = format!(r"C:\Users\{special}\skynet-brain.exe");
            let list = setups(None, Path::new(&path), Shell::PowerShell).unwrap();
            let text = setup_text(&list, Shell::PowerShell);
            for agent in ["claude", "codex"] {
                let warning = format!("Do not run the command line where `{agent}` is a .cmd file");
                assert_eq!(text.matches(&warning).count(), 1, "{path}: {text}");
                assert!(text.find(&warning) < text.find(&format!("{agent} mcp add ")), "read before the line is copied: {text}");
            }
            // For a program: no command to run, the reason, and a block for a file instead.
            let told = blocks(&list);
            for nth in [0, 1] {
                assert!(told[nth]["command"].is_null(), "{path}: {told}");
                assert!(told[nth]["command_note"].as_str().is_some_and(|n| n.contains(".cmd file")), "{path}: {told}");
                assert!(told[nth]["file"].is_string() && told[nth]["snippet"].is_string(), "{path}: {told}");
            }
            assert!(told[2]["command_note"].is_null() && told[3]["command_note"].is_null(), "{told}");
            // Claude Code's file is the one its documentation shows for a server written by hand.
            assert_eq!(told[0]["file"], ".mcp.json");
            let claude: Value = serde_json::from_str(told[0]["snippet"].as_str().unwrap()).unwrap();
            assert_eq!(claude, json!({"mcpServers": {"skynet": {"type": "stdio", "command": path, "args": ["mcp"]}}}));
            assert!(text.contains("Or write into .mcp.json:"), "{text}");
            // A POSIX shell hands the word on as it is.
            let posix = setups(None, Path::new(&path), Shell::Posix).unwrap();
            assert!(!setup_text(&posix, Shell::Posix).contains(".cmd"), "{path}");
            assert!(blocks(&posix)[0]["command"].is_string(), "{path}");
        }
        // An ordinary path, also with a space or a bracket, needs none of it.
        for path in [INSTALLED, r"C:\Program Files (x86)\Sky Net\skynet-brain.exe"] {
            let list = setups(None, Path::new(path), Shell::PowerShell).unwrap();
            let text = setup_text(&list, Shell::PowerShell);
            assert!(!text.contains(".cmd file") && !text.contains(".mcp.json"), "{text}");
            let told = blocks(&list);
            assert!(told[0]["command"].is_string() && told[1]["command"].is_string(), "{told}");
            assert!(told.as_array().unwrap().iter().all(|o| o["command_note"].is_null()), "{told}");
        }
    }

    /// The page shows the blocks for `INSTALLED`. They are what this program prints for it.
    #[test]
    fn the_agents_page_shows_what_setup_prints() {
        let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/other-agents.md");
        let page = std::fs::read_to_string(page).unwrap().replace("\r\n", "\n");
        for s in setups(None, Path::new(INSTALLED), Shell::PowerShell).unwrap() {
            let section = page.split("\n## ").find(|part| part.starts_with(s.name)).unwrap_or_else(|| panic!("{}", s.name));
            if let Some(command) = &s.command {
                assert!(section.contains(&format!("```powershell\n{command}\n```")), "{command}\n{section}");
            }
            if let (Some(file), Some(snippet)) = (s.file, &s.snippet) {
                let kind = if file.ends_with(".toml") { "toml" } else { "json" };
                assert!(section.contains(&format!("```{kind}\n{snippet}```")), "{snippet}\n{section}");
                assert!(section.contains(&format!("`{file}`")), "{file}\n{section}");
            }
        }
    }

    #[test]
    fn setup_json_is_a_list_with_the_same_five_keys_for_every_agent() {
        let exe = Path::new(INSTALLED);
        let text = mcp_setup_json(None, exe).unwrap();
        assert!(text.is_ascii() && !text.contains('\n'), "one line a program can read in any code page: {text}");
        let all: Value = serde_json::from_str(&text).unwrap();
        let list = all.as_array().unwrap();
        assert_eq!(
            list.iter().map(|o| o["agent"].as_str().unwrap()).collect::<Vec<_>>(),
            SETUP_AGENTS.map(|(agent, _)| agent)
        );
        for o in list {
            let mut keys: Vec<&str> = o.as_object().unwrap().keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, ["agent", "command", "command_note", "file", "snippet"], "{o}");
            for key in ["command", "command_note", "file", "snippet"] {
                assert!(o[key].is_string() || o[key].is_null(), "{key}: {o}");
            }
            assert_eq!(o["file"].is_null(), o["snippet"].is_null(), "a file comes with what to put into it: {o}");
            assert!(o["command"].is_string() || o["file"].is_string(), "each agent has a way in: {o}");
        }
        // Which agent has a command of its own, and which a file.
        let ways: Vec<(bool, bool)> = list.iter().map(|o| (o["command"].is_string(), o["file"].is_string())).collect();
        assert_eq!(ways, [(true, false), (true, true), (false, true), (false, true)]);
        // One agent: the same list, with that one in it.
        let one: Value = serde_json::from_str(&mcp_setup_json(Some("muse-code"), exe).unwrap()).unwrap();
        assert_eq!(one, json!([list[2]]));
        // A name that is not ASCII stays whole.
        let path = "C:\\Users\\a\\J\u{fc}rgen\\skynet-brain.exe";
        let text = mcp_setup_json(Some("cursor"), Path::new(path)).unwrap();
        assert!(text.is_ascii(), "{text}");
        let told: Value = serde_json::from_str(&text).unwrap();
        let snippet: Value = serde_json::from_str(told[0]["snippet"].as_str().unwrap()).unwrap();
        assert_eq!(snippet["mcpServers"]["skynet"]["command"], json!(path));
    }

    #[test]
    fn an_unknown_agent_lists_the_known_ones() {
        let exe = Path::new(INSTALLED);
        let want = "no setup for \"copilot\"; pick one of: claude-code, codex, muse-code, cursor";
        assert_eq!(mcp_setup(Some("copilot"), exe).unwrap_err(), want);
        assert_eq!(mcp_setup_json(Some("copilot"), exe).unwrap_err(), want);
        // A name is taken as written: no guess at what was meant.
        for near in ["Claude-Code", "claude", "muse", " codex", ""] {
            let e = mcp_setup(Some(near), exe).unwrap_err();
            assert!(e.ends_with("pick one of: claude-code, codex, muse-code, cursor"), "{near:?}: {e}");
        }
        // On the command line: the error and nothing else.
        let (mut out, mut err) = (vec![], vec![]);
        assert_eq!(mcp_setup_command(&["copilot".to_string()], exe, &mut out, &mut err), 2);
        assert_eq!((String::from_utf8(out).unwrap().as_str(), String::from_utf8(err).unwrap().trim()), ("", want));
    }

    #[test]
    fn setup_takes_one_agent_and_the_json_flag_and_nothing_else() {
        let exe = Path::new(INSTALLED);
        let run = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let (mut out, mut err) = (vec![], vec![]);
            let code = mcp_setup_command(&args, exe, &mut out, &mut err);
            (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
        };
        assert_eq!(run(&[]), (0, format!("{}\n", mcp_setup(None, exe).unwrap()), String::new()));
        assert_eq!(run(&["codex"]), (0, format!("{}\n", mcp_setup(Some("codex"), exe).unwrap()), String::new()));
        assert_eq!(run(&["--json"]), (0, format!("{}\n", mcp_setup_json(None, exe).unwrap()), String::new()));
        let one = (0, format!("{}\n", mcp_setup_json(Some("codex"), exe).unwrap()), String::new());
        assert_eq!(run(&["codex", "--json"]), one);
        assert_eq!(run(&["--json", "codex"]), one, "the flag may come first");
        for bad in [&["codex", "cursor"][..], &["--jsn"], &["codex", "--http", "127.0.0.1:1"], &["--json", "--json", "-x"]] {
            let (code, out, err) = run(bad);
            assert_eq!((code, out.as_str()), (2, ""), "{bad:?}");
            assert!(err.contains(SETUP_USAGE), "{bad:?}: {err}");
        }
        for help in ["--help", "-h"] {
            assert_eq!(run(&[help]), (0, format!("{SETUP_USAGE}\n"), String::new()));
        }
    }

    /// A path that is not Unicode cannot be written into JSON or TOML as it is:
    /// an error, never a path that is nearly this program's.
    #[test]
    fn a_path_that_is_not_unicode_is_an_error() {
        #[cfg(windows)]
        let exe = {
            use std::os::windows::ffi::OsStringExt;
            let mut wide: Vec<u16> = r"C:\SkyNet\".encode_utf16().collect();
            wide.push(0xd800);
            wide.extend(r"\skynet-brain.exe".encode_utf16());
            PathBuf::from(std::ffi::OsString::from_wide(&wide))
        };
        #[cfg(unix)]
        let exe = {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(b"/opt/sky\xffnet/skynet-brain"))
        };
        for agent in [None, Some("codex")] {
            let e = mcp_setup(agent, &exe).unwrap_err();
            assert!(e.starts_with("this program's path is not valid Unicode"), "{e}");
            assert_eq!(mcp_setup_json(agent, &exe).unwrap_err(), e);
        }
    }

    #[test]
    fn timing_table_like_python() {
        let ev = json!({"type": "timing", "turn": 1, "index": 2, "command": "click 10 20", "frame_t": 1.0,
                        "request_t": 1.1, "headers_t": null, "line_start_t": 1.5, "line_done_t": 1.6,
                        "dispatched_t": 1.65, "app_response_t": null, "feedback_t": null});
        let t = Timing::from_event(&ev);
        let c = t.clocks();
        assert_eq!(c[0], Some(100.0));
        assert_eq!(c[1], None, "no headers mark");
        assert_eq!(c[2], Some(400.0), "inference from the request when no headers");
        assert_eq!(c[7], Some(650.0));
        let table = timing_table(&[t]);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines[0], "    #  command                               obs    net    inf   line   disp    app     fb  total");
        assert_eq!(lines[2], "1.2    click 10 20                           100      -    400    100     50      -      -    650");
    }

    #[test]
    fn the_apps_saved_voice_is_read_and_never_guessed() {
        let dir = std::env::temp_dir().join(format!("skynet-appvoice-{}", crate::ids::hex128()));
        std::fs::create_dir_all(dir.join("a-folder")).unwrap();
        let path = dir.join("settings.json");
        assert_eq!(app_voice(&path), AppVoice::NoSettings);
        for (text, want) in [
            ("{\"stt\": \" parakeet:v3 \"}", AppVoice::Saved("parakeet:v3".into())),
            ("\u{feff}{\"mode\": \"dry-run\", \"stt\": \"\"}", AppVoice::Saved(String::new())),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(app_voice(&path), want, "{text:?}");
        }
        for (text, why) in [
            ("", "is not valid JSON"),
            ("nonsense", "is not valid JSON"),
            ("[]", "does not say which voice the app uses"),
            ("{}", "does not say which voice the app uses"),
            ("{\"stt\": null}", "does not say which voice the app uses"),
            ("{\"stt\": [\"x\"]}", "does not say which voice the app uses"),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(app_voice(&path), AppVoice::Unknown { path: path.clone(), why: why.into() }, "{text:?}");
        }
        // Something there that is not a file to read.
        let folder = dir.join("a-folder");
        assert!(matches!(app_voice(&folder), AppVoice::Unknown { why, .. } if why.starts_with("cannot be read: ")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn live_needs_the_word_live() {
        let mut sink = vec![];
        assert!(confirm_live(&mut "live\n".as_bytes(), &mut sink).is_ok());
        assert_eq!(confirm_live(&mut "yes\n".as_bytes(), &mut sink).unwrap_err(), "aborted");
        assert!(confirm_live(&mut "".as_bytes(), &mut sink).unwrap_err().contains("--yes-live"));
    }

    #[test]
    fn replay_reads_python_run_logs() {
        let dir = std::env::temp_dir().join(format!("skynet-replay-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("run.jsonl");
        std::fs::write(
            &path,
            "\u{feff}{\"type\": \"session\", \"provider\": \"fake:demo\", \"decider\": \"fake\", \"live\": false}\n\
             {\"type\": \"turn\", \"t\": 0.5, \"turn\": 1, \"frame_seq\": 3}\n\
             {\"type\": \"turn_done\", \"text\": \"click 1 2\\n\\ndone\"}\n\
             {\"type\": \"run_done\", \"t\": 1.25, \"status\": \"done\", \"summary\": \"ok\"}\n{\"type\": \"tur",
        )
        .unwrap();
        let (mut out, mut err) = (vec![], vec![]);
        assert_eq!(replay(&dir, &mut out, &mut err), 1, "incomplete");
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("session: provider=fake:demo decider=fake live=False"), "{out}");
        assert!(out.contains("[  0.500] turn 1 frame #3"));
        assert!(out.contains("           | click 1 2\n           | done"));
        assert!(out.contains("[  1.250] done: ok"));
        assert!(String::from_utf8(err).unwrap().contains("line 5: invalid JSON record at the end of the log"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn notes_round_trip() {
        let mut cfg = Config::default();
        let dir = std::env::temp_dir().join(format!("skynet-notes-{}", crate::ids::hex128()));
        cfg.data_dir = dir.to_string_lossy().into_owned();
        let (mut out, mut err) = (vec![], vec![]);
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(notes(&cfg, &args(&["add", "Mail", "Sign emails with Best, Sam"]), false, &mut out, &mut err), 0);
        assert_eq!(notes(&cfg, &args(&["remove", "Nope"]), false, &mut out, &mut err), 1);
        let mut j = vec![];
        assert_eq!(notes(&cfg, &args(&["list"]), true, &mut j, &mut err), 0);
        let v: Value = serde_json::from_slice(&j).unwrap();
        assert_eq!(v["apps"]["Mail"], json!(["Sign emails with Best, Sam"]));
        assert_eq!(v["enabled"], true);
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("Mail: 1 of 5 notes\nno notes for Nope"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
