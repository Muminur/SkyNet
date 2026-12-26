//! The pointer lane (`point/`): a fast model that does the mouse work for
//! one instruction.
//!
//! The planner writes `point "Click the Search button"`. The brain hands the
//! instruction to the configured pointer (a dexter-server), which watches
//! the target app's frames and returns mouse steps; `Lane` turns each into
//! an ordinary command line (move, click, double, drag, scroll) that goes
//! through the safety gate and the client like any other.
//!
//! ```text
//! pointer = ""                          off (default)
//! pointer = "dexter"                    dexter-server at SKYNET_DEXTER_URL
//! pointer = "dexter:ws://host:8765/ws"  dexter-server at that URL
//! ```
//!
//! Wire: dexter-server protocol 106, msgpack maps over one WebSocket
//! (`wire.py`); decoding is strict. Privacy: frames come only from the
//! session ring, which a target-app client fills with frames masked to that
//! app's windows; the session builds no pointer outside Private mode. An
//! optional guard box refuses any frame lit outside it before it leaves the
//! brain. The cursor Dexter sees is drawn on each frame at the last point
//! this lane commanded.
//!
//! Unlike Python, where the lines run on their own task while frames keep
//! streaming, this client runs a line between two frames: the frame stream
//! pauses while the gate and the client handle it.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use crate::config::{Config, is_loopback, parse_url, split_spec};
use crate::frames::Frame;
use crate::image::{Rgb, decode, encode};
use crate::wsclient::{Recv, WsClient};

// ------------------------------------------------------------------ msgpack

/// A msgpack value (maps keep their order, keys are strings).
#[derive(Debug, Clone, PartialEq)]
pub enum Mp {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bin(Vec<u8>),
    Array(Vec<Mp>),
    Map(Vec<(String, Mp)>),
}

impl Mp {
    pub fn get(&self, key: &str) -> Option<&Mp> {
        match self {
            Mp::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

fn put_len(out: &mut Vec<u8>, len: usize, fix: Option<(u8, usize)>, codes: [u8; 3]) {
    match fix {
        Some((base, max)) if len < max => out.push(base | len as u8),
        _ if len <= u8::MAX as usize && codes[0] != 0 => out.extend([codes[0], len as u8]),
        _ if len <= u16::MAX as usize => {
            out.push(codes[1]);
            out.extend((len as u16).to_be_bytes());
        }
        _ => {
            out.push(codes[2]);
            out.extend((len as u32).to_be_bytes());
        }
    }
}

/// `msgpack.packb(value, use_bin_type=True)`.
pub fn pack(v: &Mp, out: &mut Vec<u8>) {
    match v {
        Mp::Nil => out.push(0xc0),
        Mp::Bool(b) => out.push(if *b { 0xc3 } else { 0xc2 }),
        Mp::Int(i) => {
            let i = *i;
            if (0..128).contains(&i) {
                out.push(i as u8);
            } else if (-32..0).contains(&i) {
                out.push(i as i8 as u8);
            } else if i > 0 {
                if i <= u8::MAX as i64 {
                    out.extend([0xcc, i as u8]);
                } else if i <= u16::MAX as i64 {
                    out.push(0xcd);
                    out.extend((i as u16).to_be_bytes());
                } else if i <= u32::MAX as i64 {
                    out.push(0xce);
                    out.extend((i as u32).to_be_bytes());
                } else {
                    out.push(0xcf);
                    out.extend((i as u64).to_be_bytes());
                }
            } else if i >= i8::MIN as i64 {
                out.extend([0xd0, i as i8 as u8]);
            } else if i >= i16::MIN as i64 {
                out.push(0xd1);
                out.extend((i as i16).to_be_bytes());
            } else if i >= i32::MIN as i64 {
                out.push(0xd2);
                out.extend((i as i32).to_be_bytes());
            } else {
                out.push(0xd3);
                out.extend(i.to_be_bytes());
            }
        }
        Mp::Float(f) => {
            out.push(0xcb);
            out.extend(f.to_be_bytes());
        }
        Mp::Str(s) => {
            put_len(out, s.len(), Some((0xa0, 32)), [0xd9, 0xda, 0xdb]);
            out.extend(s.as_bytes());
        }
        Mp::Bin(b) => {
            put_len(out, b.len(), None, [0xc4, 0xc5, 0xc6]);
            out.extend(b);
        }
        Mp::Array(a) => {
            put_len(out, a.len(), Some((0x90, 16)), [0, 0xdc, 0xdd]);
            a.iter().for_each(|x| pack(x, out));
        }
        Mp::Map(m) => {
            put_len(out, m.len(), Some((0x80, 16)), [0, 0xde, 0xdf]);
            for (k, x) in m {
                pack(&Mp::Str(k.clone()), out);
                pack(x, out);
            }
        }
    }
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
    depth: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], ()> {
        let s = self.b.get(self.i..self.i + n).ok_or(())?;
        self.i += n;
        Ok(s)
    }

    fn uint(&mut self, n: usize) -> Result<u64, ()> {
        Ok(self.take(n)?.iter().fold(0u64, |a, b| a << 8 | *b as u64))
    }

    fn value(&mut self) -> Result<Mp, ()> {
        if self.depth > 64 {
            return Err(());
        }
        let t = self.take(1)?[0];
        let str_of = |r: &mut Self, n: usize| -> Result<Mp, ()> {
            Ok(Mp::Str(String::from_utf8(r.take(n)?.to_vec()).map_err(|_| ())?))
        };
        Ok(match t {
            0x00..=0x7f => Mp::Int(t as i64),
            0xe0..=0xff => Mp::Int(t as i8 as i64),
            0xa0..=0xbf => str_of(self, (t & 0x1f) as usize)?,
            0x90..=0x9f => self.array((t & 0x0f) as usize)?,
            0x80..=0x8f => self.map((t & 0x0f) as usize)?,
            0xc0 => Mp::Nil,
            0xc2 => Mp::Bool(false),
            0xc3 => Mp::Bool(true),
            0xc4..=0xc6 => {
                let n = self.uint(1 << (t - 0xc4))? as usize;
                Mp::Bin(self.take(n)?.to_vec())
            }
            0xca => Mp::Float(f32::from_bits(self.uint(4)? as u32) as f64),
            0xcb => Mp::Float(f64::from_bits(self.uint(8)?)),
            0xcc..=0xcf => {
                let v = self.uint(1 << (t - 0xcc))?;
                Mp::Int(i64::try_from(v).map_err(|_| ())?)
            }
            0xd0 => Mp::Int(self.uint(1)? as u8 as i8 as i64),
            0xd1 => Mp::Int(self.uint(2)? as u16 as i16 as i64),
            0xd2 => Mp::Int(self.uint(4)? as u32 as i32 as i64),
            0xd3 => Mp::Int(self.uint(8)? as i64),
            0xd9..=0xdb => {
                let n = self.uint(1 << (t - 0xd9))? as usize;
                str_of(self, n)?
            }
            0xdc | 0xdd => {
                let n = self.uint(if t == 0xdc { 2 } else { 4 })? as usize;
                self.array(n)?
            }
            0xde | 0xdf => {
                let n = self.uint(if t == 0xde { 2 } else { 4 })? as usize;
                self.map(n)?
            }
            _ => return Err(()), // ext types and the reserved byte
        })
    }

    fn array(&mut self, n: usize) -> Result<Mp, ()> {
        self.depth += 1;
        let mut v = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            v.push(self.value()?);
        }
        self.depth -= 1;
        Ok(Mp::Array(v))
    }

    fn map(&mut self, n: usize) -> Result<Mp, ()> {
        self.depth += 1;
        let mut m: Vec<(String, Mp)> = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let Mp::Str(k) = self.value()? else { return Err(()) }; // strict_map_key: strings only
            let v = self.value()?;
            match m.iter_mut().find(|(kk, _)| *kk == k) {
                Some(slot) => slot.1 = v,
                None => m.push((k, v)),
            }
        }
        self.depth -= 1;
        Ok(Mp::Map(m))
    }
}

/// `msgpack.unpackb(data, raw=False, strict_map_key=True)`: one whole value.
#[allow(clippy::result_unit_err)]
pub fn unpack(data: &[u8]) -> Result<Mp, ()> {
    let mut r = Reader { b: data, i: 0, depth: 0 };
    let v = r.value()?;
    if r.i != data.len() {
        return Err(());
    }
    Ok(v)
}

// ------------------------------------------------------------------ wire

pub const PROTOCOL_VERSION: i64 = 106;
pub const STATE_WIDTH: usize = 5;
pub const MAX_ROWS: usize = 64;

/// A rectangle in frame pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

impl Rect {
    fn to_mp(self) -> Mp {
        Mp::Map(vec![
            ("x".into(), Mp::Int(self.x)),
            ("y".into(), Mp::Int(self.y)),
            ("w".into(), Mp::Int(self.w)),
            ("h".into(), Mp::Int(self.h)),
        ])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerConfig {
    pub control_hz: i64,
    pub request_stride: i64,
    pub images_per_request: i64,
    pub image_stride: i64,
    pub image_on_every_capture: bool,
    pub button_threshold: f64,
    pub cursor_deadzone: f64,
    pub scroll_threshold: f64,
    pub scroll_gain: f64,
    pub combine: String,
    pub model: Option<String>,
}

pub type Row = [f64; 5];

#[derive(Debug, Clone, PartialEq)]
pub struct Actions {
    pub session_id: String,
    pub rows: Vec<Row>,
    pub first_frame_id: i64,
    pub read_frame_id: i64,
    pub inference_ms: f64,
    pub step_status: Option<String>,
}

/// One server message.
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    ServerConfig(ServerConfig),
    ViewSet(Rect),
    ViewRefused(String),
    WarmupDone,
    Keepalive,
    SessionReady(String),
    SessionEnded(String),
    ObsAck(String, i64),
    Actions(Actions),
}

impl Msg {
    pub fn kind(&self) -> &'static str {
        match self {
            Msg::ServerConfig(_) => "server_config",
            Msg::ViewSet(_) => "view_set",
            Msg::ViewRefused(_) => "view_refused",
            Msg::WarmupDone => "warmup_done",
            Msg::Keepalive => "keepalive",
            Msg::SessionReady(_) => "session_ready",
            Msg::SessionEnded(_) => "session_ended",
            Msg::ObsAck(..) => "obs_ack",
            Msg::Actions(_) => "actions",
        }
    }
}

fn message(kind: &str, fields: Vec<(&str, Mp)>) -> Vec<u8> {
    let mut m = vec![("type".to_string(), Mp::Str(kind.into()))];
    m.extend(fields.into_iter().map(|(k, v)| (k.to_string(), v)));
    let mut out = vec![];
    pack(&Mp::Map(m), &mut out);
    out
}

pub fn session_id_ok(sid: &str) -> bool {
    (1..=64).contains(&sid.len()) && sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub mod wire {
    use super::*;

    pub fn config(package_version: &str) -> Vec<u8> {
        message(
            "config",
            vec![
                ("protocol_version", Mp::Int(PROTOCOL_VERSION)),
                ("package_version", Mp::Str(package_version.into())),
                ("platform", Mp::Str("macos".into())),
                ("features", Mp::Array(vec![])),
            ],
        )
    }

    pub fn view(display: Rect, wanted: Rect) -> Vec<u8> {
        message("view", vec![("display", display.to_mp()), ("wanted", wanted.to_mp())])
    }

    pub fn warmup(jpeg: &[u8]) -> Vec<u8> {
        message("warmup", vec![("frame", Mp::Bin(jpeg.to_vec()))])
    }

    pub fn session(kind: &str, session_id: &str) -> Result<Vec<u8>, String> {
        if !matches!(kind, "session_begin" | "session_end") || !session_id_ok(session_id) {
            return Err("bad session message".into());
        }
        Ok(message(kind, vec![("session_id", Mp::Str(session_id.into()))]))
    }

    pub fn instruction(session_id: &str, text: &str, frame_id: i64) -> Result<Vec<u8>, String> {
        if skynet_pycompat::text::strip(text).is_empty() {
            return Err("blank instruction".into());
        }
        Ok(message(
            "instruction",
            vec![
                ("session_id", Mp::Str(session_id.into())),
                ("text", Mp::Str(text.into())),
                ("frame_id", Mp::Int(frame_id)),
            ],
        ))
    }

    pub fn obs(session_id: &str, jpeg: &[u8], state: &[f64; 5], frame_id: i64, t: f64, request: bool) -> Vec<u8> {
        message(
            "obs",
            vec![
                ("session_id", Mp::Str(session_id.into())),
                ("frame", Mp::Bin(jpeg.to_vec())),
                ("state", Mp::Array(state.iter().map(|v| Mp::Float(*v)).collect())),
                ("frame_id", Mp::Int(frame_id)),
                ("t", Mp::Float(t)),
                ("request", Mp::Bool(request)),
            ],
        )
    }

    pub fn keepalive() -> Vec<u8> {
        message("keepalive", vec![])
    }

    fn field<'a>(raw: &'a Mp, name: &str) -> Result<&'a Mp, String> {
        raw.get(name).ok_or_else(|| format!("missing field {}", skynet_pycompat::text::repr(name)))
    }

    fn wrong(name: &str) -> String {
        format!("field {} has the wrong type", skynet_pycompat::text::repr(name))
    }

    fn int(raw: &Mp, name: &str, low: i64, high: i64) -> Result<i64, String> {
        let Mp::Int(v) = field(raw, name)? else { return Err(wrong(name)) };
        if !(low..=high).contains(v) {
            return Err(format!("field {} out of range", skynet_pycompat::text::repr(name)));
        }
        Ok(*v)
    }

    const BIG: i64 = 1 << 53;

    fn num(v: &Mp, name: &str) -> Result<f64, String> {
        let x = match v {
            Mp::Int(i) => *i as f64,
            Mp::Float(f) => *f,
            _ => return Err(wrong(name)),
        };
        if !x.is_finite() {
            return Err(format!("field {} must be a finite number", skynet_pycompat::text::repr(name)));
        }
        Ok(x)
    }

    fn str_field<'a>(raw: &'a Mp, name: &str) -> Result<&'a str, String> {
        match field(raw, name)? {
            Mp::Str(s) => Ok(s),
            _ => Err(wrong(name)),
        }
    }

    fn map_field<'a>(raw: &'a Mp, name: &str) -> Result<&'a Mp, String> {
        match field(raw, name)? {
            m @ Mp::Map(_) => Ok(m),
            _ => Err(wrong(name)),
        }
    }

    fn rect(raw: &Mp) -> Result<Rect, String> {
        let l = 1 << 20;
        let r = Rect { x: int(raw, "x", -l, l)?, y: int(raw, "y", -l, l)?, w: int(raw, "w", -l, l)?, h: int(raw, "h", -l, l)? };
        if r.w < 1 || r.h < 1 {
            return Err("rect needs a positive size".into());
        }
        Ok(r)
    }

    fn session_id(raw: &Mp) -> Result<String, String> {
        let sid = str_field(raw, "session_id")?;
        if !session_id_ok(sid) {
            return Err("bad session id".into());
        }
        Ok(sid.into())
    }

    /// One server message, decoded strictly; an error for anything malformed.
    pub fn decode(data: &[u8]) -> Result<Msg, String> {
        let raw = unpack(data).map_err(|_| "not msgpack".to_string())?;
        if !matches!(raw, Mp::Map(_)) {
            return Err("missing field 'type'".into());
        }
        let kind = str_field(&raw, "type")?.to_string();
        Ok(match kind.as_str() {
            "server_config" => {
                let pv = raw.get("protocol_version");
                let ok = match pv {
                    Some(Mp::Int(v)) => *v == PROTOCOL_VERSION,
                    Some(Mp::Float(v)) => *v == PROTOCOL_VERSION as f64,
                    _ => false,
                };
                if !ok {
                    let shown = match pv {
                        Some(Mp::Int(v)) => v.to_string(),
                        Some(Mp::Str(s)) => skynet_pycompat::text::repr(s),
                        None | Some(Mp::Nil) => "None".into(),
                        Some(other) => format!("{other:?}"),
                    };
                    return Err(format!("server speaks protocol {shown}, this client {PROTOCOL_VERSION}"));
                }
                let sched = map_field(&raw, "image_schedule")?;
                let play = map_field(&raw, "play")?;
                let combine = map_field(&raw, "combine")?;
                let flag = match field(sched, "image_on_every_capture")? {
                    Mp::Bool(b) => *b,
                    _ => return Err(wrong("image_on_every_capture")),
                };
                Msg::ServerConfig(ServerConfig {
                    control_hz: int(&raw, "control_hz", 1, 240)?,
                    request_stride: int(sched, "request_stride", 1, 1000)?,
                    images_per_request: int(sched, "images_per_request", 1, 1000)?,
                    image_stride: int(sched, "image_stride", 1, 1000)?,
                    image_on_every_capture: flag,
                    button_threshold: num(field(play, "button_threshold")?, "button_threshold")?,
                    cursor_deadzone: num(field(play, "cursor_deadzone")?, "cursor_deadzone")?,
                    scroll_threshold: num(field(play, "scroll_threshold")?, "scroll_threshold")?,
                    scroll_gain: num(field(play, "scroll_gain")?, "scroll_gain")?,
                    combine: str_field(combine, "name")?.into(),
                    model: match raw.get("model") {
                        Some(Mp::Str(s)) => Some(s.clone()),
                        _ => None,
                    },
                })
            }
            "view_set" => Msg::ViewSet(rect(map_field(&raw, "capture")?)?),
            "view_refused" => Msg::ViewRefused(str_field(&raw, "reason")?.chars().take(300).collect()),
            "warmup_done" => Msg::WarmupDone,
            "keepalive" => Msg::Keepalive,
            "session_ready" => Msg::SessionReady(session_id(&raw)?),
            "session_ended" => Msg::SessionEnded(session_id(&raw)?),
            "obs_ack" => Msg::ObsAck(session_id(&raw)?, int(&raw, "frame_id", -BIG, BIG)?),
            "actions" => {
                let Mp::Array(rows) = field(&raw, "rows")? else { return Err(wrong("rows")) };
                if !(1..=MAX_ROWS).contains(&rows.len()) {
                    return Err("actions need 1 to 64 rows".into());
                }
                let mut parsed = vec![];
                for row in rows {
                    let Mp::Array(r) = row else { return Err("an action row needs 5 values".into()) };
                    if r.len() != STATE_WIDTH {
                        return Err("an action row needs 5 values".into());
                    }
                    let mut out = [0.0; 5];
                    for (i, v) in r.iter().enumerate() {
                        out[i] = num(v, "v")?;
                    }
                    parsed.push(out);
                }
                let status = match raw.get("step_status") {
                    None | Some(Mp::Nil) => None,
                    Some(Mp::Str(s)) if ["none", "complete", "impossible"].contains(&s.as_str()) => Some(s.clone()),
                    Some(Mp::Str(s)) => return Err(format!("unknown step_status {}", skynet_pycompat::text::repr(s))),
                    Some(_) => return Err("unknown step_status".into()),
                };
                let a = Actions {
                    session_id: session_id(&raw)?,
                    rows: parsed,
                    first_frame_id: int(&raw, "first_frame_id", -BIG, BIG)?,
                    read_frame_id: int(&raw, "read_frame_id", -BIG, BIG)?,
                    inference_ms: num(field(&raw, "inference_ms")?, "inference_ms")?,
                    step_status: status,
                };
                if a.first_frame_id <= a.read_frame_id {
                    return Err("first_frame_id must be after read_frame_id".into());
                }
                Msg::Actions(a)
            }
            other => return Err(format!("unexpected message {}", skynet_pycompat::text::repr(other))),
        })
    }
}

// ------------------------------------------------------------------ gestures

/// Smaller moves are not worth a command.
pub const MOVE_MIN_PX: i64 = 3;
/// A hold released closer than this is a click.
pub const DRAG_MIN_PX: i64 = 4;
/// One wheel line in SkyNet's scroll grammar.
pub const SCROLL_PX: i64 = 40;

#[derive(Debug, Clone, PartialEq)]
pub struct Gesture {
    /// move | hold | release | click | double | right | scroll
    pub kind: &'static str,
    pub x: f64,
    pub y: f64,
    /// scroll: + up, - down (wheel lines).
    pub ticks: i64,
}

/// `classify`: the gesture one step's rows perform, given whether left was
/// held before.
pub fn classify(rows: &[Row], held: bool, button: f64, scroll_threshold: f64, scroll_gain: f64) -> Gesture {
    let last = rows[rows.len() - 1];
    let g = |kind, ticks| Gesture { kind, x: last[0], y: last[1], ticks };
    let left: Vec<bool> = rows.iter().map(|r| r[2] > button).collect();
    if rows.iter().any(|r| r[3] > button) {
        return g("right", 0);
    }
    let scroll: f64 = rows.iter().filter(|r| r[4].abs() >= scroll_threshold).map(|r| r[4]).sum::<f64>() * scroll_gain;
    if scroll != 0.0 {
        let t = scroll.trunc() as i64;
        let ticks = if t != 0 { t } else if scroll > 0.0 { 1 } else { -1 };
        return g("scroll", ticks);
    }
    let presses = std::iter::once(held)
        .chain(left[..left.len() - 1].iter().copied())
        .zip(left.iter())
        .filter(|(before, now)| **now && !before)
        .count();
    if presses >= 2 {
        g("double", 0)
    } else if left.iter().all(|l| *l) {
        g("hold", 0)
    } else if held {
        g("release", 0)
    } else if left[0] || presses > 0 {
        g("click", 0)
    } else {
        g("move", 0)
    }
}

/// Python's `round()`: half to even.
fn py_round(v: f64) -> i64 {
    let r = v.round();
    if (v - v.trunc()).abs() == 0.5 && r as i64 % 2 != 0 { (r - v.signum()) as i64 } else { r as i64 }
}

/// `to_px`: 0..1 of the capture to frame pixels.
pub fn to_px(x: f64, y: f64, c: Rect) -> (i64, i64) {
    let px = py_round(c.x as f64 + x.clamp(0.0, 1.0) * c.w as f64);
    let py = py_round(c.y as f64 + y.clamp(0.0, 1.0) * c.h as f64);
    (px.min(c.x + c.w - 1), py.min(c.y + c.h - 1))
}

/// Gesture to command lines, with the hold and last-commanded-point state.
#[derive(Debug, Clone)]
pub struct Lane {
    pub capture: Rect,
    /// The last commanded point, frame px.
    pub cursor: Option<(i64, i64)>,
    pub hold_from: Option<(i64, i64)>,
    pub sent: Vec<String>,
}

impl Lane {
    pub fn new(capture: Rect, cursor: Option<(i64, i64)>) -> Lane {
        Lane { capture, cursor, hold_from: None, sent: vec![] }
    }

    pub fn held(&self) -> bool {
        self.hold_from.is_some()
    }

    pub fn lines(&mut self, g: &Gesture) -> Vec<String> {
        let (x, y) = to_px(g.x, g.y, self.capture);
        let mut out = vec![];
        if g.kind == "hold" {
            if self.hold_from.is_none() {
                self.hold_from = Some((x, y));
            }
        } else if g.kind == "release" {
            let (sx, sy) = self.hold_from.take().unwrap_or((x, y));
            if (sx - x).abs() + (sy - y).abs() < DRAG_MIN_PX {
                out.push(format!("click {sx} {sy}"));
            } else {
                out.push(format!("drag {sx} {sy} {x} {y}"));
            }
        } else if self.held() {
            // Dexter changed its mind: drop the hold (nothing was pressed).
            self.hold_from = None;
        }
        match g.kind {
            "click" => out.push(format!("click {x} {y}")),
            "double" => out.push(format!("double {x} {y}")),
            "right" => out.push(format!("click {x} {y} right")),
            "scroll" => out.push(format!("scroll {x} {y} 0 {}", -g.ticks * SCROLL_PX)),
            "move" => {
                if self.cursor.is_none_or(|(lx, ly)| (lx - x).abs() + (ly - y).abs() >= MOVE_MIN_PX) {
                    out.push(format!("move {x} {y}"));
                    // Only a sent move changes where the pointer really is.
                    self.cursor = Some((x, y));
                }
            }
            _ => self.cursor = Some((x, y)),
        }
        self.sent.extend(out.iter().cloned());
        out
    }
}

/// `presses_twice`: a double click; wait for the whole step before asking again.
pub fn presses_twice(rows: &[Row], threshold: f64) -> bool {
    [2, 3].iter().any(|&c| {
        let down: Vec<bool> = rows.iter().map(|r| r[c] >= threshold).collect();
        std::iter::once(false).chain(down[..down.len().saturating_sub(1)].iter().copied()).zip(&down).filter(|(b, n)| **n && !b).count()
            >= 2
    })
}

// ------------------------------------------------------------------ the dexter client

pub const JPEG_QUALITY: u8 = 50;
pub const LIT: u8 = 24;
pub const WARMUP_TIMEOUT_S: f64 = 240.0;
pub const OPEN_TIMEOUT_S: f64 = 10.0;
/// How often the connect looks for a stop.
const STOP_POLL: Duration = Duration::from_millis(20);
const CURSOR: [(i64, i64); 7] = [(0, 0), (0, 17), (4, 13), (7, 20), (10, 19), (7, 12), (12, 12)];
const PRESSES: &[&str] = &["click", "double", "drag", "scroll"];

/// How one instruction ended (`PointResult`).
#[derive(Debug, Clone, Default)]
pub struct PointResult {
    /// done | pressed (dry-run) | impossible | timeout | stopped | error
    pub status: String,
    pub detail: String,
    pub steps: u32,
    pub step_ms: Vec<f64>,
    pub inference_ms: Vec<f64>,
    pub lines: Vec<String>,
    pub setup_ms: f64,
    pub first_press_ms: Option<f64>,
    pub capture: Option<Rect>,
}

impl PointResult {
    pub fn new(status: &str, detail: &str) -> PointResult {
        PointResult { status: status.into(), detail: detail.into(), ..Default::default() }
    }

    pub fn summary(&self) -> String {
        let mut s = format!("pointer {}", self.status);
        if !self.detail.is_empty() {
            s += &format!(" ({})", self.detail);
        }
        let median = |v: &[f64]| {
            let mut o = v.to_vec();
            o.sort_by(f64::total_cmp);
            (o[o.len() / 2], o[o.len() - 1])
        };
        if !self.step_ms.is_empty() {
            let (m, x) = median(&self.step_ms);
            s += &format!(", {} steps, step median {m:.0} ms, max {x:.0} ms", self.steps);
        }
        if !self.inference_ms.is_empty() {
            s += &format!(", inference median {:.0} ms", median(&self.inference_ms).0);
        }
        s += &format!(", setup {:.0} ms", self.setup_ms);
        if let Some(f) = self.first_press_ms {
            s += &format!(", first press {f:.0} ms");
        }
        s
    }
}

/// `check_url`: a dexter-server URL. Errors never echo the URL (it may hold
/// a secret).
pub fn check_url(url: &str) -> Result<String, String> {
    let head = url.split("/ws").next().unwrap_or_default();
    let u = parse_url(url).map_err(|_| "dexter url is not a valid URL".to_string())?;
    if u.has_credentials || head.contains('@') {
        return Err("dexter url must not carry a user or password; set SKYNET_DEXTER_KEY instead".into());
    }
    if !matches!(u.scheme.as_str(), "ws" | "wss") || u.host.is_empty() {
        let scheme = if url.contains("://") { skynet_pycompat::text::repr(&u.scheme) } else { "'none'".into() };
        return Err(format!("dexter url must be ws:// or wss://host:port/ws (got scheme {scheme})"));
    }
    if u.path != "/ws" || url.contains('#') {
        return Err("dexter-server speaks on the /ws path only".into());
    }
    Ok(url.to_string())
}

/// `cleartext_remote`: ws:// to a host other than this computer.
pub fn cleartext_remote(url: &str) -> bool {
    parse_url(url).is_ok_and(|u| u.scheme == "ws" && !(u.host == "localhost" || (is_loopback(&u.host) && u.host != "localhost.")))
}

/// `pointer_url`: the dexter-server URL for a pointer spec.
pub fn pointer_url(spec: &str, cfg: &Config) -> Result<String, String> {
    let (vendor, rest) = split_spec(spec);
    if vendor != "dexter" {
        return Err(format!(
            "unknown pointer {} (use dexter or dexter:ws://host:port/ws)",
            skynet_pycompat::text::repr(spec)
        ));
    }
    let url = if rest.is_empty() { cfg.dexter_url.clone() } else { rest };
    if url.is_empty() {
        return Err("pointer dexter needs SKYNET_DEXTER_URL (for example ws://127.0.0.1:8770/ws)".into());
    }
    let url = check_url(&url)?;
    if cleartext_remote(&url) && !cfg.dexter_allow_cleartext {
        return Err(format!(
            "{url} would send app frames to another host unencrypted. Use wss:// or an SSH tunnel to a 127.0.0.1 \
             port, or set SKYNET_DEXTER_ALLOW_CLEARTEXT=1 on a network you trust"
        ));
    }
    Ok(url)
}

/// `guard_for`: privacy::check against pointer_guard_box, or None when unset.
pub fn guard_box(cfg: &Config) -> Result<Option<(i64, i64, i64, i64)>, String> {
    if cfg.pointer_guard_box.is_empty() {
        return Ok(None);
    }
    let v: Vec<i64> = cfg.pointer_guard_box.split(',').map(|p| p.trim().parse().map_err(|_| ())).collect::<Result<_, _>>()
        .map_err(|_| "pointer_guard_box must be x0,y0,x1,y1".to_string())?;
    if v.len() != 4 {
        return Err("pointer_guard_box must be x0,y0,x1,y1".into());
    }
    Ok(Some((v[0], v[1], v[2], v[3])))
}

/// `get_pointer`: the configured pointer, None when off.
pub fn get_pointer(spec: &str, cfg: &Config) -> Result<Option<DexterPointer>, String> {
    let s = spec.trim().to_lowercase();
    if s.is_empty() || s == "off" || s == "none" {
        return Ok(None);
    }
    let mut p = DexterPointer::new(&pointer_url(spec, cfg)?)?;
    p.key = cfg.api_key("dexter");
    p.max_seconds = cfg.pointer_max_seconds;
    p.max_presses = cfg.pointer_max_presses;
    p.guard = guard_box(cfg)?;
    p.package_version = format!("skynet-{}", env!("CARGO_PKG_VERSION"));
    Ok(Some(p))
}

/// `lit_bbox`: Pillow's getbbox of the pixels brighter than LIT.
pub fn lit_bbox(img: &Rgb) -> Option<(i64, i64, i64, i64)> {
    let g = img.gray();
    let (w, h) = (img.width as i64, img.height as i64);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, -1, -1);
    for y in 0..h {
        for x in 0..w {
            if g[(y * w + x) as usize] > LIT {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
        }
    }
    (x1 >= 0).then_some((x0, y0, x1 + 1, y1 + 1))
}

/// The arrow Dexter was trained to see, white with a black outline.
fn draw_cursor(img: &mut Rgb, cx: i64, cy: i64) {
    let pts: Vec<(f64, f64)> = CURSOR.iter().map(|(dx, dy)| ((cx + dx) as f64, (cy + dy) as f64)).collect();
    let (w, h) = (img.width as i64, img.height as i64);
    let mut set = |x: i64, y: i64, c: u8| {
        if (0..w).contains(&x) && (0..h).contains(&y) {
            let i = ((y * w + x) * 3) as usize;
            img.data[i..i + 3].copy_from_slice(&[c, c, c]);
        }
    };
    for y in cy..=cy + 20 {
        for x in cx..=cx + 12 {
            let (px, py) = (x as f64, y as f64);
            let mut inside = false;
            for i in 0..pts.len() {
                let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                if (a.1 > py) != (b.1 > py) && px < (b.0 - a.0) * (py - a.1) / (b.1 - a.1) + a.0 {
                    inside = !inside;
                }
            }
            if inside {
                set(x, y, 255);
            }
        }
    }
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        let n = ((b.0 - a.0).abs().max((b.1 - a.1).abs()) as i64).max(1);
        for k in 0..=n {
            let t = k as f64 / n as f64;
            set((a.0 + (b.0 - a.0) * t).round() as i64, (a.1 + (b.1 - a.1) * t).round() as i64, 0);
        }
    }
}

/// Request pacing, ported from Dexter's step player (`_Steps`).
struct Steps {
    stride: i64,
    last_request: Option<i64>,
    awaiting: bool,
    request_after: i64,
    steps_end: i64,
    rows: VecDeque<(i64, Row)>,
}

impl Steps {
    fn due(&self, frame: i64) -> bool {
        match self.last_request {
            None => true,
            Some(last) => !self.awaiting && frame >= self.request_after && frame - last >= self.stride,
        }
    }

    fn requested(&mut self, frame: i64) {
        self.last_request = Some(frame);
        self.awaiting = true;
    }

    fn take(&mut self, a: &Actions, frame: i64) {
        let start = frame.max(self.steps_end);
        let end = start + a.rows.len() as i64;
        self.steps_end = end;
        self.awaiting = false;
        let offset = a.first_frame_id - a.read_frame_id;
        self.request_after =
            if presses_twice(&a.rows, 0.5) { end } else { start + 1.max(a.rows.len() as i64 - offset) };
        self.rows.extend(a.rows.iter().enumerate().map(|(i, r)| (start + i as i64, *r)));
    }
}

/// What a pointer run needs from the session.
pub struct Io<'a> {
    /// The newest frame of the session ring.
    pub newest: &'a dyn Fn() -> Option<Frame>,
    /// Gate and run one line; false when it was denied or failed.
    pub dispatch: &'a mut dyn FnMut(&str) -> bool,
    /// True once the run should stop (Esc twice, an interruption).
    pub should_stop: &'a dyn Fn() -> bool,
}

pub struct DexterPointer {
    pub url: String,
    pub key: Option<String>,
    pub max_seconds: f64,
    pub max_presses: u32,
    pub max_scrolls: u32,
    /// pointer_guard_box: refuse any frame lit outside it.
    pub guard: Option<(i64, i64, i64, i64)>,
    pub draw_cursor: bool,
    pub package_version: String,
}

fn socket_err(e: &str) -> String {
    format!("dexter-server connection: {}", crate::redact::redact(e, &[]))
}

impl DexterPointer {
    pub fn new(url: &str) -> Result<DexterPointer, String> {
        Ok(DexterPointer {
            url: check_url(url)?,
            key: None,
            max_seconds: 20.0,
            max_presses: 2,
            max_scrolls: 10,
            guard: None,
            draw_cursor: true,
            package_version: "skynet".into(),
        })
    }

    pub fn name(&self) -> &str {
        "dexter"
    }

    /// One ring frame, decoded after the guard passed it.
    fn source(&self, f: &Frame) -> Result<Rgb, String> {
        if let Some(b) = self.guard {
            crate::privacy::check(&f.jpeg, b, crate::privacy::MAX_LIT_OUTSIDE)?;
        }
        decode(&f.jpeg)
    }

    fn encode(&self, img: &Rgb, c: Rect, cursor: Option<(i64, i64)>) -> Vec<u8> {
        let mut crop = img.crop(c.x as u32, c.y as u32, (c.x + c.w) as u32, (c.y + c.h) as u32);
        if self.draw_cursor
            && let Some((x, y)) = cursor
        {
            draw_cursor(&mut crop, x - c.x, y - c.y);
        }
        encode(&crop, JPEG_QUALITY)
    }

    fn open(&self) -> Result<WsClient, String> {
        let headers: Vec<(&str, String)> = self.key.iter().map(|k| ("Authorization", format!("Bearer {k}"))).collect();
        WsClient::connect(&self.url, &headers)
    }

    /// `open` that a stop ends at once. A name lookup and a TCP connect
    /// cannot be interrupted, so they run on a thread, which a stop leaves
    /// behind. What that thread may still send is the WebSocket upgrade
    /// request, with the bearer key; the socket is then dropped. No picture
    /// and no step goes out on it, and nothing it gets can act.
    fn open_until(&self, stop: &dyn Fn() -> bool) -> Result<WsClient, String> {
        let (url, key, job) = (self.url.clone(), self.key.clone(), crate::cancel::current());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("skynet-pointer-connect".into())
            .spawn(move || {
                let headers: Vec<(&str, String)> = key.iter().map(|k| ("Authorization", format!("Bearer {k}"))).collect();
                let _ = tx.send(WsClient::connect_until(&url, &headers, job));
            })
            .map_err(|e| e.to_string())?;
        loop {
            match rx.recv_timeout(STOP_POLL) {
                Ok(ws) => return ws,
                Err(RecvTimeoutError::Timeout) if !stop() => {}
                Err(_) => return Err(crate::cancel::STOPPED.into()),
            }
        }
    }

    /// The next message of one of `kinds`. `stop` is asked between two reads,
    /// and a read waits 20 ms at most (`wsclient.rs`).
    fn expect(ws: &mut WsClient, kinds: &[&str], timeout: f64, stop: &dyn Fn() -> bool) -> Result<Msg, String> {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout);
        loop {
            if stop() {
                return Err(crate::cancel::STOPPED.into());
            }
            if Instant::now() >= deadline {
                return Err(format!("no {} from dexter-server in {timeout:.0} s", kinds.join("/")));
            }
            match ws.recv() {
                Recv::Binary(b) => {
                    let m = wire::decode(&b)?;
                    if kinds.contains(&m.kind()) {
                        return Ok(m);
                    }
                    if !matches!(m.kind(), "obs_ack" | "keepalive" | "actions") {
                        return Err(format!("unexpected {} from dexter-server", m.kind()));
                    }
                }
                Recv::Text(_) => return Err("expected a binary message".into()),
                Recv::Idle => {}
                Recv::Closed(..) => return Err(socket_err("ConnectionClosed")),
            }
        }
    }

    /// `probe`: one config handshake, no frames; a plain status line.
    pub fn probe(&self) -> Result<String, String> {
        let t0 = Instant::now();
        let mut ws = self.open().map_err(|e| format!("cannot reach {} ({e})", self.url))?;
        ws.send_binary(wire::config(&self.package_version)).map_err(|e| socket_err(&e))?;
        let got = Self::expect(&mut ws, &["server_config"], 3.0, &|| false);
        ws.close();
        let Msg::ServerConfig(cfg) = got.map_err(|e| format!("{} answered but not as a dexter-server ({e})", self.url))? else {
            unreachable!()
        };
        Ok(format!(
            "model {}, {} Hz, handshake {:.0} ms",
            cfg.model.as_deref().unwrap_or("unnamed"),
            cfg.control_hz,
            t0.elapsed().as_secs_f64() * 1000.0
        ))
    }

    /// Run one instruction to done, impossible, timeout or a stop.
    /// `stop_after_press`: end with "pressed" once the first click-like line
    /// ran (dry-run: nothing changes on screen, so Dexter never sees done).
    pub fn point(&self, instruction: &str, io: &mut Io, stop_after_press: bool) -> PointResult {
        if skynet_pycompat::text::strip(instruction).is_empty() {
            return PointResult::new("error", "empty instruction");
        }
        let t_start = Instant::now();
        let Some(frame) = (io.newest)() else { return PointResult::new("error", "no frame") };
        let img = match self.source(&frame) {
            Ok(i) => i,
            Err(e) => return PointResult::new("error", &format!("frame guard: {e}")),
        };
        let interrupted = || PointResult::new("stopped", "interrupted");
        let mut ws = match self.open_until(io.should_stop) {
            Ok(ws) => ws,
            Err(_) if (io.should_stop)() => return interrupted(),
            Err(_) => {
                return PointResult::new("error", &format!("cannot reach dexter-server at {}: ConnectionError", self.url));
            }
        };
        let r = self.session(&mut ws, instruction, io, &frame, img, t_start, stop_after_press);
        ws.close();
        r.unwrap_or_else(|e| {
            // A stop also ends a write that waits for the server, with the socket's words.
            if (io.should_stop)() { interrupted() } else { PointResult::new("error", &e.chars().take(300).collect::<String>()) }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn session(
        &self,
        ws: &mut WsClient,
        instruction: &str,
        io: &mut Io,
        frame: &Frame,
        img: Rgb,
        t_start: Instant,
        stop_after_press: bool,
    ) -> Result<PointResult, String> {
        let send = |ws: &mut WsClient, b: Vec<u8>| ws.send_binary(b).map_err(|e| socket_err(&e));
        let stop = io.should_stop;
        send(ws, wire::config(&self.package_version))?;
        let Msg::ServerConfig(cfg) = Self::expect(ws, &["server_config"], OPEN_TIMEOUT_S, stop)? else { unreachable!() };
        if !cfg.image_on_every_capture || cfg.combine != "play_steps" {
            return Err("this dexter-server does not serve a step model".into());
        }
        let (fw, fh) = (frame.width as i64, frame.height as i64);
        let display = Rect { x: 0, y: 0, w: fw, h: fh };
        let wanted = lit_bbox(&img).map_or(display, |(x0, y0, x1, y1)| Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 });
        send(ws, wire::view(display, wanted))?;
        let mut got = Self::expect(ws, &["view_set", "view_refused"], OPEN_TIMEOUT_S, stop)?;
        if matches!(got, Msg::ViewRefused(_)) && wanted != display {
            send(ws, wire::view(display, display))?;
            got = Self::expect(ws, &["view_set", "view_refused"], OPEN_TIMEOUT_S, stop)?;
        }
        let capture = match got {
            Msg::ViewSet(c) => c,
            Msg::ViewRefused(why) => return Err(format!("dexter-server refused the {fw}x{fh} frame: {why}")),
            _ => unreachable!(),
        };
        if capture.x < 0 || capture.y < 0 || capture.x + capture.w > fw || capture.y + capture.h > fh {
            return Err(format!(
                "dexter-server set a view Rect(x={}, y={}, w={}, h={}) outside the {fw}x{fh} frame",
                capture.x, capture.y, capture.w, capture.h
            ));
        }
        let mut lane = Lane::new(capture, Some((capture.x + capture.w / 2, capture.y + capture.h / 2)));
        send(ws, wire::warmup(&self.encode(&img, capture, lane.cursor)))?;
        Self::expect(ws, &["warmup_done"], WARMUP_TIMEOUT_S, stop)?;
        let sid = format!("ff_{}", &crate::ids::hex128()[..20]);
        send(ws, wire::session("session_begin", &sid)?)?;
        Self::expect(ws, &["session_ready"], OPEN_TIMEOUT_S, stop)?;
        let mut result = PointResult::new("timeout", "");
        result.capture = Some(capture);
        result.setup_ms = t_start.elapsed().as_secs_f64() * 1000.0;
        let played = self.play(ws, &sid, &cfg, instruction, io, frame, img, &mut lane, &mut result, stop_after_press);
        result.lines = lane.sent.clone();
        if send(ws, wire::session("session_end", &sid)?).is_ok() {
            let _ = Self::expect(ws, &["session_ended"], 2.0, stop);
        }
        played?;
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn play(
        &self,
        ws: &mut WsClient,
        sid: &str,
        cfg: &ServerConfig,
        instruction: &str,
        io: &mut Io,
        frame: &Frame,
        mut img: Rgb,
        lane: &mut Lane,
        result: &mut PointResult,
        stop_after_press: bool,
    ) -> Result<(), String> {
        let hz = cfg.control_hz as f64;
        let mut steps = Steps {
            stride: cfg.request_stride,
            last_request: None,
            awaiting: false,
            request_after: 0,
            steps_end: 0,
            rows: VecDeque::new(),
        };
        let mut queue: VecDeque<String> = VecDeque::new();
        let mut requested_at: HashMap<i64, Instant> = HashMap::new();
        let mut state = [0.5, 0.5, 0.0, 0.0, 0.0];
        if let Some((cx, cy)) = lane.cursor {
            state[0] = (cx - lane.capture.x) as f64 / lane.capture.w as f64;
            state[1] = (cy - lane.capture.y) as f64 / lane.capture.h as f64;
        }
        let t0 = Instant::now();
        let frame_now = |t0: Instant| (t0.elapsed().as_secs_f64() * hz) as i64;
        let (mut presses, mut scrolls) = (0u32, 0u32);
        let mut ending: Option<&'static str> = None;
        let mut seq = frame.seq;
        #[allow(clippy::type_complexity)]
        let mut cached: Option<((u64, (i64, i64)), Vec<u8>)> = None;
        let mut last_frame_id = -1i64;
        ws.send_binary(wire::instruction(sid, instruction, 0)?).map_err(|e| socket_err(&e))?;
        loop {
            // Server messages that arrived (a server that never pauses holds up no stop).
            while !(io.should_stop)() {
                match ws.recv() {
                    Recv::Binary(b) => {
                        let m = wire::decode(&b)?;
                        let a = match m {
                            Msg::Actions(a) => a,
                            Msg::ObsAck(..) | Msg::Keepalive => continue,
                            other => return Err(format!("unexpected {} during a session", other.kind())),
                        };
                        if a.session_id != sid {
                            return Err("actions for another session".into());
                        }
                        if let Some(sent) = requested_at.remove(&a.read_frame_id) {
                            result.step_ms.push(sent.elapsed().as_secs_f64() * 1000.0);
                        }
                        result.inference_ms.push(a.inference_ms);
                        result.steps += 1;
                        steps.take(&a, frame_now(t0));
                        if let Some(s) = a.step_status.as_deref().filter(|s| ["complete", "impossible"].contains(s)) {
                            ending.get_or_insert(if s == "complete" { "done" } else { "impossible" });
                            break;
                        }
                        let g = classify(&a.rows, lane.held(), cfg.button_threshold, cfg.scroll_threshold, cfg.scroll_gain);
                        for line in lane.lines(&g) {
                            let verb = line.split(' ').next().unwrap_or_default();
                            if PRESSES.contains(&verb) {
                                if verb == "scroll" { scrolls += 1 } else { presses += 1 }
                            }
                            if presses > self.max_presses || scrolls > self.max_scrolls {
                                // The screen did not show the effect Dexter
                                // wanted, so it presses again: never without limit.
                                result.detail = format!(
                                    "press limit ({} clicks, {} scrolls) reached",
                                    self.max_presses, self.max_scrolls
                                );
                                ending.get_or_insert("stopped");
                                break;
                            }
                            queue.push_back(line);
                        }
                        if ending.is_some() {
                            break;
                        }
                    }
                    Recv::Idle => break,
                    Recv::Text(_) => return Err("expected a binary message".into()),
                    Recv::Closed(..) => return Err(socket_err("ConnectionClosed")),
                }
            }
            // The decided lines, in order, each through the gate and the client.
            while let Some(line) = queue.pop_front() {
                if (io.should_stop)() {
                    result.status = "stopped".into();
                    result.detail = "interrupted".into();
                    return Ok(());
                }
                if let Some(newest) = (io.newest)().filter(|n| n.seq != seq)
                    && let Err(e) = self.source(&newest)
                {
                    // A frame lit outside the guard: send none of the queued lines.
                    queue.clear();
                    result.status = "error".into();
                    result.detail = format!("frame guard refused a frame mid-run: {}", e.chars().take(200).collect::<String>());
                    return Ok(());
                }
                if !(io.dispatch)(&line) {
                    result.status = "stopped".into();
                    result.detail = format!("command not run: {line}");
                    return Ok(());
                }
                let verb = line.split(' ').next().unwrap_or_default();
                if result.first_press_ms.is_none() && PRESSES.contains(&verb) {
                    result.first_press_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                    if stop_after_press {
                        result.status = "pressed".into();
                        return Ok(());
                    }
                }
            }
            if let Some(e) = ending {
                result.status = e.into();
                return Ok(());
            }
            if (io.should_stop)() {
                result.status = "stopped".into();
                result.detail = "interrupted".into();
                return Ok(());
            }
            if t0.elapsed().as_secs_f64() > self.max_seconds {
                result.status = "timeout".into();
                result.detail = format!("no done after {:.0} s", self.max_seconds);
                return Ok(());
            }
            let fid = frame_now(t0);
            if fid <= last_frame_id {
                let next = (last_frame_id + 1) as f64 / hz - t0.elapsed().as_secs_f64();
                if next > 0.0 {
                    std::thread::sleep(Duration::from_secs_f64(next.min(0.05)));
                }
                continue;
            }
            last_frame_id = fid;
            if let Some(newest) = (io.newest)().filter(|n| n.seq != seq) {
                if (newest.width, newest.height) != (frame.width, frame.height) {
                    // The app crop changed: pending points are in the old frame.
                    result.status = "error".into();
                    result.detail = "frame size changed".into();
                    return Ok(());
                }
                match self.source(&newest) {
                    Ok(i) => img = i,
                    Err(e) => {
                        result.status = "error".into();
                        result.detail =
                            format!("frame guard refused a frame mid-run: {}", e.chars().take(200).collect::<String>());
                        return Ok(());
                    }
                }
                seq = newest.seq;
            }
            while steps.rows.front().is_some_and(|(f, _)| *f <= fid) {
                let (_, row) = steps.rows.pop_front().unwrap_or_default();
                state = [
                    row[0],
                    row[1],
                    if row[2] > cfg.button_threshold { 1.0 } else { 0.0 },
                    if row[3] > cfg.button_threshold { 1.0 } else { 0.0 },
                    if row[4].abs() >= cfg.scroll_threshold { row[4] } else { 0.0 },
                ];
            }
            let request = steps.due(fid);
            if request {
                steps.requested(fid);
                requested_at.insert(fid, Instant::now());
            }
            let cursor = to_px(state[0], state[1], lane.capture);
            let key = (seq, cursor);
            if cached.as_ref().is_none_or(|(k, _)| *k != key) {
                cached = Some((key, self.encode(&img, lane.capture, Some(cursor))));
            }
            let jpeg = &cached.as_ref().map(|(_, j)| j.clone()).unwrap_or_default();
            ws.send_binary(wire::obs(sid, jpeg, &state, fid, fid as f64 / hz, request)).map_err(|e| socket_err(&e))?;
            state[4] = 0.0; // a scroll is reported once
        }
    }
}

/// `pointer_check` (doctor): a status line and a fix, sending no frames.
pub fn pointer_check(cfg: &Config) -> (String, Option<String>) {
    let p = cfg.pointer.trim().to_lowercase();
    if p.is_empty() || p == "off" || p == "none" {
        return ("off (optional: SKYNET_POINTER=dexter and SKYNET_DEXTER_URL=ws://host:port/ws)".into(), None);
    }
    let url = match pointer_url(&cfg.pointer, cfg) {
        Ok(u) => u,
        Err(e) => return (format!("MISCONFIGURED: {e}"), Some(format!("The pointer lane is on but {e}."))),
    };
    let mut probe = match DexterPointer::new(&url) {
        Ok(p) => p,
        Err(e) => return (format!("MISCONFIGURED: {e}"), Some(format!("The pointer lane is on but {e}."))),
    };
    probe.key = cfg.api_key("dexter");
    match probe.probe() {
        Ok(status) => {
            let mut line = format!("{url} ok, {status}");
            if cleartext_remote(&url) {
                line += " (WARNING: ws:// to another host sends app frames unencrypted; use wss:// or an SSH tunnel)";
            }
            (line + ". Frames flow only from a client with a target app.", None)
        }
        Err(e) => (
            format!("NOT REACHABLE: {e}"),
            Some(format!(
                "The pointer lane is on but no dexter-server answers at {url}. Start one (on a Mac: dexter-server \
                 serve --host 127.0.0.1 --port 8770 --device mlx), fix SKYNET_DEXTER_URL, or unset SKYNET_POINTER."
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(x: f64, y: f64, left: [u8; 4], right: f64, scroll: f64) -> Vec<Row> {
        (0..4)
            .map(|i| [x, y, left[i] as f64, if i == 0 { right } else { 0.0 }, if i == 0 { scroll } else { 0.0 }])
            .collect()
    }

    #[test]
    fn msgpack_round_trips_and_packs_like_python() {
        let v = Mp::Map(vec![
            ("type".into(), Mp::Str("x".into())),
            ("n".into(), Mp::Int(-1)),
            ("big".into(), Mp::Int(300)),
            ("f".into(), Mp::Float(0.5)),
            ("b".into(), Mp::Bin(vec![1, 2])),
            ("a".into(), Mp::Array(vec![Mp::Bool(true), Mp::Nil])),
        ]);
        let mut out = vec![];
        pack(&v, &mut out);
        // msgpack.packb({"type": "x", "n": -1, "big": 300, "f": 0.5, "b": b"\x01\x02", "a": [True, None]}, use_bin_type=True)
        let want: Vec<u8> = [
            &[0x86, 0xa4][..], b"type", &[0xa1, b'x', 0xa1, b'n', 0xff, 0xa3], b"big", &[0xcd, 0x01, 0x2c, 0xa1, b'f', 0xcb],
            &0.5f64.to_be_bytes(), &[0xa1, b'b', 0xc4, 2, 1, 2, 0xa1, b'a', 0x92, 0xc3, 0xc0],
        ]
        .concat();
        assert_eq!(out, want);
        assert_eq!(unpack(&out), Ok(v));
        assert!(unpack(b"\xc1not msgpack").is_err());
        assert!(unpack(&[0x81, 0x01, 0x02]).is_err(), "map keys must be strings");
    }

    #[test]
    fn classify_reads_each_dexter_gesture() {
        let c = |r: Vec<Row>, held| classify(&r, held, 0.5, 0.5, 1.0);
        assert_eq!(c(rows(0.2, 0.3, [0; 4], 0.0, 0.0), false).kind, "move");
        assert_eq!(c(rows(0.2, 0.3, [1, 0, 0, 0], 0.0, 0.0), false).kind, "click");
        assert_eq!(c(rows(0.2, 0.3, [1, 0, 1, 0], 0.0, 0.0), false).kind, "double");
        assert_eq!(c(rows(0.2, 0.3, [0; 4], 1.0, 0.0), false).kind, "right");
        let (up, down) = (c(rows(0.2, 0.3, [0; 4], 0.0, 1.0), false), c(rows(0.2, 0.3, [0; 4], 0.0, -1.0), false));
        assert_eq!((up.kind, up.ticks, down.ticks), ("scroll", 1, -1));
        assert_eq!(c(rows(0.2, 0.3, [1; 4], 0.0, 0.0), false).kind, "hold");
        assert_eq!(c(rows(0.2, 0.3, [1; 4], 0.0, 0.0), true).kind, "hold");
        assert_eq!(c(rows(0.2, 0.3, [1, 0, 0, 0], 0.0, 0.0), true).kind, "release");
    }

    #[test]
    fn lane_maps_gestures_to_gated_lines() {
        let g = |kind, x, y, ticks| Gesture { kind, x, y, ticks };
        let mut lane = Lane::new(Rect { x: 50, y: 40, w: 300, h: 200 }, None);
        assert_eq!(lane.lines(&g("move", 0.5, 0.5, 0)), ["move 200 140"]);
        assert!(lane.lines(&g("move", 0.501, 0.5, 0)).is_empty());
        assert_eq!(lane.lines(&g("click", 0.0, 0.0, 0)), ["click 50 40"]);
        assert_eq!(lane.lines(&g("double", 1.0, 1.0, 0)), ["double 349 239"]);
        assert_eq!(lane.lines(&g("right", 0.5, 0.5, 0)), ["click 200 140 right"]);
        assert_eq!(lane.lines(&g("scroll", 0.5, 0.5, 2)), ["scroll 200 140 0 -80"]);
        assert_eq!(lane.lines(&g("scroll", 0.5, 0.5, -1)), ["scroll 200 140 0 40"]);
        assert!(lane.lines(&g("hold", 0.1, 0.1, 0)).is_empty());
        assert!(lane.lines(&g("hold", 0.5, 0.1, 0)).is_empty());
        assert_eq!(lane.lines(&g("release", 0.9, 0.1, 0)), ["drag 80 60 320 60"]);
        assert!(lane.lines(&g("hold", 0.1, 0.1, 0)).is_empty());
        assert_eq!(lane.lines(&g("release", 0.1, 0.1, 0)), ["click 80 60"]);
    }

    #[test]
    fn decode_rejects_malformed_server_messages() {
        let m = |fields: Vec<(&str, Mp)>| message("actions", fields);
        let r = |v: Vec<f64>| Mp::Array(vec![Mp::Array(v.into_iter().map(Mp::Float).collect())]);
        let good = || {
            vec![
                ("session_id", Mp::Str("s1".into())),
                ("rows", r(vec![0.5, 0.5, 0.0, 0.0, 0.0])),
                ("first_frame_id", Mp::Int(3)),
                ("read_frame_id", Mp::Int(1)),
                ("inference_ms", Mp::Float(9.0)),
            ]
        };
        assert!(matches!(wire::decode(&m(good())), Ok(Msg::Actions(a)) if a.rows[0][0] == 0.5));
        let with = |k: &str, v: Mp| {
            let mut f = good();
            f.retain(|(kk, _)| *kk != k);
            f.push((Box::leak(k.to_string().into_boxed_str()), v));
            m(f)
        };
        for bad in [
            with("rows", r(vec![0.5, 0.5, 0.0, 0.0])),
            with("rows", r(vec![f64::NAN, 0.5, 0.0, 0.0, 0.0])),
            with("first_frame_id", Mp::Int(1)),
            with("step_status", Mp::Str("maybe".into())),
            with("step_status", Mp::Array(vec![Mp::Str("complete".into())])),
            with("session_id", Mp::Str("../x".into())),
            with("rows", Mp::Array(vec![Mp::Array(vec![Mp::Bool(true), Mp::Float(0.5), Mp::Int(0), Mp::Int(0), Mp::Int(0)])])),
        ] {
            assert!(wire::decode(&bad).is_err());
        }
        assert!(wire::decode(b"\xc1not msgpack").is_err());
        assert!(wire::decode(&message("shell", vec![("cmd", Mp::Str("rm".into()))])).is_err());
    }

    #[test]
    fn urls_and_config() {
        let cfg = Config { dexter_url: "ws://127.0.0.1:8770/ws".into(), ..Default::default() };
        assert_eq!(pointer_url("dexter", &cfg).unwrap(), "ws://127.0.0.1:8770/ws");
        assert_eq!(pointer_url("dexter:wss://gpu.example:443/ws", &cfg).unwrap(), "wss://gpu.example:443/ws");
        for bad in ["dexter:http://x/ws", "dexter:ws://x/other", "dexter:ws://x/ws?a=1", "other"] {
            assert!(pointer_url(bad, &cfg).is_err(), "{bad}");
        }
        assert!(pointer_url("dexter", &Config::default()).is_err());
        assert!(get_pointer("", &cfg).unwrap().is_none() && get_pointer("off", &cfg).unwrap().is_none());
        assert!(cleartext_remote("ws://10.0.0.5:8765/ws") && !cleartext_remote("ws://127.0.0.1:8770/ws"));
        assert!(!cleartext_remote("wss://gpu.example/ws") && cleartext_remote("ws://gpu.local:8765/ws"));
        for local in ["ws://127.0.0.2:8770/ws", "ws://localhost:8770/ws", "ws://[::1]:8770/ws"] {
            assert!(!cleartext_remote(local) && pointer_url(&format!("dexter:{local}"), &cfg).is_ok(), "{local}");
        }
        assert!(pointer_url("dexter:ws://10.0.0.5:8765/ws", &cfg).unwrap_err().contains("unencrypted"));
        let open = Config { dexter_allow_cleartext: true, ..cfg.clone() };
        assert!(pointer_url("dexter:ws://10.0.0.5:8765/ws", &open).is_ok());
        let at = '@';
        for url in [
            format!("http://user:hunter2{at}gpu.example/ws"),
            format!("wss://user:hunter2{at}gpu.example/ws"),
            format!("user:hunter2{at}gpu.example/ws"),
            format!("ftp://hunter2{at}gpu.example"),
            format!("ws://hunter2{at}gpu.example:99999/ws"),
            "ws://[hunter2/ws".to_string(),
            "http://hunter2.example/ws".to_string(),
        ] {
            let e = check_url(&url).unwrap_err();
            assert!(!e.contains("hunter2"), "{url}: {e}");
            let (line, fix) = pointer_check(&Config { pointer: format!("dexter:{url}"), ..Default::default() });
            assert!(!line.contains("hunter2") && !fix.unwrap_or_default().contains("hunter2"));
        }
        let (line, fix) = pointer_check(&Config::default());
        assert!(line.starts_with("off") && fix.is_none());
        let (line, fix) = pointer_check(&Config { pointer: "dexter".into(), ..Default::default() });
        assert!(line.contains("MISCONFIGURED") && fix.unwrap().contains("SKYNET_DEXTER_URL"));
        assert!(guard_box(&Config { pointer_guard_box: "1,2,x".into(), ..Default::default() }).is_err());
    }
}
