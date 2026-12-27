//! Speech-to-text backends (`audio/stt.py`): OpenAI-compatible
//! transcription (OpenAI, Groq, any OpenAI-compatible server), Gemini,
//! DeepSeek, a Whisper server on this machine (`whisper-local`), the
//! on-device models (`local_speech.rs`) and the scripted `fake`.
//!
//! Cloud services are HTTPS, so they wait for the TLS stack like the
//! planner providers; `whisper-local` is plain http on loopback and works.

use std::time::Duration;

use serde_json::{Value, json};

use crate::audio::{pcm_to_wav, resample};
use crate::config::{Config, split_spec};
use crate::http;
use crate::prompt::language_name;
use crate::redact::safe_error_text;

pub const LOCAL_VENDOR: &str = "whisper-local";
pub const LOCAL_RATE: u32 = 16_000;
pub const LOCAL_DEFAULT_MODEL: &str = "whisper-1";
pub const LOCAL_DEFAULT_URL: &str = "http://127.0.0.1:8178/v1";
const KEYLESS_VENDORS: &[&str] = &["openai-compatible"];

/// Why a transcription failed. Messages never carry a key.
#[derive(Debug, Clone, PartialEq)]
pub enum SttError {
    MissingKey { name: String, vendor_label: String },
    TooLong { vendor_label: String, seconds: f64, limit_s: f64 },
    /// The service stopped before the end of the speech (why, in its word):
    /// what it had until then is not the request, so it is not given out.
    Incomplete(String),
    /// The service answered without a transcript (why, in its word), which is
    /// not the same as hearing no speech.
    NoTranscript(String),
    /// An on-device model cannot run, or cannot take this speech whole; the
    /// message is for the user.
    Local(String),
    Http(u16, String),
    Timeout,
    Connect(String),
    Network,
    Other(String),
}

impl std::fmt::Display for SttError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SttError::MissingKey { name, .. } => write!(f, "no API key for STT {name}"),
            SttError::TooLong { vendor_label, seconds, limit_s } => write!(
                f,
                "{vendor_label} speech-to-text takes at most {limit_s:.0} s at a time; this was {} s, so nothing was sent",
                seconds.ceil()
            ),
            SttError::Incomplete(why) => write!(f, "the transcript is incomplete ({why})"),
            SttError::NoTranscript(why) => write!(f, "the service gave no transcript ({why})"),
            SttError::Local(m) | SttError::Other(m) => f.write_str(m),
            SttError::Http(s, m) => write!(f, "STT HTTP {s}: {m}"),
            SttError::Timeout => f.write_str("timed out"),
            SttError::Connect(m) => f.write_str(m),
            SttError::Network => f.write_str("network error"),
        }
    }
}

/// A short reason for a failed transcription (`stt_failure_reason`): a
/// status code or the kind of failure, never the provider's text.
pub fn failure_reason(e: &SttError) -> String {
    match e {
        SttError::Timeout => "timed out".into(),
        SttError::Connect(_) => "no server answered".into(),
        SttError::Network => "network error".into(),
        SttError::Http(s, _) => format!("HTTP {s}"),
        SttError::MissingKey { .. } => "no API key".into(),
        SttError::TooLong { .. } => "AudioTooLong".into(),
        SttError::Incomplete(_) => "IncompleteTranscript".into(),
        SttError::NoTranscript(_) => "NoTranscript".into(),
        SttError::Local(_) => "LocalSpeechError".into(),
        SttError::Other(_) => "RuntimeError".into(),
    }
}

fn label(vendor: &str) -> String {
    match vendor {
        "openai" => "OpenAI",
        "groq" => "Groq",
        "deepseek" => "DeepSeek",
        "gemini" => "Gemini",
        other => other,
    }
    .to_string()
}

pub trait Stt: Send + Sync {
    fn name(&self) -> &str;
    /// True when every utterance would be refused for want of a key.
    fn key_missing(&self) -> bool {
        false
    }
    fn transcribe(&self, pcm: &[u8], rate: u32) -> Result<String, SttError>;
}

fn http_err(e: String) -> SttError {
    if e == "timed out" {
        SttError::Timeout
    } else if e.starts_with("no server answered") || e.starts_with("cannot resolve") {
        SttError::Connect(e)
    } else if e.starts_with("network error") {
        SttError::Network
    } else {
        SttError::Other(crate::redact::redact(&e, &[]))
    }
}

fn text_of(resp: http::Response) -> Result<String, SttError> {
    let status = resp.status;
    let body = resp.bytes(1 << 20).map_err(http_err)?;
    if status >= 400 {
        return Err(SttError::Http(status, safe_error_text(&body, 200)));
    }
    let v: Value = serde_json::from_slice(&body).map_err(|_| SttError::Other("the reply was not valid JSON".into()))?;
    Ok(v.get("text").and_then(Value::as_str).unwrap_or_default().trim().to_string())
}

/// ISO 639-1 base code, "" for auto (`normalize_language`).
pub fn normalize_language(code: &str) -> Result<String, String> {
    let raw = code.trim().to_lowercase().replace('_', "-");
    if matches!(raw.as_str(), "" | "auto" | "detect") {
        return Ok(String::new());
    }
    let base = raw.split('-').next().unwrap_or_default().to_string();
    if !(2..=3).contains(&base.len()) || !base.chars().all(|c| c.is_ascii_lowercase()) {
        return Err(format!(
            "unknown language {code:?}: use an ISO 639-1 code such as es, fr or pt-BR, or auto"
        ));
    }
    Ok(base)
}

/// The form fields of a transcription request (never the key).
pub fn openai_form(model: &str, language: &str) -> Vec<(&'static str, String)> {
    let mut f = vec![("model", model.to_string()), ("response_format", "json".to_string())];
    if !language.is_empty() {
        f.push(("language", language.to_string()));
    }
    f
}

/// `/audio/transcriptions` (OpenAI, Groq, OpenAI-compatible, whisper-local).
pub struct OpenAiTranscription {
    pub model: String,
    pub vendor: String,
    pub name: String,
    key: Option<String>,
    pub base_url: String,
    pub language: String,
    /// whisper-local: loopback only, no key, 16 kHz, 60 s.
    local: bool,
}

impl OpenAiTranscription {
    pub fn form(&self) -> Vec<(&'static str, String)> {
        openai_form(&self.model, &self.language)
    }
}

impl Stt for OpenAiTranscription {
    fn name(&self) -> &str {
        &self.name
    }

    fn key_missing(&self) -> bool {
        !self.local && self.key.is_none() && !KEYLESS_VENDORS.contains(&self.vendor.as_str())
    }

    fn transcribe(&self, pcm: &[u8], rate: u32) -> Result<String, SttError> {
        if self.key_missing() {
            return Err(SttError::MissingKey {
                name: self.name.clone(),
                vendor_label: label(&self.vendor),
            });
        }
        let wav = if self.local {
            pcm_to_wav(&resample(pcm, rate, LOCAL_RATE), LOCAL_RATE)
        } else {
            pcm_to_wav(pcm, rate)
        };
        let form = self.form();
        let fields: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (ctype, body) = http::multipart(&fields, ("file", "audio.wav", "audio/wav", &wav));
        let mut headers = vec![("content-type", ctype)];
        if let Some(k) = self.key.as_ref().filter(|_| !self.local) {
            headers.push(("authorization", format!("Bearer {k}")));
        }
        let timeout = Some(Duration::from_secs(if self.local { 60 } else { 30 }));
        let url = format!("{}/audio/transcriptions", self.base_url);
        let resp = http::post_bytes(&url, &headers, &body, timeout).map_err(|e| {
            if self.local && !e.starts_with("timed out") {
                SttError::Connect(format!(
                    "no local speech-to-text server answers at {} ({e}). Start it as in the README section Voice \
                     that stays on your Mac, or run: skynet-brain doctor",
                    self.base_url
                ))
            } else {
                http_err(e)
            }
        })?;
        if self.local && (300..400).contains(&resp.status) {
            // Redirects are never followed: the audio would leave this machine.
            return Err(SttError::Other(format!(
                "local speech-to-text answered with a redirect (HTTP {}); refused",
                resp.status
            )));
        }
        text_of(resp)
    }
}

pub struct GeminiTranscription {
    pub model: String,
    name: String,
    key: Option<String>,
    base_url: String,
    pub language: String,
}

/// Room for the longest push to talk (two minutes) in any script, and for a
/// model that counts its thoughts too. One that reaches it was cut short.
pub const GEMINI_MAX_TOKENS: u32 = 8192;

const GEMINI_PROMPT: &str =
    "Transcribe this audio verbatim. Return only the spoken words, or an empty string if there is no speech.";

impl GeminiTranscription {
    /// `gemini:<model>` at `base_url`; the key goes in the x-goog-api-key header.
    pub fn new(model: &str, key: Option<String>, base_url: &str, language: &str) -> GeminiTranscription {
        let model = model.strip_prefix("models/").unwrap_or(model);
        GeminiTranscription {
            name: format!("gemini:{model}"),
            model: model.into(),
            key,
            base_url: base_url.trim_end_matches('/').into(),
            language: language.into(),
        }
    }

    pub fn prompt(&self) -> String {
        Self::prompt_for(&self.language)
    }

    /// The transcription prompt for a language code ("" = detect).
    pub fn prompt_for(language: &str) -> String {
        let code = normalize_language(language).unwrap_or_default();
        if code.is_empty() {
            GEMINI_PROMPT.into()
        } else {
            format!("The speaker uses {}. {GEMINI_PROMPT}", language_name(&code))
        }
    }

    pub fn payload(&self, pcm: &[u8], rate: u32) -> Value {
        json!({
            "contents": [{"role": "user", "parts": [
                {"inline_data": {"mime_type": "audio/wav", "data": http::base64(&pcm_to_wav(pcm, rate))}},
                {"text": self.prompt()},
            ]}],
            "generationConfig": {"temperature": 0.0, "maxOutputTokens": GEMINI_MAX_TOKENS},
        })
    }
}

impl Stt for GeminiTranscription {
    fn name(&self) -> &str {
        &self.name
    }

    fn key_missing(&self) -> bool {
        self.key.is_none()
    }

    fn transcribe(&self, pcm: &[u8], rate: u32) -> Result<String, SttError> {
        let key = self.key.clone().ok_or_else(|| SttError::MissingKey {
            name: self.name.clone(),
            vendor_label: "Gemini".into(),
        })?;
        let url = format!("{}/models/{}:generateContent", self.base_url, self.model);
        let headers = [("x-goog-api-key", key), ("content-type", "application/json".to_string())];
        let resp = http::post_json(&url, &headers, &self.payload(pcm, rate).to_string(), Some(Duration::from_secs(30)))
            .map_err(http_err)?;
        let status = resp.status;
        let body = resp.bytes(1 << 20).map_err(http_err)?;
        if status >= 400 {
            return Err(SttError::Http(status, safe_error_text(&body, 200)));
        }
        let v: Value = serde_json::from_slice(&body).map_err(|_| SttError::Other("the reply was not valid JSON".into()))?;
        let short = |v: &Value, none: &str| -> String {
            v.as_str().filter(|s| !s.is_empty()).unwrap_or(none).chars().take(40).collect()
        };
        let candidates = v["candidates"].as_array().map(Vec::as_slice).unwrap_or_default();
        if candidates.is_empty() {
            // Google: something was wrong with the prompt.
            return Err(SttError::NoTranscript(short(&v["promptFeedback"]["blockReason"], "no candidates")));
        }
        let mut out = String::new();
        for cand in candidates {
            // MAX_TOKENS, or a filter that stopped it: only a part of the words.
            // Without a reason, Google says, it had not stopped generating.
            if cand["finishReason"] != "STOP" {
                return Err(SttError::Incomplete(short(&cand["finishReason"], "no finish reason")));
            }
            for part in cand["content"]["parts"].as_array().into_iter().flatten() {
                if let Some(t) = part.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                    && part.get("thought").is_none_or(|x| x == &Value::Bool(false))
                {
                    out.push_str(t);
                }
            }
        }
        Ok(out.trim().to_string())
    }
}

pub struct DeepSeekTranscription {
    key: Option<String>,
    base_url: String,
}

impl DeepSeekTranscription {
    pub const MAX_SECONDS: f64 = 120.0;
}

impl Stt for DeepSeekTranscription {
    fn name(&self) -> &str {
        "deepseek:asr"
    }

    fn key_missing(&self) -> bool {
        self.key.is_none()
    }

    fn transcribe(&self, pcm: &[u8], rate: u32) -> Result<String, SttError> {
        let key = self.key.clone().ok_or_else(|| SttError::MissingKey {
            name: "deepseek:asr".into(),
            vendor_label: "DeepSeek".into(),
        })?;
        // Checked before upload: a longer recording would only fail after leaving the machine.
        let seconds = if rate > 0 { pcm.len() as f64 / (2.0 * rate as f64) } else { 0.0 };
        if seconds > Self::MAX_SECONDS {
            return Err(SttError::TooLong {
                vendor_label: "DeepSeek".into(),
                seconds,
                limit_s: Self::MAX_SECONDS,
            });
        }
        let (ctype, body) = http::multipart(&[], ("file", "audio.wav", "audio/wav", &pcm_to_wav(pcm, rate)));
        let headers = [("content-type", ctype), ("authorization", format!("Bearer {key}"))];
        let resp = http::post_bytes(&format!("{}/v1/tools/asr", self.base_url), &headers, &body, Some(Duration::from_secs(30)))
            .map_err(http_err)?;
        text_of(resp)
    }
}

/// Scripted: partial transcripts grow with the audio's length, like a real recognizer.
pub struct FakeStt {
    pub text: String,
}

impl Stt for FakeStt {
    fn name(&self) -> &str {
        "fake"
    }

    fn transcribe(&self, pcm: &[u8], rate: u32) -> Result<String, SttError> {
        let words: Vec<&str> = self.text.split_whitespace().collect();
        let secs = pcm.len() as f64 / 2.0 / rate.max(1) as f64;
        let n = 1usize.max(words.len().min((secs * 3.0) as usize));
        Ok(words[..n.min(words.len())].join(" "))
    }
}

/// The base URL when it is a literal loopback address (`loopback_url`):
/// a name such as "localhost" could be pointed elsewhere.
pub fn loopback_url(url: &str) -> Result<String, String> {
    let u = crate::config::parse_url(url).map_err(|_| format!("bad local speech-to-text URL {url:?}"))?;
    if !(u.scheme == "http" || u.scheme == "https") || u.host.is_empty() {
        return Err(format!("local speech-to-text URL must be http://127.0.0.1:PORT/v1, got {url:?}"));
    }
    let ok = u.host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if !ok {
        return Err(format!(
            "local speech-to-text must listen on 127.0.0.1 (this Mac only), got host {:?}",
            u.host
        ));
    }
    if u.has_credentials {
        return Err("local speech-to-text URL must not carry a user name or password".into());
    }
    Ok(url.trim_end_matches('/').to_string())
}

/// Does a local Whisper server answer? Plain words; sends no audio.
pub fn probe_local(base_url: &str) -> String {
    let base = match loopback_url(base_url) {
        Ok(b) => b,
        Err(e) => return format!("REFUSED: {e}"),
    };
    let u = crate::config::parse_url(&base).unwrap();
    let origin = format!("{}://{}:{}/", u.scheme, if u.host.contains(':') { format!("[{}]", u.host) } else { u.host.clone() }, u.port);
    let mut last = 0;
    for url in [format!("{base}/models"), origin] {
        match http::get(&url, &[], Some(Duration::from_secs(1))) {
            Err(_) => return format!("not running ({base})"),
            Ok(r) if (300..400).contains(&r.status) => return format!("REFUSED: {url} redirects elsewhere"),
            Ok(r) if r.status < 400 => return format!("answers at {base}"),
            Ok(r) => last = r.status,
        }
    }
    format!("answers at {base} (HTTP {last} on GET; transcription not checked)")
}

/// Speech-to-text stays on this computer ("Voice stays on this Mac").
pub fn voice_stays_local(cfg: &Config) -> bool {
    split_spec(&cfg.stt).0 == LOCAL_VENDOR || crate::local_speech::is_local(&cfg.stt)
}

/// A backend for `spec`.
pub fn make_stt(spec: &str, cfg: &Config) -> Result<Box<dyn Stt>, String> {
    let (vendor, model) = split_spec(spec);
    let language = normalize_language(&cfg.stt_language)?;
    Ok(match vendor.as_str() {
        "fake" => Box::new(FakeStt { text: model }),
        LOCAL_VENDOR => {
            let base = cfg.base_url_unchecked(LOCAL_VENDOR);
            let base = loopback_url(if base.is_empty() { LOCAL_DEFAULT_URL } else { &base })?;
            let model = if model.is_empty() { LOCAL_DEFAULT_MODEL.to_string() } else { model };
            Box::new(OpenAiTranscription {
                name: format!("{LOCAL_VENDOR}:{model}"),
                model,
                vendor: LOCAL_VENDOR.into(),
                key: None,
                base_url: base,
                language,
                local: true,
            })
        }
        "openai" | "groq" | "openai-compatible" => Box::new(OpenAiTranscription {
            name: format!("{vendor}:{model}"),
            model,
            key: cfg.api_key(&vendor),
            base_url: cfg.base_url(&vendor)?,
            vendor,
            language,
            local: false,
        }),
        "deepseek" => Box::new(DeepSeekTranscription {
            key: cfg.api_key("deepseek"),
            base_url: cfg.base_url("deepseek")?,
        }),
        _ if crate::local_speech::is_local(spec) => Box::new(crate::local_speech::LocalTranscription {
            spec: spec.to_string(),
            language,
        }),
        "gemini" => {
            let model = if model.is_empty() { "gemini-3.5-flash-lite".to_string() } else { model };
            let model = model.strip_prefix("models/").unwrap_or(&model).to_string();
            Box::new(GeminiTranscription {
                name: format!("gemini:{model}"),
                model,
                key: cfg.api_key("gemini"),
                base_url: cfg.base_url("gemini")?,
                language,
            })
        }
        _ => return Err(format!("unknown STT {spec:?}")),
    })
}

/// What the user sees when a transcription failed (`_transcription_error`).
pub fn transcription_error(spec: &str, e: &SttError) -> String {
    if crate::local_speech::is_local(spec) {
        return "On-device speech failed. Try typing.".into();
    }
    let reason = failure_reason(e);
    if reason.starts_with("HTTP ") {
        return format!("Transcription failed ({reason}).");
    }
    match reason.as_str() {
        "timed out" => "Speech service timed out. Try again.",
        "no server answered" => "Cannot reach the speech service.",
        "network error" => "Speech service connection failed.",
        "IncompleteTranscript" => {
            "Only part of your speech was understood, so nothing was started. Say it in shorter parts, or type it."
        }
        "NoTranscript" => {
            "The speech service gave no transcript for that recording, so nothing was started. Try again, or type it."
        }
        _ => "Transcription failed. Try typing.",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_rules() {
        assert!(loopback_url("http://127.0.0.1:8178/v1/").is_ok());
        assert!(loopback_url("http://[::1]:8178/v1").is_ok());
        assert!(loopback_url("http://localhost:8178/v1").is_err(), "a name could point anywhere");
        assert!(loopback_url("http://10.0.0.2:8178/v1").is_err());
        assert!(loopback_url("http://u:p@127.0.0.1:8178/v1").is_err());
        assert!(loopback_url("ftp://127.0.0.1/v1").is_err());
    }

    #[test]
    fn fake_partials_grow() {
        let f = FakeStt { text: "open the mail app now".into() };
        assert_eq!(f.transcribe(&vec![0; 16000], 16000).unwrap(), "open");
        assert_eq!(f.transcribe(&vec![0; 64000], 16000).unwrap(), "open the mail app now");
        assert_eq!(normalize_language("pt_BR").unwrap(), "pt");
        assert!(normalize_language("english").is_err());
    }
}
