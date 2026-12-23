//! Planner models (`providers/`): one trait, thin HTTP adapters selected by
//! the same `vendor:model` strings as the Python brain, keys from the same
//! environment variables, errors scrubbed of keys (`redact.rs`).
//!
//! Ported: OpenAI Responses (`openai:`), Anthropic Messages (`anthropic:`,
//! `claude:`), Gemini (`gemini:`, `google:`), OpenRouter, DeepSeek and
//! OpenAI-compatible Chat Completions (`openai-compatible:`, `ollama:`,
//! `lmstudio:`, `vllm:`), Vercel AI Gateway (`vercel:`), the ChatGPT plan
//! through the user's Codex CLI (`chatgpt:`, `codex:`, in `chatgpt.rs`) and
//! the scripted `fake:` planner. The realtime and live providers are in
//! `live_backends.rs`.
//!
//! An adapter yields text as it arrives; the planner parses complete lines
//! out of it while the model is still writing.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{Config, is_loopback, parse_url, split_spec};
use crate::http::{self, Sse, base64};
use crate::prompt::{NORM1000, PIXELS};
use crate::pyjson::{PyValue, float_repr, loads};
use crate::redact::{redact, redact_provider_text, safe_error_text};

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: String,
    pub content: String,
}

impl Message {
    pub fn new(role: &str, content: &str) -> Message {
        Message {
            role: role.into(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Image {
    pub jpeg: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
}

impl Image {
    pub fn b64(&self) -> String {
        base64(&self.jpeg)
    }

    pub fn data_url(&self) -> String {
        format!("data:image/jpeg;base64,{}", self.b64())
    }
}

/// One planner (or structured decider) request.
#[derive(Debug, Clone)]
pub struct Request {
    pub messages: Vec<Message>,
    /// Screenshots, oldest first.
    pub images: Vec<Image>,
    pub max_tokens: u32,
    /// The longest a read may wait; None: 60 s.
    pub timeout: Option<Duration>,
}

pub use crate::stream_guard::Delta;

/// A reply's text deltas; an Err ends the reply.
pub type Stream<'a> = Box<dyn Iterator<Item = Result<Delta, String>> + Send + 'a>;

/// A stream of plain text deltas (no position).
fn plain<'a>(it: impl Iterator<Item = Result<String, String>> + Send + 'a) -> Stream<'a> {
    Box::new(it.map(|r| r.map(Delta::from)))
}

/// What a reply said about itself; None is what it did not say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Served {
    /// The company OpenRouter sent the request to, by the name it gives it.
    pub by: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// Those of `input_tokens` that were read from the provider's cache.
    pub cached_tokens: Option<u64>,
}

impl Served {
    /// Keep what one event of a chat stream says; anything malformed is
    /// passed over. `names_backend`: its `provider` field is who answered.
    /// This runs on every event, before the text in it is handed on.
    fn note(&mut self, ev: &Value, names_backend: bool) {
        if names_backend
            && let Some(name) = ev.get("provider").and_then(Value::as_str).map(str::trim)
            && !name.is_empty()
            && name.chars().count() <= 64
            && self.by.as_deref() != Some(name)
            && skynet_pycompat::text::is_printable(name)
        {
            self.by = Some(name.to_string());
        }
        let Some(usage) = ev.get("usage") else { return };
        let count = |key: &str| usage.get(key).and_then(Value::as_u64);
        if let (Some(input), Some(output)) = (count("prompt_tokens"), count("completion_tokens")) {
            self.input_tokens = Some(input);
            self.output_tokens = Some(output);
            self.cached_tokens = usage.pointer("/prompt_tokens_details/cached_tokens").and_then(Value::as_u64);
        }
    }
}

pub trait Provider: Send {
    /// `openai:gpt-6-luna`, `fake:demo`.
    fn name(&self) -> &str;
    /// How the model writes X Y: `pixels`, or `norm1000` (a 0-1000 grid).
    fn coordinate_space(&self) -> &str {
        PIXELS
    }
    /// The reply as text deltas, in order. An Err ends the reply.
    fn stream(&mut self, req: &Request) -> Result<Stream<'_>, String>;
    /// Who answered the last `stream`, and its token counts, where the
    /// adapter reads them. Complete once the stream has been read to its end.
    fn served(&self) -> Served {
        Served::default()
    }
}

/// A provider error message: scrubbed of keys like `ProviderError`.
fn perr(msg: impl AsRef<str>) -> String {
    redact(msg.as_ref(), &[])
}

/// The model's own reply could not be parsed by its server (Ollama's Qwen
/// tool-call parser, public #1060): planning the turn again can work.
pub fn unreadable_reply(err: &str) -> bool {
    let t = err.to_lowercase();
    t.contains("xml syntax error") || t.contains("tool call parsing failed")
}

// ------------------------------------------------------------------ fake

pub const DEFAULT_SCRIPT: &str = "open \"Safari\"\nwait 500\ndone \"opened Safari (scripted)\"\n";

/// The first-run dry run: the original demo point when it fits, otherwise
/// the screenshot centre.
pub fn demo_script(frame: Option<(u32, u32)>) -> String {
    let (mut x, mut y) = (640, 360);
    if let Some((w, h)) = frame
        && (x >= w || y >= h)
    {
        (x, y) = (w / 2, h / 2);
    }
    format!(
        "say \"This is a dry run. I plan every click and key, and post nothing.\"\n\
         move {x} {y}\n\
         click {x} {y}\n\
         type \"hello from SkyNet\"\n\
         done \"dry run finished, nothing was sent to your apps\"\n"
    )
}

pub struct FakeProvider {
    name: String,
    model: String,
    scripts: Vec<String>,
    chunk: usize,
    pub calls: usize,
    /// SKYNET_FAKE_UNRELIABLE: deliver each reply with repeated, reordered
    /// and late chunks (`stream_guard::unreliable`), seeded per call.
    pub unreliable_seed: Option<u64>,
}

impl FakeProvider {
    pub fn new(model: &str, scripts: Option<Vec<String>>) -> FakeProvider {
        let model = if model.is_empty() { "scripted" } else { model };
        let scripts = match (model, scripts) {
            ("demo", _) => vec![demo_script(None)],
            (_, Some(s)) if !s.is_empty() => s,
            _ => vec![DEFAULT_SCRIPT.into()],
        };
        FakeProvider {
            name: format!("fake:{model}"),
            model: model.into(),
            scripts,
            chunk: 7,
            calls: 0,
            unreliable_seed: None,
        }
    }
}

impl Provider for FakeProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&mut self, req: &Request) -> Result<Stream<'_>, String> {
        self.calls += 1;
        let idx = (self.calls - 1).min(self.scripts.len() - 1);
        let mut text = self.scripts[idx].clone();
        if self.model == "demo"
            && let Some(last) = req.images.last()
        {
            text = demo_script(Some((last.width, last.height)));
        }
        if let Some(seed) = self.unreliable_seed {
            let seed = seed + self.calls as u64 - 1;
            let pieces = crate::stream_guard::unreliable(&text, self.chunk, seed, None);
            return Ok(Box::new(pieces.into_iter().map(Ok)));
        }
        let chars: Vec<char> = text.chars().collect();
        let pieces: Vec<Result<String, String>> = chars.chunks(self.chunk).map(|c| Ok(c.iter().collect())).collect();
        Ok(plain(pieces.into_iter()))
    }
}

// ------------------------------------------------------------------ OpenAI Responses

/// `inputs(messages, images)`: the Responses API input list.
pub fn responses_inputs(messages: &[Message], images: &[Image]) -> Value {
    let mut items: Vec<Value> = messages.iter().map(|m| json!({"role": m.role, "content": m.content})).collect();
    if !images.is_empty() {
        if items.last().is_none_or(|i| i["role"] != "user") {
            items.push(json!({"role": "user", "content": ""}));
        }
        let last = items.last_mut().unwrap();
        let text = last["content"].as_str().unwrap_or_default().to_string();
        let mut parts: Vec<Value> = if text.is_empty() {
            vec![]
        } else {
            vec![json!({"type": "input_text", "text": text})]
        };
        parts.extend(images.iter().map(|f| json!({"type": "input_image", "image_url": f.data_url()})));
        last["content"] = Value::Array(parts);
    }
    Value::Array(items)
}

pub struct OpenAIResponses {
    model: String,
    name: String,
    key: Option<String>,
    base_url: String,
    /// The model refused a reasoning effort: ask without one from now on.
    plain: bool,
}

fn event_reason(event: &Value) -> String {
    let mut err = event.get("error").filter(|e| e.is_object()).cloned();
    if err.is_none()
        && let Some(r) = event.get("response").filter(|r| r.is_object())
    {
        err = r
            .get("error")
            .filter(|e| !e.is_null())
            .or_else(|| r.get("incomplete_details"))
            .filter(|e| e.is_object())
            .cloned();
    }
    match err {
        Some(e) => {
            let text = safe_error_text(json!({"error": e}).to_string().as_bytes(), 200);
            if text.is_empty() { String::new() } else { format!(": {text}") }
        }
        None => String::new(),
    }
}

struct ResponsesStream {
    resp: http::Response,
    host: String,
    saw_event: bool,
    done: bool,
}

impl Iterator for ResponsesStream {
    type Item = Result<String, String>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            let line = match self.resp.next_line() {
                Err(e) => {
                    self.done = true;
                    return Some(Err(perr(e)));
                }
                Ok(None) => {
                    self.done = true;
                    if !self.saw_event {
                        let kind = self
                            .resp
                            .header("content-type")
                            .and_then(|c| c.split(';').next())
                            .filter(|c| !c.is_empty())
                            .unwrap_or("no content type")
                            .to_string();
                        return Some(Err(perr(format!("{} sent no stream events (reply type {kind})", self.host))));
                    }
                    return Some(Err("Responses stream ended prematurely".into()));
                }
                Ok(Some(l)) => l,
            };
            let Some(data) = line.strip_prefix("data:") else { continue };
            let data = data.trim();
            if data == "[DONE]" {
                self.done = true;
                self.resp.finish();
                return None;
            }
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                self.done = true;
                return Some(Err(perr(format!("{} sent a reply that is not valid JSON", self.host))));
            };
            self.saw_event = true;
            match event.get("type").and_then(Value::as_str) {
                Some("response.output_text.delta") => {
                    return Some(Ok(event["delta"].as_str().unwrap_or_default().to_string()));
                }
                Some("response.completed") => {
                    self.done = true;
                    self.resp.finish();
                    return None;
                }
                Some(kind @ ("error" | "response.failed" | "response.incomplete" | "response.refusal.done")) => {
                    self.done = true;
                    return Some(Err(perr(format!("OpenAI Responses: {kind}{}", event_reason(&event)))));
                }
                _ => {}
            }
        }
    }
}

impl Provider for OpenAIResponses {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&mut self, req: &Request) -> Result<Stream<'_>, String> {
        let mut body = json!({
            "model": self.model,
            "input": responses_inputs(&req.messages, &req.images),
            "stream": true,
            "store": false,
            "max_output_tokens": req.max_tokens,
        });
        let key = self.key.clone().ok_or("no OpenAI API key (set OPENAI_API_KEY)")?;
        let url = format!("{}/responses", self.base_url);
        let host = parse_url(&self.base_url).map(|u| u.host).unwrap_or_default();
        let headers = [("Authorization", format!("Bearer {key}")), ("Content-Type", "application/json".into())];
        // The models that reason first: as little as they all take.
        let reasons = !self.plain && ["gpt-5", "gpt-6", "o3", "o4"].iter().any(|m| self.model.starts_with(m));
        if reasons {
            body["reasoning"] = json!({"effort": "low"});
        }
        let mut resp = http::post_json(&url, &headers, &body.to_string(), req.timeout).map_err(perr)?;
        if reasons && resp.status == 400 {
            body.as_object_mut().map(|b| b.remove("reasoning"));
            let _ = resp.bytes(1 << 20); // to its end: the next request goes on the same connection
            resp = http::post_json(&url, &headers, &body.to_string(), req.timeout).map_err(perr)?;
            self.plain = resp.is_success();
        }
        if !resp.is_success() {
            let status = resp.status;
            let reason = safe_error_text(&resp.bytes(1 << 20).unwrap_or_default(), 200);
            let tail = if reason.is_empty() { String::new() } else { format!(": {reason}") };
            return Err(perr(format!("HTTP {status} from {host}{tail}")));
        }
        Ok(plain(ResponsesStream {
            resp,
            host,
            saw_event: false,
            done: false,
        }))
    }
}

// ------------------------------------------------------------------ OpenAI-compatible

pub const OLLAMA_PORT: u16 = 11434;
pub const VERCEL_BASE_URL: &str = "https://ai-gateway.vercel.sh/v1";
/// Groq's OpenAI-compatible endpoint (`config.rs` DEFAULT_BASE_URLS).
pub const GROQ_BASE_URL: &str = "https://api.groq.com/openai/v1";
/// The Groq planner the apps offer: Groq's vision model (console.groq.com/docs/vision,
/// read 2026-12-18; a Preview model there, so it may change). `groq:<model>` picks another.
pub const GROQ_DEFAULT_MODEL: &str = "qwen/qwen3.8-27b";
/// Groq's vision models take at most 3 images per request (the same page).
pub const GROQ_MAX_IMAGES: usize = 3;

/// `chat_payload` for Groq: `max_completion_tokens` (Groq deprecated
/// `max_tokens`), no `stream_options`, and the newest [`GROQ_MAX_IMAGES`]
/// frames as OpenAI-style `image_url` parts.
pub fn groq_payload(model: &str, messages: &[Message], images: &[Image], max_tokens: u32) -> Value {
    let images = &images[images.len().saturating_sub(GROQ_MAX_IMAGES)..];
    let mut p = chat_payload(model, messages, images, max_tokens);
    if let Value::Object(o) = &mut p {
        o.remove("max_tokens");
        o.remove("stream_options");
        o.insert("max_completion_tokens".into(), json!(max_tokens));
    }
    p
}

/// `build_payload` of the Chat Completions adapters.
pub fn chat_payload(model: &str, messages: &[Message], images: &[Image], max_tokens: u32) -> Value {
    let mut out: Vec<Value> = messages.iter().map(|m| json!({"role": m.role, "content": m.content})).collect();
    if !images.is_empty() {
        if out.last().is_none_or(|i| i["role"] != "user") {
            out.push(json!({"role": "user", "content": ""}));
        }
        let last = out.last_mut().unwrap();
        let text = last["content"].as_str().unwrap_or_default().to_string();
        let mut parts: Vec<Value> = images
            .iter()
            .map(|f| json!({"type": "image_url", "image_url": {"url": f.data_url()}}))
            .collect();
        if !text.is_empty() {
            parts.push(json!({"type": "text", "text": text}));
        }
        last["content"] = Value::Array(parts);
    }
    json!({
        "model": model,
        "messages": out,
        "stream": true,
        "max_tokens": max_tokens,
        "temperature": 0.2,
        "stream_options": {"include_usage": true},
    })
}

/// Convention by model id, for adapters that serve many vendors' models.
pub fn model_space(model: &str) -> &'static str {
    let model = model.to_lowercase();
    let name = model.rsplit('/').next().unwrap_or_default();
    if let Some(rest) = name.strip_prefix("qwen3-vl")
        && (rest.is_empty() || rest.starts_with([':', '-']))
    {
        return NORM1000;
    }
    if model.contains("gemini") { NORM1000 } else { PIXELS }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Compatible,
    OpenRouter,
    DeepSeek,
    /// Groq (`groq:<model>`): OpenAI-compatible chat completions.
    Groq,
    /// Vercel AI Gateway (`providers/vercel.py`): one key, many labs' models;
    /// a streamed tool call comes back as one command line.
    Vercel,
}

pub struct ChatCompletions {
    flavor: Flavor,
    vendor: String,
    model: String,
    name: String,
    key: Option<String>,
    base_url: String,
    think_off: bool,
    reasoning_effort: String,
    space: &'static str,
    /// OpenRouter: the providers to try first (`Config::openrouter_providers`).
    order: Vec<String>,
    /// Its name as it came; `served()` scrubs it.
    served: Served,
}

impl ChatCompletions {
    fn headers(&self) -> Result<Vec<(&'static str, String)>, String> {
        let missing = match self.flavor {
            Flavor::OpenRouter => Some("no OpenRouter API key (set OPENROUTER_API_KEY)"),
            Flavor::DeepSeek => Some("no DeepSeek API key (set DEEPSEEK_API_KEY)"),
            Flavor::Groq => Some("no Groq API key (set GROQ_API_KEY)"),
            Flavor::Vercel => Some("no Vercel AI Gateway key (set AI_GATEWAY_API_KEY)"),
            Flavor::Compatible => None,
        };
        if let Some(m) = missing
            && self.key.is_none()
        {
            return Err(m.into());
        }
        let mut h = vec![("content-type", "application/json".to_string())];
        if let Some(k) = &self.key {
            h.push(("authorization", format!("Bearer {k}")));
        }
        if self.flavor == Flavor::OpenRouter {
            h.push(("x-title", "SkyNet".into()));
        }
        Ok(h)
    }

    pub fn payload(&self, req: &Request) -> Value {
        if self.flavor == Flavor::Groq {
            return groq_payload(&self.model, &req.messages, &req.images, req.max_tokens);
        }
        let mut p = chat_payload(&self.model, &req.messages, &req.images, req.max_tokens);
        if self.flavor == Flavor::Compatible {
            if self.think_off {
                p["reasoning_effort"] = json!("none");
                p["think"] = json!(false);
            } else if !self.reasoning_effort.is_empty() {
                p["reasoning_effort"] = json!(self.reasoning_effort);
            }
        }
        match self.flavor {
            Flavor::OpenRouter => {
                p["reasoning"] = json!({"enabled": false});
                p["usage"] = json!({"include": true});
                if !self.order.is_empty() {
                    p["provider"] = json!({"order": self.order});
                }
            }
            Flavor::DeepSeek => p["thinking"] = json!({"type": "disabled"}),
            Flavor::Compatible | Flavor::Vercel | Flavor::Groq => {}
        }
        p
    }
}

struct ChatStream<'a> {
    sse: Sse,
    vendor: String,
    served: &'a mut Served,
    /// OpenRouter: its `provider` field names who answered.
    names_backend: bool,
    queue: std::collections::VecDeque<String>,
    done: bool,
    /// Vercel: streamed tool calls by index, (name, arguments).
    calls: Option<std::collections::BTreeMap<i64, (String, String)>>,
}

impl Iterator for ChatStream<'_> {
    type Item = Result<String, String>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(t) = self.queue.pop_front() {
                return Some(Ok(t));
            }
            if self.done {
                return None;
            }
            let ev = match self.sse.next() {
                None => {
                    self.done = true;
                    // Each tool call, once complete, as one command line.
                    for (_, (name, args)) in self.calls.take().unwrap_or_default() {
                        if !name.is_empty() {
                            self.queue.push_back(format!("\n{}\n", tool_call_line(&name, &args, &[])));
                        }
                    }
                    continue;
                }
                Some(Err(e)) => {
                    self.done = true;
                    return Some(Err(perr(e)));
                }
                Some(Ok(ev)) => ev,
            };
            self.served.note(&ev, self.names_backend);
            if let Some(err) = ev.get("error") {
                self.done = true;
                let msg = match err {
                    Value::Object(m) => m.get("message").and_then(Value::as_str).unwrap_or_default().to_string(),
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                let msg: String = redact_provider_text(&msg).chars().take(200).collect();
                return Some(Err(perr(format!("{} error: {msg}", self.vendor))));
            }
            for choice in ev.get("choices").and_then(Value::as_array).into_iter().flatten() {
                if let Some(t) = choice.get("delta").and_then(|d| d.get("content")).and_then(Value::as_str)
                    && !t.is_empty()
                {
                    self.queue.push_back(t.to_string());
                }
                let Some(calls) = self.calls.as_mut() else { continue };
                let deltas = choice.get("delta").and_then(|d| d.get("tool_calls")).and_then(Value::as_array);
                for tc in deltas.into_iter().flatten() {
                    let n = calls.len() as i64;
                    let index = match tc.get("index") {
                        Some(Value::Number(i)) => i.as_i64().or_else(|| i.as_f64().map(|f| f as i64)).unwrap_or(n),
                        Some(Value::String(i)) => i.trim().parse().unwrap_or(n),
                        _ => n,
                    };
                    let slot = calls.entry(index).or_default();
                    let f = tc.get("function");
                    slot.0.push_str(f.and_then(|f| f.get("name")).and_then(Value::as_str).unwrap_or_default());
                    slot.1.push_str(f.and_then(|f| f.get("arguments")).and_then(Value::as_str).unwrap_or_default());
                }
            }
        }
    }
}

// ------------------------------------------------------------------ Vercel tool calls

/// Tool arguments that already hold a whole command line.
const LINE_ARGS: &[&str] = &["line", "command"];

/// Python's `str()` of a value `json.loads` read.
fn py_str(v: &PyValue) -> String {
    match v {
        PyValue::Str(s) => s.clone(),
        other => py_repr(other),
    }
}

fn py_repr(v: &PyValue) -> String {
    match v {
        PyValue::Null => "None".into(),
        PyValue::Bool(b) => (if *b { "True" } else { "False" }).into(),
        PyValue::Int(i) => i.clone(),
        PyValue::Float(f) if f.is_nan() => "nan".into(),
        PyValue::Float(f) if f.is_infinite() => (if *f > 0.0 { "inf" } else { "-inf" }).into(),
        PyValue::Float(f) => float_repr(*f),
        PyValue::Str(s) => skynet_pycompat::text::repr(s),
        PyValue::List(items) => format!("[{}]", items.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        PyValue::Dict(d) => format!(
            "{{{}}}",
            d.iter()
                .map(|(k, v)| format!("{}: {}", skynet_pycompat::text::repr(k), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `_arg`: numbers bare, booleans as true/false, anything else quoted.
fn tool_arg(v: &PyValue) -> String {
    match v {
        PyValue::Bool(b) => (if *b { "true" } else { "false" }).into(),
        PyValue::Float(f) if *f == 0.0 => "0".into(),
        PyValue::Float(f) if f.is_finite() && f.fract() == 0.0 => format!("{f:.0}"),
        PyValue::Int(_) | PyValue::Float(_) => py_str(v),
        other => skynet_lines::commands::quote(&py_str(other)),
    }
}

/// `tool_call_line`: one command line for a function call: the verb, then
/// its arguments in the order the tool declares them (`tools`: each tool's
/// name and parameter names), then in the order they came (numbers bare,
/// text quoted). The planner sends no tools, so a model's own call keeps
/// its argument order.
pub fn tool_call_line(name: &str, arguments: &str, tools: &[(&str, &[&str])]) -> String {
    let name = skynet_pycompat::text::strip(name);
    let args = if skynet_pycompat::text::strip(arguments).is_empty() {
        vec![]
    } else {
        match loads(arguments) {
            Ok(PyValue::Dict(d)) => d,
            _ => vec![],
        }
    };
    for key in LINE_ARGS {
        if args.len() == 1
            && let Some((_, PyValue::Str(line))) = args.iter().find(|(k, _)| k == key)
        {
            return skynet_pycompat::text::strip(line).to_string();
        }
    }
    let mut order: Vec<&str> = tools.iter().find(|(n, _)| *n == name).map(|(_, p)| p.to_vec()).unwrap_or_default();
    for (k, _) in &args {
        if !order.contains(&k.as_str()) {
            order.push(k);
        }
    }
    let mut parts = vec![name.to_string()];
    for k in order {
        if let Some((_, v)) = args.iter().find(|(kk, _)| kk == k)
            && *v != PyValue::Null
        {
            parts.push(tool_arg(v));
        }
    }
    parts.join(" ")
}

impl Provider for ChatCompletions {
    fn name(&self) -> &str {
        &self.name
    }

    fn coordinate_space(&self) -> &str {
        self.space
    }

    fn served(&self) -> Served {
        let mut s = self.served.clone();
        s.by = s.by.map(|name| redact(&name, &[]));
        s
    }

    fn stream(&mut self, req: &Request) -> Result<Stream<'_>, String> {
        self.served = Served::default();
        if self.base_url.is_empty() {
            return Err(format!("no base URL for {}", self.vendor));
        }
        let headers = self.headers()?;
        let headers: Vec<(&str, String)> = headers.into_iter().collect();
        let sse = http::sse_json(&format!("{}/chat/completions", self.base_url), &headers, &self.payload(req), req.timeout)
            .map_err(perr)?;
        Ok(plain(ChatStream {
            sse,
            vendor: self.vendor.clone(),
            served: &mut self.served,
            names_backend: self.flavor == Flavor::OpenRouter,
            queue: Default::default(),
            done: false,
            calls: (self.flavor == Flavor::Vercel).then(Default::default),
        }))
    }
}

/// The `ollama:` spec, or any compatible spec at Ollama's port on this machine.
pub fn is_ollama(vendor: &str, base_url: &str) -> bool {
    vendor == "ollama" || parse_url(base_url).is_ok_and(|u| u.port == OLLAMA_PORT && is_loopback(&u.host))
}

// ------------------------------------------------------------------ Anthropic

pub const ANTHROPIC_VERSION: &str = "2023-06-01";

pub fn anthropic_payload(model: &str, messages: &[Message], images: &[Image], max_tokens: u32) -> Value {
    let system: Vec<&str> = messages.iter().filter(|m| m.role == "system").map(|m| m.content.as_str()).collect();
    let mut convo: Vec<Value> = messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| json!({"role": m.role, "content": [{"type": "text", "text": m.content}]}))
        .collect();
    if !images.is_empty() {
        if convo.last().is_none_or(|c| c["role"] != "user") {
            convo.push(json!({"role": "user", "content": []}));
        }
        let last = convo.last_mut().unwrap();
        let mut blocks: Vec<Value> = images
            .iter()
            .map(|f| json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": f.b64()}}))
            .collect();
        blocks.extend(last["content"].as_array().cloned().unwrap_or_default());
        last["content"] = Value::Array(blocks);
    }
    let mut p = json!({"model": model, "max_tokens": max_tokens, "messages": convo, "stream": true});
    if !system.is_empty() {
        p["system"] = json!(system.join("\n\n"));
    }
    p
}

pub struct Anthropic {
    model: String,
    name: String,
    key: Option<String>,
    base_url: String,
    /// The model refused `quick`: ask plainly from now on.
    plain: bool,
}

/// Whether a Claude model takes `output_config.effort` (platform.claude.com/docs,
/// "Effort", read 2026-12-21): Opus from 4.5, Sonnet from 4.6, Haiku from 5,
/// every Fable and Mythos.
pub fn claude_takes_effort(model: &str) -> bool {
    let mut parts = model.trim_start_matches("claude-").split('-');
    let family = parts.next().unwrap_or_default();
    // A date (claude-opus-4-20250514) is no minor version.
    let mut number = || parts.next().and_then(|p| p.parse::<u32>().ok()).filter(|n| *n < 100).unwrap_or(0);
    let version = (number(), number());
    model.starts_with("claude-")
        && match family {
            "opus" => version >= (4, 5),
            "sonnet" => version >= (4, 6),
            "haiku" => version >= (5, 0),
            "fable" | "mythos" => true,
            _ => false,
        }
}

/// `payload` for a control loop: the newer models think before every answer
/// unless told how much, at medium or high effort; low is the quickest. The
/// system prompt, the same every turn, is cached.
fn quick(mut payload: Value) -> Value {
    payload["output_config"] = json!({"effort": "low"});
    if let Some(system) = payload["system"].as_str().map(str::to_string) {
        payload["system"] = json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}]);
    }
    payload
}

struct AnthropicStream {
    sse: Sse,
    done: bool,
}

impl Iterator for AnthropicStream {
    type Item = Result<String, String>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.done {
                return None;
            }
            let ev = match self.sse.next() {
                None => {
                    self.done = true;
                    return Some(Err("Anthropic stream ended before message_stop".into()));
                }
                Some(Err(e)) => {
                    self.done = true;
                    return Some(Err(perr(e)));
                }
                Some(Ok(ev)) => ev,
            };
            match ev.get("type").and_then(Value::as_str) {
                Some("content_block_delta") => {
                    let Some(delta) = ev.get("delta").filter(|d| d.is_object()) else {
                        self.done = true;
                        return Some(Err("Anthropic sent an invalid content block delta".into()));
                    };
                    if delta.get("type").and_then(Value::as_str) != Some("text_delta") {
                        continue;
                    }
                    match delta.get("text") {
                        Some(Value::String(t)) if !t.is_empty() => return Some(Ok(t.clone())),
                        Some(Value::String(_)) => continue,
                        _ => {
                            self.done = true;
                            return Some(Err("Anthropic sent an invalid content block delta".into()));
                        }
                    }
                }
                Some("error") => {
                    self.done = true;
                    let kind = ev["error"]["type"].as_str().unwrap_or("unknown").to_string();
                    return Some(Err(perr(format!("Anthropic error: {kind}"))));
                }
                Some("message_stop") => {
                    self.done = true;
                    self.sse.finish();
                    return None;
                }
                _ => {}
            }
        }
    }
}

impl Provider for Anthropic {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&mut self, req: &Request) -> Result<Stream<'_>, String> {
        let key = self.key.clone().ok_or("no Anthropic API key (set ANTHROPIC_API_KEY)")?;
        let headers = [
            ("x-api-key", key),
            ("anthropic-version", ANTHROPIC_VERSION.to_string()),
            ("content-type", "application/json".to_string()),
        ];
        let payload = anthropic_payload(&self.model, &req.messages, &req.images, req.max_tokens);
        let url = format!("{}/messages", self.base_url);
        if !self.plain && claude_takes_effort(&self.model) {
            match http::sse_json(&url, &headers, &quick(payload.clone()), req.timeout) {
                Ok(sse) => return Ok(plain(AnthropicStream { sse, done: false })),
                Err(e) if e.starts_with("HTTP 400 from ") => {}
                Err(e) => return Err(perr(e)),
            }
        }
        let sse = http::sse_json(&url, &headers, &payload, req.timeout).map_err(perr)?;
        // Plain worked where quick did not (or was not tried).
        self.plain = true;
        Ok(plain(AnthropicStream { sse, done: false }))
    }
}

// ------------------------------------------------------------------ Gemini

/// The lowest-latency thinking setting for a control loop.
pub fn default_thinking(model: &str) -> Option<Value> {
    let (major, minor) = match model.find("gemini-") {
        Some(i) => {
            let rest = &model[i + 7..];
            let maj: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if maj.is_empty() {
                (2, 0)
            } else {
                let after = &rest[maj.len()..];
                let min: String = after
                    .strip_prefix('.')
                    .map(|r| r.chars().take_while(char::is_ascii_digit).collect())
                    .unwrap_or_default();
                (maj.parse().unwrap_or(2), min.parse().unwrap_or(0))
            }
        }
        None => (2, 0),
    };
    if major >= 4 {
        if ["live", "image", "tts", "embedding", "decision"].iter().any(|t| model.contains(t)) {
            return None;
        }
        return Some(json!({"thinkingLevel": "low"}));
    }
    if !model.contains("flash") {
        return None;
    }
    if major < 3 {
        return Some(json!({"thinkingBudget": 0}));
    }
    if major == 3 && minor >= 8 {
        return Some(json!({"thinkingLevel": "low"}));
    }
    Some(json!({"thinkingLevel": "minimal"}))
}

pub fn gemini_payload(messages: &[Message], images: &[Image], max_tokens: u32, thinking: Option<&Value>) -> Value {
    let system: Vec<&str> = messages.iter().filter(|m| m.role == "system").map(|m| m.content.as_str()).collect();
    let mut contents: Vec<Value> = messages
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| {
            let role = if m.role == "assistant" { "model" } else { "user" };
            json!({"role": role, "parts": [{"text": m.content}]})
        })
        .collect();
    if !images.is_empty() {
        if contents.last().is_none_or(|c| c["role"] != "user") {
            contents.push(json!({"role": "user", "parts": []}));
        }
        let last = contents.last_mut().unwrap();
        let mut parts: Vec<Value> = images
            .iter()
            .map(|f| json!({"inline_data": {"mime_type": "image/jpeg", "data": f.b64()}}))
            .collect();
        parts.extend(last["parts"].as_array().cloned().unwrap_or_default());
        last["parts"] = Value::Array(parts);
    }
    let mut generation = json!({"maxOutputTokens": max_tokens, "temperature": 0.2});
    if let Some(t) = thinking {
        generation["thinkingConfig"] = t.clone();
    }
    let mut p = json!({"contents": contents, "generationConfig": generation});
    if !system.is_empty() {
        p["systemInstruction"] = json!({"parts": [{"text": system.join("\n\n")}]});
    }
    p
}

pub struct Gemini {
    model: String,
    name: String,
    key: Option<String>,
    base_url: String,
    thinking: Option<Value>,
}

struct GeminiStream {
    sse: Sse,
    queue: std::collections::VecDeque<String>,
    done: bool,
}

impl Iterator for GeminiStream {
    type Item = Result<String, String>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(t) = self.queue.pop_front() {
                return Some(Ok(t));
            }
            if self.done {
                return None;
            }
            let ev = match self.sse.next() {
                None => {
                    self.done = true;
                    continue;
                }
                Some(Err(e)) => {
                    self.done = true;
                    return Some(Err(perr(e)));
                }
                Some(Ok(ev)) => ev,
            };
            if let Some(err) = ev.get("error") {
                self.done = true;
                let status = err.get("status").and_then(Value::as_str).unwrap_or("unknown");
                let msg = err.get("message").and_then(Value::as_str).unwrap_or_default();
                let detail: String = redact_provider_text(msg).chars().take(200).collect();
                let tail = if detail.is_empty() { String::new() } else { format!(": {detail}") };
                return Some(Err(perr(format!("Gemini error: {status}{tail}"))));
            }
            for cand in ev.get("candidates").and_then(Value::as_array).into_iter().flatten() {
                for part in cand["content"]["parts"].as_array().into_iter().flatten() {
                    if let Some(t) = part.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                        && part.get("thought").is_none_or(|v| v == &Value::Bool(false) || v.is_null())
                    {
                        self.queue.push_back(t.to_string());
                    }
                }
            }
        }
    }
}

impl Provider for Gemini {
    fn name(&self) -> &str {
        &self.name
    }

    fn coordinate_space(&self) -> &str {
        // Gemini writes points on a 0-1000 grid whatever the prompt asks.
        NORM1000
    }

    fn stream(&mut self, req: &Request) -> Result<Stream<'_>, String> {
        let key = self.key.clone().ok_or("no Gemini API key (set GEMINI_API_KEY)")?;
        let url = format!("{}/models/{}:streamGenerateContent?alt=sse", self.base_url, self.model);
        let headers = [("x-goog-api-key", key), ("content-type", "application/json".to_string())];
        let mut payload = gemini_payload(&req.messages, &req.images, req.max_tokens, self.thinking.as_ref());
        let sse = match http::sse_json(&url, &headers, &payload, req.timeout) {
            Ok(s) => s,
            // A bad request once: retry without the thinking setting, which a
            // model may not support, and keep it off for this provider.
            Err(e) if e.starts_with("HTTP 400 from ")
                && payload["generationConfig"].as_object_mut().and_then(|g| g.remove("thinkingConfig")).is_some() =>
            {
                let s = http::sse_json(&url, &headers, &payload, req.timeout).map_err(perr)?;
                self.thinking = None;
                s
            }
            Err(e) => return Err(perr(e)),
        };
        Ok(plain(GeminiStream {
            sse,
            queue: Default::default(),
            done: false,
        }))
    }
}

// ------------------------------------------------------------------ constructors

impl OpenAIResponses {
    pub fn new(model: &str, key: Option<String>, base_url: &str) -> OpenAIResponses {
        OpenAIResponses {
            model: model.into(),
            name: format!("openai:{model}"),
            key,
            base_url: base_url.trim_end_matches('/').into(),
            plain: false,
        }
    }
}

impl ChatCompletions {
    /// `vendor`: openai-compatible, ollama, lmstudio, vllm, openrouter, deepseek, groq or vercel.
    pub fn new(vendor: &str, model: &str, key: Option<String>, base_url: &str, think_off: bool, reasoning_effort: &str) -> ChatCompletions {
        let flavor = match vendor {
            "openrouter" => Flavor::OpenRouter,
            "deepseek" => Flavor::DeepSeek,
            "groq" => Flavor::Groq,
            "vercel" => Flavor::Vercel,
            _ => Flavor::Compatible,
        };
        ChatCompletions {
            flavor,
            vendor: vendor.into(),
            model: model.into(),
            name: format!("{vendor}:{model}"),
            key,
            base_url: base_url.trim_end_matches('/').into(),
            think_off: think_off && flavor == Flavor::Compatible,
            reasoning_effort: if flavor == Flavor::Compatible { reasoning_effort.trim().into() } else { String::new() },
            space: if flavor == Flavor::DeepSeek { NORM1000 } else { model_space(model) },
            order: vec![],
            served: Served::default(),
        }
    }
}

impl Anthropic {
    pub fn new(model: &str, key: Option<String>, base_url: &str) -> Anthropic {
        Anthropic {
            model: model.into(),
            name: format!("anthropic:{model}"),
            key,
            base_url: base_url.trim_end_matches('/').into(),
            plain: false,
        }
    }
}

impl Gemini {
    pub fn new(model: &str, key: Option<String>, base_url: &str) -> Gemini {
        let model = model.strip_prefix("models/").unwrap_or(model);
        Gemini {
            model: model.into(),
            name: format!("gemini:{model}"),
            key,
            base_url: base_url.trim_end_matches('/').into(),
            thinking: default_thinking(model),
        }
    }
}

// ------------------------------------------------------------------ registry

/// Vendor aliases the Rust brain has adapters for.
pub const VENDORS: &[&str] = &[
    "openai", "openai-responses", "anthropic", "claude", "gemini", "google", "openrouter", "deepseek", "groq",
    "openai-compatible", "ollama", "lmstudio", "vllm", "vercel", "chatgpt", "codex", "fake",
];

/// Python vendors that are not ported yet.
const LATER: &[&str] = &[
    "openai-realtime", "realtime", "gemini-live", "gemini-computer-use",
];

/// A planner for `spec`. SKYNET_FAKE_SCRIPT_FILE names a UTF-8 file of
/// scripted replies for `fake:` (one per turn, separated by a line `---`).
pub fn get_provider(spec: &str, cfg: &Config) -> Result<Box<dyn Provider>, String> {
    let (vendor, model) = split_spec(spec);
    if LATER.contains(&vendor.as_str()) {
        return Err(format!("provider {vendor:?} is not in the SkyNet Rust brain yet"));
    }
    if !VENDORS.contains(&vendor.as_str()) {
        let mut known: Vec<&str> = VENDORS.iter().chain(LATER).copied().collect();
        known.sort();
        return Err(format!("unknown provider vendor {vendor:?}; known: {}", known.join(", ")));
    }
    // chatgpt: = Codex's default model.
    if model.is_empty() && !["fake", "chatgpt", "codex"].contains(&vendor.as_str()) {
        return Err(format!("provider spec {spec:?} needs a model, e.g. {vendor}:<model>"));
    }
    Ok(match vendor.as_str() {
        "fake" => {
            let scripts = match std::env::var("SKYNET_FAKE_SCRIPT_FILE").ok() {
                Some(p) => {
                    let raw = std::fs::read_to_string(Path::new(&p))
                        .map_err(|e| format!("SKYNET_FAKE_SCRIPT_FILE: cannot read {p} ({e})"))?;
                    (!raw.trim().is_empty())
                        .then(|| raw.split("\n---\n").map(|part| format!("{}\n", part.trim_matches('\n'))).collect())
                }
                None => None,
            };
            let mut p = FakeProvider::new(&model, scripts);
            p.unreliable_seed = std::env::var("SKYNET_FAKE_UNRELIABLE").ok().and_then(|v| v.trim().parse().ok());
            Box::new(p)
        }
        "chatgpt" | "codex" => Box::new(crate::chatgpt::ChatGPTProvider::from_config(&model, cfg)),
        "openai" | "openai-responses" => Box::new(OpenAIResponses {
            name: format!("openai:{model}"),
            model,
            key: cfg.api_key("openai"),
            base_url: {
                let u = cfg.base_url("openai")?;
                if u.is_empty() { "https://api.openai.com/v1".into() } else { u }
            },
            plain: false,
        }),
        "anthropic" | "claude" => Box::new(Anthropic {
            name: format!("anthropic:{model}"),
            model,
            key: cfg.api_key("anthropic"),
            base_url: cfg.base_url("anthropic")?,
            plain: false,
        }),
        "gemini" | "google" => {
            let model = model.strip_prefix("models/").unwrap_or(&model).to_string();
            Box::new(Gemini {
                name: format!("gemini:{model}"),
                thinking: default_thinking(&model),
                model,
                key: cfg.api_key("gemini"),
                base_url: cfg.base_url("gemini")?,
            })
        }
        "openrouter" | "deepseek" => {
            let flavor = if vendor == "openrouter" { Flavor::OpenRouter } else { Flavor::DeepSeek };
            Box::new(ChatCompletions {
                flavor,
                name: format!("{vendor}:{model}"),
                space: if flavor == Flavor::DeepSeek { NORM1000 } else { model_space(&model) },
                key: cfg.api_key(&vendor),
                base_url: cfg.base_url(&vendor)?,
                vendor,
                model,
                think_off: false,
                reasoning_effort: String::new(),
                order: if flavor == Flavor::OpenRouter { cfg.openrouter_providers.clone() } else { vec![] },
                served: Served::default(),
            })
        }
        "groq" => Box::new(ChatCompletions {
            flavor: Flavor::Groq,
            name: format!("groq:{model}"),
            space: model_space(&model),
            key: cfg.api_key("groq"),
            base_url: {
                let u = cfg.base_url("groq")?;
                if u.is_empty() { GROQ_BASE_URL.into() } else { u }
            },
            vendor,
            model,
            think_off: false,
            reasoning_effort: String::new(),
            order: vec![],
            served: Served::default(),
        }),
        "vercel" => Box::new(ChatCompletions {
            flavor: Flavor::Vercel,
            name: format!("vercel:{model}"),
            space: model_space(&model),
            key: cfg.api_key("vercel"),
            base_url: {
                let u = cfg.base_url("vercel")?;
                if u.is_empty() { VERCEL_BASE_URL.into() } else { u }
            },
            vendor,
            model,
            think_off: false,
            reasoning_effort: String::new(),
            order: vec![],
            served: Served::default(),
        }),
        _ => {
            // openai-compatible, ollama, lmstudio, vllm
            let key_vendor = if cfg.key_envs.contains_key(&vendor) { vendor.clone() } else { "openai-compatible".into() };
            let base_url = cfg.base_url(&vendor)?;
            let think_off = is_ollama(&vendor, &base_url) && !cfg.ollama_think(&model);
            Box::new(ChatCompletions {
                flavor: Flavor::Compatible,
                name: format!("{vendor}:{model}"),
                space: model_space(&model),
                key: cfg.api_key(&key_vendor),
                base_url,
                vendor,
                model,
                think_off,
                reasoning_effort: cfg.reasoning_effort.trim().to_string(),
                order: vec![],
                served: Served::default(),
            })
        }
    })
}

/// True for planners that replay a fixed script without looking at the screen.
pub fn scripted(spec: &str) -> bool {
    split_spec(spec).0 == "fake"
}

/// The Demo model (`fake:demo`, "Demo (no key, never acts)"): a fixed plan
/// for a first run with no key. It plans in dry-run and acts nowhere else.
pub fn is_demo(spec: &str) -> bool {
    let (vendor, model) = split_spec(spec);
    vendor == "fake" && model == "demo"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(p: &mut dyn Provider, images: Vec<(u32, u32)>) -> String {
        let req = Request {
            messages: vec![],
            images: images
                .into_iter()
                .map(|(width, height)| Image {
                    jpeg: Arc::new(vec![]),
                    width,
                    height,
                })
                .collect(),
            max_tokens: 600,
            timeout: None,
        };
        p.stream(&req).unwrap().map(|d| d.unwrap().text).collect()
    }

    #[test]
    fn demo_clicks_the_centre_of_a_small_frame() {
        let mut p = FakeProvider::new("demo", None);
        assert_eq!(p.name(), "fake:demo");
        let text = collect(&mut p, vec![(1280, 720)]);
        assert!(text.contains("click 640 360\n"), "{text}");
        let text = collect(&mut p, vec![(400, 300)]);
        assert!(text.contains("click 200 150\n"), "{text}");
        assert!(text.ends_with("nothing was sent to your apps\"\n"));
    }

    #[test]
    fn scripts_repeat_their_last_reply() {
        let mut p = FakeProvider::new("x", Some(vec!["wait 1\n".into(), "done\n".into()]));
        assert_eq!(collect(&mut p, vec![]), "wait 1\n");
        assert_eq!(collect(&mut p, vec![]), "done\n");
        assert_eq!(collect(&mut p, vec![]), "done\n");
        assert!(scripted("fake:demo") && scripted(" FAKE:x") && !scripted("openai:gpt"));
    }

    /// Scrubbing takes milliseconds the first time and runs on no event of
    /// the stream: only when somebody asks who answered.
    #[test]
    fn a_backend_name_is_scrubbed_when_asked_for_not_on_every_event() {
        let odd = "sk-madeup0123456789";
        let mut p = ChatCompletions::new("openrouter", "x/y", None, "http://127.0.0.1:9", false, "");
        p.served.note(&json!({"provider": odd, "choices": []}), true);
        assert_eq!(p.served.by.as_deref(), Some(odd), "kept as it came");
        assert_eq!(p.served().by.as_deref(), Some("[redacted]"));
    }

    #[test]
    fn registry() {
        let cfg = Config::default();
        assert!(get_provider("nope:x", &cfg).is_err());
        assert!(get_provider("openai", &cfg).err().unwrap().contains("needs a model"));
        assert!(get_provider("gemini-live:x", &cfg).err().unwrap().contains("not in the SkyNet Rust brain yet"));
        assert!(get_provider("vercel:", &cfg).err().unwrap().contains("needs a model"));
        let v = get_provider("vercel:google/gemini-3.1-flash-lite", &cfg).unwrap();
        assert_eq!((v.name(), v.coordinate_space()), ("vercel:google/gemini-3.1-flash-lite", NORM1000));
        assert_eq!(get_provider("gemini:models/gemini-2.5-flash", &cfg).unwrap().name(), "gemini:gemini-2.5-flash");
        assert_eq!(get_provider("ollama:qwen3-vl:8b", &cfg).unwrap().coordinate_space(), NORM1000);
        assert_eq!(get_provider("deepseek:deepseek-flash", &cfg).unwrap().coordinate_space(), NORM1000);
        assert_eq!(get_provider("openai:gpt-x", &cfg).unwrap().coordinate_space(), PIXELS);
        assert!(unreadable_reply("ollama error: XML syntax error on line 3"));
    }

    #[test]
    fn groq_is_a_planner_with_its_own_key_and_endpoint() {
        let mut cfg = Config::default();
        assert!(get_provider("groq", &cfg).err().unwrap().contains("needs a model"));
        cfg.key_envs.insert("groq".into(), vec!["SKYNET_TEST_NO_SUCH_GROQ_KEY".into()]);
        let mut p = get_provider(&format!("groq:{GROQ_DEFAULT_MODEL}"), &cfg).unwrap();
        assert_eq!((p.name(), p.coordinate_space()), ("groq:qwen/qwen3.8-27b", PIXELS));
        let req = Request { messages: vec![], images: vec![], max_tokens: 10, timeout: None };
        assert_eq!(p.stream(&req).err().unwrap(), "no Groq API key (set GROQ_API_KEY)");
        assert_eq!(Config::default().base_url("groq").unwrap(), GROQ_BASE_URL);
        assert_eq!(Config::default().key_env_name("groq"), "GROQ_API_KEY");

        let img = |w| Image { jpeg: Arc::new(vec![]), width: w, height: 1 };
        let images: Vec<Image> = (1..=5).map(img).collect();
        let p = groq_payload("m", &[Message::new("user", "go")], &images, 600);
        assert_eq!(p["max_completion_tokens"], 600);
        assert!(p.get("max_tokens").is_none() && p.get("stream_options").is_none());
        let parts = p["messages"][0]["content"].as_array().unwrap();
        let shown = parts.iter().filter(|x| x["type"] == "image_url").count();
        assert_eq!(shown, GROQ_MAX_IMAGES, "Groq takes at most 3 images: the newest");
        assert_eq!(parts.last().unwrap()["text"], "go");
    }
}
