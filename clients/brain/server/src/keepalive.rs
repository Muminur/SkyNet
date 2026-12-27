//! One HTTP client for the whole process, so the next model call goes out on
//! the connection of the last one instead of opening a new one. It holds what
//! is the same for every call and nothing of any one provider: keys and other
//! headers, and the timeouts, are given with each request (`http.rs`). A
//! connection is kept once its reply was read to the end.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, ShutdownHandle, Transport};

use crate::http::{CONNECT_TIMEOUT, USER_AGENT, WRITE_TIMEOUT};

/// How long an unused connection is kept. The gap between two steps of a task
/// is about 2 s, so this serves a whole task. The providers keep theirs longer
/// (120 s and more, measured 2026-12-22), but the longer one lies unused, the
/// likelier it died without a word, and that costs a call its whole timeout.
pub const IDLE: Duration = Duration::from_secs(30);

/// The services that fell silent (`origin`): a wait for them ran out of time
/// or was given up. Every connection kept to them may be dead, so the next
/// call takes none of them.
static SILENT: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn silent() -> MutexGuard<'static, BTreeSet<String>> {
    SILENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// What ureq keeps connections by: scheme, host and port.
fn origin(url: &Uri) -> String {
    format!("{:?} {:?}", url.scheme(), url.authority())
}

/// A request to `url` was stopped before its reply began. Nobody can tell
/// whether the service was only slow or its connections are dead: one new
/// connection costs far less than a call that waits on a dead one.
pub fn gave_up(url: &str) {
    if let Ok(u) = url.parse() {
        silent().insert(origin(&u));
    }
}

pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        // ring has no post-quantum key exchange (rustls marks it deprecated for
        // that); the provider that has it, aws-lc-rs, needs cmake and NASM.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(provider)
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .user_agent(USER_AGENT)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_per_write(Some(WRITE_TIMEOUT))
            .max_idle_age(IDLE)
            .build();
        ureq::Agent::with_parts(config, Watch(DefaultConnector::new()), Lookup(DefaultResolver::default()))
    })
}

/// ureq's own resolver, but `localhost` is 127.0.0.1 before it is ::1: model
/// servers on this computer listen there, few on both, and Windows takes two
/// seconds to say that nobody listens at an address.
#[derive(Debug)]
struct Lookup(DefaultResolver);

impl Resolver for Lookup {
    fn resolve(&self, uri: &Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut found = self.0.resolve(uri, config, timeout).map_err(|e| match e {
            ureq::Error::Io(_) => ureq::Error::HostNotFound,
            other => other,
        })?;
        if found.iter().all(|a| a.ip().is_loopback()) {
            found.sort_by_key(|a| a.is_ipv6());
        }
        Ok(found)
    }
}

/// What happened to the request this thread sends now.
#[derive(Clone, Copy, Default)]
struct Sent {
    /// A new connection was tried for it.
    opened: bool,
    /// Bytes of its reply came.
    answered: bool,
}

thread_local! {
    static SENT: Cell<Sent> = const { Cell::new(Sent { opened: false, answered: false }) };
}

/// Sends with `send(idle)`, which is to use no connection unused for `idle`.
/// A server may close a kept connection just as a request goes out on it. The
/// request is then sent once more, on a new connection, when not one byte of a
/// reply had come; what fails on a new connection fails. A request that ran
/// out of time is not sent again: the server may be at work on it.
pub fn send<R>(url: &str, send: impl Fn(Duration) -> Result<R, ureq::Error>) -> Result<R, ureq::Error> {
    SENT.set(Sent::default());
    // With no idle time at all ureq drops every connection kept to the service.
    let distrust = url.parse().is_ok_and(|u| silent().remove(&origin(&u)));
    let r = send(if distrust { Duration::ZERO } else { IDLE });
    let sent = SENT.get();
    let lost = matches!(&r, Err(ureq::Error::Io(e)) if matches!(
        e.kind(),
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe
    ));
    // Not for a job that was stopped meanwhile (`cancel::scope`).
    let wanted = !crate::cancel::is_set(&crate::cancel::current());
    if lost && !sent.opened && !sent.answered && wanted { send(Duration::ZERO) } else { r }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One call, for the thread that waits for it: another thread (`during`)
/// does the reading, in one long wait, and `give_up` ends that wait by
/// shutting the socket down. (Not by reading in short steps: a socket is not
/// to be used again once a receive on it timed out.)
#[derive(Default)]
pub struct Call {
    pub gone: Arc<AtomicBool>,
    wire: Mutex<Option<Arc<Wire>>>,
}

/// A connection, and the call it serves now.
#[derive(Default)]
struct Wire {
    socket: Mutex<Option<Weak<dyn ShutdownHandle>>>,
    call: Mutex<Weak<Call>>,
}

impl std::fmt::Debug for Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wire")
    }
}

thread_local! {
    static CALL: RefCell<Option<Arc<Call>>> = const { RefCell::new(None) };
}

/// Runs `f`, whose requests on this thread belong to `call`.
pub fn during<T>(call: Arc<Call>, f: impl FnOnce() -> T) -> T {
    CALL.set(Some(call));
    let r = f();
    CALL.set(None);
    r
}

impl Call {
    /// Nobody waits any more: hang up, now or as soon as there is a connection.
    pub fn give_up(&self) {
        self.gone.store(true, Ordering::SeqCst);
        let Some(wire) = lock(&self.wire).take() else { return };
        // Locked until it is shut down: no other call takes it over meanwhile.
        let user = lock(&wire.call);
        if std::ptr::eq(user.as_ptr(), self)
            && let Some(socket) = lock(&wire.socket).as_ref().and_then(Weak::upgrade)
        {
            socket.shutdown();
        }
    }

    /// The reply was read to its end: its connection may serve others now.
    pub fn over(&self) {
        lock(&self.wire).take();
    }
}

impl Wire {
    /// This thread's call, if any, uses the connection from now on.
    fn used_here(self: &Arc<Wire>) {
        let call = CALL.with_borrow(Clone::clone);
        *lock(&self.call) = call.as_ref().map(Arc::downgrade).unwrap_or_default();
        if let Some(call) = call {
            *lock(&call.wire) = Some(self.clone());
            if call.gone.load(Ordering::SeqCst) {
                call.give_up();
            }
        }
    }
}

/// ureq's own connector, noting for `send` what the connections do. ureq
/// opens and uses them on the thread that calls it, or that reads the reply.
#[derive(Debug)]
struct Watch(DefaultConnector);

impl Connector for Watch {
    type Out = Watched;

    fn connect(&self, details: &ConnectionDetails, chained: Option<()>) -> Result<Option<Watched>, ureq::Error> {
        SENT.set(Sent { opened: true, ..SENT.get() });
        let wire = Arc::new(Wire::default());
        let (mine, agents) = (wire.clone(), details.register_shutdown.clone());
        // As soon as there is a socket: before the TLS handshake too.
        let register = move |socket: Weak<dyn ShutdownHandle>| {
            *lock(&mine.socket) = Some(socket.clone());
            mine.used_here();
            agents(socket)
        };
        let details = ConnectionDetails {
            uri: details.uri,
            addrs: details.addrs.clone(),
            config: details.config,
            request_level: details.request_level,
            resolver: details.resolver,
            now: details.now,
            timeout: details.timeout,
            current_time: details.current_time.clone(),
            run_connector: details.run_connector.clone(),
            register_shutdown: Arc::new(register),
        };
        Ok(self.0.connect(&details, chained)?.map(|t| Watched(t, origin(details.uri), wire)))
    }
}

#[derive(Debug)]
struct Watched(Box<dyn Transport>, String, Arc<Wire>);

impl Watched {
    /// Passes `r` on, noting a service that did not take or send a byte in time.
    fn noted<T>(&self, r: Result<T, ureq::Error>) -> Result<T, ureq::Error> {
        if matches!(r, Err(ureq::Error::Timeout(_))) {
            silent().insert(self.1.clone());
        }
        r
    }
}

impl Transport for Watched {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.0.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.2.used_here(); // a kept connection may serve another call now
        let sent = self.0.transmit_output(amount, timeout);
        self.noted(sent)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let came = self.0.await_input(timeout);
        let came = self.noted(came)?;
        if came {
            SENT.set(Sent { answered: true, ..SENT.get() });
        }
        Ok(came)
    }

    fn is_open(&mut self) -> bool {
        self.0.is_open()
    }

    fn is_tls(&self) -> bool {
        self.0.is_tls()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{DefaultResolver, Lookup, NextTimeout, Resolver, Uri, agent};
    use crate::http;
    use crate::provider::{Anthropic, ChatCompletions, Gemini, Message, OpenAIResponses, Provider, Request};
    use crate::stt::{GeminiTranscription, Stt};

    /// What the server does with one request: the pieces of its reply, 30 ms
    /// apart, and whether it then closes the connection.
    struct Act(Vec<&'static str>, bool);

    fn answer(reply: &'static str) -> Act {
        Act(vec![reply], false)
    }

    const HANG_UP: Act = Act(vec![], true);
    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

    /// A plain HTTP server on loopback that keeps connections open.
    struct Server {
        url: String,
        accepted: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        fn accepted(&self) -> usize {
            self.accepted.load(Ordering::SeqCst)
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    /// One request, headers and body; None when the client closed.
    fn read_request(s: &mut TcpStream) -> Option<String> {
        let (mut got, mut buf) = (vec![], [0u8; 4096]);
        loop {
            let n = s.read(&mut buf).ok().filter(|n| *n > 0)?;
            got.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&got).to_ascii_lowercase();
            let Some(end) = text.find("\r\n\r\n") else { continue };
            let len = text.lines().find_map(|l| l.strip_prefix("content-length: ")).map_or(0, |v| v.trim().parse().unwrap());
            if got.len() >= end + 4 + len {
                return Some(text);
            }
        }
    }

    /// `act(n)`: what to do with the n-th request, counted over all connections.
    fn serve(act: impl Fn(usize) -> Act + Send + Sync + 'static) -> Server {
        serve_by(move |_, n| act(n))
    }

    /// `act(c, n)`: the same, for the n-th request, which came on connection `c`.
    fn serve_by(act: impl Fn(usize, usize) -> Act + Send + Sync + 'static) -> Server {
        serve_deaf(0, act)
    }

    /// The same, but the first `deaf` connections are read no further after
    /// one request, and stay open.
    fn serve_deaf(deaf: usize, act: impl Fn(usize, usize) -> Act + Send + Sync + 'static) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let (accepted, requests, act) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(vec![])), Arc::new(act));
        let server = Server { url, accepted: accepted.clone(), requests: requests.clone() };
        std::thread::spawn(move || {
            for s in l.incoming() {
                let (mut s, requests, act) = (s.unwrap(), requests.clone(), act.clone());
                let c = accepted.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    while let Some(r) = read_request(&mut s) {
                        let n = {
                            let mut all = requests.lock().unwrap();
                            all.push(r);
                            all.len() - 1
                        };
                        let Act(pieces, close) = act(c, n);
                        for (i, p) in pieces.iter().enumerate() {
                            if i > 0 {
                                std::thread::sleep(Duration::from_millis(30));
                            }
                            s.write_all(p.as_bytes()).unwrap();
                        }
                        if close {
                            return;
                        }
                        if c < deaf {
                            loop {
                                std::thread::park();
                            }
                        }
                    }
                });
            }
        });
        server
    }

    fn post(s: &Server, key: &str, timeout: Option<Duration>) -> Result<(u16, Vec<u8>), String> {
        let headers = [("Authorization", format!("Bearer {key}"))];
        let r = http::post_json(&format!("{}/x", s.url), &headers, "{}", timeout)?;
        Ok((r.status, r.bytes(1 << 20)?))
    }

    /// The gap between two steps, in small.
    fn gap() {
        std::thread::sleep(Duration::from_millis(200));
    }

    #[test]
    fn two_calls_use_one_connection_and_no_header_stays_on_it() {
        let s = serve(|_| answer(OK));
        assert_eq!(post(&s, "first-key", None), Ok((200, b"ok".to_vec())));
        assert_eq!(post(&s, "second-key", None), Ok((200, b"ok".to_vec())));
        http::get(&format!("{}/x", s.url), &[], None).unwrap().bytes(9).unwrap();
        assert_eq!(s.accepted(), 1);
        let r = s.requests();
        assert!(r[0].contains("first-key") && !r[0].contains("second-key"), "{}", r[0]);
        assert!(r[1].contains("second-key") && !r[1].contains("first-key"), "{}", r[1]);
        assert!(!r[2].contains("authorization") && !r[2].contains("-key"), "{}", r[2]);
    }

    /// A model server on this computer, by its name: every step used to open
    /// a new connection, and to wait first for the IPv6 address, where most
    /// of these servers do not listen (Windows takes two seconds to say so).
    #[test]
    fn a_server_on_this_computer_is_found_at_once_and_keeps_its_connection() {
        let s = serve(|_| answer(OK));
        let url = s.url.replace("127.0.0.1", "localhost");
        let uri: Uri = url.parse().unwrap();
        let found = Lookup(DefaultResolver::default()).resolve(&uri, agent().config(), NextTimeout::default()).unwrap();
        assert!(found[0].is_ipv4(), "{found:?}");
        for in_job in [false, true, true] {
            let _scope = in_job.then(|| crate::cancel::scope(Arc::new(AtomicBool::new(false))));
            assert_eq!(http::post_json(&url, &[], "{}", None).unwrap().bytes(9).unwrap(), b"ok");
            gap();
        }
        assert_eq!((s.accepted(), s.requests().len()), (1, 3));
    }

    /// A model server that is still loading, or works on a request, sees that
    /// nobody waits for it any more, and is free for the next one.
    #[test]
    fn a_request_nobody_waits_for_is_hung_up() {
        for reply in ["", "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok"] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/v1", l.local_addr().unwrap());
            let (tx, hung_up) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let _ = s.read(&mut [0; 4096]);
                s.write_all(reply.as_bytes()).unwrap();
                while matches!(s.read(&mut [0; 4096]), Ok(n) if n > 0) {}
                let _ = tx.send(());
            });
            let _time = crate::cancel::deadline(Duration::from_millis(700));
            let r = http::post_json(&url, &[], "{}", None).and_then(|r| r.bytes(9));
            assert_eq!(r, Err("timed out".into()), "{reply:?}");
            assert!(hung_up.recv_timeout(Duration::from_secs(5)).is_ok(), "{reply:?}");
        }
    }

    /// The long wait itself ends, not only the caller's; and what a call that
    /// is over gives up is not the connection the next one uses.
    #[test]
    fn giving_up_ends_the_wait_and_only_its_own_connection() {
        let s = serve(|n| if n == 0 { Act(vec![], false) } else { answer(OK) });
        let call = Arc::new(super::Call::default());
        let (theirs, url) = (call.clone(), s.url.clone());
        let waits = std::thread::spawn(move || {
            super::during(theirs, || agent().get(&url).config().proxy(None).build().call().map(|_| ()))
        });
        while s.requests().is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        call.give_up();
        assert!(crate::cancel::join_within(waits, Duration::from_secs(20)), "still reading");

        let old = Arc::new(super::Call::default());
        super::during(old.clone(), || post(&s, "k", Some(Duration::from_secs(20))).unwrap());
        let next = Arc::new(super::Call::default());
        super::during(next, || post(&s, "k", Some(Duration::from_secs(20))).unwrap());
        old.give_up();
        assert!(post(&s, "k", None).is_ok());
        assert_eq!((s.accepted(), s.requests().len()), (2, 4), "one connection for the last three");
    }

    #[test]
    fn a_connection_the_server_closed_in_between_is_replaced() {
        let s = serve(|_| Act(vec![OK], true));
        assert!(post(&s, "k", None).is_ok());
        gap();
        assert!(post(&s, "k", None).is_ok());
        assert_eq!((s.accepted(), s.requests().len()), (2, 2));
    }

    #[test]
    fn a_kept_connection_lost_under_the_request_is_tried_once_more() {
        // The server hangs up just as the second request reaches it.
        let s = serve(|n| if n == 1 { HANG_UP } else { answer(OK) });
        assert!(post(&s, "k", None).is_ok());
        assert_eq!(post(&s, "k", None), Ok((200, b"ok".to_vec())));
        assert_eq!((s.accepted(), s.requests().len()), (2, 3));
    }

    /// The job is stopped while its request waits on a kept connection, and
    /// only then is the connection lost: nobody wants the request any more.
    #[test]
    fn a_stopped_request_is_not_sent_again() {
        for stopped in [true, false] {
            let s = serve(|n| {
                if n == 1 {
                    std::thread::sleep(Duration::from_millis(600));
                    return HANG_UP;
                }
                answer(OK)
            });
            assert!(post(&s, "k", None).is_ok());
            let stop = Arc::new(AtomicBool::new(false));
            let _job = crate::cancel::scope(stop.clone());
            let requests = s.requests.clone();
            std::thread::spawn(move || {
                while requests.lock().unwrap().len() < 2 {
                    std::thread::sleep(Duration::from_millis(5));
                }
                stop.store(stopped, Ordering::SeqCst);
            });
            let got = post(&s, "k", None);
            std::thread::sleep(Duration::from_millis(1200));
            let (want, sent) = if stopped { (Err("stopped".into()), 2) } else { (Ok((200, b"ok".to_vec())), 3) };
            assert_eq!((got, s.requests().len()), (want, sent), "stopped: {stopped}");
        }
    }

    /// The same for push to talk, whether its transcription began in a pause
    /// or once the talk keys were released: what the user stopped is not
    /// uploaded a second time.
    #[test]
    fn a_stopped_recording_is_not_sent_again() {
        // (stt_early, the keys were released, stopped, requests in all)
        let want = [("off", true, false, 3), ("off", true, true, 2), ("on", false, true, 2), ("on", true, true, 2)];
        let got = want.map(|(early, released, stopped, _)| {
            let s = serve(|n| {
                if n == 1 {
                    std::thread::sleep(Duration::from_millis(600));
                    return HANG_UP;
                }
                answer(OK)
            });
            assert!(post(&s, "k", None).is_ok());
            // Speech to text that needs no key.
            let mut cfg = crate::config::Config { stt: "whisper-local:x".into(), stt_early: early.into(), ..Default::default() };
            cfg.base_urls.insert("whisper-local".into(), s.url.clone());
            let (tx, _rx) = std::sync::mpsc::channel();
            let session = crate::session::Session::new(cfg, Default::default(), tx);
            session.create(serde_json::json!({"client": "t/0", "modes": ["dry-run"], "mode": "dry-run"})).unwrap();
            // A microphone frame: kind 2, time, number, then PCM16: 0.3 s of sound, 0.4 s of silence.
            let mut frame = vec![0u8; 13];
            frame[0] = 2;
            for i in 0..7200 {
                frame.extend_from_slice(&(if i % 40 < 20 { 8000i16 } else { -8000 }).to_le_bytes());
            }
            frame.resize(frame.len() + 2 * 9600, 0);
            session.receive_binary(&frame).unwrap();
            if released {
                session.receive_text(r#"{"type": "input.audio.end", "data": {}}"#).unwrap();
            }
            let sent = Instant::now();
            while s.requests().len() < 2 {
                assert!(sent.elapsed() < Duration::from_secs(10), "nothing was sent");
                std::thread::sleep(Duration::from_millis(5));
            }
            if stopped {
                session.stop(true);
            }
            std::thread::sleep(Duration::from_millis(1200));
            (early, released, stopped, s.requests().len())
        });
        assert_eq!(got, want);
    }

    #[test]
    fn a_request_is_sent_twice_at_most() {
        let s = serve(|n| if n == 0 { answer(OK) } else { HANG_UP });
        assert!(post(&s, "k", None).is_ok());
        assert!(post(&s, "k", None).is_err());
        assert_eq!((s.accepted(), s.requests().len()), (2, 3));
    }

    #[test]
    fn a_new_connection_or_a_begun_reply_is_not_tried_again() {
        let s = serve(|_| HANG_UP);
        assert!(post(&s, "k", None).is_err());
        assert_eq!(s.requests().len(), 1, "a new connection");
        let s = serve(|n| if n == 0 { answer(OK) } else { Act(vec!["HTTP/1.1 200"], true) });
        assert!(post(&s, "k", None).is_ok());
        assert!(post(&s, "k", None).is_err());
        assert_eq!((s.accepted(), s.requests().len()), (1, 2), "a begun reply");
    }

    #[test]
    fn a_failed_tls_handshake_is_not_tried_again() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://127.0.0.1:{}/x", l.local_addr().unwrap().port());
        let accepted = Arc::new(AtomicUsize::new(0));
        let n = accepted.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                n.fetch_add(1, Ordering::SeqCst);
                let _ = s.unwrap().read(&mut [0; 4096]);
            }
        });
        assert!(http::get(&url, &[], None).is_err());
        gap();
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    const TOO_MANY: &str = "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 30\r\n\r\n{\"error\":{\"message\":\"slow\"}}  ";

    #[test]
    fn an_error_reply_leaves_the_connection_usable() {
        let s = serve(|n| answer(if n == 0 { TOO_MANY } else { OK }));
        let e = http::sse_json(&format!("{}/x", s.url), &[], &serde_json::json!({}), None).err().unwrap();
        assert!(e.text.starts_with("HTTP 429 from 127.0.0.1: slow"), "{e:?}");
        assert!(post(&s, "k", None).is_ok());
        assert_eq!(s.accepted(), 1);
        // The same for the speech calls, and for the reply after an error.
        let said = r#"{"candidates":[{"content":{"parts":[{"text":"hey"}]},"finishReason":"STOP"}]}"#;
        let said: &str = Box::leak(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{said}", said.len()).into_boxed_str());
        let s = serve(move |n| answer(if n == 0 { TOO_MANY } else { said }));
        let stt = GeminiTranscription::new("m", Some("k".into()), &s.url, "");
        assert!(stt.transcribe(&[0; 320], 16_000).is_err());
        assert_eq!(stt.transcribe(&[0; 320], 16_000).ok().as_deref(), Some("hey"));
        assert_eq!(stt.transcribe(&[0; 320], 16_000).ok().as_deref(), Some("hey"));
        assert_eq!(s.accepted(), 1);
    }

    #[test]
    fn each_call_keeps_its_own_timeout() {
        // Request 1 is never answered; request 2 is, after 600 ms.
        let s = serve(|n| match n {
            1 => Act(vec![], false),
            2 => {
                std::thread::sleep(Duration::from_millis(600));
                answer(OK)
            }
            _ => answer(OK),
        });
        assert!(post(&s, "k", Some(Duration::from_secs(5))).is_ok());
        let t0 = Instant::now();
        assert_eq!(post(&s, "k", Some(Duration::from_millis(300))), Err("timed out".into()));
        assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
        assert_eq!(s.requests().len(), 2, "a timeout is not tried again");
        assert!(post(&s, "k", Some(Duration::from_secs(5))).is_ok(), "not the 300 ms of the call before");
        // A reply that goes silent half way.
        let s = serve(|n| if n == 0 { answer(OK) } else { answer("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf") });
        assert!(post(&s, "k", None).is_ok());
        let t0 = Instant::now();
        assert_eq!(post(&s, "k", Some(Duration::from_millis(300))), Err("timed out".into()));
        assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
    }

    /// `n` calls at once, which `s` answers after 500 ms: `n` kept connections.
    fn keep_open(s: &Server, n: usize) {
        std::thread::scope(|t| {
            for _ in 0..n {
                t.spawn(|| assert!(post(s, "k", None).is_ok()));
            }
        });
        assert_eq!(s.accepted(), n);
    }

    /// The same dead connections, but the user stops the first call long
    /// before its timeout: the next one is not to find out all over again.
    #[test]
    fn a_call_stopped_before_its_reply_leaves_no_dead_connection_to_the_next() {
        let s = serve_by(|c, n| {
            if n < 3 {
                std::thread::sleep(Duration::from_millis(500)); // three at a time: three connections
            } else if c < 3 {
                return Act(vec![], false);
            }
            answer(OK)
        });
        keep_open(&s, 3);
        {
            let stop = Arc::new(AtomicBool::new(false));
            let _job = crate::cancel::scope(stop.clone());
            let requests = s.requests.clone();
            std::thread::spawn(move || {
                while requests.lock().unwrap().len() < 4 {
                    std::thread::sleep(Duration::from_millis(5));
                }
                stop.store(true, Ordering::SeqCst);
            });
            // Its own timeout comes long after this test.
            assert_eq!(post(&s, "k", Some(Duration::from_secs(60))), Err("stopped".into()));
        }
        for _ in 0..2 {
            assert_eq!(post(&s, "k", Some(Duration::from_secs(2))), Ok((200, b"ok".to_vec())));
        }
        assert_eq!((s.accepted(), s.requests().len()), (4, 6), "one new connection, kept again");
    }

    /// A screenshot goes out on a dead connection: it fills what the system
    /// takes, and the call ends at its write limit, before any wait for a
    /// reply. That limit is far below `IDLE` here, so it is not the age of the
    /// other connection that keeps the next call off it.
    #[test]
    fn a_timeout_while_sending_leaves_no_dead_connection_to_the_next() {
        let s = serve_deaf(2, |_, n| {
            if n < 2 {
                std::thread::sleep(Duration::from_millis(500)); // two at a time: two connections
            }
            answer(OK)
        });
        keep_open(&s, 2);
        let (url, big) = (format!("{}/x", s.url), vec![b' '; 32 << 20]);
        let r = super::send(&url, |idle| {
            let post = super::agent().post(&url).config().max_idle_age(idle).timeout_per_write(Some(Duration::from_millis(300)));
            post.build().send(&big[..])
        });
        assert!(matches!(r, Err(ureq::Error::Timeout(_))), "{r:?}");
        assert_eq!(s.accepted(), 2, "it went out on a kept connection");
        for _ in 0..2 {
            assert_eq!(post(&s, "k", Some(Duration::from_secs(2))), Ok((200, b"ok".to_vec())));
        }
        assert_eq!((s.accepted(), s.requests().len()), (3, 4), "one new connection, kept again");
    }

    /// The way to the service died without a word (a VPN switched, a firewall
    /// forgot the connections): all that were kept are dead, and only the
    /// first call finds out by waiting.
    #[test]
    fn dead_kept_connections_cost_one_call_not_each_its_own() {
        const WAIT: Option<Duration> = Some(Duration::from_secs(1));
        for silent in [vec![], vec!["HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf"]] {
            let s = serve_by(move |c, n| {
                if n < 3 {
                    std::thread::sleep(Duration::from_millis(500)); // three at a time: three connections
                } else if c < 3 {
                    return Act(silent.clone(), false);
                }
                answer(OK)
            });
            keep_open(&s, 3);
            assert_eq!(post(&s, "k", WAIT), Err("timed out".into()));
            assert_eq!(post(&s, "k", WAIT), Ok((200, b"ok".to_vec())), "the next call");
            assert_eq!(post(&s, "k", WAIT), Ok((200, b"ok".to_vec())), "and the one after it");
            assert_eq!((s.accepted(), s.requests().len()), (4, 6), "one new connection, kept again");
        }
    }

    /// A streamed reply whose last chunk comes a moment after its last event,
    /// as the real services send it.
    fn streamed(events: &str) -> [&'static str; 2] {
        let head = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{events}\r\n", events.len());
        [Box::leak(head.into_boxed_str()), "0\r\n\r\n"]
    }

    #[test]
    fn a_streamed_reply_leaves_its_connection_for_the_next_turn() {
        type Make = fn(&str) -> Box<dyn Provider>;
        let cases: [(&str, Make); 4] = [
            (
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\ndata: {\"type\":\"response.completed\"}\n\n",
                |u| Box::new(OpenAIResponses::new("m", Some("k".into()), u)),
            ),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
                |u| Box::new(ChatCompletions::new("openrouter", "m", Some("k".into()), u, false, "")),
            ),
            (
                "event: x\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                |u| Box::new(Anthropic::new("m", Some("k".into()), u)),
            ),
            (
                "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}]}\n\n",
                |u| Box::new(Gemini::new("m", Some("k".into()), u)),
            ),
        ];
        let req = Request { messages: vec![Message::new("user", "hello")], images: vec![], max_tokens: 9, timeout: None };
        for (events, make) in cases {
            // In a job (a helper thread reads the reply) and outside one.
            for in_job in [true, false] {
                let _scope = in_job.then(|| crate::cancel::scope(Arc::new(AtomicBool::new(false))));
                let pieces = streamed(events);
                let s = serve(move |_| Act(pieces.to_vec(), false));
                let mut p = make(&s.url);
                for _ in 0..2 {
                    let text: String = p.stream(&req).unwrap().map(|d| d.unwrap().text).collect();
                    assert_eq!(text, "hi");
                    gap();
                }
                assert_eq!((s.accepted(), s.requests().len()), (1, 2), "{} in a job: {in_job}", p.name());
            }
        }
    }
}