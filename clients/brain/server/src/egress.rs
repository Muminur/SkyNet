//! Which providers and deciders a caller may pick (`safety/egress.py`).
//!
//! A client names the Live provider (`live.start`), and an MCP caller may
//! name a provider or a decider for a task. Both choose where screen frames
//! and the microphone go, so the brain checks them against the user's own
//! configuration instead of taking the caller's word:
//!
//! - the spec the brain itself runs with (`provider`, `decider`,
//!   `live_provider`);
//! - the specs in `allowed_providers` / `allowed_deciders` (user config or
//!   environment only: a working-directory config cannot add any). An entry
//!   without a model (`openrouter`) allows any model of that vendor, and `*`
//!   allows any spec;
//! - local ones that send nothing off this computer: the offline deciders,
//!   the scripted `fake` provider, and self-hosted servers whose configured
//!   address is loopback.
//!
//! Anything else is refused with a message that says what is allowed. It is
//! never replaced by another backend.

use crate::Config;
use crate::config::{is_loopback, parse_url, split_spec};

const OFFLINE_DECIDERS: &[&str] = &["local", "heuristic", "none", "fake"];
const OFFLINE_PROVIDERS: &[&str] = &["fake"];
const SELF_HOSTED: &[&str] = &["openai-compatible", "ollama", "lmstudio", "vllm", "nemotron"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Provider,
    Decider,
    LiveProvider,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Provider => "provider",
            Kind::Decider => "decider",
            Kind::LiveProvider => "live provider",
        }
    }
}

fn loopback_server(cfg: &Config, vendor: &str) -> bool {
    let Ok(mut url) = cfg.base_url(vendor) else { return false };
    if url.is_empty() && vendor == "nemotron" {
        url = "http://127.0.0.1:8000/v1".into(); // the Nemotron decider's default
    }
    parse_url(&url).is_ok_and(|u| is_loopback(&u.host))
}

/// True when `spec` keeps everything on this computer.
pub fn is_local(kind: Kind, spec: &str, cfg: &Config) -> bool {
    let (vendor, rest) = split_spec(spec);
    if kind == Kind::Decider {
        if OFFLINE_DECIDERS.contains(&vendor.as_str()) {
            return true;
        }
        if vendor == "structured" {
            return !rest.is_empty() && is_local(Kind::Provider, &rest, cfg);
        }
        return SELF_HOSTED.contains(&vendor.as_str()) && loopback_server(cfg, &vendor);
    }
    if OFFLINE_PROVIDERS.contains(&vendor.as_str()) {
        return true;
    }
    SELF_HOSTED.contains(&vendor.as_str()) && loopback_server(cfg, &vendor)
}

fn same(spec: &str, allowed: &str) -> bool {
    if allowed.trim() == "*" {
        return true;
    }
    let (vendor, rest) = split_spec(spec);
    let (a_vendor, a_rest) = split_spec(allowed);
    if a_vendor.is_empty() || vendor != a_vendor {
        return false;
    }
    a_rest.is_empty() || rest == a_rest
}

/// The specs the user chose for `kind`.
pub fn configured(kind: Kind, cfg: &Config) -> Vec<String> {
    let (first, rest) = match kind {
        Kind::Decider => (&cfg.decider, &cfg.allowed_deciders),
        Kind::LiveProvider => (&cfg.live_provider, &cfg.allowed_providers),
        Kind::Provider => (&cfg.provider, &cfg.allowed_providers),
    };
    std::iter::once(first).chain(rest).filter(|s| !s.trim().is_empty()).cloned().collect()
}

/// `spec` (trimmed) if the user configured it or it is local, else why not.
pub fn check(kind: Kind, spec: &str, cfg: &Config) -> Result<String, String> {
    let label = kind.label();
    if spec.trim().is_empty() || spec.chars().count() > 256 {
        return Err(format!("invalid {label}"));
    }
    let spec = spec.trim();
    let allowed = configured(kind, cfg);
    if allowed.iter().any(|a| same(spec, a)) || is_local(kind, spec, cfg) {
        return Ok(spec.to_string());
    }
    let setting = if kind == Kind::Decider { "allowed_deciders" } else { "allowed_providers" };
    let names: Vec<String> = allowed.iter().map(|a| skynet_pycompat::text::repr(a)).collect();
    Err(format!(
        "{label} {} is not allowed: a caller can choose only {} (add others to {setting} in your config) or one that \
         stays on this computer",
        skynet_pycompat::text::repr(spec),
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_allowed_and_local_specs_only() {
        let mut cfg = Config { live_provider: "gemini-live:gemini-4-live".into(), ..Config::default() };
        assert!(check(Kind::LiveProvider, "gemini-live:gemini-4-live", &cfg).is_ok());
        assert!(check(Kind::LiveProvider, " fake:fixture ", &cfg).is_ok_and(|s| s == "fake:fixture"));
        let e = check(Kind::LiveProvider, "openai-realtime:gpt-realtime-2.1", &cfg).unwrap_err();
        assert_eq!(
            e,
            "live provider 'openai-realtime:gpt-realtime-2.1' is not allowed: a caller can choose only \
             'gemini-live:gemini-4-live' (add others to allowed_providers in your config) or one that stays on this \
             computer"
        );
        cfg.allowed_providers = vec!["openai-realtime".into()];
        assert!(check(Kind::LiveProvider, "openai-realtime:gpt-realtime-2.1", &cfg).is_ok());
        assert!(check(Kind::LiveProvider, "", &cfg).is_err());
        cfg.allowed_providers = vec!["*".into()];
        assert!(check(Kind::LiveProvider, "qwen:x", &cfg).is_ok());
        assert!(check(Kind::Decider, "local", &cfg).is_ok());
        assert!(check(Kind::Decider, "structured:fake:x", &cfg).is_ok());
    }
}
