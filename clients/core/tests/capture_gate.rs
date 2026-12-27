//! What the session does with what the capture saw (`Capture::look`): only a
//! frame that goes out is encoded, none says it is newer than its pixels, and
//! a window that cannot be captured is no change of the screen. A fake
//! capture and a brain in memory; nothing on this machine is captured.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skynet_client_core::backend::{Capture, Frame, Seen};
use skynet_client_core::fakes::{self, FIXTURE_JPEG, FIXTURE_SIZE, FakeCapture};
use skynet_client_core::frame_gate::{COLS, ROWS};
use skynet_client_core::privacy::{CapturePlan, WindowInfo};
use skynet_client_core::protocol::DisplayInfo;
use skynet_client_core::session::CAPTURE_NOTE;
use skynet_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use skynet_client_core::{Client, ClientConfig};

struct Screen {
    grid: Vec<u8>,
    taken: Option<Instant>,
    blind: Vec<[f64; 4]>,
    notes: Vec<String>,
    looks: u32,
    encodes: u32,
    fail_encode: bool,
}

/// A capture that leaves the JPEG out until it is asked for.
struct Lazy {
    screen: FakeCapture,
    seen: Rc<RefCell<Screen>>,
}

impl Capture for Lazy {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.screen.displays()
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        self.screen.display_bounds(display)
    }
    fn windows(&self) -> Vec<WindowInfo> {
        Vec::new()
    }
    fn grab(&mut self, _: u32, _: &CapturePlan) -> Result<Frame, String> {
        panic!("the session looks first");
    }
    fn look(&mut self, _: u32, _: &CapturePlan) -> Result<Seen, String> {
        let mut s = self.seen.borrow_mut();
        s.looks += 1;
        Ok(Seen {
            frame: Frame {
                jpeg: Vec::new(),
                width: FIXTURE_SIZE[0],
                height: FIXTURE_SIZE[1],
                owner: None,
                grid: Some(s.grid.clone()),
            },
            taken: s.taken.take(),
            blind: s.blind.clone(),
        })
    }
    fn encode(&mut self, mut frame: Frame) -> Result<Frame, String> {
        let mut s = self.seen.borrow_mut();
        if std::mem::take(&mut s.fail_encode) {
            return Err("jpeg: no".into());
        }
        s.encodes += 1;
        frame.jpeg = FIXTURE_JPEG.to_vec();
        Ok(frame)
    }
    fn notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.seen.borrow_mut().notes)
    }
}

fn session() -> (Client<MemTransport>, MemTransport, Rc<RefCell<Screen>>) {
    let seen = Rc::new(RefCell::new(Screen {
        grid: vec![80; COLS * ROWS],
        taken: None,
        blind: Vec::new(),
        notes: Vec::new(),
        looks: 0,
        encodes: 0,
        fail_encode: false,
    }));
    let (mine, mut brain) = mem_pair();
    let created = json!({"type": "session.created", "id": "evt_b", "session": "s_1", "ts": 1.0,
                         "data": {"session": "s_1", "brain": "test"}});
    brain.send_text(created.to_string()).unwrap();
    let mut backends = fakes::backends(None).0;
    backends.capture = Box::new(Lazy {
        screen: FakeCapture::default(),
        seen: seen.clone(),
    });
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), mine, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.recv(Duration::from_secs(1)).unwrap().expect("session.create");
    (c, brain, seen)
}

/// The metadata of the next frame, which comes with a JPEG.
fn meta(brain: &mut MemTransport) -> Value {
    let Some(Incoming::Binary(b)) = brain.recv(Duration::from_secs(1)).unwrap() else { panic!("no frame") };
    assert!(b.ends_with(FIXTURE_JPEG), "the picture is in it");
    let Some(Incoming::Text(t)) = brain.recv(Duration::from_secs(1)).unwrap() else { panic!("no metadata") };
    serde_json::from_str::<Value>(&t).unwrap()["data"].clone()
}

#[test]
fn only_a_frame_that_goes_out_is_encoded() {
    let (mut c, mut brain, seen) = session();
    c.cfg.heartbeat_s = 1000.0;
    // Five seconds of an unchanged screen, at the session's four looks a second.
    let sent = (0..20).filter(|_| c.capture_once().unwrap()).count();
    assert_eq!((sent, seen.borrow().looks, seen.borrow().encodes), (1, 20, 1));
    assert_eq!(meta(&mut brain)["changed_rect"], json!([0, 0, 1280, 800]));
    // A heartbeat needs one, and so does a change.
    c.cfg.heartbeat_s = 0.0;
    assert!(c.capture_once().unwrap());
    assert_eq!(meta(&mut brain)["changed_rect"], json!([]));
    seen.borrow_mut().grid[10 * COLS + 9] = 200;
    assert!(c.capture_once().unwrap());
    assert_eq!(meta(&mut brain)["changed_rect"], json!([45, 50, 5, 5]));
    assert_eq!(seen.borrow().encodes, 3);
}

#[test]
fn a_frame_never_says_it_is_newer_than_its_pixels() {
    let (mut c, mut brain, seen) = session();
    std::thread::sleep(Duration::from_millis(30));
    let (old, old_s) = (Instant::now(), c.now());
    std::thread::sleep(Duration::from_millis(40));
    let command_at = c.now(); // a command went out here
    std::thread::sleep(Duration::from_millis(10));
    seen.borrow_mut().taken = Some(old);
    assert!(c.capture_once().unwrap());
    let captured = meta(&mut brain)["captured"].as_f64().unwrap();
    assert!((captured - old_s).abs() < 0.005 && captured < command_at, "{captured} {old_s} {command_at}");
    // Pixels from after the look began: when it began is still true of them.
    let began = c.now();
    let mut s = seen.borrow_mut();
    s.taken = Some(Instant::now() + Duration::from_secs(5));
    s.grid[0] = 200;
    drop(s);
    assert!(c.capture_once().unwrap());
    let captured = meta(&mut brain)["captured"].as_f64().unwrap();
    assert!(began <= captured && captured <= c.now(), "{began} {captured}");
}

#[test]
fn a_window_that_went_black_is_no_change_but_what_changed_beside_it_is() {
    let (mut c, mut brain, seen) = session();
    c.cfg.heartbeat_s = 1000.0;
    assert!(c.capture_once().unwrap());
    meta(&mut brain);
    let left = |s: &mut Screen, v: u8| {
        for row in s.grid.chunks_exact_mut(COLS) {
            row[..COLS / 2].fill(v);
        }
        s.blind = if v == 0 { vec![[0.0, 0.0, 640.0, 800.0]] } else { vec![] };
    };
    left(&mut seen.borrow_mut(), 0);
    assert!(!c.capture_once().unwrap(), "not told as a change");
    // The next heartbeat has the picture as it is, and says nothing changed.
    c.cfg.heartbeat_s = 0.0;
    assert!(c.capture_once().unwrap());
    assert_eq!(meta(&mut brain)["changed_rect"], json!([]));
    seen.borrow_mut().grid[10 * COLS + 200] = 200;
    assert!(c.capture_once().unwrap());
    assert_eq!(meta(&mut brain)["changed_rect"], json!([1000, 50, 5, 5]));
    // It is seen again, as it was before: still no change.
    left(&mut seen.borrow_mut(), 80);
    assert!(c.capture_once().unwrap());
    assert_eq!(meta(&mut brain)["changed_rect"], json!([]));
    // Black once more, and something else is there when it is seen again.
    left(&mut seen.borrow_mut(), 0);
    assert!(c.capture_once().unwrap());
    assert_eq!(meta(&mut brain)["changed_rect"], json!([]));
    left(&mut seen.borrow_mut(), 140);
    assert!(c.capture_once().unwrap());
    assert_eq!(meta(&mut brain)["changed_rect"], json!([0, 0, 640, 800]));
}

#[test]
fn a_change_whose_frame_could_not_be_encoded_is_sent_by_the_next_look() {
    let (mut c, mut brain, seen) = session();
    c.cfg.heartbeat_s = 1000.0;
    assert!(c.capture_once().unwrap());
    meta(&mut brain);
    seen.borrow_mut().grid[0] = 200;
    seen.borrow_mut().fail_encode = true;
    assert_eq!(c.capture_once().unwrap_err(), "jpeg: no");
    assert!(c.capture_once().unwrap(), "the change is not forgotten");
    assert_ne!(meta(&mut brain)["changed_rect"], json!([]));
}

#[test]
fn what_the_capture_has_to_say_is_in_the_log_also_when_nothing_is_sent() {
    let (mut c, _brain, seen) = session();
    c.capture_once().unwrap();
    seen.borrow_mut().notes = vec!["20 looks".into()];
    assert!(!c.capture_once().unwrap());
    assert!(c.log.contains(&format!("{CAPTURE_NOTE}20 looks")), "{:?}", c.log);
}
