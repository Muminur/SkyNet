//! The WebSocket to the brain, and an in-memory pair for tests.
//!
//! The skeleton speaks plain `ws://` to a brain on this machine only
//! (127.0.0.1, ::1 or localhost). A remote brain over `wss://` is a later,
//! opt-in step.

use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use tungstenite::{Message, WebSocket};

use crate::protocol::SESSION_PATH;

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Text(String),
    Binary(Vec<u8>),
    Closed,
}

pub trait Transport {
    fn send_text(&mut self, text: String) -> Result<(), String>;
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String>;
    /// None when nothing arrived within `timeout`.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String>;
}

/// Parse `ws://HOST:PORT/v1/session` and refuse anything that is not loopback.
pub fn loopback_addr(url: &str) -> Result<SocketAddr, String> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or("only ws:// to a local brain is supported")?;
    let (authority, path) = rest
        .split_once('/')
        .map(|(a, p)| (a, format!("/{p}")))
        .unwrap_or((rest, String::new()));
    if path != SESSION_PATH {
        return Err(format!("brain URL must end in {SESSION_PATH}"));
    }
    if authority.contains('@') {
        return Err("no credentials in the brain URL".into());
    }
    let addrs: Vec<SocketAddr> = authority
        .to_socket_addrs()
        .map_err(|e| format!("bad brain address: {e}"))?
        .collect();
    let addr = addrs.first().copied().ok_or("bad brain address")?;
    if !addrs.iter().all(|a| a.ip().is_loopback()) {
        return Err("the brain must be on this machine (loopback)".into());
    }
    Ok(addr)
}

/// How long one write may wait for the brain to read. A brain that hangs
/// stops reading; without a limit the session would wait on it for good, and
/// Stop, Esc twice and Quit with it.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

pub struct WsTransport {
    ws: WebSocket<TcpStream>,
    /// A write ran out of time: part of a message may have gone out, so the
    /// brain can read nothing after it. The connection is lost, and why.
    lost: Option<String>,
}

impl WsTransport {
    pub fn connect(url: &str, timeout: Duration) -> Result<Self, String> {
        let addr = loopback_addr(url)?;
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("cannot reach the brain: {e}"))?;
        stream.set_nodelay(true).ok();
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(|e| e.to_string())?;
        let (ws, _resp) = tungstenite::client::client(url, stream).map_err(|e| format!("handshake failed: {e}"))?;
        Ok(WsTransport { ws, lost: None })
    }

    fn write(&mut self, m: Message) -> Result<(), String> {
        if let Some(why) = &self.lost {
            return Err(why.clone());
        }
        self.ws.send(m).map_err(|e| match e {
            tungstenite::Error::Io(e) if timed_out(&e) => {
                let why = "the brain does not answer".to_string();
                self.lost = Some(why.clone());
                why
            }
            // Any other failure: `recv` still gives what the brain sent before it.
            e => e.to_string(),
        })
    }
}

/// A read that only ran out of time. On Windows a socket read with a
/// timeout can also end with ERROR_IO_PENDING (997, "Overlapped I/O operation
/// is in progress") instead of WSAETIMEDOUT; nothing was lost, so it is a
/// timeout too, not a broken connection.
fn timed_out(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) || e.raw_os_error() == Some(997)
}

impl Transport for WsTransport {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.write(Message::text(text))
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.write(Message::binary(bytes))
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        if let Some(why) = &self.lost {
            return Err(why.clone());
        }
        self.ws
            .get_mut()
            .set_read_timeout(Some(timeout.max(Duration::from_millis(1))))
            .map_err(|e| e.to_string())?;
        loop {
            return match self.ws.read() {
                Ok(Message::Text(t)) => Ok(Some(Incoming::Text(t.as_str().to_string()))),
                Ok(Message::Binary(b)) => Ok(Some(Incoming::Binary(b.to_vec()))),
                Ok(Message::Close(_)) => Ok(Some(Incoming::Closed)),
                Ok(_) => continue, // ping/pong: tungstenite answers on the next write
                Err(tungstenite::Error::Io(e)) if timed_out(&e) => Ok(None),
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    Ok(Some(Incoming::Closed))
                }
                Err(e) => Err(e.to_string()),
            };
        }
    }
}

/// One end of an in-memory connection.
pub struct MemTransport {
    tx: Sender<Incoming>,
    rx: Receiver<Incoming>,
}

/// (client end, brain end).
pub fn mem_pair() -> (MemTransport, MemTransport) {
    let (a_tx, a_rx) = channel();
    let (b_tx, b_rx) = channel();
    (MemTransport { tx: a_tx, rx: b_rx }, MemTransport { tx: b_tx, rx: a_rx })
}

impl Transport for MemTransport {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.tx.send(Incoming::Text(text)).map_err(|_| "peer gone".into())
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.tx.send(Incoming::Binary(bytes)).map_err(|_| "peer gone".into())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => Ok(Some(m)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Ok(Some(Incoming::Closed)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_brains() {
        assert!(loopback_addr("ws://127.0.0.1:8765/v1/session").is_ok());
        assert!(loopback_addr("ws://[::1]:8765/v1/session").is_ok());
        assert!(loopback_addr("ws://10.0.0.2:8765/v1/session").is_err());
        assert!(loopback_addr("ws://8.8.8.8:80/v1/session").is_err());
        assert!(loopback_addr("wss://127.0.0.1:8765/v1/session").is_err());
        assert!(loopback_addr("ws://127.0.0.1:8765/other").is_err());
        let with_credentials = format!("ws://user{}127.0.0.1:8765/v1/session", '@');
        assert!(loopback_addr(&with_credentials).is_err());
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    /// A brain that hangs reads nothing: a write gives up and the connection
    /// counts as lost, so Stop, Esc twice and Quit are never held up for good.
    #[test]
    fn a_brain_that_stops_reading_is_a_lost_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}{SESSION_PATH}", listener.local_addr().unwrap());
        let (done, wait) = channel::<()>();
        let brain = std::thread::spawn(move || {
            let ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            let _ = wait.recv(); // connected, and never reads
            drop(ws);
        });
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut t = WsTransport::connect(&url, Duration::from_secs(5)).unwrap();
            // More than any socket buffer holds.
            let sent = (0..256).try_for_each(|_| t.send_binary(vec![0u8; 1 << 20]));
            let begun = std::time::Instant::now();
            let after = (t.send_text("stop".into()), t.recv(Duration::from_secs(5)));
            let _ = tx.send((sent, after, begun.elapsed()));
        });
        let (sent, after, took) = rx.recv_timeout(Duration::from_secs(30)).expect("a write waits for a hung brain");
        let lost = "the brain does not answer".to_string();
        assert_eq!(sent, Err(lost.clone()));
        assert_eq!(after, (Err(lost.clone()), Err(lost)), "and it stays lost");
        assert!(took < Duration::from_secs(1), "at once: {took:?}");
        drop(done);
        brain.join().unwrap();
    }

    #[test]
    fn a_pending_read_is_a_timeout_not_a_failure() {
        assert!(timed_out(&std::io::Error::from(std::io::ErrorKind::TimedOut)));
        assert!(timed_out(&std::io::Error::from(std::io::ErrorKind::WouldBlock)));
        assert!(timed_out(&std::io::Error::from_raw_os_error(997)), "ERROR_IO_PENDING on Windows");
        assert!(!timed_out(&std::io::Error::from(std::io::ErrorKind::ConnectionReset)));
    }
}
