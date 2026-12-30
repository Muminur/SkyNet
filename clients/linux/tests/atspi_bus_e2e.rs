//! Private mode's start against an accessibility bus that hangs: a stand-in
//! for `org.a11y.Bus` that never answers, then one that names a bus whose
//! socket never answers. And typing into the field of a stand-in app that
//! refuses to tell the caret, the length or its toolkit. Run by `clients/linux/scripts/e2e.sh` on a session
//! bus of its own (the real accessibility bus has the name on the other one);
//! skipped unless SKYNET_LINUX_E2E=1, and compiled only on Linux.

#![cfg(target_os = "linux")]

use std::os::unix::net::UnixListener;
use std::pin::Pin;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_core::Stream;
use skynet_client_core::safety::StopFlag;
use skynet_linux::atspi::{self, ObjRef};
use skynet_linux::atspi_dbus::DbusSource;
use zbus::message::Type;
use zbus::{Connection, MessageStream, Variant, block_on};

/// A session bus has one accessibility bus at a time, and so one test here.
static BUS: Mutex<()> = Mutex::new(());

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

#[test]
fn a_hung_accessibility_bus_does_not_hang_the_start() {
    if std::env::var("SKYNET_LINUX_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: run clients/linux/scripts/e2e.sh (sets SKYNET_LINUX_E2E=1)");
        return;
    }
    let _alone = BUS.lock().unwrap_or_else(|e| e.into_inner());
    const WHY: &str = "at-spi: the accessibility bus did not answer in time";

    let silent = stand_in(None);
    assert_eq!(gives_up("no answer to a call"), WHY);
    assert!(block_on(silent.release_name("org.a11y.Bus")).unwrap());

    // The socket takes the connection, and nobody ever speaks on it.
    let path = std::env::temp_dir().join(format!("skynet-atspi-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _mute = UnixListener::bind(&path).unwrap();
    let names_it = stand_in(Some(format!("unix:path={}", path.display())));
    let why = gives_up("no answer on the bus's socket");
    let _ = std::fs::remove_file(&path);
    assert!(block_on(names_it.release_name("org.a11y.Bus")).unwrap());
    assert_eq!(why, WHY);
}

/// What a stand-in field answers for the caret, the length and its app's
/// toolkit, and for its role: the value, or the name of a D-Bus error (without
/// its prefix), or [`WRONG`].
type Refusals = [Option<&'static str>; 4];

/// A good reply with something else in it than what was asked for.
const WRONG: &str = "";

/// The text in the field, and each InsertText that came (position, text, length).
type Field = Arc<Mutex<(String, Vec<(i32, String, i32)>)>>;

/// An app on the bus with one text field that holds "Ada", the caret behind
/// its first letter.
fn app(refuses: Refusals) -> (Connection, Field) {
    let conn = block_on(Connection::session()).unwrap();
    let field: Field = Arc::new(Mutex::new(("Ada".into(), Vec::new())));
    let mut messages = MessageStream::from(&conn);
    let (answering, state) = (conn.clone(), field.clone());
    std::thread::spawn(move || {
        while let Some(Ok(msg)) = block_on(std::future::poll_fn(|cx| Pin::new(&mut messages).poll_next(cx))) {
            if msg.message_type() != Type::MethodCall {
                continue;
            }
            let (header, body) = (msg.header(), msg.body());
            let mut state = state.lock().unwrap();
            match header.member().unwrap().as_str() {
                "Get" => {
                    let (_iface, name) = body.deserialize::<(String, String)>().unwrap();
                    let (at, value) = match name.as_str() {
                        "CaretOffset" => (0, Variant::from(1i32)),
                        "CharacterCount" => (1, Variant::from(state.0.chars().count() as i32)),
                        "ToolkitName" => (2, Variant::from("stand-in")),
                        other => panic!("an unexpected property: {other}"),
                    };
                    match refuses[at] {
                        None => block_on(answering.reply(&header, &value)).unwrap(),
                        Some(WRONG) => block_on(answering.reply(&header, &Variant::from(1.5f64))).unwrap(),
                        Some(no) => {
                            let no = format!("org.freedesktop.DBus.Error.{no}");
                            block_on(answering.reply_error(&header, no.as_str(), &"not here")).unwrap();
                        }
                    }
                }
                "GetRole" if refuses[3] == Some(WRONG) => block_on(answering.reply(&header, &"text")).unwrap(),
                "GetRole" => block_on(answering.reply(&header, &61u32)).unwrap(),
                "GetRoleName" => block_on(answering.reply(&header, &"text")).unwrap(),
                "InsertText" => {
                    let (at, text, length) = body.deserialize::<(i32, String, i32)>().unwrap();
                    let byte = state.0.char_indices().nth(at as usize).map_or(state.0.len(), |(i, _)| i);
                    state.0.insert_str(byte, &text);
                    state.1.push((at, text, length));
                    block_on(answering.reply(&header, &true)).unwrap();
                }
                "GetText" => {
                    let (from, to) = body.deserialize::<(i32, i32)>().unwrap();
                    let part: String = state.0.chars().skip(from as usize).take((to - from) as usize).collect();
                    block_on(answering.reply(&header, &part)).unwrap();
                }
                other => panic!("an unexpected call: {other}"),
            }
        }
    });
    (conn, field)
}

/// An app may lack what is asked before a text goes in, and says so in one of
/// D-Bus's own error names: the text goes in all the same. One whose caret or
/// length merely failed to come gets nothing.
#[test]
fn a_field_that_lacks_a_caret_takes_text_and_one_whose_caret_failed_does_not() {
    if std::env::var("SKYNET_LINUX_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: run clients/linux/scripts/e2e.sh (sets SKYNET_LINUX_E2E=1)");
        return;
    }
    let _alone = BUS.lock().unwrap_or_else(|e| e.into_inner());
    // The accessibility bus is the session bus itself.
    let names_it = stand_in(Some(std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap()));
    let mut source = DbusSource::connect().unwrap();
    let mut type_into = |refuses: Refusals| {
        let (conn, field) = app(refuses);
        let object = ObjRef {
            bus: conn.unique_name().unwrap().to_string(),
            path: "/field".into(),
        };
        let typed = atspi::insert(&mut source, &object, true, "Łu", &StopFlag::default());
        let state = field.lock().unwrap();
        (typed, state.0.clone(), state.1.clone())
    };
    let at = |position: i32| vec![(position, "Łu".to_string(), 3)]; // three bytes
    assert_eq!(type_into([None, None, None, None]), (Ok(()), "AŁuda".into(), at(1)));
    for lacks in ["UnknownProperty", "InvalidArgs", "UnknownInterface"] {
        let no = Some(lacks);
        assert_eq!(type_into([no, no, no, None]), (Ok(()), "ŁuAda".into(), at(0)), "{lacks}: nothing told");
        assert_eq!(type_into([no, None, None, None]), (Ok(()), "AdaŁu".into(), at(3)), "{lacks}: at the end");
    }
    let failed = Some("Failed");
    assert_eq!(type_into([None, None, failed, None]), (Ok(()), "AŁuda".into(), at(1)), "only the toolkit");
    for refuses in [[failed, None, None, None], [None, failed, None, None]] {
        let (typed, text, calls) = type_into(refuses);
        assert!(typed.as_ref().unwrap_err().contains("Failed"), "{typed:?}");
        assert_eq!((text.as_str(), calls.len()), ("Ada", 0), "nothing went in");
    }
    // Each of the four says something else than what was asked.
    for at in 0..4 {
        let mut refuses = [None; 4];
        refuses[at] = Some(WRONG);
        assert_eq!(type_into(refuses), (Err(atspi::UNREADABLE.into()), "Ada".into(), vec![]), "answer {at}");
    }
    let gone = Some("UnknownObject");
    assert_eq!(type_into([gone, gone, gone, None]).0, Err("stale_target".into()), "the brain looks again");
    drop(source);
    assert!(block_on(names_it.release_name("org.a11y.Bus")).unwrap());
}
