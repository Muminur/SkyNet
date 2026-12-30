//! xdg-desktop-portal rules for Wayland, pure so they are tested on any OS.
//! The D-Bus calls are in `portal_dbus` (Linux only).
//!
//! - ScreenCast: full screen is a monitor source; Private mode a window
//!   source, so the compositor streams that one window and nothing else.
//!   The user picks the source in the compositor's dialog.
//! - RemoteDesktop (drive mode): keyboard and pointer, in the same session
//!   as the screencast so absolute pointer positions map to the stream.
//! - GlobalShortcuts: the stop shortcut (see `monitor`).
//! - A session ends when the portal closes it, or when the portal's service
//!   goes away: then the shortcut no longer works, and no new picture comes.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use skynet_client_core::privacy::{TargetBinding, WindowInfo};
use skynet_client_core::runner::SHARING_ENDED;

use crate::monitor::{self, Signal};
use crate::pixels::PixelFormat;

pub const DESTINATION: &str = "org.freedesktop.portal.Desktop";
pub const OBJECT: &str = "/org/freedesktop/portal/desktop";

/// ScreenCast source types.
pub const SOURCE_MONITOR: u32 = 1;
pub const SOURCE_WINDOW: u32 = 2;
/// RemoteDesktop device types.
pub const DEVICE_KEYBOARD: u32 = 1;
pub const DEVICE_POINTER: u32 = 2;
/// ScreenCast cursor mode: drawn into the frames (so the model sees it).
pub const CURSOR_EMBEDDED: u32 = 2;

pub fn source_type(private: bool) -> u32 {
    if private { SOURCE_WINDOW } else { SOURCE_MONITOR }
}

/// The Request object a portal call will answer on: the sender's unique
/// name without ':' and with '.' as '_', then the handle token.
pub fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{OBJECT}/request/{sender}/{token}")
}

/// Request.Response codes.
pub fn response(code: u32) -> Result<(), String> {
    match code {
        0 => Ok(()),
        1 => Err("the user cancelled the portal dialog".into()),
        _ => Err("the portal request failed".into()),
    }
}

/// One PipeWire stream the portal started.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stream {
    pub node: u32,
    /// Position in the compositor's logical space (monitor sources).
    pub position: Option<[i32; 2]>,
    pub size: Option<[i32; 2]>,
    pub source_type: Option<u32>,
}

impl Stream {
    /// `[x, y, w, h]` in logical points, from the stream properties (or the
    /// frame size when the compositor gives none).
    pub fn bounds(&self, frame: Option<[u32; 2]>) -> Option<[f64; 4]> {
        let [x, y] = self.position.unwrap_or([0, 0]);
        let [w, h] = match (self.size, frame) {
            (Some(s), _) => s,
            (None, Some(f)) => [f[0] as i32, f[1] as i32],
            (None, None) => return None,
        };
        (w > 0 && h > 0).then_some([x as f64, y as f64, w as f64, h as f64])
    }
}

/// The window list a Wayland session can offer: in Private mode the one
/// window the user picked for the target, filling the stream. Wayland does
/// not say which process owns that window; the binding is the user's pick.
pub fn private_window(stream: &Stream, target: TargetBinding, frame: Option<[u32; 2]>) -> Vec<WindowInfo> {
    match (stream.source_type, stream.bounds(frame)) {
        (Some(SOURCE_WINDOW), Some(b)) => vec![WindowInfo {
            owner: target,
            rect: [0.0, 0.0, b[2], b[3]],
            on_screen: true,
        }],
        _ => Vec::new(),
    }
}

// ------------------------------------------------------------------ the end of a session

/// What the portal and the bus tell about a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEvent<'a> {
    /// Session.Closed: the user stopped sharing, or the compositor ended it.
    Closed { session: &'a str },
    /// NameOwnerChanged: the service behind `name` started, went or was
    /// replaced. The connection to the bus stays open, and a new service
    /// knows nothing of the old one's sessions.
    OwnerChanged { name: &'a str },
    /// GlobalShortcuts.Activated.
    Activated { session: &'a str, id: &'a str },
    /// An Activated that cannot be read: keys were pressed, not known which.
    UnreadKeys,
}

/// Why the session `ours` is over, when `event` means that it is.
pub fn session_over(event: SessionEvent, ours: &str) -> Option<&'static str> {
    match event {
        SessionEvent::Closed { session } => (session == ours).then_some("you or the desktop stopped the sharing"),
        SessionEvent::OwnerChanged { name } => {
            (name == DESTINATION).then_some("the desktop's portal service quit or restarted")
        }
        SessionEvent::Activated { .. } | SessionEvent::UnreadKeys => None,
    }
}

/// What `event` means to the stop shortcut bound in the session `ours`: its
/// keys, and the end of the session (nothing would hear the keys any more),
/// both stop the agent.
pub fn shortcut_signal(event: SessionEvent, ours: &str) -> Option<Signal> {
    match event {
        SessionEvent::Activated { session, id } if session == ours => monitor::shortcut_activated(id),
        SessionEvent::UnreadKeys => Some(Signal::Stop), // rather once too often
        other => session_over(other, ours).map(|_| Signal::Stop),
    }
}

/// The D-Bus match rules for the events above.
pub fn match_rules(session: &str) -> [String; 3] {
    [
        format!(
            "type='signal',sender='{DESTINATION}',interface='org.freedesktop.portal.Session',member='Closed',path='{session}'"
        ),
        format!(
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{DESTINATION}'"
        ),
        format!(
            "type='signal',sender='{DESTINATION}',interface='org.freedesktop.portal.GlobalShortcuts',member='Activated'"
        ),
    ]
}

// ------------------------------------------------------------------ the shared picture

/// One frame as PipeWire delivered it.
#[derive(Debug, Clone, PartialEq)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

/// The states of a PipeWire stream (pw_stream_state).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState {
    Error,
    Unconnected,
    Connecting,
    Paused,
    Streaming,
}

/// Whether a stream that changed to `state` gives no picture any more. Paused
/// is no end: a compositor pauses a stream while nothing moves or the format
/// changes. A stream only changes to Unconnected after it was connected.
pub fn stream_over(state: StreamState) -> bool {
    matches!(state, StreamState::Error | StreamState::Unconnected)
}

#[derive(Debug, Default)]
struct Feed {
    frame: Option<Arc<RawFrame>>,
    /// The size of the last frame, kept when the sharing ends.
    size: Option<[u32; 2]>,
    /// Why there is no picture any more.
    ended: Option<String>,
}

/// The newest frame of a shared screen, between the threads that fill it and
/// the capture that reads it. Once the sharing ends the frame is gone for
/// good: it would show a screen the user no longer shares. The age of a frame
/// says nothing, since a screen where nothing moves sends no new ones.
#[derive(Debug, Clone, Default)]
pub struct Sharing(Arc<Mutex<Feed>>);

impl Sharing {
    fn feed(&self) -> MutexGuard<'_, Feed> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn put(&self, frame: RawFrame) {
        let mut feed = self.feed();
        if feed.ended.is_none() {
            feed.size = Some([frame.width, frame.height]);
            feed.frame = Some(Arc::new(frame));
        }
    }

    /// The sharing is over; the first reason stays.
    pub fn end(&self, why: &str) {
        let mut feed = self.feed();
        feed.frame = None;
        feed.ended.get_or_insert_with(|| why.to_string());
    }

    pub fn stream_changed(&self, state: StreamState, why: &str) {
        if stream_over(state) {
            self.end(why);
        }
    }

    pub fn latest(&self) -> Option<Arc<RawFrame>> {
        self.feed().frame.clone()
    }

    pub fn ended(&self) -> Option<String> {
        self.feed().ended.clone()
    }

    /// The newest frame, or why there is none.
    pub fn frame(&self) -> Result<Arc<RawFrame>, String> {
        if let Some(why) = self.ended() {
            return Err(format!("{SHARING_ENDED}: {why}"));
        }
        self.latest().ok_or("no frame from the compositor yet".into())
    }

    /// The size of the newest frame. After the end it is never None: the
    /// session asks for a screen's bounds before it asks for its picture, and
    /// must get as far as the error that says why there is none.
    pub fn size(&self) -> Option<[u32; 2]> {
        let feed = self.feed();
        feed.size.or(feed.ended.is_some().then_some([1, 1]))
    }
}

/// Wait for the first frame, `limit` at most. The compositor sends one when
/// the stream starts, a moment after the user picked what to share.
pub fn wait_first_frame(
    sharing: &Sharing,
    limit: Duration,
    mut elapsed: impl FnMut() -> Duration,
    mut pause: impl FnMut(),
) -> Result<(), String> {
    loop {
        if sharing.latest().is_some() {
            return Ok(());
        }
        if let Some(why) = sharing.ended() {
            return Err(format!("the shared screen gave no picture: {why}"));
        }
        if elapsed() >= limit {
            return Err(format!("the shared screen gave no picture within {} s", limit.as_secs()));
        }
        pause();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::STOP_SHORTCUT_ID;

    #[test]
    fn the_stop_shortcut_stops_the_agent_when_the_portal_drops_it() {
        let ours = "/org/freedesktop/portal/desktop/session/1_42/s";
        let other = "/org/freedesktop/portal/desktop/session/1_43/s";
        let signal = |e| shortcut_signal(e, ours);
        let id = STOP_SHORTCUT_ID;
        assert_eq!(signal(SessionEvent::Activated { session: ours, id }), Some(Signal::Stop));
        assert_eq!(signal(SessionEvent::Activated { session: other, id }), None);
        assert_eq!(signal(SessionEvent::Activated { session: ours, id: "x" }), None);
        assert_eq!(signal(SessionEvent::UnreadKeys), Some(Signal::Stop));
        assert_eq!(session_over(SessionEvent::UnreadKeys, ours), None);
        // The session closed, or the portal's service restarted.
        assert_eq!(signal(SessionEvent::Closed { session: ours }), Some(Signal::Stop));
        assert_eq!(signal(SessionEvent::Closed { session: other }), None);
        assert_eq!(signal(SessionEvent::OwnerChanged { name: DESTINATION }), Some(Signal::Stop));
        assert_eq!(signal(SessionEvent::OwnerChanged { name: "org.example.App" }), None);
        // The same end for a shared screen; its keys are none of its business.
        let closed = session_over(SessionEvent::Closed { session: ours }, ours).unwrap();
        let restarted = session_over(SessionEvent::OwnerChanged { name: DESTINATION }, ours).unwrap();
        assert!(closed.contains("stopped the sharing") && restarted.contains("portal"), "told apart");
        assert_eq!(session_over(SessionEvent::Activated { session: ours, id }, ours), None);
        let rules = match_rules(ours);
        assert!(rules[0].contains("member='Closed'") && rules[0].ends_with(&format!("path='{ours}'")));
        assert!(rules[1].contains("NameOwnerChanged") && rules[1].ends_with("arg0='org.freedesktop.portal.Desktop'"));
        assert!(rules[2].contains("member='Activated'"));
    }

    fn frame(width: u32) -> RawFrame {
        RawFrame {
            width,
            height: 1,
            stride: width as usize * 4,
            format: PixelFormat::BGRX,
            data: vec![7; width as usize * 4],
        }
    }

    #[test]
    fn no_picture_is_left_once_the_sharing_ends() {
        for state in [StreamState::Error, StreamState::Unconnected] {
            let s = Sharing::default();
            assert_eq!((s.latest(), s.size()), (None, None));
            s.put(frame(2));
            for state in [StreamState::Connecting, StreamState::Paused, StreamState::Streaming] {
                s.stream_changed(state, "x");
            }
            assert_eq!(s.latest().unwrap().width, 2, "a stream that pauses keeps its picture");
            s.stream_changed(state, "the stream ended");
            assert_eq!((s.latest(), s.ended().as_deref()), (None, Some("the stream ended")));
            // A frame still under way does not bring it back.
            s.put(frame(3));
            s.end("later");
            assert_eq!((s.latest(), s.ended().as_deref()), (None, Some("the stream ended")));
            assert_eq!(s.size(), Some([2, 1]), "the bounds stay");
        }
        let s = Sharing::default();
        assert!(s.frame().unwrap_err().contains("no frame"), "one may still come");
        s.end("closed");
        let e = s.frame().unwrap_err();
        assert!(e.starts_with(SHARING_ENDED) && e.ends_with(": closed"), "{e}");
        assert_eq!(s.size(), Some([1, 1]), "also without any frame before");
    }

    #[test]
    fn the_first_frame_is_waited_for_within_a_limit() {
        let limit = Duration::from_secs(10);
        let clock = std::cell::Cell::new(0);
        let elapsed = || Duration::from_secs(clock.get());
        let s = Sharing::default();
        let late = s.clone();
        let pause = || {
            clock.set(clock.get() + 1);
            if clock.get() == 4 {
                late.put(frame(2));
            }
        };
        assert_eq!(wait_first_frame(&s, limit, elapsed, pause), Ok(()));
        assert_eq!(clock.get(), 4);

        clock.set(0);
        let tick = || clock.set(clock.get() + 1);
        let e = wait_first_frame(&Sharing::default(), limit, elapsed, tick).unwrap_err();
        assert!(e.contains("within 10 s"), "{e}");
        assert_eq!(clock.get(), 10);

        let s = Sharing::default();
        s.end("no more input formats");
        let e = wait_first_frame(&s, limit, elapsed, || panic!("over already")).unwrap_err();
        assert!(e.contains("no more input formats"), "{e}");
    }

    #[test]
    fn paths_codes_and_streams() {
        assert_eq!(
            request_path(":1.42", "ff_1"),
            "/org/freedesktop/portal/desktop/request/1_42/ff_1"
        );
        assert!(response(0).is_ok());
        assert!(response(1).unwrap_err().contains("cancelled"));
        assert!(response(2).is_err());
        assert_eq!(source_type(true), SOURCE_WINDOW);
        let monitor = Stream {
            node: 40,
            position: Some([1920, 0]),
            size: Some([2560, 1440]),
            source_type: Some(SOURCE_MONITOR),
        };
        assert_eq!(monitor.bounds(None), Some([1920.0, 0.0, 2560.0, 1440.0]));
        let t = TargetBinding { pid: 5, start_time: 6 };
        assert!(
            private_window(&monitor, t, None).is_empty(),
            "a monitor stream is never a Private-mode window"
        );
        let window = Stream {
            node: 41,
            position: None,
            size: None,
            source_type: Some(SOURCE_WINDOW),
        };
        assert_eq!(window.bounds(None), None);
        let w = private_window(&window, t, Some([800, 600]));
        assert_eq!(
            w,
            vec![WindowInfo {
                owner: t,
                rect: [0.0, 0.0, 800.0, 600.0],
                on_screen: true
            }]
        );
    }
}
