//! Local-only JSONL log of timings and events (`telemetry.py`). Nothing
//! ever leaves the machine.
//!
//! One file per session under `runs_dir` when `log_sessions` is on (`serve
//! --runs-dir DIR` turns it on). Each line is a JSON object with `t`
//! (session seconds, 4 decimals), `type` and fields, in the order written.
//! Frames are not stored, only their sizes and timestamps. Typed text is
//! stored, except text typed into a password field, which the planner logs
//! as `type "•••••••"` (`redact::masked_entry`). Treat the runs folder as
//! private anyway: a new folder is owner-only and so is every log (POSIX
//! modes; on Windows the user's profile ACLs).
//! `skynet-brain replay` reads these files.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value};

pub struct Telemetry {
    pub path: PathBuf,
    file: Mutex<Option<File>>,
}

impl Telemetry {
    /// Open `<runs_dir>/<session_id>.jsonl` for appending.
    pub fn open(runs_dir: &Path, session_id: &str) -> std::io::Result<Telemetry> {
        if !runs_dir.is_dir() {
            if let Some(parent) = runs_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            let mut b = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b.recursive(true).create(runs_dir)?;
        }
        let path = runs_dir.join(format!("{session_id}.jsonl"));
        let mut o = std::fs::OpenOptions::new();
        o.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let file = o.open(&path)?;
        Ok(Telemetry {
            path,
            file: Mutex::new(Some(file)),
        })
    }

    /// One record: `{"t": t, "type": kind, ...fields}`, written and flushed.
    pub fn event(&self, t: f64, kind: &str, fields: Value) {
        // `t` and `type` first, as Python writes them; then the fields.
        let mut line = format!("{{\"t\":{},\"type\":{}", round4(t), Value::String(kind.into()));
        if let Value::Object(f) = fields {
            for (k, v) in f.into_iter().filter(|(k, _)| k != "t" && k != "type") {
                line.push_str(&format!(",{}:{v}", Value::String(k)));
            }
        }
        line.push_str("}\n");
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = guard.as_mut() {
            let _ = f.write_all(line.as_bytes()).and_then(|_| f.flush());
        }
    }

    pub fn close(&self) {
        self.file.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// Python's `round(x, 4)` for a JSON number.
pub fn round4(t: f64) -> Value {
    serde_json::Number::from_f64((t * 10_000.0).round() / 10_000.0).map_or(Value::Null, Value::Number)
}

/// Milliseconds between two marks, one decimal (`clock.ms`).
fn ms(a: Option<f64>, b: Option<f64>) -> Value {
    match (a, b) {
        (Some(a), Some(b)) => serde_json::Number::from_f64(((b - a) * 1000.0 * 10.0).round() / 10.0)
            .map_or(Value::Null, Value::Number),
        _ => Value::Null,
    }
}

/// Session-clock marks (seconds) for one command (`ActionTiming`).
#[derive(Debug, Clone, Default)]
pub struct ActionTiming {
    pub turn: u32,
    pub index: u32,
    pub command: String,
    pub frame_t: Option<f64>,
    pub request_t: Option<f64>,
    pub headers_t: Option<f64>,
    pub line_start_t: Option<f64>,
    pub line_done_t: Option<f64>,
    pub dispatched_t: Option<f64>,
    pub app_response_t: Option<f64>,
    pub feedback_t: Option<f64>,
    pub extra: Map<String, Value>,
}

impl ActionTiming {
    /// `clocks()`: the derived durations in ms.
    pub fn clocks(&self) -> Value {
        let headers = self.headers_t.or(self.request_t);
        serde_json::json!({
            "observation": ms(self.frame_t, self.request_t),
            "transport": ms(self.request_t, self.headers_t),
            "inference": ms(headers, self.line_start_t),
            "dispatch": ms(self.line_done_t, self.dispatched_t),
            "app_response": ms(self.dispatched_t, self.app_response_t),
            "feedback": ms(self.app_response_t, self.feedback_t),
            "line": ms(self.line_start_t, self.line_done_t),
            "total": ms(self.frame_t, self.dispatched_t),
        })
    }

    /// Milliseconds from the frame to `t`.
    pub fn since_frame(&self, t: Option<f64>) -> Value {
        ms(self.frame_t, t)
    }

    /// `to_dict()`: the fields as the `timing` record holds them.
    pub fn to_json(&self) -> Value {
        let f = |v: Option<f64>| v.and_then(serde_json::Number::from_f64).map_or(Value::Null, Value::Number);
        serde_json::json!({
            "turn": self.turn,
            "index": self.index,
            "command": self.command,
            "frame_t": f(self.frame_t),
            "request_t": f(self.request_t),
            "headers_t": f(self.headers_t),
            "line_start_t": f(self.line_start_t),
            "line_done_t": f(self.line_done_t),
            "dispatched_t": f(self.dispatched_t),
            "app_response_t": f(self.app_response_t),
            "feedback_t": f(self.feedback_t),
            "extra": self.extra,
            "clocks": self.clocks(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_are_jsonl_with_t_and_type_first() {
        let dir = std::env::temp_dir().join(format!("skynet-runs-{}", crate::ids::hex128()));
        let t = Telemetry::open(&dir.join("runs"), "s_1").unwrap();
        t.event(1.234567, "turn", serde_json::json!({"turn": 1}));
        t.close();
        t.event(2.0, "lost", serde_json::json!({}));
        let text = std::fs::read_to_string(dir.join("runs/s_1.jsonl")).unwrap();
        assert_eq!(text, "{\"t\":1.2346,\"type\":\"turn\",\"turn\":1}\n");
        let timing = ActionTiming {
            turn: 1,
            index: 2,
            command: "click 1 2".into(),
            frame_t: Some(1.0),
            request_t: Some(1.1),
            line_start_t: Some(1.5),
            line_done_t: Some(1.6),
            dispatched_t: Some(1.65),
            ..Default::default()
        };
        let v = timing.to_json();
        assert_eq!(v["clocks"]["inference"], 400.0);
        assert_eq!(v["clocks"]["transport"], Value::Null);
        assert_eq!(v["clocks"]["total"], 650.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
