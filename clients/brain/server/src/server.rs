//! The WebSocket listener (`server/__init__.py` Hub): loopback only, one
//! thread per connection, one session per connection at `/v1/session`.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use skynet_protocol::SESSION_PATH;
use tungstenite::handshake::server::{Request, Response};
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, WebSocket};

use crate::Config;
use crate::session::{DRY_RUN_ONLY, EventError, Hub, Out, Session};

/// The biggest frame a client may send (a JPEG screenshot), as in Python.
pub const MAX_MESSAGE: usize = 8 << 20;

/// Bind a listener on `host:port`, refusing anything but loopback.
/// `localhost` is 127.0.0.1; port 0 picks a free port.
pub fn bind(host: &str, port: u16) -> Result<TcpListener, String> {
    let ip: IpAddr = if host == "localhost" {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        host.trim_matches(['[', ']'])
            .parse()
            .map_err(|_| format!("not an IP address: {host:?} (the brain listens on loopback only)"))?
    };
    if !ip.is_loopback() {
        return Err(format!("refusing to listen on {ip}: the brain listens on loopback only (127.0.0.1 or ::1)"));
    }
    TcpListener::bind(SocketAddr::new(ip, port)).map_err(|e| format!("cannot listen on {ip}:{port}: {e}"))
}

/// Accept connections until the listener fails.
pub fn serve(listener: TcpListener, cfg: Config) -> Result<(), String> {
    serve_with(listener, cfg, Arc::new(Hub::default()))
}

/// `serve` with a hub the caller keeps (the control channel shares it).
pub fn serve_with(listener: TcpListener, cfg: Config, hub: Arc<Hub>) -> Result<(), String> {
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("skynet-brain: accept failed: {e}");
                continue;
            }
        };
        // A listener on loopback only sees loopback peers; check anyway.
        if !stream.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
            continue;
        }
        let (cfg, hub) = (cfg.clone(), hub.clone());
        let spawned = std::thread::Builder::new()
            .name("skynet-conn".into())
            .spawn(move || connection(stream, cfg, hub));
        if let Err(e) = spawned {
            eprintln!("skynet-brain: no thread for a connection: {e}");
        }
    }
    Ok(())
}

fn close(ws: &mut WebSocket<TcpStream>, code: u16, reason: &str) {
    let _ = ws.close(Some(CloseFrame {
        code: CloseCode::from(code),
        reason: reason.to_string().into(),
    }));
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        match ws.read() {
            Ok(_) => continue,
            Err(_) => break,
        }
    }
}

fn read_timeout(ws: &mut WebSocket<TcpStream>, d: Duration) {
    let _ = ws.get_mut().set_read_timeout(Some(d.max(Duration::from_millis(1))));
}

enum Read {
    Msg(Message),
    Idle,
    Closed,
}

fn read(ws: &mut WebSocket<TcpStream>) -> Read {
    match ws.read() {
        Ok(Message::Close(_)) => Read::Closed,
        Ok(m) => Read::Msg(m),
        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) || e.raw_os_error() == Some(997) => Read::Idle,
        Err(_) => Read::Closed,
    }
}

/// One client connection: the handshake, session.create, then events
/// until the client goes away.
pub fn connection(stream: TcpStream, cfg: Config, hub: Arc<Hub>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut path = String::new();
    let callback = |req: &Request, resp: Response| {
        path = req.uri().path().to_string();
        Ok(resp)
    };
    let ws_cfg = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let Ok(mut ws) = tungstenite::accept_hdr_with_config(stream, callback, Some(ws_cfg)) else {
        return; // a port probe or a plain HTTP request
    };
    if path != SESSION_PATH {
        close(&mut ws, 1008, "expected /v1/session");
        return;
    }
    let (tx, rx) = channel();
    let session = Session::new(cfg, hub.clone(), tx);

    // The first message must be session.create, within ten seconds.
    read_timeout(&mut ws, Duration::from_secs(10));
    let first = match read(&mut ws) {
        Read::Msg(Message::Text(t)) => t.as_str().to_string(),
        Read::Closed => return,
        _ => String::new(),
    };
    let created = serde_json::from_str::<serde_json::Value>(&first)
        .map_err(|e| e.to_string())
        .and_then(|v| {
            if v.get("type").and_then(|t| t.as_str()) != Some("session.create") || !v["data"].is_object() {
                return Err("expected session.create".into());
            }
            session.create(v["data"].clone())
        });
    if created.is_err() {
        close(&mut ws, 1008, "invalid session.create or missing consent");
        return;
    }
    hub.sessions.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(&session));
    read_timeout(&mut ws, Duration::from_millis(10));
    let ok = pump(&mut ws, &session, &rx);
    session.close();
    let _ = drain(&mut ws, &rx);
    if ok {
        close(&mut ws, 1000, "");
    }
}

/// Send what the session queued. False when the socket is gone.
fn drain(ws: &mut WebSocket<TcpStream>, rx: &Receiver<Out>) -> bool {
    while let Ok(out) = rx.try_recv() {
        match out {
            Out::Text(t) => {
                if ws.send(Message::text(t)).is_err() {
                    return false;
                }
            }
            Out::Binary(b) => {
                if ws.send(Message::binary(b)).is_err() {
                    return false;
                }
            }
            Out::Close(code, reason) => {
                close(ws, code, &reason);
                return false;
            }
        }
    }
    true
}

/// Events until the client closes. True when the socket is still open.
fn pump(ws: &mut WebSocket<TcpStream>, session: &Arc<Session>, rx: &Receiver<Out>) -> bool {
    loop {
        if !drain(ws, rx) {
            return false;
        }
        let result = match read(ws) {
            Read::Idle => continue,
            Read::Closed => return false,
            Read::Msg(Message::Text(t)) => session.receive_text(t.as_str()),
            Read::Msg(Message::Binary(b)) => session.receive_binary(&b),
            Read::Msg(_) => continue, // ping and pong: tungstenite answers
        };
        match result {
            Ok(()) => {}
            Err(EventError::DryRunOnly) => session.error("dry_run_only", DRY_RUN_ONLY),
            Err(EventError::DemoOnly) => session.demo_only(),
            Err(EventError::MissingKey(message)) => session.error("missing_key", &message),
            Err(EventError::Bad(why)) => {
                eprintln!("skynet-brain: bad event: {why}");
                session.error("bad_event", "Invalid event or busy session");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listens_on_loopback_only() {
        assert!(bind("0.0.0.0", 0).is_err());
        assert!(bind("192.168.1.2", 0).is_err());
        assert!(bind("example.com", 0).is_err());
        let l = bind("127.0.0.1", 0).unwrap();
        assert!(l.local_addr().unwrap().ip().is_loopback());
        assert!(bind("localhost", 0).is_ok());
    }
}
