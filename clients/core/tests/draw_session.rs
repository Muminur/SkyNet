//! Drawing through a whole session with a fake overlay: the `draw`
//! capability, drawing lines acknowledged as overlay output (never input),
//! frame pixels mapped to screen points, the companion's state, and one Esc
//! clearing the drawings with `draw.event`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use skynet_client_core::draw::{Companion, Overlay, Scene, Shape};
use skynet_client_core::fakes;
use skynet_client_core::safety::{UserEvent, UserEventKind};
use skynet_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use skynet_client_core::{Client, ClientConfig};

const T: Duration = Duration::from_millis(200);

#[derive(Default)]
struct Seen {
    scenes: Vec<Scene>,
    companions: Vec<Companion>,
    targets: Vec<(f64, f64)>,
}

struct FakeOverlay(Arc<Mutex<Seen>>);

impl Overlay for FakeOverlay {
    fn update(&mut self, scene: &Scene, _now: f64, companion: Companion, target: Option<(f64, f64)>) {
        let mut s = self.0.lock().unwrap();
        s.scenes.push(scene.clone());
        s.companions.push(companion);
        if let Some(t) = target {
            s.targets.push(t);
        }
    }
}

fn say(brain: &mut MemTransport, kind: &str, data: Value) {
    let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
    brain.send_text(env.to_string()).unwrap();
}

fn next_text(brain: &mut MemTransport, kind: &str) -> Value {
    loop {
        match brain.recv(T).unwrap().expect("nothing sent") {
            Incoming::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == kind {
                    return v["data"].clone();
                }
            }
            Incoming::Binary(_) => {}
            Incoming::Closed => panic!("closed"),
        }
    }
}

#[test]
fn drawings_reach_the_overlay_and_esc_clears_them() {
    let (client_end, mut brain) = mem_pair();
    let (backends, _h) = fakes::backends(None);
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), client_end, backends);
    let seen = Arc::new(Mutex::new(Seen::default()));
    c.set_overlay(Box::new(FakeOverlay(seen.clone())));
    say(&mut brain, "session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    c.start(Duration::from_secs(1)).unwrap();
    let create = next_text(&mut brain, "session.create");
    assert!(create["capabilities"].as_array().unwrap().contains(&json!("draw")));
    assert!(c.capture_once().unwrap());
    say(&mut brain, "computer.label.updated", json!({"label": "Working"}));
    c.pump(T).unwrap();

    say(
        &mut brain,
        "computer.commands",
        json!({"frame_seq": 1, "cmds": [
            {"cmd_id": "c1", "line": "circle 100 100 20 \"Here\""},
            {"cmd_id": "c2", "line": "box 1 2 3"},
        ]}),
    );
    c.pump(T).unwrap();
    let results = next_text(&mut brain, "computer.command.results")["results"].as_array().unwrap().clone();
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[0]["observed"]["via"], "overlay");
    assert_eq!(results[1]["ok"], false, "a malformed drawing is refused");
    assert!(results[1]["error"].as_str().unwrap().starts_with("bad_command:"));
    {
        let s = seen.lock().unwrap();
        let last = s.scenes.last().unwrap();
        assert_eq!(last.items.len(), 1);
        assert!(matches!(last.items[0].drawing.shape, Shape::Circle { .. }));
        assert!(s.companions.contains(&Companion::Working));
    }

    // One Esc: the drawings go and the brain hears it.
    c.on_user_event(UserEvent { kind: UserEventKind::KeyDown { escape: true }, tag: 0, t: 10.0 }).unwrap();
    let ev = next_text(&mut brain, "draw.event");
    assert_eq!(ev, json!({"kind": "cleared", "by": "user"}));
    assert!(seen.lock().unwrap().scenes.last().unwrap().items.is_empty());
    assert!(!c.stopped(), "one Esc stops nothing");
}

#[test]
fn without_an_overlay_nothing_changes() {
    let (client_end, mut brain) = mem_pair();
    let (backends, _h) = fakes::backends(None);
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), client_end, backends);
    say(&mut brain, "session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    c.start(Duration::from_secs(1)).unwrap();
    let create = next_text(&mut brain, "session.create");
    assert!(!create["capabilities"].as_array().unwrap().contains(&json!("draw")));
}

#[test]
fn voice_in_and_out() {
    use skynet_client_core::media::{self, MediaKind};
    let (client_end, mut brain) = mem_pair();
    let (backends, _h) = fakes::backends(None);
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), client_end, backends);
    say(&mut brain, "session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    c.start(Duration::from_secs(1)).unwrap();
    next_text(&mut brain, "session.create");
    c.send_audio(&[1, 0, 2, 0, 3]).unwrap();
    match brain.recv(T).unwrap().unwrap() {
        Incoming::Binary(b) => {
            let (kind, _, seq, pcm) = media::decode(&b).unwrap();
            assert_eq!((kind, seq, pcm), (MediaKind::AudioIn, 1, &[1u8, 0, 2, 0][..]), "whole samples only");
        }
        other => panic!("{other:?}"),
    }
    c.audio_end().unwrap();
    next_text(&mut brain, "input.audio.end");
    c.live_start(None, true).unwrap();
    assert_eq!(next_text(&mut brain, "live.start"), json!({"speak": true}));
    // The brain's voice and its live events reach the app.
    brain.send_binary(media::encode(MediaKind::VoiceOut, 1.0, 1, &[9, 9])).unwrap();
    c.pump(T).unwrap();
    assert_eq!(c.voice.pop_front().unwrap(), vec![9, 9]);
    say(&mut brain, "live.transcript", json!({"role": "user", "text": "hi", "final": true}));
    c.pump(T).unwrap();
    assert_eq!(c.events.pop_front().unwrap(), ("live.transcript".into(), json!({"role": "user", "text": "hi", "final": true})));
}

#[test]
fn point_flies_the_companion_and_writes_the_label() {
    let (client_end, mut brain) = mem_pair();
    let (backends, _h) = fakes::backends(None);
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), client_end, backends);
    let seen = Arc::new(Mutex::new(Seen::default()));
    c.set_overlay(Box::new(FakeOverlay(seen.clone())));
    say(&mut brain, "session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    c.start(Duration::from_secs(1)).unwrap();
    next_text(&mut brain, "session.create");
    assert!(c.capture_once().unwrap());
    say(
        &mut brain,
        "computer.commands",
        json!({"frame_seq": 1, "cmds": [
            {"cmd_id": "c1", "line": "circle 100 100 20"},
            {"cmd_id": "c2", "line": "point 100 100 \"Send\""},
            {"cmd_id": "c3", "line": "point_at 100 100"},
            {"cmd_id": "c4", "line": "point #3 \"Search\""},
        ]}),
    );
    c.pump(T).unwrap();
    let results = next_text(&mut brain, "computer.command.results")["results"].as_array().unwrap().clone();
    let via: Vec<Value> = results.iter().map(|r| r["observed"]["via"].clone()).collect();
    assert_eq!(via[..3], [json!("overlay"), json!("overlay"), json!("overlay")], "{results:?}");
    assert_eq!(results[3]["error"], "stale_target", "no element table to point at");
    let s = seen.lock().unwrap();
    let scene = s.scenes.last().unwrap();
    let Shape::Circle { x, y, .. } = scene.items[0].drawing.shape else { panic!("{scene:?}") };
    // The companion flies to the same place a drawing at that pixel lands.
    assert_eq!(s.targets.last().copied(), Some((x, y)));
    let label = &scene.items[1].drawing;
    assert_eq!((label.shape.clone(), label.text.as_deref()), (Shape::Label { x, y: y + 34.0 }, Some("Send")));
    assert_eq!(scene.items.len(), 2, "point_at without a label writes nothing");
}

#[test]
fn without_an_overlay_point_is_acknowledged_and_shows_nothing() {
    let (client_end, mut brain) = mem_pair();
    let (backends, _h) = fakes::backends(None);
    let mut c = Client::new(ClientConfig::new("skynet-test/0.1"), client_end, backends);
    say(&mut brain, "session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    c.start(Duration::from_secs(1)).unwrap();
    next_text(&mut brain, "session.create");
    assert!(c.capture_once().unwrap());
    say(&mut brain, "computer.commands", json!({"frame_seq": 1, "cmds": [{"cmd_id": "c1", "line": "point 5 5 \"x\""}]}));
    c.pump(T).unwrap();
    let results = next_text(&mut brain, "computer.command.results")["results"].as_array().unwrap().clone();
    assert_eq!((results[0]["ok"].clone(), results[0]["observed"]["via"].clone()), (json!(true), json!("noop")));
}
