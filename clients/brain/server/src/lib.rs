//! SkyNet's brain in Rust: the session server (phase B1) and the planner
//! with real model providers (phase B2).
//!
//! A loopback-only WebSocket server at `ws://127.0.0.1:8765/v1/session`
//! speaking protocol v1 like the Python `skynet serve`
//! (`src/skynet/server`). The planner builds the Python brain's prompt,
//! streams the model's reply and runs each command line as soon as it is
//! complete; every line goes through the Rust line grammar
//! (`skynet-lines`) and the safety gate (`skynet-gate`, `gate.rs`)
//! before the client sees it. Models: OpenAI, Anthropic, Gemini,
//! OpenRouter, DeepSeek, OpenAI-compatible servers, and the scripted
//! `fake:demo`, which runs with no key and no network.
//!
//! Voice (B4) and Live mode (B5) are in; the MCP control channel is a later phase; see
//! `README.md` for what differs from the Python brain.

pub mod acting;
pub mod app_notes;
pub mod audio;
pub mod cancel;
pub mod catalog;
pub mod chatgpt;
pub mod cli;
pub mod clock;
pub mod codex_trust;
pub mod config;
pub mod control;
#[rustfmt::skip]
pub mod decide_text;
pub mod decider;
pub mod egress;
pub mod frames;
pub mod gate;
pub mod http;
pub mod image;
pub mod ids;
pub mod instant;
pub mod jpeg;
#[cfg(feature = "tls")]
mod keepalive;
pub mod live;
pub mod live_backends;
pub mod live_resolve;
#[rustfmt::skip]
pub mod live_text;
pub mod mcp;
pub mod local_speech;
pub mod planner;
pub mod point;
pub mod privacy;
pub mod prompt;
#[rustfmt::skip]
pub mod prompt_text;
pub mod provider;
pub mod pyjson;
pub mod redact;
pub mod risky;
pub mod routines;
pub mod server;
pub mod sha256;
pub mod speech;
#[cfg(feature = "onnx")]
pub mod speech_onnx;
pub mod session;
pub mod stream_guard;
pub mod stt;
pub mod tasks;
pub mod telemetry;
pub mod voice;
pub mod wsclient;
pub mod toml;

pub use config::Config;

/// `brain` in session.created, as the Python brain names itself.
pub const BRAIN_NAME: &str = "skynet/0.2";
pub const DEFAULT_PORT: u16 = 8765;

/// The client's OS as the brain resolves it: the client's `platform`, else
/// the brain's own OS (Windows on Windows, else macOS, as in `platforms.py`).
pub fn resolve_platform(platform: Option<&str>) -> &str {
    match platform {
        Some(p) => p,
        None if cfg!(windows) => "windows",
        None => "macos",
    }
}
