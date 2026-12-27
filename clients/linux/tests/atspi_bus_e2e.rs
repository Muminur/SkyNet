//! Private mode's start against an accessibility bus that hangs: a stand-in
//! for `org.a11y.Bus` that never answers, then one that names a bus whose
//! socket never answers. Run by `clients/linux/scripts/e2e.sh` on a session
//! bus of its own (the real accessibility bus has the name on the other one);
//! skipped unless SKYNET_LINUX_E2E=1, and compiled only on Linux.

#![cfg(target_os = "linux")]

use std::os::unix::net::UnixListener;
use std::pin::Pin;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use futures_core::Stream;
use skynet_linux::atspi_dbus::DbusSource;
use zbus::message::Type;
use zbus::{Connection, MessageStream, block_on};

/// Owns the accessibility bus's name. With an address it answers every call
/// (GetAddress with that address); without one it answers none.
fn stand_in(address: Option<String>) -> Connection {
    let conn = block_on(Connection::session()).unwrap();
    let mut messages = MessageStream::from(&conn);
    block_on(conn.request_name("org.a11y.Bus")).unwrap();
    let answering = conn.clone();
    std::thread::spawn(move || {
        while let Some(Ok(msg)) = block_on(std::future::poll_fn(|cx| Pin::new(&mut messages).poll_next(cx))) {
            let Some(address) = address.as_ref().filter(|_| msg.message_type() == Type::MethodCall) else {
                continue;
            };
            let header = msg.header();
            if header.member().is_some_and(|m| m.as_str() == "GetAddress") {
                block_on(answering.reply(&header, address)).unwrap();
            } else {
                block_on(answering.reply(&header, &())).unwrap();
            }
        }
    });
    conn
}

/// The error of a connect that must give up by itself.
fn gives_up(what: &str) -> String {
    let (done, wait) = channel();
    let start = Instant::now();
    std::thread::spawn(move || done.send(DbusSource::connect().map(|_| ())));
    let result = wait
        .recv_timeout(Duration::from_secs(15))
        .unwrap_or_else(|_| panic!("{what}: still waiting after 15 s"));
    println!("{what}: {result:?} after {:?}", start.elapsed());
    result.expect_err(what)
}

/// One test: a session bus has one accessibility bus at a time.
#[test]
fn a_hung_accessibility_bus_does_not_hang_the_start() {
    if std::env::var("SKYNET_LINUX_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: run clients/linux/scripts/e2e.sh (sets SKYNET_LINUX_E2E=1)");
        return;
    }
    const WHY: &str = "at-spi: the accessibility bus did not answer in time";

    let silent = stand_in(None);
    assert_eq!(gives_up("no answer to a call"), WHY);
    assert!(block_on(silent.release_name("org.a11y.Bus")).unwrap());

    // The socket takes the connection, and nobody ever speaks on it.
    let path = std::env::temp_dir().join(format!("skynet-atspi-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _mute = UnixListener::bind(&path).unwrap();
    let _names_it = stand_in(Some(format!("unix:path={}", path.display())));
    let why = gives_up("no answer on the bus's socket");
    let _ = std::fs::remove_file(&path);
    assert_eq!(why, WHY);
}
