//! The owner-only control channel (`server/__init__.py`, Windows variant):
//! a loopback TCP port whose number and a random per-run token go to
//! `~/.skynet/control-<ws port>.json` (protected by the user profile's
//! ACLs). Each connection sends one JSON line with `op`, its arguments and
//! the token, and gets one JSON line back: `{"value": ...}`, `{"error": ...}`
//! or `{"offline": true}` when no app session is connected. `skynet-brain
//! mcp` is the client.
//!
//! The file also names the brain's process (`pid`, and `started`, its
//! creation time, so a reused pid is told apart), its WebSocket port, and
//! `app: true` when the SkyNet app started it (SKYNET_APP_BRAIN=1). With
//! no SKYNET_PORT, `skynet-brain mcp` and `doctor` find the brain with
//! [`discover`]: a file owned by this user, whose process is alive, and
//! whose port proves it holds the file's token (`hello`, a challenge the
//! token answers; the token itself is sent only after that). A brain
//! removes its own file when it exits, and files whose process is gone are
//! removed when a brain starts and when `discover` scans.
//!
//! The client never sends the token to a port that has not just proved it
//! holds it: [`request`] (SKYNET_PORT, a file by name) and [`request_to`]
//! (a discovered brain) both start with that same `hello`. And neither
//! waits for ever: a brain gets a few seconds to prove itself, and then a
//! ceiling per operation ([`answer_limit`]) to answer the call.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::session::Hub;

/// `~/.skynet/control-<port>.json`.
pub fn endpoint_path(port: u16) -> PathBuf {
    control_dir().join(format!("control-{port}.json"))
}

/// `~/.skynet`, where the control files are.
pub fn control_dir() -> PathBuf {
    crate::config::home().join(".skynet")
}

/// The WebSocket port of a control file's name: exactly
/// `control-<port>.json`, the port in plain decimal; anything else is None.
pub fn control_name_port(name: &str) -> Option<u16> {
    let digits = name.strip_prefix("control-")?.strip_suffix(".json")?;
    if digits.is_empty() || digits.len() > 5 || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.starts_with('0') {
        return None;
    }
    digits.parse().ok().filter(|p| *p != 0)
}

/// The endpoint file; removed when this is dropped.
pub struct Control {
    pub path: PathBuf,
    pub port: u16,
}

impl Drop for Control {
    fn drop(&mut self) {
        remove_own();
    }
}

/// This brain's file and token, for [`remove_own`].
static OWN: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);

/// Remove this brain's control file, if it is still the one it wrote (its
/// token): on a clean exit, Ctrl+C, or when its stdin closes.
pub fn remove_own() {
    let own = OWN.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some((path, token)) = own
        && read_endpoint(&path).is_some_and(|e| same(e.token.as_bytes(), token.as_bytes()))
    {
        let _ = std::fs::remove_file(&path);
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

/// Who a brain is, as its control file and its `hello` say.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Identity {
    pid: u32,
    started: u64,
    ws_port: u16,
    app: bool,
}

/// What `hello` proves: the token, bound to the caller's nonce.
fn proof(token: &str, nonce: &str) -> String {
    crate::sha256::hex(format!("skynet-control-hello\n{token}\n{nonce}").as_bytes())
}

/// Listen on 127.0.0.1 (a free port), write the endpoint for `ws_port`,
/// answer requests for the hub's session on a thread per connection.
/// `app`: the SkyNet app started this brain. Files of brains that are gone
/// are removed first.
pub fn start(hub: Arc<Hub>, ws_port: u16, app: bool) -> Result<Control, String> {
    sweep(&control_dir());
    // On a thread: Windows takes about two seconds to say a port is closed.
    std::thread::spawn(|| sweep_without_pid(&control_dir()));
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("control port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = format!("{}{}", crate::ids::hex128(), crate::ids::hex128());
    let path = endpoint_path(ws_port);
    // No start time (it could not be read): no `started`, so no scan ever
    // takes this brain for a gone one (and discovery passes it over).
    let started = process::own_start();
    let me = Identity { pid: std::process::id(), started: started.unwrap_or(0), ws_port, app };
    write_atomic(
        &path,
        &json!({"port": port, "token": token, "pid": me.pid, "started": started, "ws_port": ws_port, "app": app})
            .to_string(),
    )?;
    *OWN.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.clone(), token.clone()));
    process::on_console_close(remove_own);
    std::thread::Builder::new()
        .name("skynet-control".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if !stream.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
                    continue;
                }
                let (hub, token) = (hub.clone(), token.clone());
                let _ = std::thread::Builder::new()
                    .name("skynet-control-req".into())
                    .spawn(move || handle(stream, &hub, &token, &me));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Control { path, port })
}

fn handle(mut stream: TcpStream, hub: &Hub, token: &str, me: &Identity) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut line = String::new();
    let read = stream.try_clone().map(|r| BufReader::new(r).take(256 << 10).read_line(&mut line));
    let result = match read {
        Ok(Ok(_)) => answer(&line, hub, token, me, &stream),
        _ => json!({"error": "control request failed"}),
    };
    let _ = stream.write_all(format!("{result}\n").as_bytes());
    let _ = stream.flush();
}

fn answer(line: &str, hub: &Hub, token: &str, me: &Identity, caller: &TcpStream) -> Value {
    let Ok(Value::Object(mut req)) = serde_json::from_str::<Value>(line) else {
        return json!({"error": "control request failed"});
    };
    // `hello` needs no token: it proves this brain holds it, for a nonce
    // the caller picked, before the caller sends the token anywhere.
    if req.get("op").and_then(Value::as_str) == Some("hello") {
        return match req.get("nonce").and_then(Value::as_str) {
            Some(n) if (16..=128).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric()) => json!({"value": {
                "pid": me.pid, "started": me.started, "ws_port": me.ws_port, "app": me.app, "proof": proof(token, n),
            }}),
            _ => json!({"error": "control request failed"}),
        };
    }
    let presented = req.remove("token");
    if !presented.as_ref().and_then(Value::as_str).is_some_and(|t| same(t.as_bytes(), token.as_bytes())) {
        return json!({"error": "unauthorized"});
    }
    let sessions = hub.live_sessions();
    match sessions.as_slice() {
        [] => json!({"offline": true}),
        [s] => {
            let op = req.remove("op").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            let call = || s.call(&op, &req);
            // A wait is for its caller alone: it ends with them.
            match if op == "wait" { crate::cancel::while_there(caller, call) } else { call() } {
                Ok(v) => json!({ "value": v }),
                Err(e) => json!({ "error": e }),
            }
        }
        _ => json!({"error": "connect only one app for MCP control"}),
    }
}

/// A control file as read: the control port and token, and (from this
/// version on) the brain's identity.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub path: PathBuf,
    /// The control port (on 127.0.0.1).
    pub port: u16,
    pub token: String,
    /// The brain's WebSocket port (the file name's).
    pub ws_port: u16,
    pub pid: Option<u32>,
    pub started: Option<u64>,
    /// The SkyNet app started this brain.
    pub app: bool,
}

impl Endpoint {
    fn identity(&self) -> Option<Identity> {
        Some(Identity { pid: self.pid?, started: self.started?, ws_port: self.ws_port, app: self.app })
    }
}

/// The control file at `path`, if it parses (an older one has no pid).
pub fn read_endpoint(path: &Path) -> Option<Endpoint> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let port = u16::try_from(v.get("port")?.as_u64()?).ok().filter(|p| *p != 0)?;
    let token = v.get("token")?.as_str()?.to_string();
    let name_port = path.file_name().and_then(|n| n.to_str()).and_then(control_name_port);
    let ws_port = match (name_port, v.get("ws_port").and_then(Value::as_u64)) {
        (Some(n), Some(w)) if u64::from(n) != w => return None, // renamed: not this brain's
        (Some(n), _) => n,
        (None, Some(w)) => u16::try_from(w).ok()?,
        (None, None) => 0,
    };
    Some(Endpoint {
        path: path.to_path_buf(),
        port,
        token,
        ws_port,
        pid: v.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()),
        started: v.get("started").and_then(Value::as_u64),
        app: v.get("app").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// The control files in `dir` (exact names only), in no order.
fn control_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| e.file_name().to_str().and_then(control_name_port).is_some())
        .map(|e| e.path())
        .collect()
}

/// Remove the control files in `dir` whose brain is gone: the recorded
/// process does not exist, or a process with that pid started at another
/// time (a reused pid). A file with no pid (an older brain's: see
/// [`sweep_without_pid`]), one that does not parse, or one whose process
/// cannot be checked is kept. Never touches any other file. The removed paths.
pub fn sweep(dir: &Path) -> Vec<PathBuf> {
    let mut removed = vec![];
    for path in control_files(dir) {
        let Ok(before) = std::fs::read(&path) else { continue };
        let Some(ep) = read_endpoint(&path) else { continue };
        let (Some(pid), Some(started)) = (ep.pid, ep.started) else { continue };
        if process::state(pid, started) != process::State::Gone {
            continue;
        }
        remove_if_still(path, &before, &mut removed);
    }
    removed
}

/// Remove `path` while it is still the file that was judged (`before`): a
/// new brain may have just replaced it.
fn remove_if_still(path: PathBuf, before: &[u8], removed: &mut Vec<PathBuf>) {
    if std::fs::read(&path).is_ok_and(|now| now == before) && std::fs::remove_file(&path).is_ok() {
        removed.push(path);
    }
}

/// Remove the control files in `dir` that name no process (an older
/// brain's) and whose control port refuses the connection: a brain listens
/// before it writes its file and until it ends, so that one is gone. A port
/// that accepts, or says nothing in time, keeps its file. The removed paths.
pub fn sweep_without_pid(dir: &Path) -> Vec<PathBuf> {
    let mut removed = vec![];
    for path in control_files(dir) {
        let Ok(before) = std::fs::read(&path) else { continue };
        let Some(ep) = read_endpoint(&path).filter(|e| e.pid.is_none()) else { continue };
        let refused = TcpStream::connect_timeout(&([127, 0, 0, 1], ep.port).into(), Duration::from_secs(5))
            .is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused);
        if refused {
            remove_if_still(path, &before, &mut removed);
        }
    }
    removed
}

/// How long a brain has to connect, and then to prove itself.
const HELLO_CONNECT: Duration = Duration::from_secs(2);
const HELLO_WAIT: Duration = Duration::from_secs(3);

/// Why a brain did not prove itself.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Unproven {
    /// Nothing accepted the connection: no brain there.
    Absent,
    /// It accepted, and said nothing in time: stuck, or busy.
    Silent,
    /// It answered, but not as the brain that holds the file's token would
    /// (another program on that port, an older brain, another token).
    Wrong,
}

/// Why a line did not arrive.
#[derive(Clone, Copy, Debug, PartialEq)]
enum NoLine {
    /// Not all of it by the deadline.
    Late,
    /// The peer closed or reset first, or sent more than allowed.
    Closed,
    /// Nobody waits for it any more (`cancel::scope`).
    Unwanted,
}

/// The line (without its newline; at most `max` bytes) that arrives on
/// `stream`, all of it by `deadline`. A read timeout alone starts again with
/// every byte that comes, so a peer that drips them could keep a caller
/// waiting as long as it liked.
fn read_line_by(stream: &mut TcpStream, deadline: Instant, max: usize) -> Result<Vec<u8>, NoLine> {
    let mut line = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    let flag = crate::cancel::current();
    loop {
        if crate::cancel::is_set(&flag) {
            return Err(NoLine::Unwanted);
        }
        let mut left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(NoLine::Late);
        }
        if flag.is_some() {
            left = left.min(Duration::from_millis(50));
        }
        stream.set_read_timeout(Some(left)).map_err(|_| NoLine::Closed)?;
        match stream.read(&mut chunk) {
            Ok(0) if line.is_empty() => return Err(NoLine::Closed),
            Ok(0) => return Ok(line), // the last line, with no newline after it
            Ok(n) => {
                let end = chunk[..n].iter().position(|b| *b == b'\n');
                line.extend_from_slice(&chunk[..end.unwrap_or(n)]);
                if line.len() > max {
                    return Err(NoLine::Closed);
                }
                if end.is_some() {
                    return Ok(line);
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            // Late only when the time is up, above: a part of it with a flag to look at.
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {}
            Err(_) => return Err(NoLine::Closed),
        }
    }
}

/// Ask the brain behind `ep` to prove it holds `ep`'s token, without
/// sending the token: what it says it is when its proof is right.
fn challenge(ep: &Endpoint) -> Result<Identity, Unproven> {
    let nonce = format!("{}{}", crate::ids::hex128(), crate::ids::hex128());
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, HELLO_CONNECT).map_err(|_| Unproven::Absent)?;
    let _ = stream.set_write_timeout(Some(HELLO_WAIT));
    stream
        .write_all(format!("{}\n", json!({"op": "hello", "nonce": nonce})).as_bytes())
        .map_err(|_| Unproven::Wrong)?;
    let line = read_line_by(&mut stream, Instant::now() + HELLO_WAIT, 64 << 10).map_err(|e| match e {
        NoLine::Late | NoLine::Unwanted => Unproven::Silent,
        NoLine::Closed => Unproven::Wrong,
    })?;
    (|| {
        let v: Value = serde_json::from_slice(&line).ok()?;
        let v = v.get("value")?;
        let shown = v.get("proof")?.as_str()?;
        if !same(shown.as_bytes(), proof(&ep.token, &nonce).as_bytes()) {
            return None;
        }
        Some(Identity {
            pid: u32::try_from(v.get("pid")?.as_u64()?).ok()?,
            started: v.get("started")?.as_u64()?,
            ws_port: u16::try_from(v.get("ws_port")?.as_u64()?).ok()?,
            app: v.get("app")?.as_bool()?,
        })
    })()
    .ok_or(Unproven::Wrong)
}

/// BUILTIN\Administrators: the owner Windows gives a file an elevated
/// process creates.
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// Whose a control file is, by its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owned {
    /// This user's: their own SID, or Administrators when this process's
    /// token holds that group (an elevated brain's file, read by an
    /// elevated caller).
    Mine,
    /// Administrators', read by a caller that is not elevated: most likely
    /// this user's brain run as administrator, but this caller cannot tell.
    Elevated,
    /// Anyone else's.
    Other,
}

/// [`Owned`] by the file's owner SID.
fn owner_of(owner: &str, me: &str, admin_member: bool) -> Owned {
    if owner == me || (owner == ADMINISTRATORS && admin_member) {
        Owned::Mine
    } else if owner == ADMINISTRATORS {
        Owned::Elevated
    } else {
        Owned::Other
    }
}

/// A file owner that is this user ([`Owned::Mine`]).
#[cfg(test)]
fn owner_ok(owner: &str, me: &str, admin_member: bool) -> bool {
    owner_of(owner, me, admin_member) == Owned::Mine
}

/// Whether this user owns `path` (Windows: the file's owner SID is this
/// process's user, or Administrators for a member of that group, see
/// [`owner_ok`]). Elsewhere the folder's permissions decide.
#[cfg(test)]
fn owned_by_me(path: &Path) -> bool {
    ownership(path) == Owned::Mine
}

/// [`Owned`] for the file at `path` (Windows; elsewhere the folder's
/// permissions decide, so it is [`Owned::Mine`]).
fn ownership(path: &Path) -> Owned {
    #[cfg(windows)]
    {
        let (Ok(me), Ok(d)) = (crate::codex_trust::win::current_user_sid(), crate::codex_trust::win::read_descriptor(path))
        else {
            return Owned::Other;
        };
        owner_of(&d.owner, &me, d.owner == ADMINISTRATORS && crate::codex_trust::win::in_administrators())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Owned::Mine
    }
}

/// The process a control file names, when it names one, still runs.
fn names_a_live_process(e: &Endpoint) -> bool {
    match (e.pid, e.started) {
        (Some(pid), Some(s)) => process::state(pid, s) == process::State::Alive,
        _ => true,
    }
}

/// The best of the brains that passed every check: the app's first, then
/// the most recently started.
fn pick(mut found: Vec<Endpoint>) -> Option<Endpoint> {
    found.sort_by_key(|e| (e.app, e.started.unwrap_or(0)));
    found.pop()
}

/// What discovery found.
#[derive(Debug)]
pub enum Discovered {
    /// A brain that proved itself: send it the call.
    Brain(Endpoint),
    /// None proved itself, but this one is alive, this user's, and accepted
    /// the connection without answering in time: stuck, or busy.
    Silent(Endpoint),
    /// None proved itself, but this one is alive and runs as administrator
    /// while this caller does not: it cannot be checked from here.
    Elevated(Endpoint),
    /// No brain at all.
    Nothing,
}

/// The running brain to drive, with no SKYNET_PORT: of the control files in
/// `dir` (stale ones are removed first), those this user owns whose
/// process is alive (pid and start time) and whose control port proves
/// the file's token and identity. The app's brain wins, then the newest.
/// When none proves itself but one is alive and owned and said nothing in
/// time, that one is [`Discovered::Silent`].
pub fn discover_brain_in(dir: &Path) -> Discovered {
    sweep(dir);
    let alive: Vec<Endpoint> = control_files(dir)
        .iter()
        .filter_map(|p| read_endpoint(p))
        .filter(|e| e.ws_port != 0)
        .filter(|e| matches!((e.pid, e.started), (Some(pid), Some(s)) if process::state(pid, s) == process::State::Alive))
        .collect();
    let (mut proven, mut silent, mut elevated) = (vec![], vec![], vec![]);
    for e in alive {
        match ownership(&e.path) {
            Owned::Mine => {}
            // Not contacted: this caller cannot tell whose it is.
            Owned::Elevated => {
                elevated.push(e);
                continue;
            }
            Owned::Other => continue,
        }
        match challenge(&e) {
            Ok(said) if e.identity() == Some(said) => proven.push(e),
            Err(Unproven::Silent) => silent.push(e),
            _ => {}
        }
    }
    decide(proven, silent, elevated)
}

/// Of the brains discovery sorted: the one it would prefer of them all
/// ([`pick`]: the app's, then the newest), and how it stands. One that
/// would have been preferred to the brain that proved itself but did not
/// answer, or cannot be checked from here, is said, not passed over for
/// another brain the person did not mean.
fn decide(proven: Vec<Endpoint>, silent: Vec<Endpoint>, elevated: Vec<Endpoint>) -> Discovered {
    let rank = |e: &Endpoint| (e.app, e.started.unwrap_or(0));
    let best = [
        pick(proven).map(|e| (rank(&e), 2, Discovered::Brain(e))),
        pick(silent).map(|e| (rank(&e), 1, Discovered::Silent(e))),
        pick(elevated).map(|e| (rank(&e), 0, Discovered::Elevated(e))),
    ];
    // On a tie the brain that proved itself is taken.
    best.into_iter().flatten().max_by_key(|(r, k, _)| (*r, *k)).map_or(Discovered::Nothing, |(_, _, d)| d)
}

/// [`discover_brain_in`], only a brain that proved itself.
pub fn discover_in(dir: &Path) -> Option<Endpoint> {
    match discover_brain_in(dir) {
        Discovered::Brain(e) => Some(e),
        _ => None,
    }
}

/// [`discover_in`] `~/.skynet`.
pub fn discover() -> Option<Endpoint> {
    discover_in(&control_dir())
}

/// [`discover_brain_in`] `~/.skynet`.
pub fn discover_brain() -> Discovered {
    discover_brain_in(&control_dir())
}

/// One request to what discovery found: the brain's answer, the "did not
/// answer" error for a silent one, None when there is no brain.
pub fn ask(found: &Discovered, op: &str, args: &Map<String, Value>) -> Option<Value> {
    match found {
        Discovered::Brain(e) => request_to(e, op, args),
        Discovered::Silent(e) => Some(json!({"error": silent_error(e)})),
        Discovered::Elevated(e) => Some(json!({"error": elevated_error(e)})),
        Discovered::Nothing => None,
    }
}

/// What a caller is told about a brain that accepted the connection and
/// said nothing in time.
fn silent_error(ep: &Endpoint) -> String {
    let at = if ep.ws_port != 0 { format!("127.0.0.1:{}", ep.ws_port) } else { format!("control port {}", ep.port) };
    format!("the brain at {at} did not answer within {} s (stuck, or busy); nothing was sent to it", HELLO_WAIT.as_secs())
}

/// What a caller that is not elevated is told about a brain that runs as
/// administrator.
fn elevated_error(ep: &Endpoint) -> String {
    format!(
        "the SkyNet brain at 127.0.0.1:{} runs as administrator and this program does not, so it cannot check that the \
         brain is yours; nothing was sent to it. Run both as administrator, or neither",
        ep.ws_port
    )
}

/// The client side: one request to the brain whose endpoint file is at
/// `path`, checked as discovery checks a file: this user's, and naming a
/// process that still runs when it names one. None: no brain to ask (no
/// such file, or not one to trust, nothing listening, or what listens does
/// not prove it holds the file's token). A brain run as administrator while
/// this caller is not is an error that says so. See [`request_to`].
pub fn request(path: &Path, op: &str, args: &Map<String, Value>) -> Option<Value> {
    let endpoint = read_endpoint(path)?;
    let alive = names_a_live_process(&endpoint);
    request_as(&endpoint, ownership(path), alive, op, args)
}

/// [`request`] for an endpoint already read: whose its file is (`owned`)
/// and whether the process it names still runs (`alive`). A live brain run
/// as administrator, asked by a caller that is not, is said as discovery
/// says it ([`elevated_error`]), not passed over.
fn request_as(endpoint: &Endpoint, owned: Owned, alive: bool, op: &str, args: &Map<String, Value>) -> Option<Value> {
    match (owned, alive) {
        (_, false) | (Owned::Other, _) => None,
        (Owned::Elevated, true) => Some(json!({"error": elevated_error(endpoint)})),
        (Owned::Mine, true) => request_to(endpoint, op, args),
    }
}

/// The most a call waits for the brain's answer, by operation. The brain
/// writes one line when the operation ends, so this is a ceiling on the
/// operation itself: set well above what a healthy brain takes
/// (`Session::call`), so only one that is stuck is ever cut off.
fn answer_limit(op: &str, args: &Map<String, Value>) -> Duration {
    let secs = match op {
        // Instant, or (observe) up to 5 s for the first frame.
        "observe" | "elements" | "tasks" | "task_status" | "set_mode" => 30,
        // As long as the caller says, at most.
        "wait" => crate::session::WAIT_MOST_S + 30,
        // Starts the task and returns.
        "run_task" => 120,
        // Cancels the task and waits for it to let go: mid-call, the model's own timeout.
        "stop" => 180,
        // One call to the decider's model (its own timeout is at most 30 s).
        "decide" => 300,
        // Each line: the gate and a password-field check, two answers of the user's (the gate's
        // pill and the password pill, up to 60 s each), two of the app's (up to 30 s each) and the
        // waits for a frame (up to 10 s each).
        "act" => {
            let lines = args.get("lines").and_then(Value::as_array).map_or(1, |l| l.len().clamp(1, 1000) as u64);
            (60 + 240 * lines).min(3600)
        }
        // Anything else is refused at once.
        _ => 30,
    };
    Duration::from_secs(secs)
}

/// One request to the brain at `ep` (always 127.0.0.1), after the brain has
/// proved it holds `ep`'s token: the token is not sent to anything else.
/// None: no brain there to ask (nothing accepts the connection, or what
/// answers is not the brain the file names, or it closes on us). A brain
/// that is there and says nothing, to the proof or to the call, is
/// `{"error": ...}` in the words of a person reading it, not a hang.
pub fn request_to(ep: &Endpoint, op: &str, args: &Map<String, Value>) -> Option<Value> {
    request_within(ep, op, args, answer_limit(op, args))
}

fn request_within(ep: &Endpoint, op: &str, args: &Map<String, Value>, limit: Duration) -> Option<Value> {
    let said = match challenge(ep) {
        Ok(said) => said,
        Err(Unproven::Silent) => return Some(json!({"error": silent_error(ep)})),
        Err(Unproven::Absent | Unproven::Wrong) => return None,
    };
    // Proved, but is it the one this file names?
    if ep.identity().is_some_and(|file| file != said) {
        return None;
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).ok()?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut req = args.clone();
    req.insert("op".into(), json!(op));
    req.insert("token".into(), json!(ep.token));
    stream.write_all(format!("{}\n", Value::Object(req)).as_bytes()).ok()?;
    // An act or a task start can take a while: as long as `limit` says, and no longer.
    // From here on the call was sent: a brain that hangs up or answers nonsense may
    // still be running it, so it is an error, never "no brain" (which would run the
    // call again in a local session).
    let closed = || json!({"error": format!("the brain closed the connection before answering {op}; it may still be running it")});
    match read_line_by(&mut stream, Instant::now() + limit, 64 << 20) {
        Ok(line) => match serde_json::from_slice::<Value>(&line) {
            Ok(v @ Value::Object(_)) => Some(v),
            _ => Some(closed()),
        },
        Err(NoLine::Late) => Some(json!({"error": format!(
            "the brain did not answer {op} within {} s; it may still be running it",
            limit.as_secs()
        )})),
        Err(NoLine::Closed) => Some(closed()),
        Err(NoLine::Unwanted) => Some(json!({"error": crate::cancel::STOPPED})),
    }
}

/// Processes by pid and start time.
pub mod process {
    /// What became of a recorded process.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum State {
        /// Running, and started when recorded.
        Alive,
        /// No such process, it has exited, or the pid now names a process
        /// started at another time.
        Gone,
        /// It cannot be checked (another user's process, say).
        Unknown,
    }

    /// This process's start time (Windows: its creation FILETIME;
    /// elsewhere 0, as [`state`] checks only the pid there).
    pub fn own_start() -> Option<u64> {
        start(std::process::id())
    }

    #[cfg(windows)]
    fn start(pid: u32) -> Option<u64> {
        match query(pid) {
            Query::Running(t) => Some(t),
            _ => None,
        }
    }

    #[cfg(windows)]
    enum Query {
        Running(u64),
        Exited,
        NoSuchProcess,
        Unreadable,
    }

    #[cfg(windows)]
    fn query(pid: u32) -> Query {
        use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, STILL_ACTIVE};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: a query-only handle, closed below.
        let h = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(h) => h,
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Query::NoSuchProcess,
            Err(_) => return Query::Unreadable,
        };
        let mut code = 0u32;
        let (mut created, mut exited, mut kernel, mut user) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: a valid handle; the out pointers live on this frame.
        let got_code = unsafe { GetExitCodeProcess(h, &mut code) }.is_ok();
        // SAFETY: as above.
        let got_times = unsafe { GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) }.is_ok();
        // SAFETY: the handle OpenProcess returned.
        let _ = unsafe { CloseHandle(h) };
        if !got_code || !got_times {
            return Query::Unreadable;
        }
        if code != STILL_ACTIVE.0 as u32 {
            return Query::Exited;
        }
        Query::Running((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    /// Whether the process `pid`, started at `started`, still runs.
    #[cfg(windows)]
    pub fn state(pid: u32, started: u64) -> State {
        match query(pid) {
            Query::Running(t) if t == started => State::Alive,
            Query::Running(_) | Query::Exited | Query::NoSuchProcess => State::Gone,
            Query::Unreadable => State::Unknown,
        }
    }

    #[cfg(not(windows))]
    fn start(_pid: u32) -> Option<u64> {
        Some(0)
    }

    /// Elsewhere: /proc says whether the pid exists (no start time).
    #[cfg(not(windows))]
    pub fn state(pid: u32, _started: u64) -> State {
        if !std::path::Path::new("/proc/self").exists() {
            return State::Unknown;
        }
        if std::path::Path::new(&format!("/proc/{pid}")).exists() { State::Alive } else { State::Gone }
    }

    /// Run `f` when the console closes or Ctrl+C / Ctrl+Break arrives, then
    /// let the default handler end the process.
    #[cfg(windows)]
    pub fn on_console_close(f: fn()) {
        use std::sync::OnceLock;
        static HOOK: OnceLock<fn()> = OnceLock::new();
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
        }
        unsafe extern "system" fn handler(_event: u32) -> i32 {
            if let Some(f) = HOOK.get() {
                f();
            }
            0 // not handled: the next handler (the default one) exits
        }
        if HOOK.set(f).is_ok() {
            // SAFETY: a static handler that only removes a file.
            unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
        }
    }

    #[cfg(not(windows))]
    pub fn on_console_close(_f: fn()) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_compare_whole() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd") && !same(b"abc", b"ab"));
    }

    #[test]
    fn only_exact_control_file_names() {
        assert_eq!(control_name_port("control-8765.json"), Some(8765));
        assert_eq!(control_name_port("control-65535.json"), Some(65535));
        for n in ["control-0.json", "control-65536.json", "control-08765.json", "control-+1.json", "control-.json",
                  "control-1.json.bak", "control-1.json.abc.tmp", "control-x.json", "Control-1.json", "acting.lock",
                  "control-1.sock"] {
            assert_eq!(control_name_port(n), None, "{n}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn this_process_is_alive_and_a_reused_pid_is_not() {
        let me = std::process::id();
        let started = process::own_start().unwrap();
        assert_ne!(started, 0);
        assert_eq!(process::state(me, started), process::State::Alive);
        assert_eq!(process::state(me, started + 1), process::State::Gone, "same pid, another start: gone");
        let mut c = std::process::Command::new("cmd").args(["/c", "exit 0"]).spawn().unwrap();
        let pid = c.id();
        c.wait().unwrap();
        drop(c);
        assert_eq!(process::state(pid, 1), process::State::Gone);
    }

    fn ep(app: bool, started: u64, ws_port: u16) -> Endpoint {
        Endpoint { path: PathBuf::new(), port: 1, token: String::new(), ws_port, pid: Some(1), started: Some(started), app }
    }

    #[test]
    fn the_apps_brain_then_the_newest() {
        let found = vec![ep(false, 30, 1), ep(true, 10, 2), ep(false, 20, 3)];
        assert_eq!(pick(found).unwrap().ws_port, 2, "the app's, though older");
        assert_eq!(pick(vec![ep(false, 10, 1), ep(false, 30, 2), ep(false, 20, 3)]).unwrap().ws_port, 2, "the newest");
        assert!(pick(vec![]).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn sweep_removes_only_dead_control_files() {
        let dir = std::env::temp_dir().join(format!("skynet-control-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        let me = std::process::id();
        let started = process::own_start().unwrap();
        let write = |name: &str, v: Value| std::fs::write(dir.join(name), v.to_string()).unwrap();
        // Gone: this pid, but another start time (a reused pid).
        write("control-1.json", json!({"port": 9, "token": "t", "pid": me, "started": started + 1}));
        // Alive: this process.
        write("control-2.json", json!({"port": 9, "token": "t", "pid": me, "started": started}));
        // No pid: an older brain's; kept.
        write("control-3.json", json!({"port": 9, "token": "t"}));
        // Not control files, though dead by their content.
        let dead = json!({"port": 9, "token": "t", "pid": me, "started": 1});
        for n in ["control-4.json.bak", "control-5.json.1234.tmp", "other.json", "control-x.json"] {
            write(n, dead.clone());
        }
        let removed = sweep(&dir);
        assert_eq!(removed, [dir.join("control-1.json")]);
        for n in ["control-2.json", "control-3.json", "control-4.json.bak", "control-5.json.1234.tmp", "other.json",
                  "control-x.json"] {
            assert!(dir.join(n).exists(), "{n} kept");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_without_a_pid_goes_once_its_port_is_closed() {
        let dir = std::env::temp_dir().join(format!("skynet-control-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, v: Value| std::fs::write(dir.join(name), v.to_string()).unwrap();
        let live = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = live.local_addr().unwrap().port();
        let closed = 1; // too low to be handed to another test
        write("control-1.json", json!({"port": closed, "token": "t"}));
        write("control-2.json", json!({"port": port, "token": "t"})); // an older brain that runs
        // A pid, but no start time that could be read: `sweep` keeps it, and so does this.
        write("control-3.json", json!({"port": closed, "token": "t", "pid": 1, "started": null}));
        write("other.json", json!({"port": closed, "token": "t"}));
        assert_eq!(sweep_without_pid(&dir), [dir.join("control-1.json")]);
        for n in ["control-2.json", "control-3.json", "other.json"] {
            assert!(dir.join(n).exists(), "{n} kept");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_renamed_file_is_not_its_brains() {
        let dir = std::env::temp_dir().join(format!("skynet-control-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("control-7.json"), json!({"port": 9, "token": "t", "ws_port": 8}).to_string()).unwrap();
        assert!(read_endpoint(&dir.join("control-7.json")).is_none());
        std::fs::write(dir.join("control-7.json"), json!({"port": 9, "token": "t", "ws_port": 7}).to_string()).unwrap();
        assert_eq!(read_endpoint(&dir.join("control-7.json")).unwrap().ws_port, 7);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- the client side, against listeners that stand in for a brain (never the user's own)

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// `f`, done within `secs`: it runs on its own thread, so a call that never returns fails the test
    /// here and does not hold up the run.
    fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(secs)).unwrap_or_else(|_| panic!("still waiting after {secs} s"))
    }

    /// A listener on 127.0.0.1 that stands in for a brain: the first line of each connection is kept and
    /// given to `reply`, whose answer is written back (None: say nothing, and keep the connection open).
    struct Mock {
        port: u16,
        seen: Arc<Mutex<Vec<Value>>>,
    }

    impl Mock {
        fn start(reply: impl Fn(&Value) -> Option<Value> + Send + Sync + 'static) -> Mock {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let seen = Arc::new(Mutex::new(vec![]));
            let (kept, reply) = (seen.clone(), Arc::new(reply));
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let (kept, reply) = (kept.clone(), reply.clone());
                    std::thread::spawn(move || {
                        let mut line = String::new();
                        let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                        let Ok(req) = serde_json::from_str::<Value>(&line) else { return };
                        kept.lock().unwrap().push(req.clone());
                        match reply(&req) {
                            Some(v) => {
                                let _ = stream.write_all(format!("{v}\n").as_bytes());
                            }
                            None => std::thread::sleep(Duration::from_secs(30)),
                        }
                    });
                }
            });
            Mock { port, seen }
        }

        /// The `op` of each request that arrived, in order.
        fn ops(&self) -> Vec<String> {
            self.seen.lock().unwrap().iter().map(|r| r["op"].as_str().unwrap_or_default().to_string()).collect()
        }

        /// Everything that arrived, as text.
        fn text(&self) -> String {
            self.seen.lock().unwrap().iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
        }
    }

    /// How the real brain answers: `hello` with a proof of `token`, any call that carries it, else "unauthorized".
    fn brain_says(token: &'static str) -> impl Fn(&Value) -> Option<Value> + Send + Sync + 'static {
        move |req| match req["op"].as_str()? {
            "hello" => Some(json!({"value": {"pid": 4242, "started": 99, "ws_port": 8765, "app": true,
                                              "proof": proof(token, req["nonce"].as_str()?)}})),
            _ if req["token"] == token => Some(json!({"value": {"op": req["op"]}})),
            _ => Some(json!({"error": "unauthorized"})),
        }
    }

    /// The control file of the brain `Mock` stands in for.
    fn endpoint_at(port: u16) -> Endpoint {
        Endpoint {
            path: PathBuf::new(),
            port,
            token: TOKEN.into(),
            ws_port: 8765,
            pid: Some(4242),
            started: Some(99),
            app: true,
        }
    }

    /// A folder with `control-8765.json` made from `file`, where SKYNET_PORT=8765 would look.
    fn control_file_of(file: Value) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("skynet-control-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("control-8765.json");
        std::fs::write(&path, file.to_string()).unwrap();
        (dir, path)
    }

    fn error_of(answer: &Option<Value>) -> String {
        answer.as_ref().and_then(|v| v["error"].as_str()).unwrap_or_default().to_string()
    }

    #[test]
    fn a_brain_that_accepts_and_says_nothing_is_given_up_on_with_a_message() {
        let mock = Mock::start(|_| None);
        let ep = endpoint_at(mock.port);
        let started = std::time::Instant::now();
        let answer = within(15, move || request_to(&ep, "observe", &Map::new()));
        assert!(error_of(&answer).contains("did not answer"), "a clear error, not a silent None: {answer:?}");
        assert!(started.elapsed() < Duration::from_secs(8), "within seconds: {:?}", started.elapsed());
        assert!(!mock.text().contains(TOKEN), "nothing is sent to a brain that has not proved itself");
    }

    #[test]
    fn a_brain_that_proves_itself_but_never_answers_the_call_is_given_up_on() {
        let say = brain_says(TOKEN);
        let mock = Mock::start(move |req| if req["op"] == "hello" { say(req) } else { None });
        let ep = endpoint_at(mock.port);
        let started = std::time::Instant::now();
        let answer = within(15, move || request_within(&ep, "act", &Map::new(), Duration::from_millis(400)));
        let text = error_of(&answer);
        assert!(text.contains("did not answer act") && text.contains("may still be running"), "{answer:?}");
        assert!(started.elapsed() < Duration::from_secs(5), "the limit is the call's, not the proof's: {:?}", started.elapsed());
        assert_eq!(mock.ops(), ["hello", "act"], "the proof first, then the call");
        assert!(!mock.seen.lock().unwrap()[0].to_string().contains(TOKEN), "the proof asks without the token");
    }

    #[test]
    fn the_token_is_sent_only_to_a_listener_that_proved_it_holds_it() {
        // Answers hello as a brain would, with a proof made without the token it was never given.
        let mock = Mock::start(|req| match req["op"].as_str()? {
            "hello" => Some(json!({"value": {"pid": 4242, "started": 99, "ws_port": 8765, "app": true,
                                              "proof": proof("some other token", req["nonce"].as_str()?)}})),
            _ => Some(json!({"error": "unauthorized"})),
        });
        let ep = endpoint_at(mock.port);
        assert_eq!(request_to(&ep, "observe", &Map::new()), None, "no brain: what answered is not the one the file names");
        assert!(!mock.text().contains(TOKEN), "{}", mock.text());

        // The same through the file SKYNET_PORT names.
        let (dir, path) = control_file_of(json!({"port": mock.port, "token": TOKEN, "pid": 4242, "started": 99, "ws_port": 8765}));
        assert_eq!(request(&path, "observe", &Map::new()), None);
        assert!(!mock.text().contains(TOKEN), "{}", mock.text());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_brain_that_proves_itself_is_sent_the_call_and_answers() {
        let mock = Mock::start(brain_says(TOKEN));
        let ep = endpoint_at(mock.port);
        let answer = request_to(&ep, "tasks", &Map::new());
        assert_eq!(answer, Some(json!({"value": {"op": "tasks"}})));
        assert_eq!(mock.ops(), ["hello", "tasks"], "the proof, then the call");
        let seen = mock.seen.lock().unwrap().clone();
        assert!(seen[0].get("token").is_none() && seen[1]["token"] == TOKEN, "{seen:?}");

        // A file with no pid or start time (an older brain's, or one that could not read its own) is proved by the token alone.
        let (dir, path) = control_file_of(json!({"port": mock.port, "token": TOKEN}));
        assert_eq!(request(&path, "tasks", &Map::new()), Some(json!({"value": {"op": "tasks"}})));
        assert_eq!(mock.ops(), ["hello", "tasks", "hello", "tasks"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_listening_is_no_brain() {
        let ep = endpoint_at(1); // too low to be handed to another test
        assert_eq!(within(10, move || request_to(&ep, "observe", &Map::new())), None);
    }

    #[test]
    fn what_answers_wrongly_is_no_brain_and_is_not_sent_the_token() {
        // Another program on the port, a brain that proves itself but is not the process the file names,
        // and one that hangs up.
        let other_words = Mock::start(|_| Some(json!({"hello": "world"})));
        let say = brain_says(TOKEN);
        let other_pid = Mock::start(move |req| {
            say(req).map(|mut v| {
                v["value"]["pid"] = json!(1);
                v
            })
        });
        let hangs_up = TcpListener::bind("127.0.0.1:0").unwrap();
        let hangs_up_port = hangs_up.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in hangs_up.incoming().flatten() {
                drop(s);
            }
        });
        for port in [other_words.port, other_pid.port, hangs_up_port] {
            let ep = endpoint_at(port);
            assert_eq!(within(10, move || request_to(&ep, "observe", &Map::new())), None, "port {port}");
        }
        assert!(!other_words.text().contains(TOKEN) && !other_pid.text().contains(TOKEN));
        assert_eq!(other_pid.ops(), ["hello"], "proved, but not as the file names it: no call is sent");
    }

    #[test]
    fn each_operation_has_a_ceiling_a_healthy_brain_stays_far_under() {
        let none = Map::new();
        // What `Session::call` serves: each one answers within its ceiling, and no ceiling is open-ended.
        for op in ["observe", "tasks", "task_status", "set_mode", "stop", "run_task", "act", "decide", "no such op"] {
            let secs = answer_limit(op, &none).as_secs();
            assert!((30..=3600).contains(&secs), "{op}: {secs} s");
        }
        // Calls that return at once or after the first frame are held to little; model calls to more.
        assert!(answer_limit("observe", &none) < answer_limit("run_task", &none));
        assert!(answer_limit("run_task", &none) < answer_limit("stop", &none));
        assert!(answer_limit("stop", &none) < answer_limit("decide", &none));
        assert!(answer_limit("decide", &none) >= Duration::from_secs(120), "a model call is not cut off at its own 30 s");
        // An act has time for every line, and still ends: an hour at most.
        let lines = |n: usize| -> Map<String, Value> {
            let mut m = Map::new();
            m.insert("lines".into(), json!(vec!["click 1 1"; n]));
            m
        };
        let (one, three, many) = (answer_limit("act", &lines(1)), answer_limit("act", &lines(3)), answer_limit("act", &lines(500)));
        assert!(one >= Duration::from_secs(60 + 60 + 30 + 10), "one line may wait for the user and the app: {one:?}");
        assert!(three > one && many > three);
        assert_eq!(many, Duration::from_secs(3600));
        assert_eq!(answer_limit("act", &lines(0)), one, "no lines: the brain refuses at once; one line's time at most");
        assert_eq!(answer_limit("act", &none), one, "lines missing: refused at once as well");
    }

    #[test]
    fn an_act_has_time_for_two_pills_and_two_client_waits_per_line() {
        let lines = |n: usize| -> Map<String, Value> {
            let mut m = Map::new();
            m.insert("lines".into(), json!(vec!["type \"x\""; n]));
            m
        };
        // A password line: the gate's pill and the password pill (60 s each), the app twice (30 s
        // each), the first-frame and fresh-frame waits and a risk call: well over 180 s.
        assert_eq!(answer_limit("act", &lines(1)), Duration::from_secs(300));
        assert_eq!(answer_limit("act", &lines(2)), Duration::from_secs(540));
        assert_eq!(answer_limit("act", &lines(20)), Duration::from_secs(3600));
    }

    #[test]
    fn a_brain_that_closes_or_garbles_after_the_call_was_sent_is_an_error_not_no_brain() {
        // `Mock` keeps a connection it does not answer open; this one closes it without a word.
        let closes_port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let mut line = String::new();
                    let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                    let Ok(req) = serde_json::from_str::<Value>(&line) else { continue };
                    if req["op"] == "hello" {
                        let v = brain_says(TOKEN)(&req).unwrap();
                        let _ = stream.write_all(format!("{v}\n").as_bytes());
                    }
                    drop(stream); // the call: closed unanswered
                }
            });
            port
        };
        let ep = endpoint_at(closes_port);
        let answer = within(15, move || request_to(&ep, "act", &Map::new()));
        assert_eq!(
            error_of(&answer),
            "the brain closed the connection before answering act; it may still be running it",
            "{answer:?}"
        );

        let say = brain_says(TOKEN);
        let garbles = Mock::start(move |req| if req["op"] == "hello" { say(req) } else { Some(json!("not an answer")) });
        let ep = endpoint_at(garbles.port);
        let answer = within(15, move || request_to(&ep, "run_task", &Map::new()));
        assert_eq!(
            error_of(&answer),
            "the brain closed the connection before answering run_task; it may still be running it",
            "{answer:?}"
        );
    }

    #[test]
    fn discovery_reports_a_live_owned_brain_that_does_not_answer() {
        let mock = Mock::start(|_| None);
        let dir = std::env::temp_dir().join(format!("skynet-control-{}", crate::ids::hex128()));
        std::fs::create_dir_all(&dir).unwrap();
        let (pid, started) = (std::process::id(), process::own_start().unwrap());
        // Its own control file (this process stands in for the brain's process).
        std::fs::write(
            dir.join("control-8765.json"),
            json!({"port": mock.port, "token": TOKEN, "pid": pid, "started": started, "ws_port": 8765}).to_string(),
        )
        .unwrap();
        let found = within(15, {
            let dir = dir.clone();
            move || discover_brain_in(&dir)
        });
        match &found {
            Discovered::Silent(ep) => assert_eq!(ep.ws_port, 8765),
            other => panic!("{other:?}"),
        }
        assert!(discover_in(&dir).is_none(), "not a brain to send the call to");
        let answer = within(15, move || ask(&found, "run_task", &Map::new()));
        assert_eq!(
            error_of(&answer),
            "the brain at 127.0.0.1:8765 did not answer within 3 s (stuck, or busy); nothing was sent to it",
            "{answer:?}"
        );
        assert!(!mock.text().contains(TOKEN), "nothing is sent to a brain that has not proved itself");
        assert_eq!(ask(&Discovered::Nothing, "run_task", &Map::new()), None, "no brain: the local session answers");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_skynet_port_names_is_checked_like_a_discovered_one() {
        let mock = Mock::start(brain_says(TOKEN));
        // The process the file names has ended (pid 4242, started at 99): nothing is sent.
        let (dir, path) = control_file_of(json!({"port": mock.port, "token": TOKEN, "pid": 4242, "started": 99, "ws_port": 8765}));
        assert_eq!(request(&path, "tasks", &Map::new()), None);
        assert!(mock.ops().is_empty(), "{:?}", mock.ops());
        let _ = std::fs::remove_dir_all(&dir);
        // A file this user wrote, naming no process, is proved by the token alone (as before).
        let (dir, path) = control_file_of(json!({"port": mock.port, "token": TOKEN}));
        assert!(owned_by_me(&path));
        assert_eq!(request(&path, "tasks", &Map::new()), Some(json!({"value": {"op": "tasks"}})));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn administrators_own_a_file_only_for_a_member_of_the_group() {
        const ME: &str = "S-1-5-21-1-2-3-1001";
        assert!(owner_ok(ME, ME, false));
        assert!(owner_ok(ADMINISTRATORS, ME, true), "an elevated brain's file");
        assert!(!owner_ok(ADMINISTRATORS, ME, false), "not a member: not ours");
        assert!(!owner_ok("S-1-5-21-1-2-3-1002", ME, true), "another user's, whatever the group");
        assert!(!owner_ok("S-1-5-18", ME, true), "SYSTEM is not Administrators");
        assert_eq!(owner_of(ADMINISTRATORS, ME, false), Owned::Elevated, "an elevated brain, to a caller that is not");
        assert_eq!(owner_of("S-1-5-21-1-2-3-1002", ME, false), Owned::Other);
    }

    /// A brain discovery would have preferred (the app's, or a newer one)
    /// that did not answer, or runs as administrator while the caller does
    /// not, is said: the call does not go to another brain instead.
    #[test]
    fn a_preferred_brain_that_cannot_be_used_is_said_not_passed_over() {
        let port = |d: Discovered| match d {
            Discovered::Brain(e) => format!("brain {}", e.ws_port),
            Discovered::Silent(e) => format!("silent {}", e.ws_port),
            Discovered::Elevated(e) => format!("elevated {}", e.ws_port),
            Discovered::Nothing => "nothing".into(),
        };
        assert_eq!(port(decide(vec![ep(false, 10, 1)], vec![ep(true, 5, 2)], vec![])), "silent 2", "the app's");
        assert_eq!(port(decide(vec![ep(false, 10, 1)], vec![ep(false, 20, 2)], vec![])), "silent 2", "newer");
        assert_eq!(port(decide(vec![ep(false, 20, 1)], vec![ep(false, 10, 2)], vec![])), "brain 1", "older: passed over");
        assert_eq!(port(decide(vec![ep(true, 10, 1)], vec![ep(false, 20, 2)], vec![])), "brain 1", "the app's first");
        assert_eq!(port(decide(vec![ep(false, 10, 1)], vec![], vec![ep(true, 5, 3)])), "elevated 3", "the app's, elevated");
        assert_eq!(port(decide(vec![ep(true, 10, 1)], vec![], vec![ep(false, 50, 3)])), "brain 1");
        assert_eq!(port(decide(vec![], vec![], vec![ep(false, 1, 3)])), "elevated 3");
        assert_eq!(port(decide(vec![], vec![], vec![])), "nothing");
        let answer = ask(&Discovered::Elevated(ep(true, 1, 8765)), "run_task", &Map::new());
        assert_eq!(
            error_of(&answer),
            "the SkyNet brain at 127.0.0.1:8765 runs as administrator and this program does not, so it cannot check \
             that the brain is yours; nothing was sent to it. Run both as administrator, or neither"
        );
    }

    /// The file SKYNET_PORT names belongs to a brain run as administrator
    /// while this caller is not: said, as discovery says it, rather than
    /// passed over for a local session the person did not mean.
    #[test]
    fn the_file_skynet_port_names_of_an_elevated_brain_is_said() {
        let e = ep(false, 1, 8765);
        let answer = request_as(&e, Owned::Elevated, true, "run_task", &Map::new());
        assert_eq!(error_of(&answer), elevated_error(&e), "{answer:?}");
        // Its process has ended, or the file is someone else's: no brain there, as before.
        assert_eq!(request_as(&e, Owned::Elevated, false, "run_task", &Map::new()), None);
        assert_eq!(request_as(&e, Owned::Other, true, "run_task", &Map::new()), None);
        assert_eq!(request_as(&e, Owned::Mine, false, "run_task", &Map::new()), None);
    }

    #[test]
    fn a_peer_that_drips_bytes_does_not_stretch_the_wait() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Some(mut s) = listener.incoming().flatten().next() {
                // One byte every 100 ms, no newline: a read timeout of 600 ms would never fire.
                for _ in 0..100 {
                    if s.write_all(b"x").is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let started = Instant::now();
        let got = read_line_by(&mut stream, started + Duration::from_millis(600), 1 << 20);
        assert_eq!(got, Err(NoLine::Late));
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(550) && waited < Duration::from_secs(3), "{waited:?}");
    }

    #[test]
    fn a_line_is_read_whole_and_no_further() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (i, mut s) in listener.incoming().flatten().enumerate() {
                let _ = match i {
                    0 => s.write_all(b"{\"a\":1}\nlater lines are not this call's\n"),
                    1 => s.write_all(b"no newline at the end"),
                    2 => s.write_all(&vec![b'y'; 5000]),
                    _ => Ok(()), // closes without a word
                };
            }
        });
        let read = |max: usize| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            read_line_by(&mut s, Instant::now() + Duration::from_secs(5), max)
        };
        assert_eq!(read(100), Ok(b"{\"a\":1}".to_vec()));
        assert_eq!(read(100), Ok(b"no newline at the end".to_vec()), "a last line may end with the connection");
        assert_eq!(read(1000), Err(NoLine::Closed), "more than allowed");
        assert_eq!(read(100), Err(NoLine::Closed), "nothing came");
    }
}
