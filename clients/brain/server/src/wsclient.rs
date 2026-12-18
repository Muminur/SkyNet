//! A WebSocket client for Live mode's realtime models: tungstenite over a
//! plain TCP socket (`ws://`, the local mocks) or over rustls on ring with
//! Mozilla's roots (`wss://`, the `tls` feature). No new crate: the same
//! rustls and webpki-roots the HTTPS calls use.
//!
//! One socket, one owner: the caller sends and polls `recv` with a short
//! timeout from one thread (`live.rs` runs an IO thread per backend).

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

use crate::config::parse_url;

/// Either kind of stream, so one WebSocket type serves both.
pub enum Stream {
    Plain(TcpStream),
    #[cfg(feature = "tls")]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.get_ref(),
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

#[cfg(feature = "tls")]
fn tls(host: &str, tcp: TcpStream) -> Result<Stream, String> {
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
fn tls(_host: &str, _tcp: TcpStream) -> Result<Stream, String> {
    Err(crate::http::NO_TLS.into())
}

impl WsClient {
    /// Connect to `url` (ws:// or wss://) with extra request headers.
    pub fn connect(url: &str, headers: &[(&str, String)]) -> Result<WsClient, String> {
        let u = parse_url(url).map_err(|_| "not a valid WebSocket URL".to_string())?;
        let port = u.port;
        let addr = (u.host.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| format!("cannot resolve {}", u.host))?
            .next()
            .ok_or_else(|| format!("cannot resolve {}", u.host))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|_| format!("no server answered at {}:{port}", u.host))?;
        let _ = tcp.set_nodelay(true);
        tcp.set_read_timeout(Some(Duration::from_secs(15))).map_err(|e| e.to_string())?;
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
        let (ws, _) = tungstenite::client::client_with_config(req, stream, Some(cfg)).map_err(|e| {
            crate::redact::redact(&format!("WebSocket handshake failed: {e}"), &[])
        })?;
        ws.get_ref().tcp().set_read_timeout(Some(Duration::from_millis(20))).map_err(|e| e.to_string())?;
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
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) || e.raw_os_error() == Some(997) => {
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
