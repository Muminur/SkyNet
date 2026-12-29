//! The WebSocket to the brain, and an in-memory pair for tests.
//!
//! The skeleton speaks plain `ws://` to a brain on this machine only
//! (127.0.0.1, ::1 or localhost). A remote brain over `wss://` is a later,
//! opt-in step.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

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
    /// None when nothing arrived within `timeout`, or when it was woken: then
    /// no message had reached this end when it looked last.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String>;
    /// What ends a `recv` early, for a transport that can be woken.
    fn waker(&self) -> Option<Waker> {
        None
    }
}

/// Ends the `recv` of its transport that waits now, or else the next one,
/// with None (or with the message that is there). From any thread.
#[derive(Clone)]
pub struct Waker(Arc<Inbox>);

impl Waker {
    pub fn wake(&self) {
        self.0.change(|q| q.woken = true);
    }
}

/// What arrived and was not received yet: `recv` waits here, for a message,
/// the end of the connection or a `Waker`.
#[derive(Default)]
struct Inbox {
    queue: Mutex<Queue>,
    changed: Condvar,
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<Incoming>,
    /// Nothing comes after `messages`: closed, or failed and why.
    end: Option<Result<(), String>>,
    woken: bool,
}

impl Inbox {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change(&self, f: impl FnOnce(&mut Queue)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    /// The first end is the one that counts.
    fn end(&self, end: Result<(), String>) {
        self.change(|q| {
            q.end.get_or_insert(end);
        });
    }

    fn recv(&self, timeout: Duration) -> Result<Option<Incoming>, String> {
        let nothing = |q: &mut Queue| q.messages.is_empty() && q.end.is_none() && !q.woken;
        let (mut q, _) = self.changed.wait_timeout_while(self.lock(), timeout, nothing).unwrap_or_else(|e| e.into_inner());
        q.woken = false;
        match (q.messages.pop_front(), &q.end) {
            (Some(m), _) => Ok(Some(m)),
            (None, None) => Ok(None),
            (None, Some(Ok(()))) => Ok(Some(Incoming::Closed)),
            (None, Some(Err(why))) => Err(why.clone()),
        }
    }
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

/// How often a reader that waits looks whether its client was dropped: on
/// Windows `shutdown` does not end a read that waits. Messages never wait for
/// this.
const DROPPED_CHECK: Duration = Duration::from_secs(1);

/// Why a connection ends whose brain does not read or does not answer.
pub(crate) const NO_ANSWER: &str = "the brain does not answer";

/// How a client finds out that its brain hangs while it has nothing to say to
/// it: a WebSocket ping every `every`, which any brain answers from the
/// thread that reads the connection, also while a model or a tool works. With
/// nothing at all from it for `limit` the connection is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pings {
    pub every: Duration,
    pub limit: Duration,
}

/// The app's. A brain that is busy for a moment (it ends a task, it closes
/// Live) answers within about 6 s.
pub const PINGS: Pings = Pings { every: Duration::from_secs(5), limit: Duration::from_secs(15) };

/// What came from the brain, told by whoever read it (the reader or `recv`).
#[derive(Default)]
struct Heard {
    anything: AtomicBool,
    /// A ping was answered. A brain that never answers one is not held to it.
    pong: AtomicBool,
}

/// The reader's count of how long the brain has been silent.
struct Watch {
    pings: Pings,
    heard: Arc<Heard>,
    /// When it was last looked at.
    at: Instant,
    silent: Duration,
    /// The brain has said something. No ping goes out before that: the first
    /// message a brain gets has to be session.create, and it closes the
    /// connection on any other.
    spoke: bool,
    /// Since the last ping. None: none was sent yet.
    pinged: Option<Duration>,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Wait,
    Ping,
    Lost,
}

impl Watch {
    /// Everything that has arrived was read, at `now`. Time in which this
    /// thread did not run (the PC slept) counts for `MOST` at the most: the
    /// brain did not run either.
    fn look(&mut self, now: Instant) -> Next {
        const MOST: Duration = Duration::from_secs(2);
        let passed = now.saturating_duration_since(self.at).min(MOST);
        self.at = now;
        let heard = self.heard.anything.swap(false, Ordering::AcqRel);
        self.silent = if heard { Duration::ZERO } else { self.silent + passed };
        self.spoke |= heard;
        if !self.spoke {
            return Next::Wait;
        }
        if self.silent >= self.pings.limit && self.heard.pong.load(Ordering::Acquire) {
            return Next::Lost;
        }
        self.pinged = self.pinged.map(|t| t + passed);
        if self.pinged.is_none_or(|t| t >= self.pings.every) {
            self.pinged = Some(Duration::ZERO);
            return Next::Ping;
        }
        Next::Wait
    }
}

/// A thread waits for the socket and fills the inbox, so `recv` can be woken.
/// It holds the lock only to take what has arrived, never while it waits.
/// `recv` takes it itself before it says that there is nothing.
/// It ends with the connection, or within about `DROPPED_CHECK` of the drop,
/// and the connection with it, whether `shutdown` worked or not.
pub struct WsTransport {
    ws: Arc<Mutex<WebSocket<TcpStream>>>,
    dropped: Arc<AtomicBool>,
    inbox: Arc<Inbox>,
    heard: Arc<Heard>,
    /// A write ran out of time: part of a message may have gone out, so the
    /// brain can read nothing after it. The connection is lost, and why.
    lost: Option<String>,
    /// `shutdown` does nothing, as when Windows refuses it.
    #[cfg(test)]
    no_shutdown: bool,
    #[cfg(test)]
    gate: Arc<Gate>,
}

/// Holds the reader up just before it waits for the socket, while a test has `shut`.
#[cfg(test)]
#[derive(Default)]
struct Gate {
    shut: Mutex<()>,
    reader_is_here: AtomicBool,
}

#[cfg(test)]
impl Gate {
    fn pass(&self) {
        self.reader_is_here.store(true, Ordering::Release);
        let _open = self.shut.lock().unwrap_or_else(|e| e.into_inner());
        self.reader_is_here.store(false, Ordering::Release);
    }
}

impl WsTransport {
    pub fn connect(url: &str, timeout: Duration) -> Result<Self, String> {
        Self::connect_watched(url, timeout, None)
    }

    /// `connect`, and with `pings` a brain that hangs is a lost connection.
    /// For the app, whose brain is `skynet-brain`: it answers from the thread
    /// that reads. The other clients, which may talk to the Python brain (one
    /// event loop for everything), send no pings.
    pub fn connect_watched(url: &str, timeout: Duration, pings: Option<Pings>) -> Result<Self, String> {
        let addr = loopback_addr(url)?;
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("cannot reach the brain: {e}"))?;
        stream.set_nodelay(true).ok();
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(|e| e.to_string())?;
        let (ws, _resp) = tungstenite::client::client(url, stream).map_err(|e| format!("handshake failed: {e}"))?;
        // From here on only the reader waits for the socket.
        let socket = ws.get_ref().try_clone().map_err(|e| e.to_string())?;
        socket.set_read_timeout(Some(DROPPED_CHECK)).map_err(|e| e.to_string())?;
        let (ws, inbox) = (Arc::new(Mutex::new(ws)), Arc::new(Inbox::default()));
        let dropped = Arc::new(AtomicBool::new(false));
        let (w, i, d) = (ws.clone(), inbox.clone(), dropped.clone());
        let heard = Arc::new(Heard::default());
        let h = heard.clone();
        let watch = pings.map(|pings| Watch { pings, heard: h.clone(), at: Instant::now(), silent: Duration::ZERO, spoke: false, pinged: None });
        #[cfg(test)]
        let gate = Arc::new(Gate::default());
        #[cfg(test)]
        let g = gate.clone();
        std::thread::Builder::new()
            .name("skynet-ws-read".into())
            .spawn(move || {
                let before_wait = || {
                    #[cfg(test)]
                    g.pass();
                };
                if let Err(why) = read_all(&w, &socket, &i, &d, &h, watch, before_wait) {
                    i.end(Err(why));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(WsTransport { ws, dropped, inbox, heard, lost: None, #[cfg(test)] no_shutdown: false, #[cfg(test)] gate })
    }

    fn write(&mut self, m: Message) -> Result<(), String> {
        if let Some(why) = &self.lost {
            return Err(why.clone());
        }
        lock(&self.ws).send(m).map_err(|e| match e {
            tungstenite::Error::Io(e) if timed_out(&e) => {
                let why = NO_ANSWER.to_string();
                self.lost = Some(why.clone());
                why
            }
            // Any other failure: `recv` still gives what the brain sent before it.
            e => e.to_string(),
        })
    }
}

impl Drop for WsTransport {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
        #[cfg(test)]
        if self.no_shutdown {
            return;
        }
        // The brain sees the end at once, though the reader still has the socket.
        // On the socket that connected: Windows can refuse it on a duplicate
        // (10057, not connected) while the connection is up.
        let _ = lock(&self.ws).get_ref().shutdown(Shutdown::Both);
    }
}

fn lock(ws: &Mutex<WebSocket<TcpStream>>) -> MutexGuard<'_, WebSocket<TcpStream>> {
    ws.lock().unwrap_or_else(|e| e.into_inner())
}

/// The next message that has arrived whole, or the end of the connection, into
/// the inbox, without waiting for one: false when there is none. The reader
/// and `recv` both do this, so the lock is held until it is in the inbox:
/// the messages keep their order.
fn take(ws: &Mutex<WebSocket<TcpStream>>, inbox: &Inbox, heard: &Heard) -> bool {
    let mut ws = lock(ws);
    if inbox.lock().end.is_some() {
        return false;
    }
    let end = loop {
        let read = read_now(&mut ws);
        if let Ok(Some(m)) = &read {
            heard.anything.store(true, Ordering::Release);
            if m.is_pong() {
                heard.pong.store(true, Ordering::Release);
            }
        }
        let message = match read {
            Ok(Some(Message::Text(t))) => Incoming::Text(t.as_str().to_string()),
            Ok(Some(Message::Binary(b))) => Incoming::Binary(b.to_vec()),
            Ok(Some(Message::Close(_))) => break Ok(()),
            Ok(Some(_)) => continue, // ping/pong: tungstenite answers on the next read
            Ok(None) => return false,
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => break Ok(()),
            Err(e) => break Err(e.to_string()),
        };
        inbox.change(|q| q.messages.push_back(message));
        return true;
    };
    inbox.end(end);
    true
}

/// Every message into the inbox until the client is dropped or the connection
/// ends. An error: why the wait for the socket failed.
fn read_all(
    ws: &Mutex<WebSocket<TcpStream>>,
    socket: &TcpStream,
    inbox: &Inbox,
    dropped: &AtomicBool,
    heard: &Heard,
    mut watch: Option<Watch>,
    before_wait: impl Fn(),
) -> Result<(), String> {
    while !dropped.load(Ordering::Acquire) {
        // All that is there first: one read of the socket may hold several messages.
        if take(ws, inbox, heard) {
            continue;
        }
        if inbox.lock().end.is_some() {
            break;
        }
        match watch.as_mut().map_or(Next::Wait, |w| w.look(Instant::now())) {
            Next::Wait => {}
            // Any other failure shows at the next read.
            Next::Ping => match lock(ws).send(Message::Ping(Vec::new().into())) {
                Err(tungstenite::Error::Io(e)) if timed_out(&e) => return Err(NO_ANSWER.into()),
                _ => {}
            },
            Next::Lost => {
                let _ = lock(ws).get_ref().shutdown(Shutdown::Both); // no write waits for it any more
                return Err(NO_ANSWER.into());
            }
        }
        before_wait();
        // Until something comes, the end of the stream, or `DROPPED_CHECK`.
        match socket.peek(&mut [0]) {
            // Perhaps only a piece of a long message, but it is alive.
            Ok(n) => heard.anything.fetch_or(n > 0, Ordering::AcqRel),
            Err(e) if timed_out(&e) || e.kind() == ErrorKind::Interrupted => false,
            Err(e) => return Err(e.to_string()),
        };
    }
    Ok(())
}

/// The next message that has arrived whole, without waiting for one. Writes
/// wait again afterwards (up to `WRITE_TIMEOUT`): they need the lock held here.
fn read_now(ws: &mut WebSocket<TcpStream>) -> Result<Option<Message>, tungstenite::Error> {
    ws.get_ref().set_nonblocking(true)?;
    let read = ws.read();
    ws.get_ref().set_nonblocking(false)?;
    match read {
        Err(tungstenite::Error::Io(e)) if timed_out(&e) => Ok(None),
        r => r.map(Some),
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
        if let Some(m) = self.inbox.recv(timeout)? {
            return Ok(Some(m));
        }
        // The reader may not have run yet since a message came. The caller acts
        // on None (a held-back command runs), and that message may be a stop.
        // All of it: one read of the socket can bring in several messages, and
        // the reader, waiting for the socket, would not know of the rest. This
        // ends when nothing more has arrived: `take` never waits for data.
        while take(&self.ws, &self.inbox, &self.heard) {}
        self.inbox.recv(Duration::ZERO)
    }
    fn waker(&self) -> Option<Waker> {
        Some(Waker(self.inbox.clone()))
    }
}

/// One end of an in-memory connection.
pub struct MemTransport {
    peer: Arc<Inbox>,
    inbox: Arc<Inbox>,
}

/// (client end, brain end).
pub fn mem_pair() -> (MemTransport, MemTransport) {
    let (a, b) = (Arc::new(Inbox::default()), Arc::new(Inbox::default()));
    (MemTransport { peer: b.clone(), inbox: a.clone() }, MemTransport { peer: a, inbox: b })
}

impl MemTransport {
    fn send(&mut self, m: Incoming) -> Result<(), String> {
        if self.inbox.lock().end.is_some() {
            return Err("peer gone".into());
        }
        self.peer.change(|q| q.messages.push_back(m));
        Ok(())
    }
}

impl Drop for MemTransport {
    fn drop(&mut self) {
        self.peer.change(|q| q.end = Some(Ok(())));
    }
}

impl Transport for MemTransport {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.send(Incoming::Text(text))
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.send(Incoming::Binary(bytes))
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        self.inbox.recv(timeout)
    }
    fn waker(&self) -> Option<Waker> {
        Some(Waker(self.inbox.clone()))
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
    use std::io::Write;
    use std::sync::mpsc::channel;

    use super::*;

    const LONG: Duration = Duration::from_secs(30);
    const SOON: Duration = Duration::from_secs(10);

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

    /// A client and the brain's end of its connection.
    fn connected() -> (WsTransport, WebSocket<TcpStream>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}{SESSION_PATH}", listener.local_addr().unwrap());
        let brain = std::thread::spawn(move || tungstenite::accept(listener.accept().unwrap().0).unwrap());
        (WsTransport::connect(&url, SOON).unwrap(), brain.join().unwrap())
    }

    #[test]
    fn a_wake_ends_the_wait_and_loses_no_message() {
        let (mut ws, mut brain) = connected();
        let (mut mem, _peer) = mem_pair();
        for t in [&mut ws as &mut dyn Transport, &mut mem] {
            let waker = t.waker().unwrap();
            let begun = std::time::Instant::now();
            waker.wake(); // before the wait: it is not lost
            assert_eq!(t.recv(LONG), Ok(None));
            let other = std::thread::spawn(move || waker.wake());
            assert_eq!(t.recv(LONG), Ok(None));
            other.join().unwrap();
            assert!(begun.elapsed() < SOON, "it waited on: {:?}", begun.elapsed());
            assert_eq!(t.recv(Duration::from_millis(1)), Ok(None), "one wake, one early return");
        }
        ws.waker().unwrap().wake();
        brain.send(Message::text("kept")).unwrap();
        let got = (0..2).find_map(|_| ws.recv(LONG).unwrap());
        assert_eq!(got, Some(Incoming::Text("kept".into())));
    }

    /// Several messages in one read of the socket, one in two pieces, and what
    /// came before the brain went away.
    #[test]
    fn every_message_arrives_in_order_however_the_socket_cuts_them() {
        let (mut ws, mut brain) = connected();
        for i in 0..50 {
            brain.write(Message::text(format!("m{i}"))).unwrap();
        }
        brain.flush().unwrap();
        for i in 0..50 {
            assert_eq!(ws.recv(LONG), Ok(Some(Incoming::Text(format!("m{i}")))));
        }
        brain.get_mut().write_all(&[0x81, 4, b'h', b'a']).unwrap(); // a text frame of four bytes
        assert_eq!(ws.recv(Duration::from_millis(50)), Ok(None), "half a message is none");
        ws.send_text("meanwhile".into()).unwrap();
        assert_eq!(brain.read().unwrap(), Message::text("meanwhile"), "and holds up no write");
        brain.get_mut().write_all(b"lf").unwrap();
        assert_eq!(ws.recv(LONG), Ok(Some(Incoming::Text("half".into()))));
        brain.send(Message::text("last")).unwrap();
        brain.close(None).unwrap();
        assert_eq!(ws.recv(LONG), Ok(Some(Incoming::Text("last".into()))));
        assert_eq!(ws.recv(LONG), Ok(Some(Incoming::Closed)));
        assert_eq!(ws.recv(LONG), Ok(Some(Incoming::Closed)), "and it stays closed");
    }

    /// Windows can refuse a `shutdown` of a connection that is up.
    #[test]
    fn a_dropped_client_ends_the_connection_even_when_shutdown_fails() {
        let (mut ws, mut brain) = connected();
        ws.no_shutdown = true;
        drop(ws);
        brain.get_ref().set_read_timeout(Some(SOON)).unwrap();
        assert!(!matches!(brain.read(), Err(tungstenite::Error::Io(e)) if timed_out(&e)), "the brain sees it go");
    }

    #[test]
    fn a_dropped_client_ends_the_connection_and_its_reader() {
        let (ws, mut brain) = connected();
        let reader = Arc::downgrade(&ws.ws); // the reader holds the other one
        drop(ws);
        brain.get_ref().set_read_timeout(Some(SOON)).unwrap();
        assert!(!matches!(brain.read(), Err(tungstenite::Error::Io(e)) if timed_out(&e)), "the brain sees it go");
        // A brain that hangs keeps its end open: the reader ends all the same.
        let begun = std::time::Instant::now();
        while reader.strong_count() > 0 {
            assert!(begun.elapsed() < SOON, "the reader still waits for the socket");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(brain);
    }

    /// What has reached this PC is received, also when the reader's thread has
    /// not run since: here it has ended.
    #[test]
    fn what_has_arrived_is_received_without_the_reader() {
        let (mut ws, mut brain) = connected();
        ws.dropped.store(true, Ordering::Release);
        let begun = std::time::Instant::now();
        while Arc::strong_count(&ws.ws) > 1 {
            assert!(begun.elapsed() < SOON, "the reader goes on");
            std::thread::sleep(Duration::from_millis(5));
        }
        brain.send(Message::Ping(vec![1].into())).unwrap();
        brain.send(Message::text("one")).unwrap();
        brain.send(Message::text("two")).unwrap();
        brain.close(None).unwrap();
        let begun = std::time::Instant::now();
        let mut got = vec![];
        while got.len() < 4 {
            assert!(begun.elapsed() < SOON, "only {got:?}");
            got.extend(ws.recv(Duration::from_millis(1)).unwrap());
        }
        let text = |t: &str| Incoming::Text(t.into());
        assert_eq!(got, [text("one"), text("two"), Incoming::Closed, Incoming::Closed]);
    }

    /// One read of the socket can bring in two messages. When `recv` does it
    /// just before the reader waits, the reader waits on an empty socket: the
    /// second message must not be left for it.
    #[test]
    fn a_message_that_came_with_another_does_not_wait_for_the_reader() {
        let (mut ws, mut brain) = connected();
        let gate = ws.gate.clone();
        let _shut = gate.shut.lock().unwrap();
        // The reader comes to the gate: it is there already, or this wakes it.
        brain.send(Message::text("zero")).unwrap();
        let begun = std::time::Instant::now();
        while !gate.reader_is_here.load(Ordering::Acquire) {
            assert!(begun.elapsed() < SOON, "the reader never waits");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(ws.recv(Duration::from_millis(50)), Ok(Some(Incoming::Text("zero".into()))));
        brain.write(Message::text("one")).unwrap();
        brain.write(Message::text("two")).unwrap();
        brain.flush().unwrap();
        let one = (0..100).find_map(|_| ws.recv(Duration::from_millis(50)).unwrap());
        assert_eq!(one, Some(Incoming::Text("one".into())));
        let begun = std::time::Instant::now();
        assert_eq!(ws.recv(LONG), Ok(Some(Incoming::Text("two".into()))));
        assert!(begun.elapsed() < SOON, "it came after {:?}", begun.elapsed());
    }

    /// The count of silence: only what this thread was awake for, and only for
    /// a brain that has answered a ping before.
    #[test]
    fn silence_counts_while_awake_and_only_for_a_brain_that_answers_pings() {
        let s = Duration::from_secs;
        let begun = Instant::now();
        let heard = Arc::new(Heard::default());
        let mut w = Watch { pings: PINGS, heard: heard.clone(), at: begun, silent: s(0), spoke: false, pinged: None };
        assert_eq!(w.look(begun), Next::Wait, "a ping before session.create would end the session");
        heard.anything.store(true, Ordering::Release);
        assert_eq!(w.look(begun), Next::Ping, "at once: soon it is known whether it answers");
        let (mut now, mut pings) = (begun, 0);
        for _ in 0..60 {
            now += s(1);
            match w.look(now) {
                Next::Lost => panic!("it never answered one: an old brain"),
                Next::Ping => pings += 1,
                Next::Wait => {}
            }
        }
        assert_eq!(pings, 12);
        for h in [&heard.anything, &heard.pong] {
            h.store(true, Ordering::Release);
        }
        now += s(1);
        assert_ne!(w.look(now), Next::Lost);
        now += s(3600); // the PC slept
        assert_ne!(w.look(now), Next::Lost);
        let awake = (1..60).find(|_| {
            now += s(1);
            w.look(now) == Next::Lost
        });
        assert_eq!(awake, Some(13), "15 s in all, 2 of them for the sleep");
    }

    /// A brain that hangs (its process is there, its thread reads nothing) is
    /// a lost connection though the client has nothing to say, and one that
    /// answers pings stays, however long it says nothing else.
    #[test]
    fn a_brain_that_answers_no_more_pings_is_a_lost_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}{SESSION_PATH}", listener.local_addr().unwrap());
        let (hang, hangs) = channel::<()>();
        let (done, wait) = channel::<()>();
        let brain = std::thread::spawn(move || {
            let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            // As the real brain: it speaks once it has the first message, which is no ping.
            assert_eq!(ws.read().unwrap(), Message::text("create"));
            ws.send(Message::text("created")).unwrap();
            ws.get_ref().set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            while hangs.try_recv().is_err() {
                let _ = ws.read(); // answers the pings
            }
            let _ = wait.recv();
        });
        // (The reader looks once a second.)
        let pings = Pings { every: Duration::from_millis(100), limit: Duration::from_secs(10) };
        let mut t = WsTransport::connect_watched(&url, SOON, Some(pings)).unwrap();
        std::thread::sleep(Duration::from_millis(300)); // time for a ping, were there one
        t.send_text("create".into()).unwrap();
        assert_eq!(t.recv(LONG), Ok(Some(Incoming::Text("created".into()))));
        assert_eq!(t.recv(pings.limit + Duration::from_secs(2)), Ok(None), "quiet, but there");
        hang.send(()).unwrap();
        let begun = Instant::now();
        assert_eq!(t.recv(LONG), Err(NO_ANSWER.into()));
        assert!(begun.elapsed() < LONG, "{:?}", begun.elapsed());
        let begun = Instant::now();
        assert!(t.send_text("stop".into()).is_err());
        assert!(begun.elapsed() < Duration::from_secs(1), "and no write waits for it");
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
