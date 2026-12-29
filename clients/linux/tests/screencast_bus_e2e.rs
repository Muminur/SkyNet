//! Asking to share a screen over a real session bus, against a stand-in for
//! xdg-desktop-portal: the ScreenCast side of `portal_dbus` without a picture
//! (`wayland_e2e.rs` has the picture). Run by `clients/linux/scripts/e2e.sh`
//! on its private bus; skipped unless SKYNET_LINUX_E2E=1, and compiled only on
//! Linux.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures_core::Stream;
use skynet_linux::portal::{DESTINATION, SOURCE_MONITOR, SOURCE_WINDOW, Sharing, request_path};
use skynet_linux::portal_dbus::{Portal, PortalSession};
use zbus::message::Type;
use zbus::{Connection, Message, MessageStream, ObjectPath, OwnedFd, OwnedObjectPath, OwnedVariant, Variant, block_on};

const SESSION: &str = "/org/freedesktop/portal/desktop/session/test/shared";
const OTHER_SESSION: &str = "/org/freedesktop/portal/desktop/session/test/other";

type Options = HashMap<String, OwnedVariant>;

/// A session bus has one portal at a time, so the tests take turns.
static BUS: Mutex<()> = Mutex::new(());

/// What the user of the stand-in does in its dialog.
#[derive(Clone, Copy)]
struct User {
    /// Request.Response's code for Start.
    code: u32,
    picks: u32,
}

struct StandIn {
    conn: Connection,
    /// The source types each SelectSources asked for, and "Close".
    calls: Arc<Mutex<Vec<String>>>,
    _turn: MutexGuard<'static, ()>,
}

impl StandIn {
    fn start(user: User) -> StandIn {
        let turn = BUS.lock().unwrap_or_else(|e| e.into_inner());
        let conn = block_on(Connection::session()).unwrap();
        let mut messages = MessageStream::from(&conn);
        block_on(conn.request_name(DESTINATION)).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (answering, seen) = (conn.clone(), calls.clone());
        std::thread::spawn(move || {
            while let Some(Ok(msg)) = block_on(std::future::poll_fn(|cx| Pin::new(&mut messages).poll_next(cx))) {
                if msg.message_type() == Type::MethodCall {
                    answer(&answering, &msg, user, &seen);
                }
            }
        });
        StandIn {
            conn,
            calls,
            _turn: turn,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn close(&self, session: &str) {
        let details = HashMap::<&str, Variant>::new();
        block_on(self.conn.emit_signal(
            None::<&str>,
            session,
            "org.freedesktop.portal.Session",
            "Closed",
            &(details,),
        ))
        .unwrap();
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        let _ = block_on(self.conn.release_name(DESTINATION));
    }
}

/// Answers as a portal does: the request's path as the reply, then its
/// Response signal.
fn answer(portal: &Connection, call: &Message, user: User, calls: &Mutex<Vec<String>>) {
    let header = call.header();
    let body = call.body();
    let mut code = 0;
    let (options, results): (Options, HashMap<&str, Variant>) = match header.member().unwrap().as_str() {
        "CreateSession" => {
            let (options,) = body.deserialize::<(Options,)>().unwrap();
            (options, HashMap::from([("session_handle", Variant::from(SESSION))]))
        }
        "SelectSources" => {
            let (session, options) = body.deserialize::<(OwnedObjectPath, Options)>().unwrap();
            assert_eq!(session.as_str(), SESSION);
            let types = u32::try_from(options["types"].try_clone().unwrap()).unwrap();
            calls.lock().unwrap().push(format!("types {types}"));
            (options, HashMap::new())
        }
        "Start" => {
            let (session, _parent, options) = body.deserialize::<(OwnedObjectPath, String, Options)>().unwrap();
            assert_eq!(session.as_str(), SESSION);
            code = user.code;
            let stream: HashMap<&str, Variant> = HashMap::from([
                ("position", Variant::from((0i32, 0i32))),
                ("size", Variant::from((1280i32, 800i32))),
                ("source_type", Variant::from(user.picks)),
            ]);
            let results = HashMap::from([("streams", Variant::from(vec![(42u32, stream)]))]);
            (options, if code == 0 { results } else { HashMap::new() })
        }
        // The client only hands this on to PipeWire, which is not here.
        "OpenPipeWireRemote" => {
            let nothing = std::fs::File::open("/dev/null").unwrap();
            let fd = OwnedFd::from(std::os::fd::OwnedFd::from(nothing));
            block_on(portal.reply(&header, &fd)).unwrap();
            return;
        }
        "Close" => {
            calls.lock().unwrap().push("Close".into());
            block_on(portal.reply(&header, &())).unwrap();
            return;
        }
        other => panic!("an unexpected call: {other}"),
    };
    let token = String::try_from(options["handle_token"].try_clone().unwrap()).unwrap();
    let caller = header.sender().unwrap();
    let request = request_path(caller.as_str(), &token);
    block_on(async {
        portal.reply(&header, &ObjectPath::try_from(request.as_str()).unwrap()).await.unwrap();
        portal
            .emit_signal(
                Some(caller),
                request.as_str(),
                "org.freedesktop.portal.Request",
                "Response",
                &(code, results),
            )
            .await
            .unwrap();
    });
}

fn enabled() -> bool {
    if std::env::var("SKYNET_LINUX_E2E").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("skipped: run clients/linux/scripts/e2e.sh (sets SKYNET_LINUX_E2E=1)");
    false
}

fn share(private: bool) -> Result<PortalSession, String> {
    Portal::connect()?.start(private, false)
}

/// Why the sharing ended, if it did `within` that time.
fn ended(sharing: &Sharing, within: Duration) -> Option<String> {
    let end = Instant::now() + within;
    while sharing.ended().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    sharing.ended()
}

#[test]
fn a_closed_session_ends_the_sharing() {
    if !enabled() {
        return;
    }
    let portal = StandIn::start(User {
        code: 0,
        picks: SOURCE_MONITOR,
    });
    let mut session = share(false).unwrap();
    assert_eq!(portal.calls(), ["types 1"], "the whole screen was asked for, once");
    assert_eq!((session.stream.node, session.stream.size), (42, Some([1280, 800])));
    assert_eq!(session.stream.source_type, Some(SOURCE_MONITOR));
    assert!(session.fd.is_some(), "the way to PipeWire came along");
    let sharing = Sharing::default();
    session.end_with(sharing.clone()).unwrap();

    portal.close(OTHER_SESSION);
    assert_eq!(ended(&sharing, Duration::from_millis(500)), None, "another program's session");
    portal.close(SESSION);
    let why = ended(&sharing, Duration::from_secs(5)).expect("the end was not heard");
    assert!(why.contains("stopped the sharing"), "{why}");

    drop(session);
    assert_eq!(portal.calls().last().map(String::as_str), Some("Close"), "the client closes it too");
}

#[test]
fn a_monitor_picked_for_private_is_refused() {
    if !enabled() {
        return;
    }
    let portal = StandIn::start(User {
        code: 0,
        picks: SOURCE_MONITOR,
    });
    let why = share(true).err().expect("a whole screen was shared for one app");
    assert_eq!(portal.calls()[0], "types 2", "only windows were offered");
    assert!(why.contains("a whole screen was picked"), "{why}");
    drop(portal);

    let _portal = StandIn::start(User {
        code: 0,
        picks: SOURCE_WINDOW,
    });
    assert_eq!(share(true).unwrap().stream.source_type, Some(SOURCE_WINDOW));
}

#[test]
fn response_code_one_says_cancelled() {
    if !enabled() {
        return;
    }
    let _portal = StandIn::start(User {
        code: 1,
        picks: SOURCE_MONITOR,
    });
    let why = share(false).err().expect("shared after a no");
    assert!(why.contains("cancelled"), "{why}");
}
