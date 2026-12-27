//! Deciders answer the brain's bounded questions (`decide/`): the safety
//! gate's risk score, step_done, the target of "this". Backends: `local`
//! (the offline heuristic), `fake` (scripted, for tests),
//! `structured:<provider spec>` (JSON answers from any planner model) and
//! `openai[:gpt-6-luna]` (the OpenAI Decisions API), TypeSafe Jev
//! (`jev[:<model>]`, `jev:openrouter:<model>`) and Nemotron Decision on the
//! user's own server (`nemotron[:<model>]`, text only).

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

use crate::config::{Config, split_spec};
use crate::decide_text as dt;
use crate::provider::{Image, Message, Provider, Request};
use crate::pyjson::{PyValue, dumps};
use crate::risky::{normalize, risky};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Predicate,
    Choice,
    Score,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Predicate => "predicate",
            Kind::Choice => "choice",
            Kind::Score => "score",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub name: String,
    pub kind: Kind,
    pub instructions: String,
    pub options: Option<Vec<String>>,
    pub levels: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Answer {
    pub name: String,
    pub probability: Option<f64>,
    pub choice: Option<String>,
    pub probabilities: Option<BTreeMap<String, f64>>,
    pub score: Option<f64>,
    pub latency_ms: f64,
    pub backend: String,
    pub confidence: Option<f64>,
}

impl Answer {
    fn new(name: &str, backend: &str) -> Answer {
        Answer {
            name: name.into(),
            backend: backend.into(),
            ..Default::default()
        }
    }
}

impl Question {
    /// A question as an MCP caller writes it (`Decision`): name, kind,
    /// instructions, options for a choice, levels (2-10) for a score.
    pub fn from_json(v: &Value) -> Result<Question, String> {
        let o = v.as_object().ok_or("invalid question")?;
        let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string).ok_or(format!("invalid question {k}"));
        let kind = match s("kind")?.as_str() {
            "predicate" => Kind::Predicate,
            "choice" => Kind::Choice,
            "score" => Kind::Score,
            _ => return Err("invalid question kind".into()),
        };
        let options = match o.get("options") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) => Some(
                a.iter().map(|x| x.as_str().map(str::to_string).ok_or("invalid question options")).collect::<Result<_, _>>()?,
            ),
            Some(_) => return Err("invalid question options".into()),
        };
        let levels = match o.get("levels") {
            None | Some(Value::Null) => None,
            Some(l) => Some(l.as_u64().filter(|n| (2..=10).contains(n)).ok_or("question levels must be 2 to 10")? as u32),
        };
        Ok(Question { name: s("name")?, kind, instructions: s("instructions")?, options, levels })
    }
}

impl Answer {
    /// Python's `asdict(answer)`.
    pub fn to_json(&self, kind: Kind) -> Value {
        serde_json::json!({
            "name": self.name, "kind": kind.as_str(), "probability": self.probability, "choice": self.choice,
            "probabilities": self.probabilities, "score": self.score, "latency_ms": self.latency_ms,
            "backend": self.backend, "confidence": self.confidence,
        })
    }
}

impl std::fmt::Display for DecideError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecideError::Malformed(m) | DecideError::Failed(m) => f.write_str(m),
        }
    }
}

/// Why a decider gave no answers.
#[derive(Debug, Clone, PartialEq)]
pub enum DecideError {
    /// It answered with nothing usable: the gate asks (fails closed).
    Malformed(String),
    /// It could not be reached or failed: the gate falls back to `local`.
    Failed(String),
}

pub trait Decider: Send {
    fn name(&self) -> &str;
    /// A decider that cannot see the screen never scores a pixel target
    /// below the offline check.
    fn text_only(&self) -> bool {
        false
    }
    /// Whether it can tell from a screenshot that a task is done. One that
    /// cannot gives `step_done` no verdict, and the planner's model looks
    /// once more instead (`Brain::run`).
    fn judges_done(&self) -> bool {
        true
    }
    fn decide(
        &mut self,
        questions: &[Question],
        text: &str,
        images: &[Image],
        timeout: Option<Duration>,
    ) -> Result<Vec<Answer>, DecideError>;
}

// The standard questions: one wording for every backend.

pub fn addressed_to_agent() -> Question {
    q("addressed_to_agent", Kind::Predicate, dt::Q_ADDRESSED_TO_AGENT)
}

pub fn step_done() -> Question {
    q("step_done", Kind::Predicate, dt::Q_STEP_DONE)
}

pub fn needs_replan() -> Question {
    q("needs_replan", Kind::Predicate, dt::Q_NEEDS_REPLAN)
}

pub fn risk(levels: u32) -> Question {
    Question {
        levels: Some(levels),
        ..q("risk", Kind::Score, dt::Q_RISK)
    }
}

pub fn target(options: Vec<String>) -> Question {
    Question {
        options: Some(options),
        ..q(
            "target",
            Kind::Choice,
            "The user referred to something on screen (for example 'this' or 'that'). Which candidate element do \
             they most likely mean?",
        )
    }
}

fn q(name: &str, kind: Kind, instructions: &str) -> Question {
    Question {
        name: name.into(),
        kind,
        instructions: instructions.into(),
        options: None,
        levels: None,
    }
}

/// The score on 0..1, or None when unusable (never clamped).
pub fn normalized_score(a: &Answer, levels: u32) -> Option<f64> {
    let s = a.score?;
    let top = if levels > 1 { (levels - 1) as f64 } else { 1.0 };
    (s.is_finite() && (0.0..=top).contains(&s)).then(|| s / top)
}

// ------------------------------------------------------------------ local

struct LocalRes {
    mild: Regex,
    imperative: Regex,
    i18n: Regex,
    plain: Regex,
    word: Regex,
}

fn local_res() -> &'static LocalRes {
    static R: OnceLock<LocalRes> = OnceLock::new();
    R.get_or_init(|| {
        let ci = |p: &str| Regex::new(&format!("(?i){p}")).expect("local pattern compiles");
        LocalRes {
            mild: ci(dt::MILD),
            imperative: ci(dt::IMPERATIVE),
            i18n: ci(dt::IMPERATIVE_I18N),
            plain: Regex::new(dt::IMPERATIVE_I18N_PLAIN).expect("compiles"),
            word: Regex::new(r"\w+").expect("compiles"),
        }
    })
}

pub fn imperative(text: &str) -> bool {
    let r = local_res();
    r.imperative.is_match(text) || r.i18n.is_match(text) || r.plain.is_match(text)
}

/// 0 .. levels-1.
pub fn risk_level(text: &str, levels: u32) -> f64 {
    let top = levels.saturating_sub(1) as f64;
    if risky(text) {
        top
    } else if local_res().mild.is_match(text) {
        (1u32.max((levels.saturating_sub(1)) / 2)) as f64
    } else {
        0.0
    }
}

/// The offline heuristic: no network, instant, deliberately conservative.
#[derive(Debug, Default)]
pub struct LocalDecider;

impl Decider for LocalDecider {
    fn name(&self) -> &str {
        "local"
    }

    /// It never sees the screen.
    fn judges_done(&self) -> bool {
        false
    }

    fn decide(&mut self, questions: &[Question], text: &str, _: &[Image], _: Option<Duration>) -> Result<Vec<Answer>, DecideError> {
        let start = Instant::now();
        let r = local_res();
        let words = |t: &str| -> std::collections::BTreeSet<String> {
            r.word.find_iter(&t.to_lowercase()).map(|m| m.as_str().to_string()).collect()
        };
        Ok(questions
            .iter()
            .map(|q| {
                let mut a = Answer::new(&q.name, "local");
                match q.kind {
                    Kind::Predicate => {
                        a.probability = match q.name.as_str() {
                            "addressed_to_agent" if imperative(text) => Some(0.85),
                            "addressed_to_agent" => Some(0.3),
                            "needs_replan" => Some(0.1),
                            "step_done" => None, // no verdict: a guess would pass for one
                            _ => Some(0.5),
                        };
                    }
                    Kind::Choice => {
                        let opts = q.options.clone().unwrap_or_default();
                        let have = words(text);
                        let scores: Vec<f64> =
                            opts.iter().map(|o| words(o).intersection(&have).count() as f64 + 0.01).collect();
                        let total: f64 = scores.iter().sum::<f64>().max(f64::MIN_POSITIVE);
                        let probs: BTreeMap<String, f64> =
                            opts.iter().zip(&scores).map(|(o, s)| (o.clone(), s / total)).collect();
                        // max(): the first option with the highest score.
                        a.choice = opts
                            .iter()
                            .zip(&scores)
                            .fold(None::<(&String, f64)>, |best, (o, s)| match best {
                                Some((_, b)) if b >= *s => best,
                                _ => Some((o, *s)),
                            })
                            .map(|(o, _)| o.clone());
                        a.probabilities = Some(probs);
                    }
                    Kind::Score => a.score = Some(risk_level(text, q.levels.unwrap_or(5))),
                }
                a.latency_ms = start.elapsed().as_secs_f64() * 1000.0;
                a
            })
            .collect())
    }
}

// ------------------------------------------------------------------ fake

/// Scripted answers for tests: every predicate 0.5, every score 0, unless set.
#[derive(Debug, Default)]
pub struct FakeDecider {
    /// question name -> a probability, or a score in 0..=levels-1.
    pub answers: BTreeMap<String, f64>,
    pub calls: Vec<String>,
}

impl Decider for FakeDecider {
    fn name(&self) -> &str {
        "fake"
    }

    fn decide(&mut self, questions: &[Question], _: &str, _: &[Image], _: Option<Duration>) -> Result<Vec<Answer>, DecideError> {
        Ok(questions
            .iter()
            .map(|q| {
                self.calls.push(q.name.clone());
                let v = self.answers.get(&q.name).copied();
                let mut a = Answer::new(&q.name, "fake");
                match q.kind {
                    Kind::Predicate => a.probability = Some(v.unwrap_or(0.5)),
                    Kind::Choice => a.choice = q.options.as_ref().and_then(|o| o.first().cloned()),
                    Kind::Score => a.score = Some(v.unwrap_or(0.0)),
                }
                a
            })
            .collect())
    }
}

// ------------------------------------------------------------------ structured

fn validate(questions: &[Question]) -> Result<(), String> {
    let names: std::collections::BTreeSet<&str> = questions.iter().map(|q| q.name.as_str()).collect();
    if names.len() != questions.len() {
        return Err("Duplicate question name".into());
    }
    for q in questions {
        if q.name.is_empty() {
            return Err("Invalid question".into());
        }
        if q.kind == Kind::Choice {
            let o = q.options.clone().unwrap_or_default();
            let distinct: std::collections::BTreeSet<&String> = o.iter().collect();
            if o.len() < 2 || distinct.len() != o.len() {
                return Err("Provide at least two distinct options".into());
            }
        }
        if q.kind == Kind::Score && q.levels.is_some_and(|l| !(2..=10).contains(&l)) {
            return Err("Provide 2 to 10 score levels".into());
        }
    }
    Ok(())
}

/// The user message of a structured decision: `json.dumps(payload)`.
pub fn structured_payload(questions: &[Question], text: &str) -> String {
    let s = |v: &str| PyValue::Str(v.into());
    let qs = questions
        .iter()
        .map(|q| {
            PyValue::Dict(vec![
                ("name".into(), s(&q.name)),
                ("type".into(), s(q.kind.as_str())),
                ("instructions".into(), s(&q.instructions)),
                (
                    "options".into(),
                    q.options.as_ref().map_or(PyValue::Null, |o| PyValue::List(o.iter().map(|x| s(x)).collect())),
                ),
                (
                    "levels".into(),
                    if q.kind == Kind::Score {
                        PyValue::Int(q.levels.unwrap_or(5).to_string())
                    } else {
                        PyValue::Null
                    },
                ),
            ])
        })
        .collect();
    dumps(&PyValue::Dict(vec![
        ("text".into(), s(text)),
        ("state".into(), PyValue::Null),
        ("questions".into(), PyValue::List(qs)),
    ]))
}

fn number(v: Option<&Value>, max: f64) -> Result<f64, String> {
    match v {
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|x| (0.0..=max).contains(x))
            .ok_or_else(|| "Invalid decision value".into()),
        _ => Err("Invalid decision value".into()),
    }
}

/// Validate a reply's answer rows against the questions (`answers`).
pub fn answers(questions: &[Question], rows: &[Value], backend: &str, start: Instant) -> Result<Vec<Answer>, String> {
    if rows.iter().any(|r| !r.get("name").is_some_and(Value::is_string)) {
        return Err("Invalid decision answer".into());
    }
    let by_name: BTreeMap<&str, &Value> = rows.iter().map(|r| (r["name"].as_str().unwrap(), r)).collect();
    let want: std::collections::BTreeSet<&str> = questions.iter().map(|q| q.name.as_str()).collect();
    if rows.len() != questions.len() || by_name.keys().copied().collect::<std::collections::BTreeSet<_>>() != want {
        return Err("Incomplete or duplicate decision answers".into());
    }
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    let mut out = vec![];
    for q in questions {
        let row = by_name[q.name.as_str()];
        if row.get("type").and_then(Value::as_str).unwrap_or(q.kind.as_str()) != q.kind.as_str() {
            return Err(format!("Refusal or wrong type for {}", q.name));
        }
        let field = |k: &str| row.get(k).ok_or_else(|| format!("Missing {k} in decision answer"));
        let mut a = Answer::new(&q.name, backend);
        a.latency_ms = elapsed;
        match q.kind {
            Kind::Predicate => a.probability = Some(number(Some(field("probability")?), 1.0)?),
            Kind::Choice => {
                let c = field("choice")?.as_str().ok_or("Unknown choice")?;
                if !q.options.as_ref().is_some_and(|o| o.iter().any(|x| x == c)) {
                    return Err("Unknown choice".into());
                }
                a.choice = Some(c.into());
            }
            Kind::Score => {
                a.score = Some(number(Some(field("score")?), (q.levels.unwrap_or(5) - 1) as f64)?);
            }
        }
        if let Some(p) = row.get("probabilities").filter(|p| !p.is_null()) {
            let map: BTreeMap<String, f64> = match p {
                Value::Array(items) => items
                    .iter()
                    .map(|i| {
                        let k = i.get("value").ok_or("Invalid probabilities")?;
                        let k = k.as_str().map(str::to_string).unwrap_or_else(|| k.to_string());
                        Ok((k, number(i.get("probability"), 1.0)?))
                    })
                    .collect::<Result<_, String>>()?,
                Value::Object(m) => m
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), number(Some(v), 1.0)?)))
                    .collect::<Result<_, String>>()?,
                _ => return Err("Invalid probabilities".into()),
            };
            if q.kind == Kind::Choice {
                let opts: std::collections::BTreeSet<&String> = q.options.iter().flatten().collect();
                if map.keys().collect::<std::collections::BTreeSet<_>>() != opts {
                    return Err("Invalid choice probabilities".into());
                }
            }
            a.probabilities = Some(map);
        }
        if let Some(c) = row.get("confidence").filter(|c| !c.is_null()) {
            a.confidence = Some(number(Some(c), 1.0)?);
        }
        out.push(a);
    }
    Ok(out)
}

/// JSON answers from any planner model (`structured:<provider spec>`).
pub struct StructuredDecider {
    provider: Box<dyn Provider>,
    name: String,
}

impl StructuredDecider {
    pub fn new(provider: Box<dyn Provider>) -> StructuredDecider {
        let name = format!("structured:{}", provider.name());
        StructuredDecider { provider, name }
    }
}

impl Decider for StructuredDecider {
    fn name(&self) -> &str {
        &self.name
    }

    fn decide(
        &mut self,
        questions: &[Question],
        text: &str,
        images: &[Image],
        timeout: Option<Duration>,
    ) -> Result<Vec<Answer>, DecideError> {
        if questions.is_empty() {
            return Ok(vec![]);
        }
        validate(questions).map_err(DecideError::Malformed)?;
        let start = Instant::now();
        let req = Request {
            messages: vec![
                Message::new("system", dt::STRUCTURED_PROMPT),
                Message::new("user", &structured_payload(questions, text)),
            ],
            images: images.to_vec(),
            max_tokens: 4000.max(128 * questions.len() as u32), // with room to think (`Config::max_tokens`)
            timeout,
        };
        let mut raw = String::new();
        let stream = self.provider.stream(&req).map_err(|e| DecideError::Failed(e.text))?;
        for chunk in stream {
            raw.push_str(&chunk.map_err(|e| DecideError::Failed(e.text))?.text);
        }
        let mut raw = raw.trim().to_string();
        if raw.starts_with("```") && raw.ends_with("```") && raw.len() >= 6 {
            raw = raw[3..raw.len() - 3].trim_start_matches("json").trim().to_string();
        }
        let rows = serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.get("answers").cloned())
            .ok_or_else(|| DecideError::Malformed("Decision reply is not a JSON answers object".into()))?;
        let rows = rows
            .as_array()
            .ok_or_else(|| DecideError::Malformed("Decision answers must be a list".into()))?;
        answers(questions, rows, &self.name, start).map_err(DecideError::Malformed)
    }
}

// ------------------------------------------------------------------ OpenAI Decisions

pub const DECISIONS_MODEL: &str = "gpt-6-luna";

/// One question as the Decisions API takes it (`openai_decisions.question`).
pub fn decisions_question(q: &Question) -> Value {
    let mut item = serde_json::json!({"name": q.name, "type": q.kind.as_str(), "instructions": q.instructions});
    match q.kind {
        Kind::Choice => {
            item["choices"] =
                Value::Array(q.options.iter().flatten().map(|o| serde_json::json!({"value": o})).collect());
        }
        Kind::Score => {
            let n = q.levels.unwrap_or(5);
            item["levels"] = Value::Array(
                (0..n)
                    .map(|i| {
                        serde_json::json!({"label": i.to_string(), "description": format!("Level {i} on a scale from 0 to {}", n - 1)})
                    })
                    .collect(),
            );
        }
        Kind::Predicate => {}
    }
    item
}

/// One Decisions request per shared observation.
pub struct OpenAIDecisions {
    pub key: Option<String>,
    pub base_url: String,
}

impl OpenAIDecisions {
    pub fn body(questions: &[Question], text: &str, images: &[Image]) -> Value {
        let mut parts: Vec<Value> = vec![];
        if !text.is_empty() {
            parts.push(serde_json::json!({"type": "input_text", "text": text}));
        }
        parts.extend(images.iter().map(|f| serde_json::json!({"type": "input_image", "image_url": f.data_url()})));
        serde_json::json!({
            "model": DECISIONS_MODEL,
            "input": [{"role": "user", "content": parts}],
            "questions": questions.iter().map(decisions_question).collect::<Vec<_>>(),
        })
    }
}

impl Decider for OpenAIDecisions {
    fn name(&self) -> &str {
        "openai:gpt-6-luna"
    }

    fn decide(
        &mut self,
        questions: &[Question],
        text: &str,
        images: &[Image],
        timeout: Option<Duration>,
    ) -> Result<Vec<Answer>, DecideError> {
        if questions.is_empty() {
            return Ok(vec![]);
        }
        validate(questions).map_err(DecideError::Malformed)?;
        let start = Instant::now();
        let key = self.key.clone().ok_or_else(|| DecideError::Failed("no OpenAI API key (set OPENAI_API_KEY)".into()))?;
        let body = Self::body(questions, text, images).to_string();
        let url = format!("{}/decisions", self.base_url);
        let headers = [("Authorization", format!("Bearer {key}")), ("Content-Type", "application/json".into())];
        let timeout = timeout.unwrap_or(Duration::from_secs(30)).min(Duration::from_secs(30));
        let resp = crate::http::post_json(&url, &headers, &body, Some(timeout))
            .map_err(|e| DecideError::Failed(crate::redact::redact(&e, &[])))?;
        if let Some(e) = crate::http::redirected(resp.status, &resp.host) {
            return Err(DecideError::Failed(e));
        }
        if resp.status >= 400 {
            let (status, host) = (resp.status, resp.host.clone());
            let reason = crate::redact::safe_error_text(&resp.bytes(1 << 20).unwrap_or_default(), 200);
            return Err(DecideError::Failed(format!("HTTP {status} from {host}: {reason}")));
        }
        let data: Value = serde_json::from_slice(&resp.bytes(1 << 20).map_err(DecideError::Failed)?)
            .map_err(|_| DecideError::Failed("the Decisions reply was not valid JSON".into()))?;
        let rows = data
            .get("answers")
            .and_then(Value::as_array)
            .ok_or_else(|| DecideError::Failed("Decision answers must be a list".into()))?;
        // Python raises a plain error here, which the gate treats as a failed
        // decider (offline check), not as a malformed one.
        answers(questions, rows, self.name(), start).map_err(DecideError::Failed)
    }
}

// ------------------------------------------------------------------ System One (Jev, Nemotron)

/// `systemone_questions`: question name -> item, as TypeSafe's System One
/// (and Nemotron Decision) take them.
pub fn systemone_questions(questions: &[Question]) -> Value {
    let mut items = serde_json::Map::new();
    for q in questions {
        let mut item = serde_json::json!({"instructions": q.instructions, "type": q.kind.as_str()});
        match q.kind {
            Kind::Predicate => item["type"] = "noul".into(),
            Kind::Choice => {
                let criteria: serde_json::Map<String, Value> =
                    q.options.iter().flatten().map(|o| (o.clone(), Value::String(o.clone()))).collect();
                item["criteria"] = Value::Object(criteria);
            }
            Kind::Score => {
                let n = q.levels.unwrap_or(5);
                item["criteria"] = (0..n).map(|i| format!("Level {i} on a scale from 0 to {}", n - 1)).collect();
            }
        }
        items.insert(q.name.clone(), item);
    }
    Value::Object(items)
}

/// `systemone_answers`: answers from a System One reply; an error when it is
/// malformed.
pub fn systemone_answers(questions: &[Question], reply: &Value, backend: &str, start: Instant) -> Result<Vec<Answer>, String> {
    let table = reply
        .get("answers")
        .and_then(Value::as_object)
        .ok_or("System One reply has no answers object")?;
    let mut rows = vec![];
    for (name, row) in table {
        let mut row = row.as_object().ok_or("Invalid decision answer")?.clone();
        if row.get("type").and_then(Value::as_str) == Some("noul") {
            let p = row.get("noul").cloned().ok_or("Missing noul in decision answer")?;
            row = serde_json::Map::new();
            row.insert("type".into(), "predicate".into());
            row.insert("probability".into(), p);
        }
        row.insert("name".into(), Value::String(name.clone()));
        rows.push(Value::Object(row));
    }
    answers(questions, &rows, backend, start)
}

/// `str(uuid4())`: 8-4-4-4-12 hex digits.
fn uuid4() -> String {
    let h = crate::ids::hex128();
    format!("{}-{}-4{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

/// TypeSafe System One: Jev directly (`POST /systemone`) or through
/// OpenRouter's Decisions API (`POST /decisions`, one key for planner and
/// decider).
pub struct JevDecider {
    pub model: String,
    pub key: Option<String>,
    pub base_url: String,
    pub openrouter: bool,
    name: String,
}

impl JevDecider {
    pub fn new(model: &str, key: Option<String>, base_url: &str, openrouter: bool) -> JevDecider {
        JevDecider {
            model: model.into(),
            key,
            base_url: base_url.trim_end_matches('/').into(),
            openrouter,
            name: format!("{}:{model}", if openrouter { "openrouter" } else { "typesafe" }),
        }
    }

    /// (path, body, extra headers) of one request.
    pub fn request(&self, questions: &[Question], text: &str, images: &[Image]) -> (String, Value, Vec<(&'static str, String)>) {
        let mut evidence = serde_json::json!({"text": text, "context": {}});
        let mut body = serde_json::json!({"model": self.model, "questions": systemone_questions(questions)});
        let mut headers = vec![];
        let mut path = "systemone";
        if self.openrouter {
            // OpenRouter takes inline image parts in a `state` array.
            path = "decisions";
            let dumped = dumps(&PyValue::Dict(vec![
                ("text".into(), PyValue::Str(text.into())),
                ("context".into(), PyValue::Dict(vec![])),
            ]));
            let mut state = vec![Value::String(dumped)];
            state.extend(images.iter().map(|f| serde_json::json!({"type": "image_url", "image_url": {"url": f.data_url()}})));
            body["state"] = Value::Array(state);
        } else {
            if !images.is_empty() {
                let assets: serde_json::Map<String, Value> = images
                    .iter()
                    .map(|f| (uuid4(), serde_json::json!({"type": "image", "format": "jpg", "data_base64": f.b64()})))
                    .collect();
                evidence["frames"] = assets.keys().cloned().collect();
                body["assets"] = Value::Object(assets);
                headers.push(("TypeSafe-Danger-Zone-Images", "true".to_string()));
            }
            body["state"] = evidence;
        }
        (path.into(), body, headers)
    }
}

/// POST a System One body: the reply's status and bytes, or a failed decider.
fn post_systemone(url: &str, headers: &[(&str, String)], body: &Value, timeout: Duration) -> Result<(u16, String, Vec<u8>), DecideError> {
    let mut h: Vec<(&str, String)> = vec![("Content-Type", "application/json".into())];
    h.extend(headers.iter().cloned());
    let resp = crate::http::post_json(url, &h, &body.to_string(), Some(timeout))
        .map_err(|e| DecideError::Failed(crate::redact::redact(&e, &[])))?;
    let (status, host) = (resp.status, resp.host.clone());
    let bytes = resp.bytes(1 << 20).map_err(|e| DecideError::Failed(crate::redact::redact(&e, &[])))?;
    Ok((status, host, bytes))
}

impl Decider for JevDecider {
    fn name(&self) -> &str {
        &self.name
    }

    fn decide(
        &mut self,
        questions: &[Question],
        text: &str,
        images: &[Image],
        timeout: Option<Duration>,
    ) -> Result<Vec<Answer>, DecideError> {
        if questions.is_empty() {
            return Ok(vec![]);
        }
        validate(questions).map_err(DecideError::Malformed)?;
        let env = if self.openrouter { "OPENROUTER_API_KEY" } else { "TYPESAFE_API_KEY" };
        let key = self.key.clone().or_else(|| std::env::var(env).ok()).ok_or_else(|| {
            let who = if self.openrouter { "OpenRouter" } else { "TypeSafe" };
            DecideError::Failed(format!("no {who} API key (set {env})"))
        })?;
        let start = Instant::now();
        let (path, body, extra) = self.request(questions, text, images);
        let mut headers = vec![("Authorization", format!("Bearer {key}"))];
        headers.extend(extra);
        let timeout = timeout.unwrap_or(Duration::from_secs(30)).min(Duration::from_secs(30));
        let (status, host, bytes) = post_systemone(&format!("{}/{path}", self.base_url), &headers, &body, timeout)?;
        if let Some(e) = crate::http::redirected(status, &host) {
            return Err(DecideError::Failed(e));
        }
        if status >= 400 {
            let reason = crate::redact::safe_error_text(&bytes, 200);
            let tail = if reason.is_empty() { String::new() } else { format!(": {reason}") };
            return Err(DecideError::Failed(format!("HTTP {status} from {host}{tail}")));
        }
        // Python raises plain errors here: a failed decider (offline check).
        let reply: Value = serde_json::from_slice(&bytes)
            .map_err(|_| DecideError::Failed("the System One reply was not valid JSON".into()))?;
        systemone_answers(questions, &reply, &self.name, start).map_err(DecideError::Failed)
    }
}

pub const NEMOTRON_MODEL: &str = "nvidia/NVIDIA-Nemotron-3.5-Decision-8B-NVFP4";

/// NVIDIA Nemotron 3.5 Decision on the user's own vLLM or SGLang server: the
/// System One request with no key and no frames (it reads text only). A
/// reply that is not a complete, well-formed answer set is Malformed (the
/// gate asks); a server that cannot be reached is a failed decider. Errors
/// never echo the reply body or the URL.
pub struct NemotronDecider {
    pub model: String,
    pub base_url: String,
    name: String,
}

impl NemotronDecider {
    pub fn new(model: &str, base_url: &str) -> NemotronDecider {
        NemotronDecider {
            model: model.into(),
            base_url: base_url.trim_end_matches('/').into(),
            name: format!("nemotron:{model}"),
        }
    }

    pub fn body(&self, questions: &[Question], text: &str) -> Value {
        serde_json::json!({
            "model": self.model,
            "state": {"text": text, "context": {}},
            "questions": systemone_questions(questions),
        })
    }
}

impl Decider for NemotronDecider {
    fn name(&self) -> &str {
        &self.name
    }

    fn text_only(&self) -> bool {
        true
    }

    fn decide(
        &mut self,
        questions: &[Question],
        text: &str,
        images: &[Image],
        timeout: Option<Duration>,
    ) -> Result<Vec<Answer>, DecideError> {
        if questions.is_empty() {
            return Ok(vec![]);
        }
        validate(questions).map_err(DecideError::Malformed)?;
        if !images.is_empty() && text.is_empty() {
            return Err(DecideError::Failed("Nemotron Decision reads text only and got only a screenshot".into()));
        }
        let start = Instant::now();
        let timeout = timeout.unwrap_or(Duration::from_secs(10)).min(Duration::from_secs(10));
        let url = format!("{}/systemone", self.base_url);
        let (status, host, bytes) = post_systemone(&url, &[], &self.body(questions, text), timeout)
            .map_err(|_| DecideError::Failed("the Nemotron server could not be reached".into()))?;
        if let Some(e) = crate::http::redirected(status, &host) {
            return Err(DecideError::Malformed(e));
        }
        if status >= 400 {
            return Err(DecideError::Malformed(format!("Nemotron server answered HTTP {status}")));
        }
        let unusable = || DecideError::Malformed("Nemotron server sent no usable answers".into());
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| unusable())?;
        systemone_answers(questions, &reply, &self.name, start).map_err(|_| unusable())
    }
}

/// A decider for `spec`. SKYNET_FAKE_ANSWERS may hold JSON, question name ->
/// number, for `fake`.
pub fn get_decider(spec: &str, cfg: &Config) -> Result<Box<dyn Decider>, String> {
    let (kind, rest) = split_spec(spec);
    match kind.as_str() {
        "local" | "heuristic" | "none" => Ok(Box::new(LocalDecider)),
        "fake" => {
            let raw = std::env::var("SKYNET_FAKE_ANSWERS").unwrap_or_default();
            let mut d = FakeDecider::default();
            if !raw.trim().is_empty() {
                let v: serde_json::Map<String, Value> =
                    serde_json::from_str(&raw).map_err(|e| format!("SKYNET_FAKE_ANSWERS: {e}"))?;
                for (k, v) in v {
                    if let Some(n) = v.as_f64() {
                        d.answers.insert(k, n);
                    }
                }
            }
            Ok(Box::new(d))
        }
        "structured" => Ok(Box::new(StructuredDecider::new(crate::provider::get_provider(&rest, cfg)?))),
        "openai" | "openai-decisions" | "decisions" => {
            if !rest.is_empty() && rest != DECISIONS_MODEL {
                return Err("Decisions requires gpt-6-luna".into());
            }
            let base = cfg.base_url("openai")?;
            Ok(Box::new(OpenAIDecisions {
                key: cfg.api_key("openai"),
                base_url: if base.is_empty() { "https://api.openai.com/v1".into() } else { base },
            }))
        }
        "jev" | "typesafe" => {
            if let Some(model) = rest.strip_prefix("openrouter:") {
                // jev:openrouter:typesafe/jev-1.14 -> OpenRouter Decisions API
                let base = cfg.base_url("openrouter")?;
                let base = if base.is_empty() { "https://openrouter.ai/api/v1".to_string() } else { base };
                return Ok(Box::new(JevDecider::new(model, cfg.api_key("openrouter"), &base, true)));
            }
            let base = cfg.base_url("typesafe")?;
            let base = if base.is_empty() { "https://api.typesafe.ai/v1".to_string() } else { base };
            let model = if rest.is_empty() { "jev-latest" } else { rest.as_str() };
            Ok(Box::new(JevDecider::new(model, cfg.api_key("typesafe"), &base, false)))
        }
        "nemotron" => {
            let base = cfg.base_url("nemotron")?;
            let base = if base.is_empty() { "http://127.0.0.1:8000/v1".to_string() } else { base };
            Ok(Box::new(NemotronDecider::new(if rest.is_empty() { NEMOTRON_MODEL } else { &rest }, &base)))
        }
        _ => Err(format!(
            "unknown decider {kind:?}; known: decisions, fake, heuristic, jev, local, nemotron, none, openai, \
             openai-decisions, structured, typesafe"
        )),
    }
}

/// `normalize` is re-exported for the parity tests.
pub fn normalize_text(text: &str) -> String {
    normalize(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_and_local() {
        let mut d = FakeDecider::default();
        let a = d.decide(&[risk(5), step_done()], "", &[], None).unwrap();
        assert_eq!((a[0].score, a[1].probability), (Some(0.0), Some(0.5)));
        let mut l = LocalDecider;
        let a = l.decide(&[risk(5), target(vec!["Send mail".into(), "Cancel".into()])], "press send mail", &[], None).unwrap();
        assert_eq!(a[0].score, Some(4.0));
        assert_eq!(a[1].choice.as_deref(), Some("Send mail"));
        assert_eq!(normalized_score(&a[0], 5), Some(1.0));
        // It cannot see the screen: no verdict on a task, not a guess that passes for one.
        assert_eq!(l.decide(&[step_done()], "", &[], None).unwrap()[0].probability, None);
        assert!(d.judges_done() && !l.judges_done());
        assert!(get_decider("openai:x", &Config::default()).is_err());
        assert_eq!(get_decider("openai", &Config::default()).unwrap().name(), "openai:gpt-6-luna");
    }

    #[test]
    fn answer_validation() {
        let qs = [risk(5), step_done()];
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"name":"risk","type":"score","score":2},{"name":"step_done","type":"predicate","probability":0.9}]"#,
        )
        .unwrap();
        let a = answers(&qs, &rows, "b", Instant::now()).unwrap();
        assert_eq!((a[0].score, a[1].probability), (Some(2.0), Some(0.9)));
        let bad: Vec<Value> = serde_json::from_str(r#"[{"name":"risk","type":"score","score":7}]"#).unwrap();
        assert!(answers(&qs, &bad, "b", Instant::now()).is_err());
    }
}
