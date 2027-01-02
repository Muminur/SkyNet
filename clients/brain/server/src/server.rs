//! The WebSocket listener (`server/__init__.py` Hub): loopback only, one
//! session per connection at `/v1/session`, and none for a page in a browser
//! (a handshake with an `Origin` header). A connection has two threads: one
//! waits for the client's events, the other sends what the session queues, as
//! soon as it is queued.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use skynet_protocol::SESSION_PATH;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::StatusCode;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, WebSocket};

use crate::Config;
use crate::session::{DRY_RUN_ONLY, EventError, Hub, Out, Session};

/// The biggest frame a client may send (a JPEG screenshot), as in Python.
pub const MAX_MESSAGE: usize = 8 << 20;

/// How long one write to the socket may wait for a client that does not read,
/// before the connection counts as lost. A message can take several writes,
/// each with this limit. Long: a client may be asking its user something.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a waiting connection looks whether the sender gave its client up:
/// on Windows `shutdown` does not end a read that waits. No message, in or
/// out, waits for this.
const GONE_CHECK: Duration = Duration::from_secs(1);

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
        Err(tungstenite::Error::Io(e)) if timed_out(&e) => Read::Idle,
        Err(_) => Read::Closed,
    }
}

/// The read only ran out of time (997: how Windows may say it).
fn timed_out(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) || e.raw_os_error() == Some(997)
}

fn lock(ws: &Mutex<WebSocket<TcpStream>>) -> MutexGuard<'_, WebSocket<TcpStream>> {
    ws.lock().unwrap_or_else(|e| e.into_inner())
}

/// `read` of what has already arrived, without waiting for more. The socket
/// is as it was again before the lock goes to the sender, whose writes wait.
fn read_now(ws: &Mutex<WebSocket<TcpStream>>) -> Read {
    let mut ws = lock(ws);
    if ws.get_ref().set_nonblocking(true).is_err() {
        return Read::Closed;
    }
    let got = read(&mut ws);
    if ws.get_ref().set_nonblocking(false).is_err() {
        return Read::Closed;
    }
    got
}

/// Runs its function when it goes away, on a panic too.
struct AtEnd<F: Fn()>(F);

impl<F: Fn()> Drop for AtEnd<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

/// One client connection: the handshake, session.create, then events
/// until the client goes away.
pub fn connection(stream: TcpStream, cfg: Config, hub: Arc<Hub>) {
    connection_with(stream, cfg, hub, WRITE_TIMEOUT)
}

fn connection_with(stream: TcpStream, cfg: Config, hub: Arc<Hub>, write_timeout: Duration) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut path = String::new();
    let callback = |req: &Request, resp: Response| {
        // A browser names the page that opens a WebSocket, in `Origin`, on
        // every handshake; the apps send no such header. A page in the
        // person's own browser can reach 127.0.0.1: it gets no session, as in
        // the Python brain (`origins=[None]`).
        if req.headers().contains_key("origin") {
            let mut refused = ErrorResponse::new(None);
            *refused.status_mut() = StatusCode::FORBIDDEN;
            return Err(refused);
        }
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
    let session = Session::new(cfg, hub.clone(), tx.clone());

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
    let Ok(socket) = ws.get_ref().try_clone() else { return session.close() };
    // On Windows each of the two handles has timeouts of its own: `socket` waits, `ws` writes.
    let _ = socket.set_read_timeout(Some(GONE_CHECK));
    let _ = ws.get_ref().set_write_timeout(Some(write_timeout));
    let (ws, gone) = (Mutex::new(ws), AtomicBool::new(false));
    std::thread::scope(|threads| {
        let sender = std::thread::Builder::new().name("skynet-send".into()).spawn_scoped(threads, || {
            // Nothing can be sent any more: `pump` stops waiting for the client.
            // The flag is enough, should Windows refuse the shutdown; that tells the client at once.
            let _gone = AtEnd(|| {
                gone.store(true, Ordering::Release);
                let _ = lock(&ws).get_ref().shutdown(Shutdown::Both);
            });
            send_all(&ws, rx);
        });
        let _end = AtEnd(|| drop(tx.send(Out::End))); // after what is queued by then
        match sender {
            Ok(_) => pump(&ws, &socket, &session, &gone),
            Err(e) => eprintln!("skynet-brain: no thread for a connection: {e}"),
        }
        session.close();
    });
}

/// Send what the session queues, in that order, until the connection is over.
fn send_all(ws: &Mutex<WebSocket<TcpStream>>, rx: Receiver<Out>) {
    for out in rx {
        let mut ws = lock(ws);
        let sent = match out {
            Out::Text(t) => ws.send(Message::text(t)),
            Out::Binary(b) => ws.send(Message::binary(b)),
            Out::Close(code, reason) => {
                read_timeout(&mut ws, Duration::from_millis(10));
                return close(&mut ws, code, &reason);
            }
            Out::End => return,
        };
        if sent.is_err() {
            return; // the client is gone, or did not read for `WRITE_TIMEOUT`
        }
    }
}

/// Events until the connection is over. The wait for the next one is on the
/// socket alone, without the lock, so the sender never waits for the client.
fn pump(ws: &Mutex<WebSocket<TcpStream>>, socket: &TcpStream, session: &Arc<Session>, gone: &AtomicBool) {
    loop {
        // All that is there first: one read of the socket may hold several events.
        let result = match read_now(ws) {
            Read::Idle if gone.load(Ordering::Acquire) => return,
            Read::Idle => match socket.peek(&mut [0]) {
                Err(e) if !timed_out(&e) && e.kind() != ErrorKind::Interrupted => return,
                _ => continue, // something came, the end of the stream, or GONE_CHECK
            },
            Read::Closed => return,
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
    use std::io::{BufRead, BufReader, Write};

    use serde_json::{Value, json};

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

    const LONG: Duration = Duration::from_secs(30);

    /// A client with an open session, the brain's session, and the brain's
    /// connection thread, which tells when it ends.
    fn connected(write_timeout: Duration) -> (WebSocket<TcpStream>, Arc<Session>, Receiver<()>) {
        let (listener, hub) = (bind("127.0.0.1", 0).unwrap(), Arc::new(Hub::default()));
        let addr = listener.local_addr().unwrap();
        let (ended, end) = channel();
        let h = hub.clone();
        std::thread::spawn(move || {
            connection_with(listener.accept().unwrap().0, Config::default(), h, write_timeout);
            let _ = ended.send(());
        });
        let stream = TcpStream::connect(addr).unwrap();
        stream.set_nodelay(true).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        let mut ws = tungstenite::client::client(format!("ws://{addr}{SESSION_PATH}"), stream).unwrap().0;
        ws.send(event("session.create", json!({"client": "t/0", "modes": ["dry-run"], "mode": "dry-run"}))).unwrap();
        assert_eq!(json_of(&ws.read().unwrap())["type"], "session.created");
        let session = hub.sessions.lock().unwrap()[0].upgrade().unwrap();
        session.error("ready", ""); // what a new session says by itself comes before this
        while json_of(&ws.read().unwrap())["data"]["code"] != "ready" {}
        (ws, session, end)
    }

    fn event(kind: &str, data: Value) -> Message {
        Message::text(json!({"type": kind, "id": "evt_1", "session": null, "ts": 0.0, "data": data}).to_string())
    }

    fn json_of(m: &Message) -> Value {
        serde_json::from_str(m.to_text().unwrap()).unwrap()
    }

    /// Each message is queued only once the one before it has arrived, so each
    /// would wait for the socket's next poll, if there were one: 10 ms and more.
    #[test]
    fn a_message_goes_out_when_it_is_queued_not_at_the_next_poll() {
        let (mut ws, session, _end) = connected(LONG);
        let start = Instant::now();
        for i in 0..500 {
            session.error("test", &i.to_string());
            assert_eq!(json_of(&ws.read().unwrap())["data"]["message"], i.to_string());
        }
        assert!(start.elapsed() < Duration::from_millis(2500), "500 messages took {:?}", start.elapsed());
    }

    /// Many events in one write of the client, a ping among them, and one cut
    /// in two: all are answered while the brain sends on its own, and what it
    /// sends keeps its order.
    #[test]
    fn events_are_all_read_however_they_arrive_while_the_brain_sends_in_order() {
        let (mut ws, session, end) = connected(LONG);
        let (many, other) = (200, 200);
        let bad = |i: usize| event("say", json!({"text": i}));
        for i in 0..many {
            ws.write(bad(i)).unwrap();
            if i == many / 2 {
                ws.write(Message::Ping(vec![7].into())).unwrap();
            }
        }
        let s = session.clone();
        let own = std::thread::spawn(move || (0..other).for_each(|i| s.error("own", &i.to_string())));
        ws.flush().unwrap();
        let (mut answers, mut owns, mut pong) = (0, vec![], false);
        while answers < many || owns.len() < other || !pong {
            match ws.read().unwrap() {
                Message::Pong(p) => pong = p[..] == [7],
                m => match json_of(&m)["data"]["code"].as_str().unwrap() {
                    "own" => owns.push(json_of(&m)["data"]["message"].as_str().unwrap().parse::<usize>().unwrap()),
                    _ => answers += 1,
                },
            }
        }
        own.join().unwrap();
        assert_eq!(owns, (0..other).collect::<Vec<_>>());

        // One text frame in two pieces (masked with zeros): the brain writes while it has half of it.
        let text = bad(0).into_text().unwrap();
        let mut frame = vec![0x81, 0x80 | 126];
        frame.extend((text.len() as u16).to_be_bytes());
        frame.extend([0; 4]);
        frame.extend(text.as_bytes());
        ws.get_mut().write_all(&frame[..frame.len() / 2]).unwrap();
        session.error("own", "meanwhile");
        assert_eq!(json_of(&ws.read().unwrap())["data"]["message"], "meanwhile");
        ws.get_mut().write_all(&frame[frame.len() / 2..]).unwrap();
        assert_eq!(json_of(&ws.read().unwrap())["data"]["code"], "bad_event");
        drop(ws);
        end.recv_timeout(LONG).expect("the connection ends with its client");
    }

    #[test]
    fn a_client_that_stops_reading_does_not_hold_the_brain_forever() {
        let (ws, session, end) = connected(Duration::from_millis(300));
        // More than any socket buffer holds.
        for _ in 0..64 {
            session.emit_media(3, &vec![0; 1 << 20]);
        }
        end.recv_timeout(LONG).expect("a write still waits for the client");
        drop(ws);
    }

    /// A client that is still there and says nothing, given up by the sender:
    /// the connection ends though the socket was not shut down.
    #[test]
    fn a_connection_ends_when_the_sender_gives_up_even_when_shutdown_fails() {
        let (_other, session, _end) = connected(LONG);
        let listener = bind("127.0.0.1", 0).unwrap();
        let addr = listener.local_addr().unwrap();
        let brain = std::thread::spawn(move || tungstenite::accept(listener.accept().unwrap().0).unwrap());
        let _quiet = tungstenite::client::client(format!("ws://{addr}/"), TcpStream::connect(addr).unwrap()).unwrap();
        let ws = brain.join().unwrap();
        let socket = ws.get_ref().try_clone().unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let (ended, end) = channel();
        std::thread::spawn(move || {
            pump(&Mutex::new(ws), &socket, &session, &AtomicBool::new(true));
            let _ = ended.send(());
        });
        end.recv_timeout(Duration::from_secs(10)).expect("it still waits for the client");
    }

    /// The head of the brain's answer to a WebSocket handshake that also
    /// carries the header lines `more`; the brain's sessions; and its
    /// connection thread, which tells when it ends. The socket stays open and
    /// says nothing more.
    fn handshake(more: &str) -> (String, Arc<Hub>, Receiver<()>, TcpStream) {
        let (listener, hub) = (bind("127.0.0.1", 0).unwrap(), Arc::new(Hub::default()));
        let addr = listener.local_addr().unwrap();
        let (ended, end) = channel();
        let h = hub.clone();
        std::thread::spawn(move || {
            connection_with(listener.accept().unwrap().0, Config::default(), h, LONG);
            let _ = ended.send(());
        });
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        let ask = format!(
            "GET {SESSION_PATH} HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: abcdefghijklmnopqrstuw==\r\n{more}\r\n"
        );
        stream.write_all(ask.as_bytes()).unwrap();
        let mut head = String::new();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        while lines.read_line(&mut head).is_ok_and(|n| n > 0) && !head.ends_with("\r\n\r\n") {}
        (head, hub, end, stream)
    }

    /// A page in the person's own browser can open a WebSocket to 127.0.0.1,
    /// and a browser names the page in `Origin` on every such handshake. The
    /// apps (`clients/core`, the Mac app) send no such header. A page is
    /// refused at the handshake: no session is made and no message is read.
    #[test]
    fn a_handshake_that_names_a_web_page_is_refused() {
        // Also a page on this computer, and a page that hides its address.
        for origin in ["https://example.invalid", "http://127.0.0.1:8765", "http://localhost", "null", ""] {
            let (head, hub, end, _open) = handshake(&format!("Origin: {origin}\r\n"));
            assert!(head.starts_with("HTTP/1.1 403 "), "{origin:?}: {head:?}");
            // At once: it does not wait for a session.create that the page may send.
            end.recv_timeout(Duration::from_secs(5)).expect("the connection ends with the refusal");
            assert!(hub.sessions.lock().unwrap().is_empty(), "{origin:?}");
        }
        // A program that is no browser is taken as before.
        let (head, _hub, _end, _open) = handshake("");
        assert!(head.starts_with("HTTP/1.1 101 "), "{head:?}");
    }

    #[test]
    fn a_connection_ends_when_its_client_leaves() {
        let (mut ws, _session, end) = connected(LONG);
        ws.close(None).unwrap();
        end.recv_timeout(LONG).expect("closed by the client");
        let (ws, _session, end) = connected(LONG);
        drop(ws);
        end.recv_timeout(LONG).expect("gone without a word");
    }

    #[test]
    fn a_close_goes_out_after_what_was_queued_before_it() {
        let listener = bind("127.0.0.1", 0).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel();
        tx.send(Out::Text("last words".into())).unwrap();
        tx.send(Out::Close(1008, "bye".into())).unwrap();
        tx.send(Out::Text("never sent".into())).unwrap();
        let brain = std::thread::spawn(move || {
            let ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            send_all(&Mutex::new(ws), rx); // returns though `tx` lives on
        });
        let mut ws = tungstenite::client::client(format!("ws://{addr}/"), TcpStream::connect(addr).unwrap()).unwrap().0;
        assert_eq!(ws.read().unwrap(), Message::text("last words"));
        assert!(matches!(ws.read(), Ok(Message::Close(Some(f))) if u16::from(f.code) == 1008));
        brain.join().unwrap();
        drop(tx);
    }
}
