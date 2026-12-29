//! A small blocking HTTP/1.1 client for the model adapters: POST a body,
//! then read the reply as it streams (Server-Sent Events) or whole.
//! Both `http://` (model servers on this computer, the mock servers of the
//! tests) and `https://` (rustls on ring) go through ureq and one pool of
//! connections (`keepalive.rs`; the `tls` feature, on by default: without it
//! `http://` alone runs, on std, a connection for each request). Redirects
//! are never followed and status codes come back as they are. Inside a job
//! (`cancel::scope`) or under a `cancel::deadline` the network runs on a
//! helper thread, so neither ever waits for a silent server.

use std::cell::Cell;
use std::io::{BufRead, BufReader, Read};
#[cfg(not(feature = "tls"))]
use std::io::Write;
#[cfg(not(feature = "tls"))]
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::Duration;

use crate::config::parse_url;

pub const USER_AGENT: &str = "skynet/0.2";
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// The most a streamed `https://` body may stay silent when the caller gives
/// no timeout: longer than `READ_TIMEOUT`, since a reasoning model can think
/// for minutes between its headers and its first words.
pub const BODY_TIMEOUT: Duration = Duration::from_secs(180);
/// How long a model server of the person's own (`http://`) may take to its
/// first words when the caller gives no timeout: it loads the model from disk
/// first, which takes minutes for a large one. From then on `READ_TIMEOUT`.
pub const LOADING_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(not(feature = "tls"))]
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// The most `Response::finish` reads.
const MAX_END_BYTES: u64 = 64 * 1024;

pub const NO_TLS: &str = "https:// needs TLS, which this skynet-brain build does not have yet; use a local \
                          http:// model server, or a build with TLS";

const BAD_URL: &str = "not a valid URL";
const BAD_SCHEME: &str = "only http:// and https:// URLs";
const LINE_BREAK: &str = "holds a line break";
const TIMED_OUT: &str = "timed out";
/// Ends the error of a server that had `LOADING_TIMEOUT` and said nothing.
/// Not worth another try: that would wait as long again.
const NOT_BEGUN: &str = "did not begin to answer in time; it may be stuck loading the model";

/// The HTTP statuses of a failure that passes: the same request can work a
/// moment later (`providers/base.RETRY_STATUSES`).
pub const RETRY_STATUSES: &[u16] = &[408, 429, 500, 502, 503, 504, 529];

/// Why a model call failed (`providers/base.ProviderError`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallError {
    pub text: String,
    /// The HTTP status, or the one an error event of the stream stands for.
    pub status: Option<u16>,
    /// How long the server asks to wait (`Retry-After` in seconds; its date
    /// form is not read).
    pub retry_after: Option<Duration>,
    /// No connection, no answer in time, or a reply that broke off.
    pub dropped: bool,
    /// The stream just ended, with no word that the reply was over (`dropped` too).
    pub ended: bool,
}

impl CallError {
    pub fn dropped(text: impl Into<String>) -> CallError {
        let text = text.into();
        CallError { dropped: !text.ends_with(NOT_BEGUN), text, ..Default::default() }
    }

    pub fn ended(text: impl Into<String>) -> CallError {
        CallError { ended: true, ..CallError::dropped(text) }
    }

    /// The error of a request that got no reply: worth another try, unless
    /// it could not be sent at all.
    fn no_reply(text: String) -> CallError {
        let never = [BAD_URL, BAD_SCHEME, NO_TLS, crate::cancel::STOPPED].contains(&text.as_str()) || [LINE_BREAK, NOT_BEGUN].iter().any(|end| text.ends_with(end));
        CallError { dropped: !never, text, ..Default::default() }
    }

    /// Whether the same call can work a moment later.
    pub fn transient(&self) -> bool {
        self.dropped || self.status.is_some_and(|s| RETRY_STATUSES.contains(&s))
    }
}

impl From<String> for CallError {
    fn from(text: String) -> CallError {
        CallError { text, ..Default::default() }
    }
}

impl From<&str> for CallError {
    fn from(text: &str) -> CallError {
        text.to_string().into()
    }
}

impl From<CallError> for String {
    fn from(e: CallError) -> String {
        e.text
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub host: String,
    body: Box<dyn BufRead + Send>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// What to say of this reply when not one stream event was in it: None for
    /// an event stream, which may be empty; else what it was instead (a
    /// sign-in page, say).
    pub fn not_a_stream(&self) -> Option<String> {
        let kind = self.header("content-type").and_then(|c| c.split(';').next()).map(str::trim).filter(|c| !c.is_empty());
        (!kind.is_some_and(|k| k.eq_ignore_ascii_case("text/event-stream")))
            .then(|| format!("{} sent no stream events (reply type {})", self.host, kind.unwrap_or("no content type")))
    }

    /// `Retry-After` in seconds.
    fn retry_after(&self) -> Option<Duration> {
        let seconds: f64 = self.header("retry-after")?.trim().parse().ok()?;
        (0.0..1e9).contains(&seconds).then(|| Duration::from_secs_f64(seconds))
    }

    /// The whole body (bounded).
    pub fn bytes(mut self, max: usize) -> Result<Vec<u8>, String> {
        let mut out = vec![];
        (&mut self.body).take(max as u64 + 1).read_to_end(&mut out).map_err(io_err)?;
        if out.len() > max {
            return Err(format!("reply from {} is larger than {max} bytes", self.host));
        }
        Ok(out)
    }

    /// Nobody needs the rest of this reply, which is only its end (after
    /// `[DONE]`, say): read it on a thread of its own, so that its
    /// connection serves the next call and this one waits for nothing.
    pub fn finish(&mut self) {
        let rest = std::mem::replace(&mut self.body, Box::new(std::io::empty()));
        let _ = std::thread::Builder::new()
            .name("skynet-http-end".into())
            .spawn(move || std::io::copy(&mut rest.take(MAX_END_BYTES), &mut std::io::sink()));
    }

    /// Up to `max` bytes of the body; empty at the end.
    pub fn read_chunk(&mut self, max: usize) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; max];
        let n = self.body.read(&mut buf).map_err(io_err)?;
        buf.truncate(n);
        Ok(buf)
    }

    /// The next line of the body without its line ending; None at the end.
    pub fn next_line(&mut self) -> Result<Option<String>, String> {
        let mut buf = vec![];
        let n = self.body.read_until(b'\n', &mut buf).map_err(io_err)?;
        if n == 0 {
            return Ok(None);
        }
        if buf.ends_with(b"\n") {
            buf.pop();
            if buf.ends_with(b"\r") {
                buf.pop();
            }
        }
        Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
    }
}

fn io_err(e: std::io::Error) -> String {
    let own = e.to_string();
    if own.ends_with(NOT_BEGUN) {
        return own;
    }
    if is_timeout(&e) { TIMED_OUT.into() } else { format!("network error ({})", e.kind()) }
}

/// Why there is no reply.
struct Failed {
    text: String,
    /// The server had the request and its whole time, and did not answer.
    silent: bool,
}

impl From<String> for Failed {
    fn from(text: String) -> Failed {
        Failed { text, silent: false }
    }
}

fn is_timeout(e: &std::io::Error) -> bool {
    // ureq wraps its own timeouts of a body read in an error of no kind.
    #[cfg(feature = "tls")]
    if e.get_ref().and_then(|e| e.downcast_ref::<ureq::Error>()).is_some_and(|e| matches!(e, ureq::Error::Timeout(_))) {
        return true;
    }
    matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock)
}

/// Reads a `Transfer-Encoding: chunked` body.
#[cfg(not(feature = "tls"))]
struct Chunked<R> {
    inner: R,
    left: usize,
    done: bool,
}

#[cfg(not(feature = "tls"))]
impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.left == 0 {
            let mut line = String::new();
            self.inner.read_line(&mut line)?;
            let size = line.trim().split(';').next().unwrap_or_default();
            let size = usize::from_str_radix(size, 16)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk size"))?;
            if size == 0 {
                self.done = true;
                return Ok(0);
            }
            self.left = size;
        }
        let n = self.inner.by_ref().take(self.left.min(buf.len()) as u64).read(buf)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated chunk"));
        }
        self.left -= n;
        if self.left == 0 {
            let mut crlf = String::new();
            self.inner.read_line(&mut crlf)?;
        }
        Ok(n)
    }
}

/// POST `body` (JSON text) to `url` with `headers`. `timeout`: the most a
/// read may wait (the whole call for a decider), default 60 s.
pub fn post_json(url: &str, headers: &[(&str, String)], body: &str, timeout: Option<Duration>) -> Result<Response, String> {
    request("POST", url, headers, Some(body.as_bytes()), timeout)
}

/// POST raw bytes (a multipart form) with the caller's content type header.
pub fn post_bytes(url: &str, headers: &[(&str, String)], body: &[u8], timeout: Option<Duration>) -> Result<Response, String> {
    request("POST", url, headers, Some(body), timeout)
}

/// A multipart/form-data body: text fields, then one file. Returns (content
/// type header value, body).
pub fn multipart(fields: &[(&str, &str)], file: (&str, &str, &str, &[u8])) -> (String, Vec<u8>) {
    let boundary = format!("skynet-{}", crate::ids::hex128());
    let mut out = Vec::new();
    for (k, v) in fields {
        out.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").into_bytes());
    }
    let (name, filename, ctype, data) = file;
    out.extend(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {ctype}\r\n\r\n"
        )
        .into_bytes(),
    );
    out.extend_from_slice(data);
    out.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
    (format!("multipart/form-data; boundary={boundary}"), out)
}

pub fn get(url: &str, headers: &[(&str, String)], timeout: Option<Duration>) -> Result<Response, String> {
    request("GET", url, headers, None, timeout)
}

thread_local! {
    static LOADED: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f`, whose requests on this thread wait no longer for a server at an
/// `http://` address than for any other: no `LOADING_TIMEOUT`.
pub fn no_loading<T>(f: impl FnOnce() -> T) -> T {
    let before = LOADED.replace(true);
    let r = f();
    LOADED.set(before);
    r
}

/// How long a server at an `http://` address may take to begin, and then each read.
fn local_limits() -> (Duration, Option<Duration>) {
    if LOADED.get() { (READ_TIMEOUT, None) } else { (LOADING_TIMEOUT, Some(READ_TIMEOUT)) }
}

/// One request. In a job's `cancel::scope` a stop ends it at once, and under a
/// `cancel::deadline` the time does, whatever the server does; the helper
/// thread then goes with the next bytes that come, or when its read times out.
fn request(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    timeout: Option<Duration>,
) -> Result<Response, String> {
    if let Some((k, _)) = headers.iter().find(|(_, v)| v.contains(['\r', '\n'])) {
        return Err(format!("header {k} {LINE_BREAK}"));
    }
    if timeout.is_none() && url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        let (first, then) = local_limits();
        return request_relayed(method, url, headers, body, Some(first), then);
    }
    if crate::cancel::current().is_none() && crate::cancel::left().is_none() {
        return request_here(method, url, headers, body, timeout).map_err(|e| e.text);
    }
    request_relayed(method, url, headers, body, timeout, None)
}

/// A reply's status, headers and host.
type Head = (u16, Vec<(String, String)>, String);

/// What the helper thread hands over: the head, then the body piece by piece
/// (an empty one: the end).
enum Piece {
    Head(Result<Head, Failed>),
    Body(std::io::Result<Vec<u8>>),
}

/// `request_here` on a helper thread. `then`: the most each read may wait once
/// the body began, when that is less than `timeout`.
fn request_relayed(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    timeout: Option<Duration>,
    then: Option<Duration>,
) -> Result<Response, String> {
    let (method, url) = (method.to_string(), url.to_string());
    let headers: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    let body = body.map(<[u8]>::to_vec);
    let stop = crate::cancel::current();
    if crate::cancel::over() {
        return Err(if crate::cancel::is_set(&stop) { crate::cancel::STOPPED } else { TIMED_OUT }.into());
    }
    // Bounded: a reader that falls behind slows the server down, as a socket does.
    let (tx, rx) = sync_channel::<Piece>(16);
    // When nobody waits any more, for whatever reason, the helper's connection
    // is shut down, and it does not send again.
    let gone = Gone(Default::default());
    let (call, service) = (gone.0.clone(), url.clone());
    std::thread::Builder::new()
        .name("skynet-http".into())
        .spawn(move || {
            let _job = crate::cancel::scope(call.gone.clone());
            let ended = call.clone();
            #[cfg(feature = "tls")]
            let request_here = |m: &str, u: &str, h: &[(&str, String)], b: Option<&[u8]>, t| {
                crate::keepalive::during(call, || request_here(m, u, h, b, t))
            };
            let headers: Vec<(&str, String)> = headers.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
            let mut resp = match request_here(&method, &url, &headers, body.as_deref(), timeout) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Piece::Head(Err(e)));
                    return;
                }
            };
            let head = (resp.status, std::mem::take(&mut resp.headers), resp.host.clone());
            if tx.send(Piece::Head(Ok(head))).is_err() {
                return;
            }
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                let piece = match resp.body.read(&mut buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    r => r.map(|n| buf[..n].to_vec()),
                };
                let last = !matches!(&piece, Ok(b) if !b.is_empty());
                if last {
                    ended.over();
                }
                if tx.send(Piece::Body(piece)).is_err() || last {
                    return;
                }
            }
        })
        .map_err(|e| e.to_string())?;
    // The request has its own timeouts: this waits for it, for a stop, or
    // until the caller's time is up.
    match crate::cancel::recv(&rx, Duration::MAX, &stop) {
        Ok(Some(Piece::Head(Ok((status, headers, host))))) => {
            let late = then.map(|_| format!("{host} {NOT_BEGUN}"));
            let body = Relayed { rx, stop, service, then, late, begun: false, have: vec![], at: 0, ended: false, _gone: gone };
            Ok(Response { status, headers, host, body: Box::new(BufReader::new(body)) })
        }
        // Which limit ran out says so, not a clock of our own: a wait may end a
        // hair before its time.
        Ok(Some(Piece::Head(Err(e)))) if e.silent && then.is_some() => {
            let host = parse_url(&service).map_or_else(|_| "the server".into(), |u| u.host);
            Err(format!("{host} {NOT_BEGUN}"))
        }
        Ok(Some(Piece::Head(Err(e)))) => Err(e.text),
        Ok(None) => {
            gave_up(&service);
            Err(crate::cancel::STOPPED.into())
        }
        Err(RecvTimeoutError::Timeout) => {
            gave_up(&service);
            Err(TIMED_OUT.into())
        }
        Ok(Some(Piece::Body(_))) | Err(_) => Err("network error (the request ended early)".into()),
    }
}

/// Nobody waits for `service` any more: its kept connections are not trusted.
fn gave_up(service: &str) {
    #[cfg(feature = "tls")]
    crate::keepalive::gave_up(service);
    #[cfg(not(feature = "tls"))]
    let _ = service;
}

#[cfg(feature = "tls")]
use crate::keepalive::Call;

/// Without a client that keeps connections, only the flag.
#[cfg(not(feature = "tls"))]
#[derive(Default)]
struct Call {
    gone: Arc<AtomicBool>,
}

#[cfg(not(feature = "tls"))]
impl Call {
    fn give_up(&self) {
        self.gone.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn over(&self) {}
}

/// Gives the call up when it drops.
struct Gone(Arc<Call>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.give_up();
    }
}

/// The body as it comes from the helper thread.
struct Relayed {
    rx: Receiver<Piece>,
    stop: Option<Arc<AtomicBool>>,
    service: String,
    then: Option<Duration>,
    /// What to say when none of it came in time, when that is a case of its own.
    late: Option<String>,
    /// Some of it came.
    begun: bool,
    have: Vec<u8>,
    at: usize,
    ended: bool,
    _gone: Gone,
}

impl Read for Relayed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.have.len() && !self.ended {
            let wait = self.then.filter(|_| self.begun).unwrap_or(Duration::MAX);
            let piece = match crate::cancel::recv(&self.rx, wait, &self.stop) {
                Ok(Some(Piece::Body(b))) => b,
                Ok(None) => Err(std::io::Error::new(std::io::ErrorKind::ConnectionAborted, crate::cancel::STOPPED)),
                Err(RecvTimeoutError::Timeout) => {
                    gave_up(&self.service);
                    Err(std::io::ErrorKind::TimedOut.into())
                }
                _ => Err(std::io::ErrorKind::UnexpectedEof.into()),
            };
            self.ended = !matches!(&piece, Ok(b) if !b.is_empty());
            let late = self.late.take().filter(|_| !self.begun);
            let piece = piece.map_err(|e| match late {
                Some(text) if is_timeout(&e) => std::io::Error::other(text),
                _ => e,
            });
            self.begun = true;
            (self.have, self.at) = (piece?, 0);
        }
        let n = (&self.have[self.at..]).read(buf)?;
        self.at += n;
        Ok(n)
    }
}

fn request_here(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    timeout: Option<Duration>,
) -> Result<Response, Failed> {
    let u = parse_url(url).map_err(|_| BAD_URL.to_string())?;
    match u.scheme.as_str() {
        "http" => plain_request(method, url, headers, body, timeout, u),
        "https" => tls_request(method, url, headers, body, timeout, &u.host),
        _ => Err(BAD_SCHEME.to_string().into()),
    }
}

#[cfg(not(feature = "tls"))]
fn no_answer(e: std::io::Error) -> Failed {
    Failed { silent: is_timeout(&e), text: io_err(e) }
}

/// One `http://` request on a connection of its own: a build without the
/// `tls` feature has no client that keeps them.
#[cfg(not(feature = "tls"))]
fn plain_request(
    method: &str,
    _url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    timeout: Option<Duration>,
    u: crate::config::Url,
) -> Result<Response, Failed> {
    let addrs: Vec<_> = (u.host.as_str(), u.port)
        .to_socket_addrs()
        .map_err(|_| format!("cannot resolve {}", u.host))?
        .collect();
    let mut stream = None;
    for a in &addrs {
        if let Ok(s) = TcpStream::connect_timeout(a, CONNECT_TIMEOUT) {
            stream = Some(s);
            break;
        }
    }
    let mut stream = stream.ok_or_else(|| format!("no server answered at {}:{}", u.host, u.port))?;
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(timeout.unwrap_or(READ_TIMEOUT))).map_err(io_err)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(io_err)?;
    let host = if u.host.contains(':') { format!("[{}]", u.host) } else { u.host.clone() };
    let mut head = format!("{method} {} HTTP/1.1\r\nHost: {host}:{}\r\nUser-Agent: {USER_AGENT}\r\nConnection: close\r\n", u.path, u.port);
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).map_err(io_err)?;
    if let Some(b) = body {
        stream.write_all(b).map_err(io_err)?;
    }
    stream.flush().map_err(io_err)?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).map_err(no_answer)?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("{} did not answer with HTTP", u.host))?;
    let mut headers = vec![];
    let mut total = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(no_answer)?;
        total += n;
        if n == 0 || total > MAX_HEADER_BYTES {
            return Err(format!("bad reply headers from {}", u.host).into());
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let find = |n: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
    let body: Box<dyn BufRead + Send> = if find("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        Box::new(BufReader::new(Chunked {
            inner: reader,
            left: 0,
            done: false,
        }))
    } else if let Some(len) = find("content-length").and_then(|v| v.parse::<u64>().ok()) {
        Box::new(BufReader::new(reader.take(len)))
    } else {
        Box::new(reader)
    };
    Ok(Response {
        status,
        headers,
        host: u.host,
        body,
    })
}

/// One `http://` request through the same client, so that a model server on
/// this computer keeps its connection too. Never through a proxy.
#[cfg(feature = "tls")]
fn plain_request(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    timeout: Option<Duration>,
    u: crate::config::Url,
) -> Result<Response, Failed> {
    agent_request(method, url, headers, body, timeout, &u.host, &format!("{}:{}", u.host, u.port), None)
}

#[cfg(not(feature = "tls"))]
fn tls_request(
    _method: &str,
    _url: &str,
    _headers: &[(&str, String)],
    _body: Option<&[u8]>,
    _timeout: Option<Duration>,
    _host: &str,
) -> Result<Response, Failed> {
    Err(NO_TLS.to_string().into())
}

/// One HTTPS request through ureq (rustls on ring, Mozilla's roots), through
/// the proxy the environment names now.
#[cfg(feature = "tls")]
fn tls_request(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    timeout: Option<Duration>,
    host: &str,
) -> Result<Response, Failed> {
    agent_request(method, url, headers, body, timeout, host, host, ureq::Proxy::try_from_env())
}

/// What belongs to one request and never to the shared client: its headers
/// (the key is one), its timeouts, how long the connection it goes on may
/// have been `idle`, and its proxy.
#[cfg(feature = "tls")]
fn for_this_call<B>(
    mut r: ureq::RequestBuilder<B>,
    headers: &[(&str, String)],
    timeout: Option<Duration>,
    idle: Duration,
    proxy: Option<ureq::Proxy>,
) -> ureq::RequestBuilder<B> {
    for (k, v) in headers {
        r = r.header(*k, v.as_str());
    }
    r.config()
        .proxy(proxy)
        .max_idle_age(idle)
        .timeout_recv_response(Some(timeout.unwrap_or(READ_TIMEOUT)))
        // Each read of the body too, or a server that goes silent mid-reply
        // would hold its reader for ever.
        .timeout_per_read(Some(timeout.unwrap_or(BODY_TIMEOUT)))
        .build()
}

/// One request through the shared client (`keepalive.rs`), on a connection an
/// earlier one left open when there is one. `place`: what an error calls a
/// server that is not there.
#[cfg(feature = "tls")]
#[allow(clippy::too_many_arguments)]
fn agent_request(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    timeout: Option<Duration>,
    host: &str,
    place: &str,
    proxy: Option<ureq::Proxy>,
) -> Result<Response, Failed> {
    use std::io::ErrorKind::{AddrNotAvailable, ConnectionRefused, HostUnreachable, NetworkDown, NetworkUnreachable};
    let agent = crate::keepalive::agent();
    let text = |e: ureq::Error| match e {
        ureq::Error::ConnectionFailed | ureq::Error::Timeout(ureq::Timeout::Connect) => format!("no server answered at {place}"),
        ureq::Error::Io(e)
            if [ConnectionRefused, HostUnreachable, NetworkUnreachable, NetworkDown, AddrNotAvailable].contains(&e.kind()) =>
        {
            format!("no server answered at {place}")
        }
        ureq::Error::Timeout(_) => TIMED_OUT.to_string(),
        ureq::Error::Io(e) => io_err(e),
        ureq::Error::HostNotFound => format!("cannot resolve {host}"),
        ureq::Error::Protocol(_) => format!("{host} did not answer with HTTP"),
        other => format!("network error ({})", crate::redact::redact(&other.to_string(), &[])),
    };
    let map = |e: ureq::Error| Failed {
        silent: matches!(e, ureq::Error::Timeout(ureq::Timeout::RecvResponse | ureq::Timeout::PerRead)),
        text: text(e),
    };
    let resp = match method {
        "GET" => crate::keepalive::send(url, |idle| {
            for_this_call(agent.get(url), headers, timeout, idle, proxy.clone()).call()
        }),
        _ => crate::keepalive::send(url, |idle| {
            for_this_call(agent.post(url), headers, timeout, idle, proxy.clone()).send(body.unwrap_or_default())
        }),
    }
    .map_err(map)?;
    let status = resp.status().as_u16();
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().to_string()))
        .collect();
    let reader = resp.into_body().into_reader();
    Ok(Response {
        status,
        headers,
        host: host.to_string(),
        body: Box::new(BufReader::new(reader)),
    })
}

/// Server-Sent Events: each `data:` JSON object as it arrives
/// (`providers/_http.sse_json`). Multi-line data joins until it parses; some
/// compatible servers omit the blank line between complete objects. A reply
/// that is no event stream and held no event is an error that says so.
pub struct Sse {
    resp: Response,
    pending: Vec<String>,
    ended: bool,
    /// An event came, or it was said that none did.
    any: bool,
    /// `[DONE]` came: the reply is whole.
    pub done: bool,
}

impl Sse {
    pub fn new(resp: Response) -> Sse {
        Sse {
            resp,
            pending: vec![],
            ended: false,
            any: false,
            done: false,
        }
    }

    /// The last event came: no more are given, and the connection is kept.
    pub fn finish(&mut self) {
        self.ended = true;
        self.resp.finish();
    }

    /// The next `data:` payload, or None at an event boundary (an empty
    /// line, and once more at the end), mirroring `_sse_data`.
    fn data(&mut self) -> Result<Option<Option<String>>, String> {
        loop {
            if self.ended {
                return Ok(None);
            }
            match self.resp.next_line()? {
                None => {
                    self.ended = true;
                    return Ok(Some(None));
                }
                Some(line) if line.is_empty() => return Ok(Some(None)),
                Some(line) => {
                    if let Some(d) = line.strip_prefix("data:") {
                        let d = d.trim();
                        if d == "[DONE]" {
                            self.done = true;
                            self.finish();
                            return Ok(Some(None));
                        }
                        if !d.is_empty() {
                            return Ok(Some(Some(d.to_string())));
                        }
                    }
                }
            }
        }
    }
}

impl Iterator for Sse {
    type Item = Result<serde_json::Value, CallError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let data = match self.data() {
                Err(e) => return Some(Err(CallError::dropped(e))),
                Ok(None) => {
                    let none = !std::mem::replace(&mut self.any, true) && !self.done;
                    return self.resp.not_a_stream().filter(|_| none).map(|e| Err(e.into()));
                }
                Ok(Some(d)) => d,
            };
            let raw = match &data {
                None => {
                    if self.pending.is_empty() {
                        continue;
                    }
                    let r = self.pending.join("\n");
                    self.pending.clear();
                    r
                }
                Some(d) if !self.pending.is_empty() => {
                    self.pending.push(d.clone());
                    continue;
                }
                Some(d) => d.clone(),
            };
            match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(v @ serde_json::Value::Object(_)) => {
                    self.any = true;
                    return Some(Ok(v));
                }
                Ok(_) => continue,
                Err(e) => {
                    // Only an incomplete first line can continue after a newline.
                    if data.is_some() && e.is_eof() {
                        self.pending.push(raw);
                    }
                    continue;
                }
            }
        }
    }
}

/// POST and stream the reply as SSE JSON events; any status but a 2xx becomes
/// `HTTP <status> from <host>: <scrubbed reason>`.
pub fn sse_json(url: &str, headers: &[(&str, String)], payload: &serde_json::Value, timeout: Option<Duration>) -> Result<Sse, CallError> {
    let resp = post_model(url, headers, &payload.to_string(), timeout)?;
    if !resp.is_success() {
        return Err(refused(resp, 400));
    }
    Ok(Sse::new(resp))
}

/// `post_json` for a model call: a failure says whether another try can help.
pub fn post_model(url: &str, headers: &[(&str, String)], body: &str, timeout: Option<Duration>) -> Result<Response, CallError> {
    post_json(url, headers, body, timeout).map_err(CallError::no_reply)
}

/// How long a Google error object asks to wait (`providers/base.retry_info`):
/// the `retryDelay` ("34.07s") of the google.rpc.RetryInfo among its `details`.
pub fn retry_info(err: &serde_json::Value) -> Option<Duration> {
    let is_it = |d: &&serde_json::Value| d["@type"].as_str().is_some_and(|t| t.ends_with("google.rpc.RetryInfo"));
    let asked = err.get("details")?.as_array()?.iter().find(is_it)?["retryDelay"].as_str()?;
    let seconds: f64 = asked.strip_suffix('s').unwrap_or(asked).parse().ok()?;
    (0.0..1e9).contains(&seconds).then(|| Duration::from_secs_f64(seconds))
}

/// What to say of a reply that is a redirect, None for any other.
pub fn redirected(status: u16, host: &str) -> Option<String> {
    (300..400)
        .contains(&status)
        .then(|| format!("HTTP {status} from {host}: a redirect, which is not followed; check the server's address in the settings"))
}

/// What a reply with an error status says: `HTTP <status> from <host>:
/// <scrubbed reason>`, the reason cut to `limit`. A redirect (a moved or wrong
/// address, a sign-in page) is one too: it is never followed, and where it
/// points is not told, since such a link may hold a secret.
pub fn refused(resp: Response, limit: usize) -> CallError {
    let (status, host, retry_after) = (resp.status, resp.host.clone(), resp.retry_after());
    let body = resp.bytes(1 << 20).unwrap_or_default();
    if let Some(text) = redirected(status, &host) {
        return CallError { text, status: Some(status), ..Default::default() };
    }
    let said: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    // Gemini says it in the body.
    let retry_after = retry_after.max(retry_info(said.get(0).unwrap_or(&said).get("error").unwrap_or(&serde_json::Value::Null)));
    let reason = crate::redact::safe_error_text(&body, limit);
    let tail = if reason.is_empty() { String::new() } else { format!(": {reason}") };
    CallError { text: format!("HTTP {status} from {host}{tail}"), status: Some(status), retry_after, ..Default::default() }
}

/// Standard base64 (for image parts).
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    fn serve_once(reply: &'static str) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            // Read the whole request first: replying early races the client's body write.
            let mut got = vec![];
            let mut buf = [0u8; 4096];
            loop {
                let n = s.read(&mut buf).unwrap_or(0);
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text
                        .lines()
                        .find_map(|l| l.split_once(": ").filter(|(k, _)| k.eq_ignore_ascii_case("content-length")))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if got.len() >= end + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            s.write_all(reply.as_bytes()).unwrap();
        });
        format!("http://127.0.0.1:{port}/v1/x")
    }

    #[test]
    fn chunked_sse_with_split_objects() {
        let body = "data: {\"a\":\ndata: 1}\n\ndata: {\"b\":2}\ndata: {\"c\":3}\n\ndata: [DONE]\n\n";
        let chunks: String = body
            .as_bytes()
            .chunks(10)
            .map(|c| format!("{:x}\r\n{}\r\n", c.len(), String::from_utf8_lossy(c)))
            .collect();
        let reply = Box::leak(
            format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}0\r\n\r\n").into_boxed_str(),
        );
        let url = serve_once(reply);
        let events: Vec<_> = sse_json(&url, &[], &serde_json::json!({}), None).unwrap().map(Result::unwrap).collect();
        assert_eq!(events, vec![serde_json::json!({"a":1}), serde_json::json!({"b":2}), serde_json::json!({"c":3})]);
    }

    /// A server that answers with `head`, then says nothing and stays open
    /// until the returned sender drops.
    fn stalls_after(head: &'static str) -> (String, std::sync::mpsc::Sender<()>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (hold, held) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            s.write_all(head.as_bytes()).unwrap();
            let _ = held.recv();
        });
        (format!("http://127.0.0.1:{port}/v1/x"), hold)
    }

    const FIRST_CHUNK: &str = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n";

    /// A body that goes silent ends with the read timeout instead of never.
    #[test]
    fn a_silent_body_times_out() {
        let (url, _hold) = stalls_after(FIRST_CHUNK);
        let t0 = std::time::Instant::now();
        let mut r = get(&url, &[], Some(Duration::from_millis(300))).unwrap();
        assert_eq!(r.read_chunk(100).unwrap(), b"hello");
        assert_eq!(r.read_chunk(100), Err("timed out".into()));
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    }

    /// A server of the person's own that loads its model first has long for
    /// that, before its headers or after them; once it speaks, a silence is
    /// one again.
    #[test]
    fn a_slow_start_is_waited_for_and_a_silence_after_it_is_not() {
        const HEAD: &str = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        for (at_once, later) in [("", FIRST_CHUNK), (HEAD, "5\r\nhello\r\n")] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/v1/x", l.local_addr().unwrap());
            let (_hold, held) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let _ = s.read(&mut [0; 4096]);
                s.write_all(at_once.as_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(900));
                s.write_all(later.as_bytes()).unwrap();
                let _ = held.recv();
            });
            let (load, then) = (Some(Duration::from_secs(30)), Some(Duration::from_millis(300)));
            let mut r = request_relayed("GET", &url, &[], None, load, then).unwrap();
            assert_eq!(r.read_chunk(100).unwrap(), b"hello");
            let t0 = std::time::Instant::now();
            assert_eq!(r.read_chunk(100), Err("timed out".into()));
            assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        }
        assert_eq!(no_loading(local_limits), (READ_TIMEOUT, None));
        assert_eq!(local_limits(), (LOADING_TIMEOUT, Some(READ_TIMEOUT)));
        const { assert!(LOADING_TIMEOUT.as_secs() >= 300 && READ_TIMEOUT.as_secs() <= 60) };
    }

    /// A server that had all that time and said nothing is not asked again,
    /// which would take as long again; the error says what is wrong.
    #[test]
    fn a_server_that_never_begins_is_not_worth_another_try() {
        const HEAD: &str = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        let short = Some(Duration::from_millis(300));
        for (what, then, again) in [("", short, false), (HEAD, short, false), ("", None, true), (HEAD, None, true)] {
            let (url, _hold) = stalls_after(what);
            let e = match request_relayed("GET", &url, &[], None, short, then) {
                Err(e) => CallError::no_reply(e),
                Ok(mut r) => CallError::dropped(r.next_line().unwrap_err()),
            };
            assert_eq!(e.transient(), again, "{what:?}: {e:?}");
            assert_eq!(e.text == "timed out", again, "{what:?}: {e:?}");
            assert!(again || e.text.starts_with("127.0.0.1 did not begin to answer"), "{e:?}");
        }
    }

    #[test]
    fn a_stop_ends_a_silent_reply_at_once() {
        // Before the head, and in the middle of the body.
        for head in ["", FIRST_CHUNK] {
            let (url, _hold) = stalls_after(head);
            let stop = Arc::new(AtomicBool::new(false));
            let s2 = stop.clone();
            let t = std::thread::spawn(move || {
                let _scope = crate::cancel::scope(s2);
                get(&url, &[], None).and_then(|r| r.bytes(100))
            });
            std::thread::sleep(Duration::from_millis(200));
            assert!(!t.is_finished(), "waits while nothing stops it");
            let t0 = std::time::Instant::now();
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(t.join().unwrap().is_err());
            assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
        }
    }

    #[test]
    fn a_reply_in_a_job_reads_the_same() {
        let _scope = crate::cancel::scope(Arc::new(AtomicBool::new(false)));
        let url = serve_once("HTTP/1.1 200 OK\r\nX-A: b\r\nContent-Length: 11\r\n\r\none\ntwo\nend");
        let mut r = get(&url, &[], None).unwrap();
        assert_eq!((r.status, r.header("x-a"), r.host.as_str()), (200, Some("b"), "127.0.0.1"));
        for line in [Some("one"), Some("two"), Some("end"), None] {
            assert_eq!(r.next_line().unwrap().as_deref(), line);
        }
        // A reply cut short is an error, not an end.
        let url = serve_once("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel");
        assert!(get(&url, &[], None).unwrap().bytes(100).is_err());
    }

    #[test]
    fn a_failed_call_says_whether_another_try_can_help() {
        let post = |url: &str, headers: &[(&str, String)]| sse_json(url, headers, &serde_json::json!({}), None).err().unwrap();
        let refusal = |status: u16, wait: &str| {
            let head = format!("HTTP/1.1 {status} X\r\nRetry-After: {wait}\r\nContent-Length: 0\r\n\r\n");
            post(&serve_once(Box::leak(head.into_boxed_str())), &[])
        };
        for (status, transient) in
            [(400, false), (401, false), (403, false), (404, false), (408, true), (429, true), (500, true), (503, true), (529, true)]
        {
            let e = refusal(status, "7");
            assert_eq!((e.status, e.transient()), (Some(status), transient));
            assert_eq!((e.retry_after, e.text), (Some(Duration::from_secs(7)), format!("HTTP {status} from 127.0.0.1")));
        }
        // A date, a negative and an absurd wait count as none said.
        for wait in ["Wed, 21 Oct 2026 07:28:00 GMT", "-1", "1e300", "nan"] {
            assert_eq!(refusal(429, wait).retry_after, None, "{wait}");
        }
        // Nobody listens there (it may be starting), against what can never be sent.
        assert!(post("http://127.0.0.1:9/x", &[]).transient());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let open = format!("http://{}/x", l.local_addr().unwrap());
        assert!(!post(&open, &[("k", "a\nb".into())]).transient());
        assert!(!post("ftp://127.0.0.1/x", &[]).transient());
        // A reply that breaks off.
        let url = serve_once("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel");
        let mut events = sse_json(&url, &[], &serde_json::json!({}), None).unwrap();
        let e = events.next().unwrap().unwrap_err();
        assert!(e.transient() && !e.ended, "{e:?}");
    }

    #[test]
    fn errors_are_scrubbed_and_https_is_refused() {
        let url = serve_once(
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 66\r\n\r\n{\"error\":{\"message\":\"bad key sk-abcdefghijklmnop\",\"code\":\"x\"}}    ",
        );
        let Err(e) = sse_json(&url, &[], &serde_json::json!({}), None) else { panic!() };
        assert!(e.text.starts_with("HTTP 401 from 127.0.0.1: bad key [redacted] (x)"), "{e:?}");
        #[cfg(not(feature = "tls"))]
        assert_eq!(post_json("https://example.com/x", &[], "{}", None).err().as_deref(), Some(NO_TLS));
        // With TLS, https goes through ureq: a closed loopback port, no real host.
        #[cfg(feature = "tls")]
        {
            let e = post_json("https://127.0.0.1:9/x", &[], "{}", Some(Duration::from_secs(2))).err().unwrap();
            assert!(e.starts_with("no server answered") || e.starts_with("network error"), "{e}");
        }
    }
}
