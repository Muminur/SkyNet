//! Wayland backends over xdg-desktop-portal (Linux only): ScreenCast capture
//! (frames from PipeWire), RemoteDesktop input for drive mode, and the
//! GlobalShortcuts stop shortcut.
//!
//! Never run on a real desktop by its author. In CI a whole screen is shared
//! from a headless Mutter (`tests/wayland_e2e.rs`), and the stop shortcut and the
//! ScreenCast calls run against a stand-in portal (`tests/portal_e2e.rs`,
//! `tests/screencast_bus_e2e.rs`); RemoteDesktop input is only compiled.
//! Needs a portal backend (GNOME, KDE, wlroots, Hyprland) and, for frames,
//! the `pipewire` feature.

use std::collections::HashMap;
use std::pin::Pin;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures_core::Stream as MessageSource;
use skynet_client_core::backend::{Capture, Frame, Input};
use skynet_client_core::plan::PlannedEvent;
use skynet_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use skynet_client_core::protocol::{DisplayInfo, Mode};
use zbus::proxy::CacheProperties;
use zbus::{Connection, MessageStream, ObjectPath, OwnedFd, OwnedObjectPath, OwnedVariant, Variant, block_on};

use crate::input::{self, Op};
use crate::keysyms;
use crate::monitor;
use crate::pixels::{self, Canvas, Encoder};
use crate::portal::{self, DESTINATION, OBJECT, SessionEvent, Sharing, Stream};

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("portal: {err}")
}

/// Wait for the next message; None once the connection is closed. Any thread
/// may wait: zbus reads the connection on a thread of its own while the one
/// that opened it is busy elsewhere.
fn next<S: MessageSource + Unpin>(messages: &mut S) -> Option<S::Item> {
    block_on(std::future::poll_fn(|cx| Pin::new(&mut *messages).poll_next(cx)))
}

type Options<'a> = HashMap<&'a str, Variant<'a>>;

/// One portal session on the session bus (closed when dropped).
pub struct Portal {
    conn: Connection,
    tokens: u32,
}

/// A portal method call itself (not the user's answer) must not hang.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a Response may take: the user may be looking at a picker.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the first frame may take once sharing has started.
const FIRST_FRAME: Duration = Duration::from_secs(10);

impl Portal {
    pub fn connect() -> Result<Portal, String> {
        let conn = block_on(
            zbus::connection::Builder::session()
                .method_timeout(CALL_TIMEOUT)
                .build(),
        )
        .map_err(e)?;
        Ok(Portal { conn, tokens: 0 })
    }

    fn token(&mut self) -> String {
        self.tokens += 1;
        format!("skynet_{}_{}", std::process::id(), self.tokens)
    }

    /// Call a portal method that answers through a Request object, and wait
    /// for its Response (the user may be looking at a dialog).
    fn request<B>(
        &self,
        iface: &str,
        method: &str,
        token: &str,
        body: &B,
    ) -> Result<HashMap<String, OwnedVariant>, String>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        let unique = self
            .conn
            .unique_name()
            .ok_or("no unique name on the session bus")?
            .to_string();
        let path = portal::request_path(&unique, token);
        let proxy = block_on(
            zbus::proxy::Builder::<zbus::Proxy>::new(&self.conn)
                .destination(DESTINATION)
                .path(path)
                .interface("org.freedesktop.portal.Request")
                .cache_properties(CacheProperties::No)
                .build(),
        )
        .map_err(e)?;
        // Subscribe before the call so the Response can not be missed; wait
        // for it on a helper thread so a portal that never answers times out.
        let mut responses = block_on(proxy.receive_signal("Response")).map_err(e)?;
        let (answer, answered) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("skynet-portal-response".into())
            .spawn(move || {
                let _ = answer.send(next(&mut responses));
            })
            .map_err(|err| format!("portal thread: {err}"))?;
        block_on(self.conn.call_method(Some(DESTINATION), OBJECT, Some(iface), method, body)).map_err(e)?;
        let msg = match answered.recv_timeout(RESPONSE_TIMEOUT) {
            Ok(Some(msg)) => msg,
            Ok(None) => return Err("the portal went away".into()),
            Err(_) => {
                return Err(format!(
                    "the portal did not answer {method} within {} s",
                    RESPONSE_TIMEOUT.as_secs()
                ));
            }
        };
        let (code, results): (u32, HashMap<String, OwnedVariant>) = msg.body().deserialize().map_err(e)?;
        portal::response(code)?;
        Ok(results)
    }

    fn session_handle(results: &HashMap<String, OwnedVariant>) -> Result<OwnedObjectPath, String> {
        let v = results.get("session_handle").ok_or("no session handle")?;
        let s: String = match &**v {
            Variant::Str(s) => s.to_string(),
            Variant::ObjectPath(p) => p.to_string(),
            _ => return Err("bad session handle".into()),
        };
        OwnedObjectPath::try_from(s).map_err(e)
    }

    fn create_session(&mut self, iface: &str) -> Result<OwnedObjectPath, String> {
        let token = self.token();
        let session_token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Variant::from(token.as_str()));
        o.insert("session_handle_token", Variant::from(session_token.as_str()));
        let r = self.request(iface, "CreateSession", &token, &(o,))?;
        Self::session_handle(&r)
    }

    /// Everything that arrives on this connection from now on, with the
    /// signals that tell the end of `session` among it ([`read_event`]). Read
    /// it soon: what is not read queues up.
    fn watch(&self, session: &OwnedObjectPath) -> Result<MessageStream, String> {
        let messages = MessageStream::from(&self.conn);
        for rule in portal::match_rules(session.as_str()) {
            block_on(self.conn.call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "AddMatch",
                &(rule.as_str(),),
            ))
            .map_err(e)?;
        }
        Ok(messages)
    }

    /// Start a screencast (and, for drive mode, remote input in the same
    /// session). Shows the compositor's picker.
    pub fn start(mut self, private: bool, remote: bool) -> Result<PortalSession, String> {
        const SC: &str = "org.freedesktop.portal.ScreenCast";
        const RD: &str = "org.freedesktop.portal.RemoteDesktop";
        let session = self.create_session(if remote { RD } else { SC })?;
        // From here on, so no end of the session is missed.
        let messages = self.watch(&session)?;
        let handle = ObjectPath::from(&session);
        if remote {
            let token = self.token();
            let mut o = Options::new();
            o.insert("handle_token", Variant::from(token.as_str()));
            o.insert("types", Variant::from(portal::DEVICE_KEYBOARD | portal::DEVICE_POINTER));
            self.request(RD, "SelectDevices", &token, &(&handle, o))?;
        }
        let token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Variant::from(token.as_str()));
        o.insert("types", Variant::from(portal::source_type(private)));
        o.insert("multiple", Variant::from(false));
        o.insert("cursor_mode", Variant::from(portal::CURSOR_EMBEDDED));
        if self.request(SC, "SelectSources", &token, &(&handle, o)).is_err() {
            // Some backends do not offer an embedded cursor: ask without it.
            let token = self.token();
            let mut o = Options::new();
            o.insert("handle_token", Variant::from(token.as_str()));
            o.insert("types", Variant::from(portal::source_type(private)));
            o.insert("multiple", Variant::from(false));
            self.request(SC, "SelectSources", &token, &(&handle, o))?;
        }
        let token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Variant::from(token.as_str()));
        let results = self.request(if remote { RD } else { SC }, "Start", &token, &(&handle, "", o))?;
        let streams = results.get("streams").map(|v| parse_streams(v)).unwrap_or_default();
        let stream = streams.into_iter().next().ok_or("the portal started no stream")?;
        if private && stream.source_type.is_some_and(|t| t != portal::SOURCE_WINDOW) {
            return Err("Private mode needs a window, and a whole screen was picked".into());
        }
        let fd: OwnedFd = block_on(self.conn.call_method(
            Some(DESTINATION),
            OBJECT,
            Some(SC),
            "OpenPipeWireRemote",
            &(&handle, Options::new()),
        ))
        .map_err(e)?
        .body()
        .deserialize()
        .map_err(e)?;
        Ok(PortalSession {
            conn: self.conn,
            handle: session,
            stream,
            fd: Some(fd),
            messages: Some(messages),
        })
    }
}

/// What `msg` tells about a portal session, handed to `with`; None for
/// anything else that arrives (replies, other signals).
fn read_event<T>(msg: &zbus::Message, with: impl FnOnce(SessionEvent) -> T) -> Option<T> {
    let header = msg.header();
    let body = msg.body();
    match (header.interface()?.as_str(), header.member()?.as_str()) {
        ("org.freedesktop.portal.Session", "Closed") => Some(with(SessionEvent::Closed {
            session: header.path()?.as_str(),
        })),
        ("org.freedesktop.DBus", "NameOwnerChanged") => {
            let (name, _old, _new) = body.deserialize::<(String, String, String)>().ok()?;
            Some(with(SessionEvent::OwnerChanged { name: &name }))
        }
        ("org.freedesktop.portal.GlobalShortcuts", "Activated") => {
            let read = body.deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedVariant>)>();
            Some(with(match &read {
                Ok((session, id, _ts, _o)) => SessionEvent::Activated {
                    session: session.as_str(),
                    id,
                },
                Err(_) => SessionEvent::UnreadKeys,
            }))
        }
        _ => None,
    }
}

fn parse_streams(v: &Variant) -> Vec<Stream> {
    let v = if let Variant::Variant(inner) = v { &**inner } else { v };
    let Variant::Array(items) = v else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter() {
        let item = if let Variant::Variant(inner) = item { &**inner } else { item };
        let Variant::Structure(s) = item else { continue };
        let (Some(Variant::U32(node)), Some(Variant::Dict(props))) = (s.fields().first(), s.fields().get(1)) else {
            continue;
        };
        let mut stream = Stream {
            node: *node,
            ..Default::default()
        };
        for (k, val) in props.iter() {
            let val = if let Variant::Variant(inner) = val { &**inner } else { val };
            let pair = |v: &Variant| match v {
                Variant::Structure(p) => match p.fields() {
                    [Variant::I32(a), Variant::I32(b)] => Some([*a, *b]),
                    _ => None,
                },
                _ => None,
            };
            match (k, val) {
                (Variant::Str(k), v) if k.as_str() == "position" => stream.position = pair(v),
                (Variant::Str(k), v) if k.as_str() == "size" => stream.size = pair(v),
                (Variant::Str(k), Variant::U32(t)) if k.as_str() == "source_type" => stream.source_type = Some(*t),
                _ => {}
            }
        }
        out.push(stream);
    }
    out
}

/// BindShortcuts results: `shortcuts` is `a(sa{sv})`; each id with its
/// `trigger_description` (empty when the compositor gives none).
fn parse_shortcuts(v: &Variant) -> Vec<(String, String)> {
    let v = if let Variant::Variant(inner) = v { &**inner } else { v };
    let Variant::Array(items) = v else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter() {
        let item = if let Variant::Variant(inner) = item { &**inner } else { item };
        let Variant::Structure(s) = item else { continue };
        let (Some(Variant::Str(id)), Some(Variant::Dict(props))) = (s.fields().first(), s.fields().get(1)) else {
            continue;
        };
        let mut trigger = String::new();
        for (k, val) in props.iter() {
            let val = if let Variant::Variant(inner) = val { &**inner } else { val };
            if let (Variant::Str(k), Variant::Str(t)) = (k, val)
                && k.as_str() == "trigger_description"
            {
                trigger = t.to_string();
            }
        }
        out.push((id.to_string(), trigger));
    }
    out
}

/// A started screencast (and remote desktop) session.
pub struct PortalSession {
    conn: Connection,
    handle: OwnedObjectPath,
    pub stream: Stream,
    /// The PipeWire remote; taken by the frame source.
    pub fd: Option<OwnedFd>,
    /// Taken by [`PortalSession::end_with`].
    messages: Option<MessageStream>,
}

impl PortalSession {
    /// End `sharing` when this session ends: the user stopped sharing, the
    /// compositor closed it, or the portal or the bus went away. Watched from
    /// a thread of its own for as long as the client runs.
    pub fn end_with(&mut self, sharing: Sharing) -> Result<(), String> {
        let mut messages = self.messages.take().ok_or("the session is watched already")?;
        let ours = self.handle.to_string();
        std::thread::Builder::new()
            .name("skynet-sharing".into())
            .spawn(move || {
                while let Some(Ok(msg)) = next(&mut messages) {
                    if let Some(why) = read_event(&msg, |event| portal::session_over(event, &ours)).flatten() {
                        return sharing.end(why);
                    }
                }
                sharing.end("the connection to the desktop was lost");
            })
            .map_err(|err| format!("sharing thread: {err}"))?;
        Ok(())
    }

    fn notify<B>(&self, method: &str, body: &B) -> Result<(), String>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        block_on(self.conn.call_method(
            Some(DESTINATION),
            OBJECT,
            Some("org.freedesktop.portal.RemoteDesktop"),
            method,
            body,
        ))
        .map(|_| ())
        .map_err(e)
    }
}

impl Drop for PortalSession {
    fn drop(&mut self) {
        let _ = block_on(self.conn.call_method(
            Some(DESTINATION),
            &self.handle,
            Some("org.freedesktop.portal.Session"),
            "Close",
            &(),
        ));
    }
}

// ------------------------------------------------------------------ frames

/// What fills a [`Sharing`]; dropped with the capture, which ends the stream.
pub trait FrameSource {
    fn sharing(&self) -> Sharing;
}

/// Capture over a portal stream.
pub struct PortalCapture {
    session: Rc<PortalSession>,
    sharing: Sharing,
    _frames: Box<dyn FrameSource>,
    /// Private mode: the app instance the user picked the window for.
    target: Option<TargetBinding>,
    encoder: Encoder,
}

impl PortalCapture {
    pub fn new(session: Rc<PortalSession>, frames: Box<dyn FrameSource>, target: Option<TargetBinding>) -> Self {
        PortalCapture {
            session,
            sharing: frames.sharing(),
            _frames: frames,
            target,
            encoder: Encoder::default(),
        }
    }

    /// Wait for the first picture, so the session starts with a screen of a
    /// known size.
    pub fn wait_first_frame(&self) -> Result<(), String> {
        let start = Instant::now();
        portal::wait_first_frame(&self.sharing, FIRST_FRAME, || start.elapsed(), || {
            std::thread::sleep(Duration::from_millis(20))
        })
    }

    fn frame_size(&self) -> Option<[u32; 2]> {
        self.sharing.size()
    }

    fn bounds(&self) -> Option<[f64; 4]> {
        let b = self.session.stream.bounds(self.frame_size())?;
        // A window stream is its own display: origin at 0,0.
        Some(if self.target.is_some() {
            [0.0, 0.0, b[2], b[3]]
        } else {
            b
        })
    }
}

impl Capture for PortalCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        let Some(b) = self.bounds() else { return Vec::new() };
        let scale = self.frame_size().map(|f| f[0] as f64 / b[2]).unwrap_or(1.0);
        vec![DisplayInfo {
            id: 1,
            width_pt: b[2],
            height_pt: b[3],
            scale,
            origin: [b[0], b[1]],
        }]
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == 1).then(|| self.bounds()).flatten()
    }

    fn windows(&self) -> Vec<WindowInfo> {
        match self.target {
            Some(t) => portal::private_window(&self.session.stream, t, self.frame_size()),
            None => Vec::new(),
        }
    }

    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let f = self.sharing.frame()?;
        let bounds = self.bounds().ok_or("unknown stream size")?;
        let rgb = pixels::to_rgb(&f.data, f.width, f.height, f.stride, f.format)?;
        let full = Canvas {
            width: f.width,
            height: f.height,
            rgb,
        };
        // The plan's region in buffer pixels (HiDPI buffers are larger than points).
        let region = [
            plan.region[0] - bounds[0],
            plan.region[1] - bounds[1],
            plan.region[2],
            plan.region[3],
        ];
        let r = pixels::to_canvas(region, [0.0, 0.0, bounds[2], bounds[3]], [f.width, f.height]);
        let canvas = if r == [0, 0, full.width as i64, full.height as i64] {
            full
        } else {
            let mut canvas = Canvas::black(r[2].max(1) as u32, r[3].max(1) as u32);
            canvas.paste(&full.rgb, full.width, full.height, -r[0], -r[1], [0, 0, r[2], r[3]]);
            canvas
        };
        let owner = match (plan.keep.is_some(), self.target) {
            (false, _) => None,
            // The compositor streams only the picked window.
            (true, Some(t)) if self.session.stream.source_type == Some(portal::SOURCE_WINDOW) => Some(t),
            (true, _) => return Err("Private mode without a window stream".into()),
        };
        self.encoder.frame(canvas, owner)
    }
}

// ------------------------------------------------------------------ drive-mode input

/// RemoteDesktop portal input for drive mode (the user allowed it in the
/// compositor's dialog).
pub struct RemoteInput {
    session: Rc<PortalSession>,
}

impl RemoteInput {
    pub fn new(session: Rc<PortalSession>) -> Self {
        RemoteInput { session }
    }
}

impl Input for RemoteInput {
    fn name(&self) -> &'static str {
        "portal-remote-desktop"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if mode != Mode::Drive {
            return input::ElementsOnly.post(events, mode, target);
        }
        let s = &self.session;
        let handle = ObjectPath::from(&s.handle);
        let origin = s.stream.position.unwrap_or([0, 0]);
        for op in input::ops(events)? {
            match op {
                Op::Motion { x, y } => s.notify(
                    "NotifyPointerMotionAbsolute",
                    &(
                        &handle,
                        Options::new(),
                        s.stream.node,
                        x - origin[0] as f64,
                        y - origin[1] as f64,
                    ),
                )?,
                Op::Button { button, press } => s.notify(
                    "NotifyPointerButton",
                    &(&handle, Options::new(), keysyms::evdev_button(button), press as u32),
                )?,
                Op::Scroll { x_button, count } => {
                    let axis: u32 = if x_button >= 6 { 1 } else { 0 };
                    let steps = if x_button == 4 || x_button == 6 {
                        -(count as i32)
                    } else {
                        count as i32
                    };
                    s.notify("NotifyPointerAxisDiscrete", &(&handle, Options::new(), axis, steps))?
                }
                Op::Key { keysym, press } => s.notify(
                    "NotifyKeyboardKeysym",
                    &(&handle, Options::new(), keysym as i32, press as u32),
                )?,
                Op::Sleep { ms } => std::thread::sleep(std::time::Duration::from_millis(ms)),
            }
        }
        Ok("hid-events")
    }
}

// ------------------------------------------------------------------ stop shortcut

/// Bind the stop shortcut through the GlobalShortcuts portal and report its
/// activations from a thread. Fails when the portal backend lacks it. The end
/// of its session is reported as a stop: the shortcut would be dead.
pub fn start_shortcut_monitor(tx: monitor::SignalSender) -> Result<(), String> {
    const GS: &str = "org.freedesktop.portal.GlobalShortcuts";
    let mut p = Portal::connect()?;
    let session = p.create_session(GS)?;
    // Before the bind, so neither an activation nor an end is missed.
    let mut messages = p.watch(&session)?;
    let token = p.token();
    let mut o = Options::new();
    o.insert("handle_token", Variant::from(token.as_str()));
    let mut props: HashMap<&str, Variant> = HashMap::new();
    props.insert("description", Variant::from("Stop SkyNet (everything it is doing)"));
    props.insert("preferred_trigger", Variant::from(monitor::STOP_SHORTCUT_TRIGGER));
    let shortcuts = vec![(monitor::STOP_SHORTCUT_ID, props)];
    let results = p.request(
        GS,
        "BindShortcuts",
        &token,
        &(ObjectPath::from(&session), shortcuts, "", o),
    )?;
    // Only a shortcut the compositor bound to real keys can stop the agent.
    let bound = results.get("shortcuts").map(|v| parse_shortcuts(v)).unwrap_or_default();
    monitor::bound_trigger(&bound)?;
    std::thread::Builder::new()
        .name("skynet-stop-shortcut".into())
        .spawn(move || {
            let _keep = p;
            // Returning drops `tx`, which is a stop too.
            while let Some(Ok(msg)) = next(&mut messages) {
                let signal = read_event(&msg, |event| portal::shortcut_signal(event, session.as_str())).flatten();
                if let Some(signal) = signal
                    && tx.send(signal).is_err()
                {
                    return; // the session ended
                }
            }
        })
        .map_err(|err| format!("shortcut thread: {err}"))?;
    Ok(())
}
