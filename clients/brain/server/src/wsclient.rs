//! A WebSocket client for Live mode's realtime models: tungstenite over a
//! plain TCP socket (`ws://`, the local mocks) or over rustls on ring with
//! Mozilla's roots (`wss://`, the `tls` feature). No new crate: the same
//! rustls and webpki-roots the HTTPS calls use.
//!
//! One socket, one owner: the caller sends and polls `recv` with a short
//! timeout from one thread (`live.rs` runs an IO thread per backend). The
//! socket never blocks: a stop ends a handshake or a write to a server that
//! stopped reading, and nothing waits longer than its limit.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

use crate::config::parse_url;

/// The most one address may take to answer, and all of a host's together.
const CONNECT_ONE: Duration = Duration::from_secs(10);
const CONNECT_ALL: Duration = Duration::from_secs(20);
/// The TLS and WebSocket handshakes together.
const HANDSHAKE: Duration = Duration::from_secs(15);
/// A server that takes nothing for this long is gone.
const WRITE_STALL: Duration = Duration::from_secs(15);
/// What `recv` waits for a message.
const POLL: Duration = Duration::from_millis(20);
/// Between two looks at a socket that is not ready.
const NAP: Duration = Duration::from_millis(5);

/// A non-blocking TCP socket that waits here instead of in Windows, where
/// neither a stop nor a limit reaches it (and where a blocking send that
/// times out may have sent part of its data).
pub struct Sock {
    tcp: TcpStream,
    stop: Option<Arc<AtomicBool>>,
    /// While shaking hands a read waits until this; after that for `POLL`.
    handshake: Option<Instant>,
}

impl Read for Sock {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let start = Instant::now();
        loop {
            match self.tcp.read(buf) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                r => return r,
            }
            match self.handshake {
                Some(_) if crate::cancel::is_set(&self.stop) => return Err(ErrorKind::ConnectionAborted.into()),
                Some(end) if Instant::now() >= end => return Err(ErrorKind::TimedOut.into()),
                None if start.elapsed() >= POLL => return Err(ErrorKind::WouldBlock.into()),
                _ => std::thread::sleep(NAP),
            }
        }
    }
}

impl Write for Sock {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let start = Instant::now();
        loop {
            match self.tcp.write(buf) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                r => return r,
            }
            if crate::cancel::is_set(&self.stop) {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            if start.elapsed() >= WRITE_STALL {
                return Err(ErrorKind::TimedOut.into());
            }
            std::thread::sleep(NAP);
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

/// Either kind of stream, so one WebSocket type serves both.
pub enum Stream {
    Plain(Sock),
    #[cfg(feature = "tls")]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, Sock>>),
}

impl Stream {
    fn sock(&mut self) -> &mut Sock {
        match self {
            Stream::Plain(s) => s,
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.get_mut(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.flush(),
        }
    }
}

pub struct WsClient {
    ws: WebSocket<Stream>,
}

pub enum Recv {
    Text(String),
    Binary(Vec<u8>),
    /// Nothing arrived in time.
    Idle,
    /// The server closed: (code, reason).
    Closed(u16, String),
}

/// The first of `addrs` that answers: a host's IPv6 address may lead nowhere
/// while its IPv4 one works.
fn connect_any(addrs: &[SocketAddr], stop: &Option<Arc<AtomicBool>>) -> Option<TcpStream> {
    let end = Instant::now() + CONNECT_ALL;
    addrs.iter().find_map(|a| {
        let left = end.saturating_duration_since(Instant::now()).min(CONNECT_ONE);
        if left.is_zero() || crate::cancel::is_set(stop) {
            return None;
        }
        TcpStream::connect_timeout(a, left).ok()
    })
}

#[cfg(feature = "tls")]
fn tls(host: &str, tcp: Sock) -> Result<Stream, String> {
    use std::sync::Arc;
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)] // ring has no post-quantum key exchange; aws-lc-rs needs cmake and NASM
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| format!("bad host {host}"))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
    Ok(Stream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))))
}

#[cfg(not(feature = "tls"))]
fn tls(_host: &str, _tcp: Sock) -> Result<Stream, String> {
    Err(crate::http::NO_TLS.into())
}

impl WsClient {
    /// Connect to `url` (ws:// or wss://) with extra request headers. In a
    /// job (`cancel::scope`) a stop ends it.
    pub fn connect(url: &str, headers: &[(&str, String)]) -> Result<WsClient, String> {
        WsClient::connect_until(url, headers, crate::cancel::current())
    }

    /// `connect`, ended by `stop`: a handshake at once, a connect at its next
    /// address. A later write that waits for the server ends by it too.
    pub fn connect_until(url: &str, headers: &[(&str, String)], stop: Option<Arc<AtomicBool>>) -> Result<WsClient, String> {
        let u = parse_url(url).map_err(|_| "not a valid WebSocket URL".to_string())?;
        let port = u.port;
        let addrs: Vec<SocketAddr> =
            (u.host.as_str(), port).to_socket_addrs().map_err(|_| format!("cannot resolve {}", u.host))?.collect();
        if addrs.is_empty() {
            return Err(format!("cannot resolve {}", u.host));
        }
        let tcp = connect_any(&addrs, &stop).ok_or_else(|| format!("no server answered at {}:{port}", u.host))?;
        let _ = tcp.set_nodelay(true);
        tcp.set_nonblocking(true).map_err(|e| e.to_string())?;
        let tcp = Sock { tcp, stop, handshake: Some(Instant::now() + HANDSHAKE) };
        let stream = match u.scheme.as_str() {
            "ws" => Stream::Plain(tcp),
            "wss" => tls(&u.host, tcp)?,
            _ => return Err("only ws:// and wss:// URLs".into()),
        };
        let mut req = url.into_client_request().map_err(|e| e.to_string())?;
        for (k, v) in headers {
            let name = tungstenite::http::HeaderName::from_bytes(k.as_bytes()).map_err(|e| e.to_string())?;
            let value = tungstenite::http::HeaderValue::from_str(v).map_err(|_| format!("bad header {k}"))?;
            req.headers_mut().insert(name, value);
        }
        let cfg = WebSocketConfig::default().max_message_size(Some(16 << 20));
        let (mut ws, _) = tungstenite::client::client_with_config(req, stream, Some(cfg)).map_err(|e| {
            crate::redact::redact(&format!("WebSocket handshake failed: {e}"), &[])
        })?;
        ws.get_mut().sock().handshake = None;
        Ok(WsClient { ws })
    }

    pub fn send_text(&mut self, text: String) -> Result<(), String> {
        self.ws.send(Message::text(text)).map_err(|e| e.to_string())
    }

    pub fn send_binary(&mut self, data: Vec<u8>) -> Result<(), String> {
        self.ws.send(Message::binary(data)).map_err(|e| e.to_string())
    }

    pub fn recv(&mut self) -> Recv {
        loop {
            return match self.ws.read() {
                Ok(Message::Text(t)) => Recv::Text(t.as_str().to_string()),
                Ok(Message::Binary(b)) => Recv::Binary(b.to_vec()),
                Ok(Message::Close(c)) => {
                    Recv::Closed(c.as_ref().map_or(1005, |c| u16::from(c.code)), c.map(|c| c.reason.to_string()).unwrap_or_default())
                }
                Ok(_) => continue,
                Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => {
                    // tungstenite may hold a queued write: flush it now.
                    let _ = self.ws.flush();
                    Recv::Idle
                }
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    Recv::Closed(1000, String::new())
                }
                Err(_) => Recv::Closed(1006, String::new()),
            };
        }
    }

    pub fn close(&mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::atomic::Ordering;

    use super::*;

    #[test]
    fn the_next_address_is_tried() {
        let gone = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap(); // closed again
        let up = TcpListener::bind("127.0.0.1:0").unwrap();
        let there = up.local_addr().unwrap();
        assert_eq!(connect_any(&[gone, there], &None).unwrap().peer_addr().unwrap(), there);
        assert!(connect_any(&[gone], &None).is_none());
        let stop = Some(Arc::new(AtomicBool::new(true)));
        assert!(connect_any(&[there], &stop).is_none(), "stopped");
    }

    #[test]
    fn a_stop_ends_a_handshake_nobody_answers() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/x", l.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || WsClient::connect_until(&url, &[], Some(s2)).is_err());
        let _quiet = l.accept().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!t.is_finished());
        let t0 = Instant::now();
        stop.store(true, Ordering::SeqCst);
        assert!(t.join().unwrap());
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    }

    #[test]
    fn a_stop_ends_a_write_the_server_does_not_read() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/x", l.local_addr().unwrap());
        let server = std::thread::spawn(move || tungstenite::accept(l.accept().unwrap().0).unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let mut ws = WsClient::connect_until(&url, &[], Some(stop.clone())).unwrap();
        let _deaf = server.join().unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::SeqCst);
        });
        let t0 = Instant::now();
        let mut r = Ok(());
        while r.is_ok() && t0.elapsed() < Duration::from_secs(10) {
            r = ws.send_text("x".repeat(4 << 20));
        }
        assert!(r.is_err() && t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        ws.close();
    }
}
