//! The owner-only control channel (`server/__init__.py`, Windows variant):
//! a loopback TCP port whose number and a random per-run token go to
//! `~/.skynet/control-<ws port>.json` (protected by the user profile's
//! ACLs). Each connection sends one JSON line with `op`, its arguments and
//! the token, and gets one JSON line back: `{"value": ...}`, `{"error": ...}`
//! or `{"offline": true}` when no app session is connected. `skynet-brain
//! mcp` is the client.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::session::Hub;

/// `~/.skynet/control-<port>.json`.
pub fn endpoint_path(port: u16) -> PathBuf {
    crate::config::home().join(".skynet").join(format!("control-{port}.json"))
}

/// The endpoint file; removed when this is dropped.
pub struct Control {
    pub path: PathBuf,
    pub port: u16,
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Equal without an early exit (`hmac.compare_digest`).
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Write `text` to `path` through a temporary file in the same folder.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{}.{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("control"), crate::ids::hex128()));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Listen on 127.0.0.1 (a free port), write the endpoint for `ws_port`,
/// answer requests for the hub's session on a thread per connection.
pub fn start(hub: Arc<Hub>, ws_port: u16) -> Result<Control, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("control port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = format!("{}{}", crate::ids::hex128(), crate::ids::hex128());
    let path = endpoint_path(ws_port);
    write_atomic(&path, &json!({"port": port, "token": token}).to_string())?;
    std::thread::Builder::new()
        .name("skynet-control".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if !stream.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
                    continue;
                }
                let (hub, token) = (hub.clone(), token.clone());
                let _ = std::thread::Builder::new().name("skynet-control-req".into()).spawn(move || handle(stream, &hub, &token));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Control { path, port })
}

fn handle(mut stream: TcpStream, hub: &Hub, token: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut line = String::new();
    let read = stream.try_clone().map(|r| BufReader::new(r).take(256 << 10).read_line(&mut line));
    let result = match read {
        Ok(Ok(_)) => answer(&line, hub, token),
        _ => json!({"error": "control request failed"}),
    };
    let _ = stream.write_all(format!("{result}\n").as_bytes());
    let _ = stream.flush();
}

fn answer(line: &str, hub: &Hub, token: &str) -> Value {
    let Ok(Value::Object(mut req)) = serde_json::from_str::<Value>(line) else {
        return json!({"error": "control request failed"});
    };
    let presented = req.remove("token");
    if !presented.as_ref().and_then(Value::as_str).is_some_and(|t| same(t.as_bytes(), token.as_bytes())) {
        return json!({"error": "unauthorized"});
    }
    let sessions = hub.live_sessions();
    match sessions.as_slice() {
        [] => json!({"offline": true}),
        [s] => {
            let op = req.remove("op").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            match s.call(&op, &req) {
                Ok(v) => json!({ "value": v }),
                Err(e) => json!({ "error": e }),
            }
        }
        _ => json!({"error": "connect only one app for MCP control"}),
    }
}

/// The client side: one request to the brain whose endpoint file is at
/// `path`. None: no brain (no file, a stale one, nothing listening).
pub fn request(path: &Path, op: &str, args: &Map<String, Value>) -> Option<Value> {
    let endpoint: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let port = endpoint.get("port")?.as_u64()? as u16;
    let token = endpoint.get("token")?.as_str()?.to_string();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).ok()?;
    let mut req = args.clone();
    req.insert("op".into(), json!(op));
    req.insert("token".into(), json!(token));
    stream.write_all(format!("{}\n", Value::Object(req)).as_bytes()).ok()?;
    // An act or a task start can take a while: wait as long as it runs.
    let _ = stream.set_read_timeout(None);
    let mut line = String::new();
    BufReader::new(stream).take(64 << 20).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_compare_whole() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd") && !same(b"abc", b"ab"));
    }
}
