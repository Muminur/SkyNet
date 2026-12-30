//! The stop shortcut over a real session bus, against a stand-in for
//! xdg-desktop-portal: the D-Bus side of `portal_dbus` (requests and their
//! answers, and signals read while the thread that opened the connection does
//! something else). Run by `clients/linux/scripts/e2e.sh` on its private bus;
//! skipped unless SKYNET_LINUX_E2E=1, and compiled only on Linux.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use futures_core::Stream;
use skynet_client_core::safety::StopFlag;
use skynet_linux::monitor::{ChannelMonitor, STOP_SHORTCUT_ID};
use skynet_linux::portal::{DESTINATION, OBJECT, request_path};
use skynet_linux::portal_dbus::start_shortcut_monitor;
use zbus::message::Type;
use zbus::{Connection, Message, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant, block_on};

const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const SESSION: &str = "/org/freedesktop/portal/desktop/session/test/one";

type Options = HashMap<String, OwnedVariant>;

/// Answers CreateSession and BindShortcuts as a portal does: the request's
/// path as the reply, then its Response signal.
fn answer(portal: &Connection, call: &Message) {
    let header = call.header();
    let body = call.body();
    let (options, results): (Options, HashMap<&str, Variant>) = match header.member().unwrap().as_str() {
        "CreateSession" => {
            let (options,) = body.deserialize::<(Options,)>().unwrap();
            (options, HashMap::from([("session_handle", Variant::from(SESSION))]))
        }
        "BindShortcuts" => {
            let (session, asked, _parent, options) = body
                .deserialize::<(OwnedObjectPath, Vec<(String, Options)>, String, Options)>()
                .unwrap();
            assert_eq!(session.as_str(), SESSION);
            assert_eq!(asked[0].0, STOP_SHORTCUT_ID);
            let bound = vec![(STOP_SHORTCUT_ID, HashMap::from([("trigger_description", Variant::from("Ctrl+Alt+."))]))];
            (options, HashMap::from([("shortcuts", Variant::from(bound))]))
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
                &(0u32, results),
            )
            .await
            .unwrap();
    });
}

/// A connection that owns the portal's name and answers calls on a thread.
fn portal() -> Connection {
    let conn = block_on(Connection::session()).unwrap();
    let mut messages = MessageStream::from(&conn);
    block_on(conn.request_name(DESTINATION)).unwrap();
    let answering = conn.clone();
    std::thread::spawn(move || {
        while let Some(Ok(msg)) = block_on(std::future::poll_fn(|cx| Pin::new(&mut messages).poll_next(cx))) {
            if msg.message_type() == Type::MethodCall {
                answer(&answering, &msg);
            }
        }
    });
    conn
}

/// Starts the monitor on a thread of its own, which then sits idle.
fn monitor() -> (ChannelMonitor, Sender<()>) {
    let (monitor, tx) = ChannelMonitor::new();
    let (started, wait) = channel();
    let (done, idle) = channel::<()>();
    std::thread::spawn(move || {
        started.send(start_shortcut_monitor(tx)).unwrap();
        let _ = idle.recv();
    });
    wait.recv_timeout(Duration::from_secs(20)).expect("the monitor did not start").unwrap();
    (monitor, done)
}

fn raised(stop: &StopFlag, within: Duration) -> bool {
    let end = Instant::now() + within;
    while !stop.raised() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    stop.raised()
}

/// One test: a session bus has one portal at a time.
#[test]
fn the_stop_shortcut_stops_and_so_does_the_end_of_its_session() {
    if std::env::var("SKYNET_LINUX_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: run clients/linux/scripts/e2e.sh (sets SKYNET_LINUX_E2E=1)");
        return;
    }
    let portal = portal();
    let session = ObjectPath::try_from(SESSION).unwrap();
    let activated = |id: &str| {
        let body = (&session, id, 1u64, HashMap::<&str, Variant>::new());
        block_on(portal.emit_signal(None::<&str>, OBJECT, SHORTCUTS, "Activated", &body)).unwrap();
    };

    let (mut stopped, _idle) = monitor();
    let stop = stopped.stop_flag();
    activated("another-shortcut");
    assert!(!raised(&stop, Duration::from_millis(500)), "another shortcut stopped the agent");
    activated(STOP_SHORTCUT_ID);
    assert!(raised(&stop, Duration::from_secs(5)), "the stop shortcut was not heard");
    assert!(!stopped.drain().is_empty());

    // Keys were pressed, and the signal cannot be read: better a stop too many.
    let (unread, _idle) = monitor();
    let stop = unread.stop_flag();
    assert!(!raised(&stop, Duration::from_millis(500)));
    block_on(portal.emit_signal(None::<&str>, OBJECT, SHORTCUTS, "Activated", &(7u32,))).unwrap();
    assert!(raised(&stop, Duration::from_secs(5)), "an unreadable press was dropped");

    // The portal quits: the shortcut would be dead, so that is a stop too.
    let (orphan, _idle) = monitor();
    let stop = orphan.stop_flag();
    assert!(!raised(&stop, Duration::from_millis(500)), "stopped with the portal still there");
    assert!(block_on(portal.release_name(DESTINATION)).unwrap());
    assert!(raised(&stop, Duration::from_secs(5)), "the end of the portal was not heard");
}
