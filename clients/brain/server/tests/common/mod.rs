//! A local mock HTTP server for the provider tests: it records each request
//! and answers with the next canned reply (the last one repeats). Loopback
//! only; no real API is ever called.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// The body as sent (binary uploads).
    pub raw: Vec<u8>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

pub struct Mock {
    pub base: String,
    pub requests: Arc<Mutex<Vec<Recorded>>>,
}

/// One HTTP reply: status and body, sent chunked (the way streaming
/// servers send SSE) in pieces of `chunk` bytes.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
    pub chunk: usize,
}

pub fn sse(events: &[serde_json::Value], done: bool) -> Reply {
    let mut body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    if done {
        body.push_str("data: [DONE]\n\n");
    }
    Reply {
        status: 200,
        content_type: "text/event-stream",
        body,
        chunk: 17,
    }
}

pub fn error(status: u16, body: &str) -> Reply {
    Reply {
        status,
        content_type: "application/json",
        body: body.into(),
        chunk: 4096,
    }
}

pub fn serve(replies: Vec<Reply>) -> Mock {
    serve_full(replies.into_iter().map(|r| (r, "", false)).collect())
}

/// `serve`, with more header lines for each reply (each ending in CRLF) and
/// whether its connection breaks off where the body ends.
pub fn serve_full(replies: Vec<(Reply, &'static str, bool)>) -> Mock {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let requests = Arc::new(Mutex::new(vec![]));
    let rec = requests.clone();
    std::thread::spawn(move || {
        let mut i = 0;
        for stream in l.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            if r.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
            let mut headers = vec![];
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let h = h.trim_end().to_string();
                if h.is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            let len: usize = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            r.read_exact(&mut body).unwrap();
            rec.lock().unwrap().push(Recorded {
                method,
                path,
                headers,
                body: String::from_utf8_lossy(&body).into_owned(),
                raw: body.clone(),
            });
            let (reply, more, breaks) = replies[i.min(replies.len() - 1)].clone();
            i += 1;
            let mut out = format!(
                "HTTP/1.1 {} X\r\nContent-Type: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n{more}\r\n",
                reply.status, reply.content_type
            )
            .into_bytes();
            for piece in reply.body.as_bytes().chunks(reply.chunk.max(1)) {
                out.extend(format!("{:x}\r\n", piece.len()).into_bytes());
                out.extend(piece);
                out.extend(b"\r\n");
            }
            out.extend(if breaks { &b"40\r\nhalf"[..] } else { &b"0\r\n\r\n"[..] });
            let _ = s.write_all(&out);
        }
    });
    Mock { base, requests }
}
