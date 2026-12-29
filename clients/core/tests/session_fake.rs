//! A whole client session against a scripted brain in memory, with the fake
//! OS backends. Nothing on this machine is captured or touched.

use std::time::{Duration, Instant};

use skynet_client_core::backend::{Accessibility, AxAction, Backends, Focused, FrontApp, PointerAt};
use skynet_client_core::fakes::{self, FakeDesk, FakeHandles};
use skynet_client_core::media;
use skynet_client_core::open::{AppWindow, Shortcut};
use skynet_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use skynet_client_core::protocol::*;
use skynet_client_core::safety::{ConfirmPolicy, Decision, EVENT_TAG, UserEvent, UserEventKind};
use skynet_client_core::transport::{Incoming, MemTransport, Transport, WsTransport, mem_pair};
use skynet_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const T: Duration = Duration::from_millis(200);

struct Brain(MemTransport);

impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        self.0.send_text(env.to_string()).unwrap();
    }
    /// The next text event from the client (binary frames are returned as `media`).
    fn next(&mut self) -> (String, Value) {
        match self.0.recv(T).unwrap().expect("client sent nothing") {
            Incoming::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                (v["type"].as_str().unwrap().to_string(), v["data"].clone())
            }
            Incoming::Binary(b) => {
                let (kind, ts, seq, _) = media::decode(&b).unwrap();
                ("media".into(), json!({"kind": kind as u8, "ts": ts, "seq": seq}))
            }
            Incoming::Closed => panic!("closed"),
        }
    }
    fn expect(&mut self, kind: &str) -> Value {
        let (k, d) = self.next();
        assert_eq!(k, kind, "{d}");
        d
    }
    fn idle(&mut self) -> bool {
        self.0.recv(Duration::from_millis(20)).unwrap().is_none()
    }
}

fn session(mode: Mode, private: bool) -> (Client<MemTransport>, Brain, FakeHandles) {
    session_on(mode, private, |_| {})
}

/// [`session`] with some of the fake backends changed.
fn session_on(
    mode: Mode,
    private: bool,
    change: impl FnOnce(&mut Backends),
) -> (Client<MemTransport>, Brain, FakeHandles) {
    let brain = json!({"session": "s_1", "brain": "skynet/0.2"});
    session_created(mode, private, brain, |b, _| change(b))
}

/// [`session`] with a brain that says `created`.
fn session_created(
    mode: Mode,
    private: bool,
    created: Value,
    change: impl FnOnce(&mut Backends, &FakeHandles),
) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (mut backends, handles) = fakes::backends(private.then_some(APP));
    change(&mut backends, &handles);
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = mode;
    cfg.drive_consent = mode == Mode::Drive;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", created);
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    assert_eq!(create["mode"], json!(mode.as_str()));
    (c, brain, handles)
}

/// [`session`] with a brain that takes the state and the pointer, or an older
/// one, and a backend that can tell what is on `desk`.
fn told_session(mode: Mode, private: bool, new_brain: bool, desk: FakeDesk) -> (Client<MemTransport>, Brain, FakeHandles) {
    let mut created = json!({"session": "s_1", "brain": "skynet/0.2"});
    if new_brain {
        created["request_pointer"] = json!(true);
        created["expect_focus"] = json!(true);
    }
    let mut s = session_created(mode, private, created, |_, h| *h.desk.borrow_mut() = Some(desk));
    s.0.cfg.drive_consent = mode == Mode::Drive;
    s
}

fn front(owner: TargetBinding, name: &str) -> Option<FrontApp> {
    Some(FrontApp { owner, name: Some(name.into()), rect: [100.0, 100.0, 800.0, 500.0] })
}

fn focused(owner: TargetBinding, role: &str, name: &str) -> Option<Focused> {
    Some(Focused::Element { role: role.into(), name: name.into(), owner, rect: [200.0, 200.0, 90.0, 20.0], id: "1".into() })
}

/// What was sent up to and with the first `kind`, by kind, frames left out.
fn sent_until(brain: &mut Brain, kind: &str) -> Vec<(String, Value)> {
    let mut all = vec![];
    loop {
        let (k, d) = brain.next();
        if matches!(k.as_str(), "media" | "media.frame.meta" | "ax.elements") {
            continue;
        }
        all.push((k, d));
        if all.last().unwrap().0 == kind {
            return all;
        }
    }
}

/// Pumps for `time`; the `client.state` messages sent meanwhile.
fn states(c: &mut Client<MemTransport>, brain: &mut Brain, time: Duration) -> Vec<Value> {
    let end = Instant::now() + time;
    while Instant::now() < end {
        c.pump(end.saturating_duration_since(Instant::now())).unwrap();
    }
    let mut got = vec![];
    while let Some(m) = brain.0.recv(Duration::from_millis(5)).unwrap() {
        if let Incoming::Text(t) = m {
            let v: Value = serde_json::from_str(&t).unwrap();
            assert_eq!(v["type"], "client.state");
            got.push(v["data"].clone());
        }
    }
    got
}

const OTHER: TargetBinding = TargetBinding { pid: 7, start_time: 7 };
const OVER_APP: PointerAt = PointerAt { x: 300.0, y: 200.0, owner: Some(APP) };

fn command(brain: &mut Brain, c: &mut Client<MemTransport>, cmds: Value) -> Vec<Value> {
    brain.say("computer.commands", json!({ "cmds": cmds }));
    c.pump(T).unwrap();
    brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone()
}

fn button(title: &str, rect: [i64; 4], enabled: bool) -> AxNode {
    AxNode {
        role: "button".into(),
        title: Some(title.into()),
        enabled,
        owner: Some(APP),
        rect,
        ..Default::default()
    }
}

#[test]
fn frames_say_they_were_captured_after_the_inputs_before_them() {
    // The brain's settle counts a frame captured after a command's `at` as
    // showing that command, even when the frame beats the acknowledgement.
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let first = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"}]),
    );
    let at = r[0]["at"].as_f64().unwrap();
    assert!(first <= at);
    std::thread::sleep(Duration::from_millis(2));
    assert!(c.capture_once().unwrap());
    let ts = brain.expect("media")["ts"].as_f64().unwrap();
    let captured = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    assert!(at < captured && captured <= ts, "{at} < {captured} <= {ts}");
}

#[test]
fn commands_inherit_the_batch_frame_unless_they_name_their_own() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], 1);
    brain.expect(ev::FRAME_META);
    let mut send = |batch| {
        brain.say(ev::COMMANDS, batch);
        c.pump(T).unwrap();
        brain.expect(ev::COMMAND_RESULTS)["results"].take()
    };

    let results = send(json!({"frame_seq": 1, "cmds": [
        {"cmd_id": "batch", "line": "click 10 20"},
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 99},
        {"cmd_id": "own", "line": "click 10 20", "frame_seq": 0, "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true, "{results}");
    assert_eq!(results[0]["observed"]["planned"][0], "mouse_move 10.5 20.5");
    assert_eq!(results[1]["ok"], true);
    assert_eq!(results[2]["error"], "no_frame_mapping");

    let results = send(json!({"frame_seq": 99, "cmds": [
        {"cmd_id": "override", "line": "click 10 20", "frame_seq": 1},
        {"cmd_id": "unavailable", "line": "click 10 20", "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");

    let results = send(json!({"cmds": [
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 1},
        {"cmd_id": "missing", "line": "click 10 20"}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn full_screen_dry_run_plans_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], json!(1));
    let meta = brain.expect("media.frame.meta");
    assert_eq!((meta["width"].clone(), meta.get("region")), (json!(1280), None));
    assert!(brain.idle(), "no element table without a bound target");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c2", "line": "type \"hello\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c3", "line": "say \"hi\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c4", "line": "click 640 360", "frame_seq": 99, "mode": "dry-run"},
            {"cmd_id": "c5", "line": "click 640 360", "frame_seq": 1, "mode": "drive"},
            {"cmd_id": "c6", "line": "press #1", "frame_seq": 1, "mode": "dry-run", "element": {"table": "t1", "n": 1}},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("dry-run"));
    assert_eq!(
        r[0]["observed"]["planned"],
        json!(["mouse_move 640.5 360.5", "mouse_down left", "mouse_up left"])
    );
    assert_eq!(r[1]["observed"]["planned"], json!(["unicode 5 chars"]));
    assert_eq!(r[2]["observed"]["via"], json!("noop"));
    assert_eq!(r[3]["error"], json!("no_frame_mapping"));
    assert!(r[4]["error"].as_str().unwrap().starts_with("bad_command: mode drive"));
    assert_eq!(r[5]["error"], json!("no_target_app"));
    assert!(h.posted.borrow().is_empty(), "dry-run never posts");
    assert!(h.ax_reads.borrow().is_empty(), "no app is read without a target");
}

#[test]
fn confirmations_are_denied_and_queries_never_read_other_apps() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert_eq!(c.cfg.confirm, ConfirmPolicy::Deny);
    brain.say(
        "confirm.request",
        json!({"confirm_id": "k1", "cmd_id": "c1", "summary": "press return (send)", "countdown_s": 60}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("confirm.reply"),
        json!({"confirm_id": "k1", "approved": false})
    );
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("ax.result"),
        json!({"query_id": "q1", "app": null, "elements": []})
    );
    assert!(h.ax_reads.borrow().is_empty());
}

#[test]
fn private_background_session_acts_on_the_target_without_the_pointer() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().extend([
        button("Search", [600, 300, 80, 30], true),
        button("Later", [100, 100, 80, 30], false),
    ]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["region"], json!([92.0, 92.0, 816.0, 516.0]));
    assert_eq!(meta["windows"], json!(1));
    let table = brain.expect("ax.elements");
    assert_eq!(table["table"], json!("t1"));
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["enabled"], json!(false));
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    assert_eq!(brain.expect("ax.elements")["unchanged"], json!(true));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "type #1 \"Jev\"", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c3", "line": "press #2", "frame_seq": 2, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 2, "mode": "background", "element": {"table": "t9", "n": 1}},
            {"cmd_id": "c5", "line": "click 10 10", "frame_seq": 2, "mode": "background"},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[1]["observed"]["via"], json!("ax-insert"));
    assert_eq!(r[2]["error"], json!("element_disabled"));
    assert_eq!(r[3]["error"], json!("stale_target"));
    assert_eq!(r[4]["observed"]["via"], json!("pid-events"));
    assert_eq!(h.acted.borrow().len(), 2);
    assert!(h.posted.borrow().iter().all(|(m, _)| *m == Mode::Background));
    // Each element action that ran may have moved the focus: the input waits before it next
    // tells the focus kind (as after a click or a Tab).
    assert_eq!(*h.focus_moved.borrow(), 2, "press #1 and type #1");

    // The element moved: the old table no longer holds.
    h.tree.borrow_mut()[0].rect = [10, 10, 80, 30];
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c6", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)}]),
    );
    assert_eq!(r[0]["error"], json!("stale_target"));
    // Queries answer with the target's elements only.
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    let res = brain.expect("ax.result");
    assert_eq!(res["app"], json!("FixtureApp"));
    assert_eq!(res["elements"].as_array().unwrap().len(), 2);
    assert!(h.ax_reads.borrow().iter().all(|b| *b == APP));
}

#[test]
fn background_refuses_focus_stealing_element_lines_and_says_why() {
    // #747: in Background mode a focus line, or a press on a text field (which
    // focuses it), would pull the target to the front. The client refuses it
    // before the backend is called, and the refusal goes back to the brain as
    // a failed result with a reason, never dropped.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let field = AxNode {
        role: "field".into(),
        title: Some("Name".into()),
        enabled: true,
        owner: Some(APP),
        rect: [300, 400, 200, 30],
        ..Default::default()
    };
    h.tree
        .borrow_mut()
        .extend([button("Search", [600, 300, 80, 30], true), field]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let table = brain.expect("ax.elements");
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["role"], json!("field"));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "focus #1", "frame_seq": 1, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "press #2", "frame_seq": 1, "mode": "background", "element": el(2)},
            {"cmd_id": "c3", "line": "focus #2", "frame_seq": 1, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "background", "element": el(1)},
            {"cmd_id": "c5", "line": "type #2 \"Ada\"", "frame_seq": 1, "mode": "background", "element": el(2)},
        ]),
    );
    assert_eq!(r.len(), 5, "every line gets a result: {r:?}");
    for (i, id) in ["c1", "c2", "c3"].iter().enumerate() {
        assert_eq!(r[i]["cmd_id"], json!(id));
        assert_eq!(r[i]["ok"], json!(false), "{id} is refused: {}", r[i]);
        let why = r[i]["error"].as_str().expect("a refusal carries its reason");
        assert!(why.starts_with("background_focus: "), "{why}");
        assert!(why.contains("Drive mode"), "the reason says what to do instead: {why}");
    }
    // Pressing a button and typing into a field still run in Background.
    assert_eq!(r[3]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[4]["observed"]["via"], json!("ax-insert"));
    let acted = h.acted.borrow();
    assert_eq!(acted.len(), 2, "the refused lines never reached the backend: {acted:?}");
    assert!(acted.iter().all(|(_, a)| *a != AxAction::Focus));
}

#[test]
fn a_field_whose_text_was_not_read_is_marked_and_counted_and_still_takes_text() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let field = |title: &str, y, value: Option<&str>, unread| AxNode {
        role: "field".into(),
        title: Some(title.into()),
        value: value.map(Into::into),
        unread,
        enabled: true,
        owner: Some(APP),
        rect: [300, y, 200, 30],
        ..Default::default()
    };
    h.tree.borrow_mut().extend([
        field("Country", 100, None, true),
        field("City", 200, None, false),
        field("Name", 300, Some("Ada"), false),
    ]);
    let table = |c: &mut Client<MemTransport>, brain: &mut Brain| {
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        brain.expect("ax.elements")
    };
    let first = table(&mut c, &mut brain);
    let shown = |i: usize| {
        let el = &first["elements"][i];
        (el.get("value").cloned(), el.get("unread").cloned())
    };
    assert_eq!(shown(0), (None, Some(json!(true))));
    assert_eq!(shown(1), (None, None), "an empty field has neither");
    assert_eq!(shown(2), (Some(json!("Ada")), None));
    let said = |c: &Client<MemTransport>| -> Vec<String> {
        let lines = c.log.iter().filter(|l| l.contains("text not read"));
        lines.cloned().collect()
    };
    assert_eq!(said(&c), ["text not read of 1 field(s)"]);

    // Read by the time the line runs: it is the same field.
    h.tree.borrow_mut()[0].unread = false;
    h.tree.borrow_mut()[0].value = Some("Germany".into());
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "type #1 \"x\"", "frame_seq": 1, "mode": "background",
                "element": {"table": "t1", "n": 1}}]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("ax-insert"), "{}", r[0]);
    let second = table(&mut c, &mut brain);
    assert_eq!(second["elements"][0]["value"], json!("Germany"));
    assert_eq!(said(&c).len(), 1, "nothing to say about a table with every text");
}

#[test]
fn keys_reach_a_password_field_only_on_a_line_the_user_confirmed() {
    // The input backend sees that its keys would reach a password field. The
    // session hands it the brain's `secure_ok` for that one line only.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    *h.focus_kind.borrow_mut() = skynet_client_core::safety::FocusKind::Password;
    let line = |id: &str, line: &str, ok: Option<bool>| {
        let mut l = json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
        if let Some(ok) = ok {
            l["secure_ok"] = json!(ok);
        }
        l
    };
    let r = command(
        &mut brain,
        &mut c,
        json!([
            line("c1", "click 300 400", None),
            line("c2", "type \"pw-test\"", None),
            line("c3", "press return", Some(false)),
            line("c4", "type \"pw-test\"", Some(true)),
            line("c5", "type \"again\"", None),
        ]),
    );
    assert_eq!(r[0]["ok"], json!(true), "clicking the field stays allowed: {}", r[0]);
    for i in [1, 2, 4] {
        assert_eq!(r[i]["ok"], json!(false), "{}", r[i]);
        assert_eq!(r[i]["error"], json!(skynet_client_core::safety::SECURE_FIELD_KEYS), "{}", r[i]);
    }
    assert_eq!(r[3]["ok"], json!(true), "confirmed for it: {}", r[3]);
    let typed: Vec<String> = h
        .posted
        .borrow()
        .iter()
        .filter_map(|(_, e)| match e {
            skynet_client_core::plan::PlannedEvent::Unicode { text } => Some(text.clone()),
            skynet_client_core::plan::PlannedEvent::KeyDown { key } => Some(key.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(typed, ["pw-test"], "only the confirmed line typed anything");
    // An ordinary field needs nothing more.
    *h.focus_kind.borrow_mut() = skynet_client_core::safety::FocusKind::Plain;
    let r = command(&mut brain, &mut c, json!([line("c6", "type \"Ada\"", None)]));
    assert_eq!(r[0]["ok"], json!(true), "{}", r[0]);
}

/// A session whose fake input can tell the focus kind (`tells`), started
/// after the handles are set up.
fn session_with(mode: Mode, private: bool, tells: bool, owner: Option<&str>) -> (Client<MemTransport>, Brain, FakeHandles, Value) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(private.then_some(APP));
    *handles.tells_focus_kind.borrow_mut() = tells;
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = mode;
    cfg.drive_consent = mode == Mode::Drive;
    cfg.owner_token = owner.map(str::to_string);
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    (c, brain, handles, create)
}

#[test]
fn a_client_that_can_tell_the_focus_kind_offers_it_and_answers_without_reading_the_tree() {
    use skynet_client_core::safety::FocusKind;
    let (_c, _brain, _h, create) = session_with(Mode::Background, true, false, None);
    assert!(!create["capabilities"].as_array().unwrap().contains(&json!(CAP_FOCUS_KIND)), "{create}");

    // Full screen (Drive): the system focus, no target.
    let (mut c, mut brain, h, create) = session_with(Mode::Drive, false, true, None);
    assert!(create["capabilities"].as_array().unwrap().contains(&json!(CAPABILITIES[2])), "{create}");
    *h.focus_kind.borrow_mut() = FocusKind::Password;
    brain.say("ax.query", json!({"query_id": "q1", "focus": true}));
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("ax.result"),
        json!({"query_id": "q1", "app": null, "elements": [], "focus": "password"})
    );
    assert_eq!(*h.focus_asked.borrow(), [(Mode::Drive, None)]);

    // Private Background: inside the bound target; its tree is not read.
    let (mut c, mut brain, h, _) = session_with(Mode::Background, true, true, None);
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    h.ax_reads.borrow_mut().clear();
    for (kind, word) in [(FocusKind::Unknown, "unknown"), (FocusKind::Plain, "plain")] {
        *h.focus_kind.borrow_mut() = kind;
        brain.say("ax.query", json!({"query_id": "q2", "focus": true}));
        c.pump(T).unwrap();
        let res = brain.expect("ax.result");
        assert_eq!(res["focus"], json!(word), "{res}");
        assert_eq!(res["app"], json!("FixtureApp"));
        assert_eq!(res["elements"], json!([]));
    }
    assert!(h.focus_asked.borrow().iter().all(|a| *a == (Mode::Background, Some(APP))));
    assert!(h.ax_reads.borrow().is_empty(), "the focus kind needs no element table");
    // An ordinary query has no focus kind.
    brain.say("ax.query", json!({"query_id": "q3"}));
    c.pump(T).unwrap();
    let res = brain.expect("ax.result");
    assert!(res.get("focus").is_none(), "{res}");
    assert_eq!(h.focus_asked.borrow().len(), 2);
}

#[test]
fn a_line_the_floor_stops_part_way_says_how_much_of_its_text_went_out() {
    use skynet_client_core::safety::{FocusKind, NOT_SECURE_FIELD, SECURE_FIELD_KEYS, SECURE_FIELD_UNCHECKED};
    let (mut c, mut brain, h, _) = session_with(Mode::Background, true, true, None);
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    let line = |id: &str, line: &str, ok: bool| {
        let mut l = json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
        if ok {
            l["secure_ok"] = json!(true);
        }
        l
    };
    // The user name goes in; the Tab moves the focus to a password field.
    *h.focus_after_tab.borrow_mut() = Some(FocusKind::Password);
    let r = command(&mut brain, &mut c, json!([line("c1", "type \"user\\tpassword\"", false)]));
    assert_eq!(r[0]["ok"], json!(false), "{}", r[0]);
    assert_eq!(r[0]["error"], json!(SECURE_FIELD_KEYS));
    assert_eq!(r[0]["observed"], json!({"typed": 5}), "\"user\" and the Tab went out");
    assert!(!r[0].to_string().contains("password"), "the text is never echoed: {}", r[0]);
    let posted: Vec<String> = h
        .posted
        .borrow()
        .iter()
        .filter_map(|(_, e)| match e {
            skynet_client_core::plan::PlannedEvent::Unicode { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(posted, ["user\t"]);
    // The Tab went out: the password field has the focus now, so the rest,
    // confirmed, goes there (as the brain sends it after a yes).
    assert_eq!(*h.focus_kind.borrow(), FocusKind::Password, "the Tab moved the focus");
    let r = command(&mut brain, &mut c, json!([line("c1b", "type \"password\"", true)]));
    assert_eq!(r[0]["ok"], json!(true), "{}", r[0]);
    // Refused before anything went out: typed 0.
    *h.focus_after_tab.borrow_mut() = None;
    *h.focus_kind.borrow_mut() = FocusKind::Unknown;
    let r = command(&mut brain, &mut c, json!([line("c2", "type \"pw-test\"", false)]));
    assert_eq!((r[0]["error"].clone(), r[0]["observed"].clone()), (json!(SECURE_FIELD_UNCHECKED), json!({"typed": 0})));
    *h.focus_kind.borrow_mut() = FocusKind::Plain;
    let r = command(&mut brain, &mut c, json!([line("c3", "type \"pw-test\"", true)]));
    assert_eq!((r[0]["error"].clone(), r[0]["observed"].clone()), (json!(NOT_SECURE_FIELD), json!({"typed": 0})));
    // Confirmed, at a password field: it goes; any other failure carries no count.
    *h.focus_kind.borrow_mut() = FocusKind::Password;
    let r = command(&mut brain, &mut c, json!([line("c4", "type \"password\"", true)]));
    assert_eq!(r[0]["ok"], json!(true), "{}", r[0]);
    *h.focus_kind.borrow_mut() = FocusKind::Plain;
    *h.fail_after.borrow_mut() = Some(0);
    let r = command(&mut brain, &mut c, json!([line("c5", "type \"abc\"", false)]));
    assert_eq!(r[0]["ok"], json!(false));
    assert!(r[0].get("observed").is_none_or(Value::is_null), "{}", r[0]);
}

#[test]
fn the_owner_token_goes_in_session_create_and_nowhere_else() {
    let token = "0123456789abcdef".repeat(4);
    let (c, _brain, _h, create) = session_with(Mode::Drive, false, false, Some(&token));
    assert_eq!(create["owner_token"], json!(token));
    assert!(!format!("{:?}", c.cfg).contains(&token), "Debug never prints it");
    let (_c, _brain, _h, create) = session_with(Mode::Drive, false, false, None);
    assert!(create.get("owner_token").is_none(), "{create}");
}

#[test]
fn the_local_log_keeps_no_confirm_summary() {
    let (mut c, mut brain, _h) = session(Mode::Background, true);
    brain.say(
        "confirm.request",
        json!({"confirm_id": "k1", "cmd_id": "c7", "summary": "type \"hunter2\"", "countdown_s": 60, "reason": "risk 0.9"}),
    );
    c.pump(T).unwrap();
    brain.expect("confirm.reply");
    let log = c.log.join("\n");
    assert!(!log.contains("hunter2"), "{log}");
    assert!(log.contains("confirm false: c7 (risk 0.9)"), "{log}");
}

#[test]
fn private_capture_stops_for_good_when_the_pid_is_reused() {
    let (mut c, mut brain, h) = session(Mode::DryRun, true);
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    h.alive.borrow_mut().insert(APP.pid, 999); // same pid, another process
    assert!(!c.capture_once().unwrap());
    h.alive.borrow_mut().insert(APP.pid, APP.start_time);
    assert!(!c.capture_once().unwrap(), "latched");
    assert!(brain.idle(), "nothing sent after the guard tripped");
    assert_eq!(*h.grabs.borrow(), 2);
    assert!(c.log.iter().any(|l| l.contains("pid was reused")));
}

#[test]
fn an_exited_target_is_gone_and_a_hidden_one_is_not() {
    let start = |windows: bool| {
        let (client_end, brain_end) = mem_pair();
        let (mut backends, h) = fakes::backends(Some(APP));
        if !windows {
            backends.capture = Box::new(fakes::FakeCapture {
                owner: Some(APP),
                ..Default::default()
            });
        }
        let mut cfg = ClientConfig::new("skynet-test/0.1");
        cfg.mode = Mode::Background;
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
        let mut brain = Brain(brain_end);
        brain.say("session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
        let mut c = Client::new(cfg, client_end, backends);
        c.start(Duration::from_secs(1)).unwrap();
        (c, brain, h)
    };
    // Minimized or on another desktop: no window to capture, the same process.
    let (mut c, _brain, h) = start(false);
    assert!(!c.capture_once().unwrap());
    assert!(!c.target_gone(), "{:?}", c.log);
    // It exits and its windows go with it: no frame is planned, so the
    // guard never sees one, and the app is gone all the same.
    h.alive.borrow_mut().clear();
    assert!(!c.capture_once().unwrap());
    assert!(c.target_gone(), "{:?}", c.log);
    assert_eq!(*h.grabs.borrow(), 0, "nothing was captured");

    // It exits while a window of it is still listed: the guard latches.
    let (mut c, _brain, h) = start(true);
    assert!(c.capture_once().unwrap());
    assert!(!c.target_gone());
    h.alive.borrow_mut().insert(APP.pid, 999); // its pid reused by another process
    assert!(!c.capture_once().unwrap());
    assert!(c.target_gone(), "{:?}", c.log);
    h.alive.borrow_mut().insert(APP.pid, APP.start_time);
    assert!(!c.capture_once().unwrap(), "still latched");
    assert!(c.target_gone(), "the latch is not undone");

    // Full screen has no target to lose.
    let (mut c, _brain, _h) = session(Mode::DryRun, false);
    c.capture_once().unwrap();
    assert!(!c.target_gone());
}

#[test]
fn escape_twice_nacks_and_stops_every_later_command() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Ignore);
    assert_eq!(c.on_user_event(esc(1.4)).unwrap(), Decision::KillAll);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": [], "released": []})
    );
    assert!(c.stopped());
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "background"}]),
    );
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.posted.borrow().is_empty());
    assert!(!c.capture_once().unwrap());
}

#[test]
fn guide_mode_refuses_every_acting_command_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::Guide, true);
    h.tree.borrow_mut().push(button("Search", [600, 300, 80, 30], true));
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    let el = json!({"table": "t1", "n": 1});
    // A brain (buggy or compromised) sending acting lines in guide: every one refused here.
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c2", "line": "press return", "frame_seq": 1},
            {"cmd_id": "c3", "line": "type \"hi\"", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c5", "line": "focus #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c6", "line": "scroll 10 10 0 3", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c7", "line": "say \"It is the blue button\"", "frame_seq": 1, "mode": "guide"},
        ]),
    );
    for res in &r[..6] {
        assert_eq!(res["ok"], json!(false), "{res}");
        assert_eq!(res["error"], json!("bad_command: guide mode never acts"), "{res}");
    }
    assert_eq!(r[6]["observed"]["via"], json!("noop"), "say is not input");
    assert!(h.posted.borrow().is_empty(), "nothing posted in guide");
    assert!(h.acted.borrow().is_empty(), "no accessibility action in guide");
}

#[test]
fn windows_private_session_announces_the_selected_display_before_the_first_frame() {
    use skynet_client_core::backend::{Capture, Frame};
    use skynet_client_core::privacy::{CapturePlan, WindowInfo};

    struct Screens(fakes::FakeCapture);

    impl Capture for Screens {
        fn displays(&self) -> Vec<DisplayInfo> {
            let screen = |id, origin| DisplayInfo {
                id,
                origin,
                ..self.0.display.clone()
            };
            vec![
                screen(1, [0.0, 0.0]),
                screen(3, [1280.0, 0.0]),
                screen(7, [-1280.0, -200.0]),
            ]
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            let d = self.displays().into_iter().find(|d| d.id == display)?;
            Some([d.origin[0], d.origin[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            vec![WindowInfo {
                owner: APP,
                rect: [-1280.0, -200.0, 1280.0, 800.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.0.grab(display, plan)
        }
    }

    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.capture = Box::new(Screens(fakes::FakeCapture {
        owner: Some(APP),
        ..Default::default()
    }));
    let mut cfg = ClientConfig::new("skynet-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 7,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    let create: SessionCreate = serde_json::from_value(brain.expect("session.create")).unwrap();
    assert_eq!(create.displays.iter().map(|d| d.id).collect::<Vec<_>>(), [7, 1, 3]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["display"], 7);
    assert_eq!(meta["region"], json!([-1280.0, -200.0, 1280.0, 800.0]));
    brain.expect("ax.elements");
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "p", "line": "click 10 10", "frame_seq": 1, "mode": "dry-run"}]),
    );
    assert_eq!(r[0]["observed"]["planned"][0], "mouse_move -1269.5 -189.5");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn each_capture_cycle_reads_the_live_display_layout() {
    // Public #748: a monitor moved after startup. The session refreshes the
    // layout before it reads bounds, so the frame's region follows the
    // monitor instead of the startup coordinates (Private mode found no
    // target window there before).
    use skynet_client_core::backend::{Capture, Frame};
    use skynet_client_core::privacy::{CapturePlan, WindowInfo};
    use std::cell::Cell;
    use std::rc::Rc;

    struct Moving {
        inner: fakes::FakeCapture,
        /// Where the OS has the monitor now; `live` catches up on refresh.
        os: Rc<Cell<[f64; 2]>>,
        live: [f64; 2],
    }

    impl Capture for Moving {
        fn refresh(&mut self) {
            self.live = self.os.get();
        }
        fn displays(&self) -> Vec<DisplayInfo> {
            vec![DisplayInfo {
                origin: self.live,
                ..self.inner.display.clone()
            }]
        }
        fn display_bounds(&self, _display: u32) -> Option<[f64; 4]> {
            let d = &self.inner.display;
            Some([self.live[0], self.live[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            // Windows are always read live, as on Windows.
            let o = self.os.get();
            vec![WindowInfo {
                owner: APP,
                rect: [o[0] + 10.0, o[1] + 10.0, 400.0, 300.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.inner.grab(display, plan)
        }
    }

    let os = Rc::new(Cell::new([0.0, 0.0]));
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, _h) = fakes::backends(Some(APP));
    backends.capture = Box::new(Moving {
        inner: fakes::FakeCapture {
            owner: Some(APP),
            ..Default::default()
        },
        os: os.clone(),
        live: [0.0, 0.0],
    });
    let mut cfg = ClientConfig::new("skynet-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    assert_eq!(
        brain.expect("media.frame.meta")["region"],
        json!([2.0, 2.0, 416.0, 316.0])
    );
    brain.expect("ax.elements");

    // The user moves the monitor 1280 points right and 200 down. The
    // window keeps its place on it; the region (8 points of padding)
    // follows.
    os.set([1280.0, 200.0]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    assert_eq!(
        brain.expect("media.frame.meta")["region"],
        json!([1282.0, 202.0, 416.0, 316.0])
    );
}

#[test]
fn session_create_carries_the_platform() {
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    let mut c = Client::new(
        ClientConfig::new("skynet-windows/0.1"),
        client_end,
        fakes::backends(None).0,
    );
    c.start(Duration::from_secs(1)).unwrap();
    assert_eq!(brain.expect("session.create")["platform"], json!("windows"));
    let (_, mut brain2) = {
        let (client_end, brain_end) = mem_pair();
        let mut b = Brain(brain_end);
        b.say("session.created", json!({"session": "s_2", "brain": "skynet/0.2"}));
        let mut c = Client::new(
            ClientConfig::new("skynet-test/0.1"),
            client_end,
            fakes::backends(None).0,
        );
        c.start(Duration::from_secs(1)).unwrap();
        (c, b)
    };
    assert_eq!(
        brain2.expect("session.create").get("platform"),
        None,
        "absent means macos"
    );
}

fn drive_session() -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(None);
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, handles)
}

fn cmd(id: &str, line: &str) -> Value {
    json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "drive"})
}

/// A monitor that hands out one batch of user events per poll, in order.
fn monitor(polls: Vec<Vec<UserEvent>>) -> Box<dyn FnMut() -> Vec<UserEvent>> {
    let mut polls = polls.into_iter();
    Box::new(move || polls.next().unwrap_or_default())
}

const CLICK: UserEvent = UserEvent {
    kind: UserEventKind::MouseDown,
    tag: 0,
    t: 1.0,
};

fn esc(t: f64) -> UserEvent {
    UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    }
}

#[test]
fn escape_twice_releases_what_the_agent_holds() {
    let (mut c, mut brain, h) = drive_session();
    let r = command(
        &mut brain,
        &mut c,
        json!([cmd("c1", "hold control"), cmd("c2", "hold mouse")]),
    );
    assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
    assert_eq!(h.held.borrow().names(), ["control", "mouse_left"]);
    c.on_user_event(esc(1.0)).unwrap();
    // The first Esc while the agent holds keys is already a takeover: it lets go.
    let first = brain.expect("computer.input.nack");
    assert_eq!(first["scope"], json!("user-input"));
    assert_eq!(first["released"], json!(["control", "mouse_left"]));
    assert_eq!(c.on_user_event(esc(1.3)).unwrap(), Decision::KillAll);
    assert_eq!(brain.expect("computer.input.nack")["scope"], json!("escape"));
    assert!(h.held.borrow().is_empty());
    let posted = h.posted.borrow();
    let tail: Vec<String> = posted.iter().rev().take(2).map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        tail,
        ["key_up control", "mouse_up left"],
        "button up, then the key, actually posted"
    );
}

#[test]
fn a_stop_mid_drag_lets_go_where_the_button_went_down() {
    // Esc twice, a takeover or exit while the agent drags: letting go over
    // whatever the pointer was dragged onto would fire it.
    let lines = ["move 10 72", "hold mouse", "move 640 360"];
    for stop in ["esc", "exit"] {
        let (mut c, mut brain, h) = drive_session();
        let batch: Vec<Value> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| cmd(&format!("c{i}"), l))
            .collect();
        let r = command(&mut brain, &mut c, json!(batch));
        assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
        let down = h.posted.borrow()[0].1.to_string(); // the move before the button went down
        if stop == "esc" {
            c.on_user_event(esc(1.0)).unwrap();
        } else {
            drop(c);
        }
        let posted = h.posted.borrow();
        let tail: Vec<String> = posted.iter().rev().take(2).rev().map(|(_, e)| e.to_string()).collect();
        assert_eq!(tail, [down.as_str(), "mouse_up left"], "{stop}");
        assert!(h.held.borrow().is_empty());
    }
    // The brain's own `release all` ends the drag where the pointer is.
    let (mut c, mut brain, h) = drive_session();
    let mut batch: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| cmd(&format!("c{i}"), l))
        .collect();
    batch.push(cmd("c9", "release all"));
    command(&mut brain, &mut c, json!(batch));
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(posted.len(), 4, "{posted:?}"); // no move back
    assert_eq!(posted[3], "mouse_up left");
}

#[test]
fn takeover_fires_while_a_batch_runs_and_the_rest_never_runs() {
    let (mut c, mut brain, h) = drive_session();
    // Nothing before c1; the user clicks before c2.
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK]]));
    brain.say(
        "computer.commands",
        json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "press a"), cmd("c3", "press b")]}),
    );
    c.pump(T).unwrap();
    let nack = brain.expect("computer.input.nack");
    assert_eq!(
        nack,
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(results[0]["ok"], json!(true));
    for r in &results[1..] {
        assert_eq!(r["error"], json!("bad_command: interrupted by the user"));
    }
    let keys: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        keys,
        ["key_down shift", "key_up shift"],
        "c2 and c3 never posted, shift let go"
    );
}

#[test]
fn escape_twice_mid_batch_stops_before_the_next_command_in_any_mode() {
    // Background: takeover is off, Esc twice still stops the batch at once.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![esc(1.0), esc(1.2)]]));
    let bg = |id: &str, n: u32| json!({"cmd_id": id, "line": format!("click {n} {n}"), "frame_seq": 1, "mode": "background"});
    brain.say(
        "computer.commands",
        json!({"cmds": [bg("c1", 10), bg("c2", 20), bg("c3", 30)]}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": ["c2", "c3"], "released": []})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        results.iter().map(|r| r["ok"].as_bool().unwrap()).collect::<Vec<_>>(),
        [true, false, false]
    );
    assert!(c.stopped());
    assert_eq!(h.posted.borrow().len(), 3, "only c1's move, down and up");
    // Every later batch is refused.
    let r = command(&mut brain, &mut c, json!([bg("c4", 40)]));
    assert_eq!(r[0]["error"], json!("bad_command: stopped by the user"));
    assert_eq!(h.posted.borrow().len(), 3);
}

#[test]
fn the_runner_loop_sees_takeover_while_the_agent_holds_a_key() {
    // Between brain messages nothing is in flight; a held key still makes the agent busy.
    let (mut c, mut brain, h) = drive_session();
    command(&mut brain, &mut c, json!([cmd("c1", "hold control")]));
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Interrupt);
    assert_eq!(brain.expect("computer.input.nack")["released"], json!(["control"]));
    assert!(h.held.borrow().is_empty());
    // Nothing held, nothing in flight: a click is the user's own business.
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
}

#[test]
fn every_poll_lets_go_again_of_what_the_os_kept_down() {
    let (mut c, _brain, h) = drive_session();
    let before = *h.release_retries.borrow();
    c.poll_user().unwrap();
    c.poll_user().unwrap();
    assert_eq!(*h.release_retries.borrow(), before + 2);
}

/// The session is replaced or ends while UAC blocks input: no later poll
/// tries again, so the end itself does, for a moment.
#[test]
fn a_client_that_ends_lets_go_again_of_what_the_os_kept_down() {
    let (mut c, mut brain, h) = drive_session();
    command(&mut brain, &mut c, json!([cmd("c1", "hold control")]));
    *h.release_blocked.borrow_mut() = 3;
    drop(c);
    assert!(h.held.borrow().is_empty(), "nothing stays down");
    // One that stays blocked does not hold up the end for long.
    let (mut c, mut brain, h) = drive_session();
    command(&mut brain, &mut c, json!([cmd("c1", "hold control")]));
    *h.release_blocked.borrow_mut() = u32::MAX;
    let t0 = std::time::Instant::now();
    drop(c);
    let took = t0.elapsed().as_secs_f64();
    assert!((1.0..2.5).contains(&took), "{took} s");
}

#[test]
fn background_mode_never_takes_over_but_esc_twice_still_stops() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK], vec![CLICK]]));
    let bg = |id: &str, line: &str| json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
    let r = command(
        &mut brain,
        &mut c,
        json!([bg("c1", "click 10 10"), bg("c2", "click 20 20")]),
    );
    assert!(
        r.iter().all(|r| r["ok"] == json!(true)),
        "the user keeps working elsewhere: {r:?}"
    );
    assert_eq!(h.posted.borrow().len(), 6);
    c.set_user_monitor(monitor(vec![vec![esc(2.0), esc(2.2)]]));
    assert_eq!(c.poll_user().unwrap(), Decision::KillAll);
    assert!(c.stopped());
}

#[test]
fn a_failed_post_releases_and_so_do_release_all_and_exit() {
    let (mut c, mut brain, h) = drive_session();
    // Windows cuts the post short after the first event of `press control+c`.
    *h.fail_after.borrow_mut() = Some(1);
    let r = command(&mut brain, &mut c, json!([cmd("c1", "press control+c")]));
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.held.borrow().is_empty(), "control was let go");
    assert!(
        h.released.borrow().contains(&vec!["control".to_string()]),
        "{:?}",
        h.released.borrow()
    );
    assert_eq!(h.posted.borrow().last().unwrap().1.to_string(), "key_up control");
    // `release all` lets go of everything.
    command(&mut brain, &mut c, json!([cmd("c2", "hold shift")]));
    let r = command(&mut brain, &mut c, json!([cmd("c3", "release all")]));
    assert_eq!(r[0]["observed"]["released"], json!(["shift"]));
    // Exit (or an error unwinding the client) lets go too.
    command(&mut brain, &mut c, json!([cmd("c4", "hold option")]));
    drop(c);
    assert_eq!(h.released.borrow().last().unwrap(), &vec!["option".to_string()]);
    assert!(h.held.borrow().is_empty());
}

/// A scroll longer than one line goes is no failure, and says what is left.
#[test]
fn a_scroll_that_is_cut_says_what_is_left() {
    let (mut c, mut brain, _h) = drive_session();
    for (line, left) in [("scroll 10 20 0 12000", json!(null)), ("scroll 10 20 -20000 300", json!([-8000, 0]))] {
        let r = command(&mut brain, &mut c, json!([cmd("c1", line)]));
        assert_eq!((r[0]["ok"].clone(), r[0]["observed"]["scroll_left"].clone()), (json!(true), left), "{line}");
    }
}

fn open(name: &str, mode: Mode) -> Value {
    json!([{"cmd_id": "c1", "line": format!("open \"{name}\""), "frame_seq": 1, "mode": mode.as_str()}])
}

fn app_window(pid: u32, exe: &str, title: &str, minimized: bool) -> AppWindow {
    AppWindow {
        hwnd: pid as isize,
        pid,
        exe: exe.into(),
        description: Some(title.into()),
        title: title.into(),
        minimized,
    }
}

#[test]
fn open_is_planned_in_dry_run_and_never_leaves_the_target() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    h.launcher.borrow_mut().windows.push(app_window(77, "claude", "Claude", true));
    let r = command(&mut brain, &mut c, open("Claude", Mode::DryRun));
    assert_eq!(
        r[0]["observed"],
        json!({"via": "dry-run", "planned": ["restore and bring forward Claude"], "open": "app", "found": "running"})
    );
    let r = command(&mut brain, &mut c, open("Nowhere", Mode::DryRun));
    assert_eq!(r[0]["error"], json!("open_not_found"));
    assert!(h.launcher.borrow().brought.is_empty() && h.launcher.borrow().launched.is_empty());

    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.launcher.borrow_mut().windows.push(app_window(77, "claude", "Claude", false));
    let r = command(&mut brain, &mut c, open("Claude", Mode::Background));
    assert_eq!(
        r[0]["error"],
        json!("off_target_app: Background acts only in FixtureApp. Pick Claude as the app, or use Drive.")
    );
    assert!(h.launcher.borrow().brought.is_empty());
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn background_restores_its_own_app_without_taking_focus() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.launcher.borrow_mut().windows.push(app_window(APP.pid, "FixtureApp", "Fixture", true));
    let r = command(&mut brain, &mut c, open("fixtureapp.exe", Mode::Background));
    assert_eq!(
        r[0]["observed"],
        json!({"via": "workspace", "open": "app", "found": "running", "launched": false, "activated": false})
    );
    let l = h.launcher.borrow();
    assert_eq!(l.brought.len(), 1);
    assert_eq!((l.brought[0].0.pid, l.brought[0].1), (APP.pid, false), "never brought to the front");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn the_log_tells_a_window_that_was_shown_again_from_one_that_stayed_minimized() {
    for (stays, said) in [(false, "shown again"), (true, "still minimized")] {
        let (mut c, mut brain, h) = session(Mode::Background, true);
        h.launcher.borrow_mut().windows.push(app_window(APP.pid, "FixtureApp", "Fixture", true));
        h.launcher.borrow_mut().stays_minimized = stays;
        let r = command(&mut brain, &mut c, open("FixtureApp", Mode::Background));
        assert_eq!(r[0]["ok"], json!(true));
        let line = c.log.iter().find(|l| l.starts_with("open app: ")).expect("it is logged");
        assert!(line.ends_with(said), "{line}");
    }
}

#[test]
fn drive_brings_a_running_app_forward_or_launches_it() {
    let (mut c, mut brain, h) = drive_session();
    h.launcher.borrow_mut().windows.push(app_window(77, "claude", "Claude", true));
    let r = command(&mut brain, &mut c, open("claude", Mode::Drive));
    assert_eq!(
        r[0]["observed"],
        json!({"via": "workspace", "open": "app", "found": "running", "launched": false, "activated": true, "opened_app": "Claude"})
    );
    assert!(h.launcher.borrow().brought[0].1);

    h.launcher.borrow_mut().shortcuts.push(Shortcut { name: "Slack".into(), path: r"C:\S\Slack.lnk".into() });
    let r = command(&mut brain, &mut c, open("Slack", Mode::Drive));
    assert_eq!(
        r[0]["observed"],
        json!({"via": "workspace", "open": "app", "found": "start-menu", "launched": true, "opened_app": "Slack"})
    );
    let r = command(&mut brain, &mut c, open("https://example.com", Mode::Drive));
    assert_eq!(r[0]["observed"], json!({"via": "workspace", "open": "url", "found": "link", "launched": true}));
    let launched = h.launcher.borrow().launched.clone();
    assert_eq!(launched.len(), 2);
    assert!(launched.iter().all(|(_, front)| *front));

    h.launcher.borrow_mut().fail = Some("open_failed: no".into());
    let r = command(&mut brain, &mut c, open("Slack", Mode::Drive));
    assert_eq!(r[0]["error"], json!("open_failed: no"));
    assert!(h.posted.borrow().is_empty(), "open posts no input");
}

#[test]
fn a_request_goes_with_the_state_and_the_pointer() {
    let desk = FakeDesk { front: front(APP, "Fixture"), focus: focused(APP, "field", "Name"), ..Default::default() };
    let (mut c, mut brain, h) = told_session(Mode::Drive, true, true, desk);
    c.set_request_pointer(Some(OVER_APP));
    c.capture_for_request().unwrap();
    c.send_text("click").unwrap();
    let sent = sent_until(&mut brain, "input.text.append");
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0].0, "client.state");
    assert_eq!(
        sent[0].1,
        json!({"held": [], "frontmost_app": "FixtureApp", "drive_consent": true,
               "ax_focus": {"role": "field", "title": "Name", "id": "f_1"}})
    );
    assert_eq!(sent[1].1, json!({"text": "click", "pointer": {"x": 300.0, "y": 200.0}}));
    assert_eq!(h.desk.borrow().as_ref().unwrap().reads, [(Mode::Drive, Some(APP))]);

    // The end of a push to talk too; and only the request it was set for.
    c.set_request_pointer(Some(OVER_APP));
    c.audio_end().unwrap();
    assert_eq!(brain.expect("input.audio.end"), json!({"pointer": {"x": 300.0, "y": 200.0}}));
    c.send_text("scroll down").unwrap();
    assert_eq!(brain.expect("input.text.append"), json!({"text": "scroll down"}));
    c.set_request_pointer(Some(OVER_APP));
    c.send_replay("click").unwrap();
    assert_eq!(brain.expect("input.text.append"), json!({"text": "click", "replay": true}));
    c.send_text("click").unwrap();
    assert_eq!(brain.expect("input.text.append"), json!({"text": "click"}), "nor one a replay left behind");
}

/// A brain from before this refuses fields it does not know: it gets what it
/// got from a client of its own version.
#[test]
fn an_older_brain_gets_neither_the_state_nor_the_pointer() {
    let desk = FakeDesk { front: front(APP, "Fixture"), focus: focused(APP, "field", "Name"), ..Default::default() };
    let (mut c, mut brain, h) = told_session(Mode::Drive, true, false, desk);
    c.set_request_pointer(Some(OVER_APP));
    c.capture_for_request().unwrap();
    c.send_text("click").unwrap();
    assert_eq!(sent_until(&mut brain, "input.text.append"), [("input.text.append".to_string(), json!({"text": "click"}))]);
    c.set_request_pointer(Some(OVER_APP));
    c.audio_end().unwrap();
    assert_eq!(brain.expect("input.audio.end"), json!({}));
    command(&mut brain, &mut c, json!([{"cmd_id": "c_1", "line": "hold shift", "mode": "drive"}]));
    assert!(states(&mut c, &mut brain, Duration::from_millis(300)).is_empty());
    assert!(h.desk.borrow().as_ref().unwrap().reads.is_empty(), "nothing is asked for nobody");
}

/// Private mode: of another app the brain hears neither the name nor the
/// focus, nor that the pointer was over it.
#[test]
fn client_state_never_tells_of_another_app() {
    for (mode, focus) in [
        (Mode::Drive, focused(OTHER, "field", "Dear diary")),
        (Mode::Drive, Some(Focused::Password { owner: OTHER })),
        (Mode::Background, focused(OTHER, "button", "Dear diary")),
        (Mode::DryRun, None),
    ] {
        let desk = FakeDesk { front: front(OTHER, "Dear diary"), focus, ..Default::default() };
        let (mut c, mut brain, _) = told_session(mode, true, true, desk);
        c.set_request_pointer(Some(PointerAt { owner: Some(OTHER), ..OVER_APP }));
        c.capture_for_request().unwrap();
        c.send_text("click").unwrap();
        let sent = sent_until(&mut brain, "input.text.append");
        let state = &sent[0].1;
        assert_eq!((&state["frontmost_app"], state.get("ax_focus")), (&Value::Null, None), "{mode:?}");
        assert_eq!(sent[1].1, json!({"text": "click"}));
        assert!(!format!("{sent:?}").contains("diary"));
    }
}

#[test]
fn a_password_field_is_told_as_one_and_an_unread_focus_as_none() {
    let desk = FakeDesk { front: front(APP, "x"), focus: Some(Focused::Password { owner: APP }), ..Default::default() };
    let (mut c, mut brain, h) = told_session(Mode::Background, true, true, desk);
    c.capture_for_request().unwrap();
    c.audio_end().unwrap();
    let state = sent_until(&mut brain, "input.audio.end").remove(0).1;
    assert_eq!(state["ax_focus"], json!({"role": "password", "title": ""}));

    // An app that does not answer holds the request up for a moment at most,
    // and what was known of the focus is not said again.
    h.desk.borrow_mut().as_mut().unwrap().focus = None;
    let start = Instant::now();
    c.capture_for_request().unwrap();
    c.audio_end().unwrap();
    assert!(start.elapsed() < Duration::from_millis(1000), "{:?}", start.elapsed());
    let state = sent_until(&mut brain, "input.audio.end").remove(0).1;
    assert_eq!((state.get("ax_focus"), &state["frontmost_app"]), (None, &json!("FixtureApp")));
    // Nor does it keep a later request from telling who is in front now.
    h.desk.borrow_mut().as_mut().unwrap().front = front(OTHER, "Dear diary");
    c.capture_for_request().unwrap();
    c.audio_end().unwrap();
    let state = sent_until(&mut brain, "input.audio.end").remove(0).1;
    assert_eq!((state.get("ax_focus"), &state["frontmost_app"]), (None, &Value::Null));
    h.desk.borrow_mut().as_mut().unwrap().front = front(APP, "x");
    // It is told once it is read.
    h.desk.borrow_mut().as_mut().unwrap().focus = focused(APP, "button", "Save");
    let later = states(&mut c, &mut brain, Duration::from_millis(100));
    assert_eq!(later.last().unwrap()["ax_focus"], json!({"role": "button", "title": "Save", "id": "f_1"}));
}

/// After a command the focus is read again, with the command it came after,
/// and told once more when the brain trusts it. Nothing while nothing runs.
#[test]
fn the_state_follows_commands_and_rests_with_them() {
    let desk = FakeDesk { front: front(APP, "Editor"), focus: focused(APP, "field", "Name"), ..Default::default() };
    let (mut c, mut brain, h) = told_session(Mode::Drive, false, true, desk);
    c.capture_for_request().unwrap();
    c.send_text("fill it in").unwrap();
    sent_until(&mut brain, "input.text.append");
    // What is held is told before the result of the line that holds it.
    brain.say("computer.commands", json!({"cmds": [{"cmd_id": "c_0001", "line": "hold shift", "mode": "drive"}]}));
    c.pump(T).unwrap();
    let sent = sent_until(&mut brain, "computer.command.results");
    assert_eq!((sent[0].0.as_str(), &sent[0].1["held"]), ("client.state", &json!(["shift"])), "{sent:?}");
    assert_eq!(sent[0].1["ax_focus"]["id"], "f_1", "Shift leaves the focus where it is");
    brain.say("computer.commands", json!({"cmds": [{"cmd_id": "c_0002", "line": "release shift", "mode": "drive"}]}));
    c.pump(T).unwrap();
    assert_eq!(sent_until(&mut brain, "computer.command.results")[0].1["held"], json!([]));

    // After a line that may move the focus it is not looked at before the
    // brain trusts it: the app may still be moving it.
    brain.say("computer.commands", json!({"cmds": [{"cmd_id": "c_0003", "line": "press tab", "mode": "drive"}]}));
    c.pump(T).unwrap();
    sent_until(&mut brain, "computer.command.results");
    let reads = |h: &FakeHandles| h.desk.borrow().as_ref().unwrap().reads.len();
    let before = reads(&h);
    let told = states(&mut c, &mut brain, Duration::from_millis(900));
    assert!(told.len() == 1 && told[0].get("ax_focus").is_none(), "unknown meanwhile: {told:?}");
    assert_eq!(reads(&h), before);
    let told = states(&mut c, &mut brain, Duration::from_millis(800));
    let want = json!({"held": [], "frontmost_app": "Editor", "drive_consent": true,
                      "ax_focus": {"role": "field", "title": "Name", "after_cmd": "c_0003", "id": "f_1"}});
    assert_eq!(told, [want]);
    assert_eq!(reads(&h), before + 1);
    // Then nobody looks, and the focus is taken back: the person may move it.
    assert!(states(&mut c, &mut brain, Duration::from_millis(1300)).is_empty());
    let told = states(&mut c, &mut brain, Duration::from_millis(1500));
    assert_eq!(told, [json!({"held": [], "frontmost_app": "Editor", "drive_consent": true})]);
    assert_eq!(reads(&h), before + 1, "nothing is asked while nothing runs");
}

/// After `open` the app from before is not told to be in front any more before
/// the line's result goes out, or a "done" right behind it would be refused.
#[test]
fn the_app_an_open_replaces_is_taken_back_before_the_result() {
    let desk = FakeDesk { front: front(OTHER, "Editor"), focus: Some(Focused::Unknown), ..Default::default() };
    let (mut c, mut brain, h) = told_session(Mode::Drive, false, true, desk);
    h.launcher.borrow_mut().shortcuts.push(Shortcut { name: "Slack".into(), path: r"C:\S\Slack.lnk".into() });
    c.capture_for_request().unwrap();
    c.send_text("open it").unwrap();
    assert_eq!(sent_until(&mut brain, "input.text.append")[0].1["frontmost_app"], "Editor");
    brain.say("computer.commands", json!({"cmds": open("Slack", Mode::Drive)}));
    c.pump(T).unwrap();
    let sent = sent_until(&mut brain, "computer.command.results");
    assert_eq!((sent[0].0.as_str(), &sent[0].1["frontmost_app"]), ("client.state", &Value::Null), "{sent:?}");
    // It never came: that is told once it had its time.
    assert!(states(&mut c, &mut brain, Duration::from_millis(900)).iter().all(|s| s["frontmost_app"].is_null()));
    let told = states(&mut c, &mut brain, Duration::from_millis(800));
    assert_eq!(told.last().unwrap()["frontmost_app"], "Editor");
}

/// A request asks for the focus anew: an answer still on its way says what it
/// was before the person asked.
#[test]
fn a_request_does_not_go_with_a_focus_from_before_it() {
    let desk = FakeDesk { front: front(APP, "Editor"), focus: None, ..Default::default() };
    let (mut c, mut brain, h) = told_session(Mode::Drive, false, true, desk);
    c.capture_for_request().unwrap(); // its read never ends
    let reads = h.desk.borrow().as_ref().unwrap().reads.len();
    c.capture_for_request().unwrap();
    assert_eq!(h.desk.borrow().as_ref().unwrap().reads.len(), reads + 1);
    c.send_text("press enter").unwrap();
    for (kind, data) in sent_until(&mut brain, "input.text.append") {
        assert!(kind != "client.state" || data.get("ax_focus").is_none(), "{data}");
    }
}

/// Click a field, type, Return: the field is told a moment after each line, so
/// the brain need not ask. After a click on a button it is told only once a
/// dialog had time to open.
#[test]
fn a_field_that_was_clicked_is_told_at_once_and_a_button_later() {
    for (role, soon) in [("field", true), ("button", false)] {
        let desk = FakeDesk { front: front(APP, "Editor"), focus: focused(APP, role, "Name"), ..Default::default() };
        let (mut c, mut brain, _) = told_session(Mode::Drive, false, true, desk);
        c.capture_for_request().unwrap();
        c.send_text("fill it in").unwrap();
        sent_until(&mut brain, "input.text.append");
        for (id, line) in [("c_0001", "click 200 200"), ("c_0002", "type \"a b\"")] {
            brain.say("computer.commands", json!({"cmds": [{"cmd_id": id, "line": line, "mode": "drive", "frame_seq": 1}]}));
            c.pump(T).unwrap();
            assert_eq!(sent_until(&mut brain, "computer.command.results").pop().unwrap().1["results"][0]["ok"], true);
            let told = states(&mut c, &mut brain, Duration::from_millis(600));
            let known = told.iter().any(|s| s["ax_focus"]["after_cmd"] == id);
            assert_eq!(known, soon, "{role} {line}: {told:?}");
        }
    }
}

/// A line nobody was asked about because of the focus told is posted only
/// while that very element has the focus.
#[test]
fn a_line_that_counts_on_the_focus_is_posted_only_there() {
    let name = || focused(APP, "field", "Name");
    let other = |id: &str| match name() {
        Some(Focused::Element { role, name, owner, rect, .. }) => Some(Focused::Element { role, name, owner, rect, id: id.into() }),
        f => f,
    };
    for (now, id, posts) in [
        (name(), "f_1", true),
        (other("2"), "f_1", false),
        (focused(APP, "button", "Delete all"), "f_1", false),
        (Some(Focused::Unknown), "f_1", false),
        (None, "f_1", false),
        (name(), "f_7", false),
    ] {
        let desk = FakeDesk { front: front(APP, "Editor"), focus: name(), ..Default::default() };
        let (mut c, mut brain, h) = told_session(Mode::Drive, false, true, desk);
        c.capture_for_request().unwrap();
        c.send_text("enter it").unwrap();
        assert_eq!(sent_until(&mut brain, "input.text.append")[0].1["ax_focus"]["id"], "f_1");
        // The app opens its own dialog; the session has not looked since.
        h.desk.borrow_mut().as_mut().unwrap().focus = now.clone();
        let r = command(&mut brain, &mut c, json!([{"cmd_id": "c_0001", "line": "press return", "mode": "drive", "expect_focus": id}]));
        assert_eq!(r[0]["ok"], posts, "{now:?} {id}: {r:?}");
        assert_eq!(h.posted.borrow().is_empty(), !posts, "{now:?} {id}");
        if !posts {
            assert_eq!(r[0]["error"], FOCUS_CHANGED);
            // Confirmed by the person: it goes where the focus is.
            let r = command(&mut brain, &mut c, json!([{"cmd_id": "c_0001", "line": "press return", "mode": "drive"}]));
            assert_eq!((&r[0]["ok"], h.posted.borrow().is_empty()), (&json!(true), false));
        }
    }
}

/// The session's thread was held up for so long that the focus told counts no
/// more: it is taken back before the waiting line runs, which posts nothing.
#[test]
fn an_old_focus_is_taken_back_before_a_waiting_line_runs() {
    let desk = FakeDesk { front: front(APP, "Editor"), focus: focused(APP, "field", "Name"), ..Default::default() };
    let (mut c, mut brain, h) = told_session(Mode::Drive, false, true, desk);
    c.capture_for_request().unwrap();
    c.send_text("enter it").unwrap();
    sent_until(&mut brain, "input.text.append");
    brain.say("computer.commands", json!({"cmds": [{"cmd_id": "c_0001", "line": "press return", "mode": "drive", "expect_focus": "f_1"}]}));
    std::thread::sleep(Duration::from_millis(2600));
    c.pump(T).unwrap();
    let sent = sent_until(&mut brain, "computer.command.results");
    assert_eq!((sent[0].0.as_str(), sent[0].1.get("ax_focus")), ("client.state", None), "{sent:?}");
    assert_eq!(sent.last().unwrap().1["results"][0]["error"], FOCUS_CHANGED);
    assert!(h.posted.borrow().is_empty());
}

/// A brain that takes the state but would not have the focus checked (the
/// Python one) is told of a password field and of no other focus.
#[test]
fn a_brain_that_does_not_have_the_focus_checked_hears_of_password_fields_only() {
    for (focus, told) in [
        (focused(APP, "field", "Name"), None),
        (Some(Focused::Password { owner: APP }), Some(json!({"role": "password", "title": ""}))),
    ] {
        let desk = FakeDesk { front: front(APP, "Editor"), focus, ..Default::default() };
        let created = json!({"session": "s_1", "brain": "skynet/0.2", "request_pointer": true});
        let (mut c, mut brain, _) = session_created(Mode::Drive, false, created, |_, h| *h.desk.borrow_mut() = Some(desk));
        c.capture_for_request().unwrap();
        c.send_text("enter it").unwrap();
        let sent = sent_until(&mut brain, "input.text.append");
        assert_eq!((sent[0].1.get("ax_focus"), &sent[0].1["frontmost_app"]), (told.as_ref(), &json!("Editor")));
    }
}

/// The end of a task lets go of what is held, and the brain is told so.
#[test]
fn keys_let_go_of_with_a_label_are_told() {
    let (mut c, mut brain, _) = told_session(Mode::Drive, false, true, FakeDesk::default());
    c.capture_for_request().unwrap();
    c.send_text("hold it").unwrap();
    sent_until(&mut brain, "input.text.append");
    brain.say("computer.commands", json!({"cmds": [{"cmd_id": "c_0001", "line": "hold shift", "mode": "drive"}]}));
    c.pump(T).unwrap();
    assert_eq!(sent_until(&mut brain, "computer.command.results")[0].1["held"], json!(["shift"]));
    brain.say("computer.label.updated", json!({"label": "Listening"}));
    let told = states(&mut c, &mut brain, Duration::from_millis(60));
    assert_eq!(told[0]["held"], json!([]), "{told:?}");
}

/// While the brain plans, a change is told within about a second; the same
/// state is not told again.
#[test]
fn a_change_is_told_while_the_brain_plans() {
    let desk = FakeDesk { front: front(APP, "Editor"), focus: Some(Focused::Unknown), ..Default::default() };
    let (mut c, mut brain, h) = told_session(Mode::DryRun, false, true, desk);
    c.capture_for_request().unwrap();
    c.send_text("go").unwrap();
    sent_until(&mut brain, "input.text.append");
    brain.say("computer.label.updated", json!({"label": "Thinking"}));
    assert!(states(&mut c, &mut brain, Duration::from_millis(1200)).is_empty());
    h.desk.borrow_mut().as_mut().unwrap().front = front(OTHER, "Mail");
    let told = states(&mut c, &mut brain, Duration::from_millis(1200));
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0], json!({"held": [], "frontmost_app": "Mail"}));
    assert!(h.desk.borrow().as_ref().unwrap().reads.is_empty(), "a dry run asks no app for its focus");
}

/// Full screen: a pointer on the captured display, wherever that lies, and
/// not on another; nor on one that changed since the brain was told of it.
#[test]
fn a_pointer_counts_only_on_the_captured_display() {
    let left = |b: &mut Backends| {
        let mut capture = fakes::FakeCapture::new();
        (capture.display.origin, capture.display.scale) = ([-1280.0, -200.0], 1.25);
        b.capture = Box::new(capture);
    };
    let created = json!({"session": "s_1", "brain": "skynet/0.2", "request_pointer": true});
    let (mut c, mut brain, _) = session_created(Mode::DryRun, false, created, |b, _| left(b));
    c.capture_for_request().unwrap();
    for (x, y, over) in [(-1280.0, -200.0, true), (-1.0, 599.0, true), (0.0, 100.0, false), (-5.0, 600.0, false)] {
        c.set_request_pointer(Some(PointerAt { x, y, owner: None }));
        c.send_text("click").unwrap();
        let sent = sent_until(&mut brain, "input.text.append").pop().unwrap().1;
        assert_eq!(sent.get("pointer"), over.then(|| json!({"x": x, "y": y})).as_ref(), "{x} {y}");
    }
}

/// Private mode: the pointer must be over the app, inside what the newest
/// frame shows of it.
#[test]
fn a_pointer_outside_the_apps_frame_does_not_count() {
    let (mut c, mut brain, _) = told_session(Mode::DryRun, true, true, FakeDesk::default());
    c.set_request_pointer(Some(OVER_APP));
    c.send_text("click").unwrap();
    assert_eq!(brain.expect("input.text.append"), json!({"text": "click"}), "no frame yet");
    c.capture_for_request().unwrap();
    for (at, over) in [(OVER_APP, true), (PointerAt { x: 1200.0, ..OVER_APP }, false), (PointerAt { owner: None, ..OVER_APP }, false)] {
        c.set_request_pointer(Some(at));
        c.send_text("click").unwrap();
        let sent = sent_until(&mut brain, "input.text.append").pop().unwrap().1;
        assert_eq!(sent.get("pointer").is_some(), over, "{at:?}");
    }
}

#[test]
fn a_dry_run_acknowledges_a_wait_without_waiting() {
    let batch = json!({"cmds": [cmd("c1", "say \"a\""), cmd("c2", "wait 10000"), cmd("c3", "say \"b\"")]});
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    brain.say("computer.commands", batch.clone());
    c.pump(T).unwrap();
    let results = brain.expect("computer.command.results")["results"].clone();
    let told: Vec<_> = results.as_array().unwrap().iter().map(|r| (r["cmd_id"].as_str().unwrap(), &r["ok"], &r["observed"])).collect();
    let noop = json!({"via": "noop"});
    assert_eq!(told, [("c1", &json!(true), &noop), ("c2", &json!(true), &noop), ("c3", &json!(true), &noop)]);

    // Every other mode waits: what follows the wait is not run yet.
    for (mode, private) in [(Mode::Guide, false), (Mode::Background, true), (Mode::Drive, false)] {
        let (mut c, mut brain, _) = session(mode, private);
        brain.say("computer.commands", batch.clone());
        c.pump(T).unwrap();
        assert_eq!(brain.expect("computer.command.results")["results"].as_array().unwrap().len(), 1, "{mode:?}");
        c.pump(Duration::ZERO).unwrap();
        assert!(brain.idle(), "{mode:?}");
    }
}

#[test]
fn a_wait_holds_back_later_commands_and_the_session_stays_responsive() {
    let (mut c, mut brain, _) = session(Mode::Guide, false);
    let ids = |v: Value| -> Vec<Value> {
        let results = v["results"].as_array().unwrap();
        results.iter().map(|r| r["cmd_id"].clone()).collect()
    };
    let start = Instant::now();
    let line = |id: &str, line: &str| json!({"cmd_id": id, "line": line});
    brain.say(
        "computer.commands",
        json!({"cmds": [line("c1", "say \"a\""), line("c2", "wait 150"), line("c3", "say \"b\"")]}),
    );
    c.pump(T).unwrap();
    assert_eq!(ids(brain.expect("computer.command.results")), ["c1"]);
    // Frames, queries and more commands are handled while it waits.
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    brain.expect("ax.result");
    brain.say("computer.commands", json!({"cmds": [line("c4", "say \"c\"")]}));
    c.pump(T).unwrap();
    assert!(brain.idle(), "c4 keeps its place in the queue");
    while c.results.len() < 4 {
        c.pump(Duration::from_secs(5)).unwrap(); // returns when the wait is over, not after 5 s
    }
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(150) && took < Duration::from_secs(3),
        "{took:?}"
    );
    assert_eq!(ids(brain.expect("computer.command.results")), ["c2", "c3", "c4"]);
}

#[test]
fn stop_cuts_a_wait_short_and_drops_what_follows() {
    let batch = json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "wait 60"), cmd("c3", "press a")]});
    let (mut c, mut brain, h) = drive_session();
    brain.say("computer.commands", batch.clone());
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Interrupt);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let refused = brain.expect("computer.command.results")["results"].clone();
    assert_eq!(refused[1]["error"], json!("bad_command: interrupted by the user"));

    // The brain ends the next task: nothing is sent back, and Shift comes up.
    label(&mut brain, &mut c, "Paused");
    brain.say("computer.commands", batch);
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    brain.say("computer.label.updated", json!({"label": "Paused"}));
    std::thread::sleep(Duration::from_millis(80)); // the wait is over too, but the task ended first
    c.pump(T).unwrap();
    c.pump(Duration::ZERO).unwrap();
    assert!(brain.idle());
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    let once = ["key_down shift", "key_up shift"];
    assert_eq!(posted, [once, once].concat(), "never `press a`");
}

/// Over a real socket: a stop that has reached this PC when the session looks
/// comes before the command that was held back, however short a time ago.
#[test]
fn a_stop_that_has_just_arrived_comes_before_a_held_back_command() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}{SESSION_PATH}", listener.local_addr().unwrap());
    let accept = std::thread::spawn(move || tungstenite::accept(listener.accept().unwrap().0).unwrap());
    let client_end = WsTransport::connect(&url, Duration::from_secs(10)).unwrap();
    let mut brain = accept.join().unwrap();
    brain.get_ref().set_nodelay(true).unwrap();
    let mut say = |kind: &str, data: Value| {
        let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        brain.send(tungstenite::Message::text(env.to_string())).unwrap();
    };
    let (backends, h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    say("session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(10)).unwrap();
    assert!(c.capture_once().unwrap());
    // Without a stop the command does run once the wait is over.
    say("computer.commands", json!({"cmds": [cmd("c1", "wait 1"), cmd("c2", "press a")]}));
    while c.results.len() < 2 {
        c.pump(Duration::from_secs(10)).unwrap();
    }
    assert!(!h.posted.borrow().is_empty(), "{:?}", c.results);
    let mut ran = vec![];
    for micros in [0, 20, 50, 100] {
        h.posted.borrow_mut().clear();
        for round in 1..=100 {
            say("computer.commands", json!({"cmds": [cmd("c1", "wait 1"), cmd("c2", "press a")]}));
            while c.pump(Duration::from_secs(10)).unwrap().is_none() {}
            std::thread::sleep(Duration::from_millis(2)); // the wait is over
            say("computer.label.updated", json!({"label": "Paused"}));
            let sent = Instant::now();
            while sent.elapsed() < Duration::from_micros(micros) {
                std::hint::spin_loop();
            }
            c.pump(Duration::ZERO).unwrap();
            while c.labels.len() < round {
                c.pump(Duration::from_secs(10)).unwrap();
            }
        }
        c.labels.clear();
        ran.push((micros, h.posted.borrow().iter().filter(|(_, e)| e.to_string() == "key_down a").count()));
    }
    assert_eq!(ran, [(0, 0), (20, 0), (50, 0), (100, 0)], "(us after the stop, times `press a` ran in 100)");
}

#[test]
fn drive_without_consent_is_refused_and_posts_nothing() {
    let (client_end, brain_end) = mem_pair();
    let (backends, h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("skynet-test/0.1");
    cfg.mode = Mode::Drive;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "skynet/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    assert_eq!(
        brain.expect("session.create")["drive_consent"],
        json!(false),
        "the brain hears it too"
    );
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    let r = command(
        &mut brain,
        &mut c,
        json!([cmd("c1", "click 10 10"), cmd("c2", "type \"hi\""), cmd("c3", "hold control")]),
    );
    for r in &r {
        assert_eq!(r["error"], json!("bad_command: drive needs consent"), "{r}");
    }
    assert!(h.posted.borrow().is_empty() && h.held.borrow().is_empty());
}

#[test]
fn the_person_moving_the_mouse_takes_over_a_drive_batch() {
    let (mut c, mut brain, h) = drive_session();
    let mv = |t| UserEvent {
        kind: UserEventKind::MouseMove,
        tag: 0,
        t,
    };
    // One small jiggle is not a takeover; a real move is.
    c.set_user_monitor(monitor(vec![vec![], vec![mv(1.0)], vec![mv(1.05), mv(1.1)]]));
    brain.say(
        "computer.commands",
        json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "press a"), cmd("c3", "press b")]}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "user-input", "cmd_ids": ["c3"], "released": ["shift"]})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        results.iter().map(|r| r["ok"].as_bool().unwrap()).collect::<Vec<_>>(),
        [true, true, false]
    );
    assert!(h.held.borrow().is_empty());
    // The agent's own moves (tagged) never take over.
    label(&mut brain, &mut c, "Paused");
    command(&mut brain, &mut c, json!([cmd("c4", "hold control")]));
    let ours = |t| UserEvent {
        kind: UserEventKind::MouseMove,
        tag: EVENT_TAG,
        t,
    };
    c.set_user_monitor(monitor(vec![vec![ours(2.0), ours(2.01), ours(2.02), ours(2.03)]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
    assert_eq!(h.held.borrow().names(), ["control"]);
}

#[test]
fn memory_goes_out_as_memory_set_capped_and_task_origin_is_read() {
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    c.set_memory("Stated preferences: I use Arc").unwrap();
    assert_eq!(brain.expect("memory.set"), json!({"text": "Stated preferences: I use Arc"}));
    c.set_memory(&"é".repeat(2500)).unwrap();
    let sent = brain.expect("memory.set");
    assert_eq!(sent["text"].as_str().unwrap().chars().count(), skynet_client_core::session::MEMORY_CHARS);
    c.set_memory("").unwrap();
    assert_eq!(brain.expect("memory.set"), json!({"text": ""}), "empty clears it");
    let task = json!({"task_id": 1, "state": "active", "title": "hi", "notes": ["a"], "origin": "user"});
    brain.say("task.updated", task);
    match c.pump(T).unwrap() {
        Some(BrainEvent::TaskUpdated(t)) => {
            assert_eq!(t.origin.as_deref(), Some("user"));
            assert_eq!(t.notes, Some(json!(["a"])));
        }
        other => panic!("{other:?}"),
    }
    brain.say("task.updated", json!({"task_id": 2, "state": "done", "title": "older brain"}));
    assert!(matches!(c.pump(T).unwrap(), Some(BrainEvent::TaskUpdated(t)) if t.origin.is_none()));
}

/// Three monitors (main at 0,0; one left of it, lower; one right of it,
/// higher), a pointer, the app's window and the grid of the next frame, all
/// shared with the test.
mod desk {
    use std::cell::RefCell;
    use std::rc::Rc;

    use skynet_client_core::backend::{Capture, Frame};
    use skynet_client_core::displays::Monitor;
    use skynet_client_core::fakes;
    use skynet_client_core::privacy::{CapturePlan, WindowInfo};
    use skynet_client_core::protocol::DisplayInfo;

    use super::APP;

    #[derive(Default)]
    pub struct State {
        pub pointer: Option<(f64, f64)>,
        pub window: Option<[f64; 4]>,
        pub grid: Option<Vec<u8>>,
        pub grabbed: Vec<u32>,
    }

    pub struct Desk {
        pub inner: fakes::FakeCapture,
        pub state: Rc<RefCell<State>>,
    }

    pub fn monitors() -> Vec<Monitor> {
        let m = |id, key: &str, rect, primary| Monitor {
            id,
            key: key.into(),
            name: key.into(),
            rect,
            dpi: 96,
            primary,
        };
        vec![
            m(1, "main", [0, 0, 1280, 800], true),
            m(2, "left", [-1920, 300, 0, 1380], false),
            m(5, "right", [1280, -400, 2560, 400], false),
        ]
    }

    impl Capture for Desk {
        fn displays(&self) -> Vec<DisplayInfo> {
            monitors().iter().map(Monitor::info).collect()
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            monitors().into_iter().find(|m| m.id == display).map(|m| m.bounds())
        }
        fn monitors(&self) -> Vec<Monitor> {
            monitors()
        }
        fn pointer(&self) -> Option<(f64, f64)> {
            self.state.borrow().pointer
        }
        fn windows(&self) -> Vec<WindowInfo> {
            let s = self.state.borrow();
            s.window
                .map(|rect| WindowInfo { owner: APP, rect, on_screen: true })
                .into_iter()
                .collect()
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.state.borrow_mut().grabbed.push(display);
            let mut f = self.inner.grab(display, plan)?;
            f.grid = self.state.borrow().grid.clone();
            Ok(f)
        }
    }
}

fn desk_session(
    rule: skynet_client_core::displays::DisplayRule,
    private: bool,
    state: desk::State,
) -> (Client<MemTransport>, Brain, std::rc::Rc<std::cell::RefCell<desk::State>>) {
    let state = std::rc::Rc::new(std::cell::RefCell::new(state));
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, _h) = fakes::backends(private.then_some(APP));
    backends.capture = Box::new(desk::Desk {
        inner: fakes::FakeCapture {
            owner: private.then_some(APP),
            ..Default::default()
        },
        state: state.clone(),
    });
    let mut cfg = ClientConfig::new("skynet-windows/0.1");
    cfg.display_rule = rule;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    brain.expect("session.create");
    (c, brain, state)
}

fn frame_meta(brain: &mut Brain) -> Value {
    brain.expect("media");
    brain.expect("media.frame.meta")
}

#[test]
fn unchanged_frames_are_not_sent_again_until_the_heartbeat() {
    use skynet_client_core::displays::DisplayRule;
    use skynet_client_core::frame_gate::{COLS, ROWS};

    let grid = vec![80u8; COLS * ROWS];
    let state = desk::State {
        grid: Some(grid.clone()),
        ..Default::default()
    };
    let (mut c, mut brain, state) = desk_session(DisplayRule::Fixed, false, state);
    c.cfg.heartbeat_s = 0.2;
    assert!(c.capture_once().unwrap());
    let meta = frame_meta(&mut brain);
    assert_eq!(
        (meta["seq"].clone(), meta["changed_rect"].clone()),
        (json!(1), json!([0, 0, 1280, 800]))
    );
    assert!(!c.capture_once().unwrap(), "the same picture is not sent again");
    assert!(brain.idle());
    // A few typed characters: sent, with where they changed.
    let mut typed = grid.clone();
    typed[10 * COLS + 9] = 120;
    state.borrow_mut().grid = Some(typed);
    assert!(c.capture_once().unwrap());
    let meta = frame_meta(&mut brain);
    assert_eq!(
        (meta["seq"].clone(), meta["changed_rect"].clone()),
        (json!(2), json!([45, 50, 5, 5]))
    );
    assert!(!c.capture_once().unwrap());
    // Nothing changes for a while: a heartbeat says so.
    std::thread::sleep(Duration::from_millis(250));
    assert!(c.capture_once().unwrap());
    assert_eq!(frame_meta(&mut brain)["changed_rect"], json!([]));
    assert_eq!(state.borrow().grabbed.len(), 5, "every cycle still looks");
}

/// The screen is at rest after a command: the brain is told at once, with the
/// heartbeat it knows, and only when the picture really is the same.
#[test]
fn a_screen_at_rest_is_told_with_a_heartbeat() {
    use skynet_client_core::looks::Look;
    use skynet_client_core::displays::DisplayRule;
    use skynet_client_core::frame_gate::{COLS, ROWS};

    let grid = vec![80u8; COLS * ROWS];
    let state = desk::State { grid: Some(grid.clone()), ..Default::default() };
    let (mut c, mut brain, state) = desk_session(DisplayRule::Fixed, false, state);
    assert!(c.capture_once().unwrap());
    frame_meta(&mut brain);
    assert!(c.capture_after(true).unwrap());
    assert_eq!(c.last_look(), Look::Same);
    let meta = frame_meta(&mut brain);
    assert_eq!((meta["seq"].clone(), meta["changed_rect"].clone()), (json!(2), json!([])));
    assert!(!c.capture_once().unwrap() && brain.idle(), "once");
    let mut drawn = grid;
    drawn[10 * COLS + 9] = 120;
    state.borrow_mut().grid = Some(drawn);
    assert!(c.capture_after(true).unwrap());
    assert_eq!(c.last_look(), Look::Changed);
    assert_eq!(frame_meta(&mut brain)["changed_rect"], json!([45, 50, 5, 5]), "a change is one all the same");
}

#[test]
fn frames_without_a_grid_are_always_sent() {
    use skynet_client_core::displays::DisplayRule;

    let (mut c, mut brain, _) = desk_session(DisplayRule::Fixed, false, desk::State::default());
    for seq in 1..=3 {
        assert!(c.capture_once().unwrap());
        let meta = frame_meta(&mut brain);
        assert_eq!(meta["seq"], json!(seq));
        assert!(meta.get("changed_rect").is_none(), "unknown, not unchanged");
    }
}

#[test]
fn the_whole_screen_is_the_monitor_under_the_pointer_when_a_request_starts() {
    use skynet_client_core::displays::DisplayRule;
    use skynet_client_core::frame_gate::{COLS, ROWS};

    let state = desk::State {
        pointer: Some((-5.0, 900.0)),
        grid: Some(vec![9u8; COLS * ROWS]),
        ..Default::default()
    };
    let (mut c, mut brain, state) = desk_session(DisplayRule::Pointer, false, state);
    assert_eq!(c.cfg.scope.display(), 2, "picked at the start");
    assert!(c.capture_once().unwrap());
    assert_eq!(frame_meta(&mut brain)["display"], json!(2));
    // The pointer moves to the right monitor mid-request: capture stays.
    state.borrow_mut().pointer = Some((2000.0, -100.0));
    assert!(!c.capture_once().unwrap(), "unchanged, same monitor");
    assert_eq!(state.borrow().grabbed, vec![2, 2]);
    // The next request starts there; the gate starts over on the new monitor.
    assert_eq!(c.choose_display(), 5);
    assert!(c.capture_once().unwrap());
    let meta = frame_meta(&mut brain);
    assert_eq!(
        (meta["display"].clone(), meta["changed_rect"].clone()),
        (json!(5), json!([0, 0, 1280, 800]))
    );
    // A command on that frame lands on that monitor.
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 0 0", "frame_seq": 2, "mode": "dry-run"}]),
    );
    assert_eq!(r[0]["observed"]["planned"][0], json!("mouse_move 1280.5 -399.5"), "{r:?}");
}

#[test]
fn private_mode_follows_the_app_or_keeps_to_the_chosen_monitor() {
    use skynet_client_core::displays::DisplayRule;

    // The app's window is mostly on the left monitor; the pointer is on the main one.
    let state = desk::State {
        pointer: Some((10.0, 10.0)),
        window: Some([-900.0, 400.0, 1000.0, 500.0]),
        ..Default::default()
    };
    let (mut c, mut brain, state) = desk_session(DisplayRule::FollowApp, true, state);
    assert!(c.capture_once().unwrap());
    let meta = frame_meta(&mut brain);
    assert_eq!(meta["display"], json!(2), "the app's monitor, not the pointer's");
    assert_eq!(meta["region"], json!([-908.0, 392.0, 908.0, 516.0]), "cut at the monitor's edge");
    brain.expect("ax.elements");
    // The user drags the app to the right monitor: the next frame follows.
    state.borrow_mut().window = Some([1300.0, -300.0, 600.0, 400.0]);
    assert!(c.capture_once().unwrap());
    assert_eq!(frame_meta(&mut brain)["display"], json!(5));
    brain.expect("ax.elements");

    // Chosen in Settings: the main monitor only. The app is on the right one: no frame.
    let state = desk::State {
        window: Some([1300.0, -300.0, 600.0, 400.0]),
        ..Default::default()
    };
    let (mut c, mut brain, state) = desk_session(DisplayRule::Monitor("main".into()), true, state);
    assert!(!c.capture_once().unwrap(), "nothing of another monitor");
    assert!(state.borrow().grabbed.is_empty());
    assert!(brain.idle());
    state.borrow_mut().window = Some([100.0, 100.0, 400.0, 300.0]);
    assert!(c.capture_once().unwrap());
    assert_eq!(frame_meta(&mut brain)["display"], json!(1));
    // A chosen monitor that is not connected: follow the app.
    let state = desk::State {
        window: Some([-900.0, 400.0, 1000.0, 500.0]),
        ..Default::default()
    };
    let (mut c, mut brain, _) = desk_session(DisplayRule::Monitor("unplugged".into()), true, state);
    assert!(c.capture_once().unwrap());
    assert_eq!(frame_meta(&mut brain)["display"], json!(2));
}

#[test]
fn a_message_the_client_cannot_read_does_not_end_the_session() {
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    // An event this client does not know, and a known one with bad data.
    brain.say("speech.model.progress", json!({"percent": 40}));
    assert_eq!(c.pump(T), Ok(None));
    brain.say("error", json!({"message": "no code"}));
    assert_eq!(c.pump(T), Ok(None));
    brain.0.send_text("not json".into()).unwrap();
    assert_eq!(c.pump(T), Ok(None));
    assert_eq!(c.log.iter().filter(|l| l.starts_with("skipped: ")).count(), 3, "{:?}", c.log);
    // The brain's own error (nothing heard) is shown, and the session goes on.
    brain.say("error", json!({"code": "audio", "message": "No speech heard"}));
    assert!(matches!(c.pump(T), Ok(Some(BrainEvent::Error(e))) if e.message == "No speech heard"));
    c.send_text("open notepad").unwrap();
    assert_eq!(brain.expect("input.text.append")["text"], "open notepad");
}

/// Esc twice while a confirmation waits: the answer is no, and the session
/// stops as it does at any other time. One Esc is only that.
#[test]
fn esc_twice_ends_a_waiting_confirmation() {
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    c.cfg.confirm = ConfirmPolicy::Ask;
    let script = std::rc::Rc::new(std::cell::RefCell::new(vec![vec![], vec![0.0], vec![], vec![5.0, 5.3]].into_iter()));
    c.set_user_monitor(Box::new(move || {
        let esc = |t| UserEvent { kind: UserEventKind::KeyDown { escape: true }, tag: 0, t };
        script.borrow_mut().next().unwrap_or_default().into_iter().map(esc).collect()
    }));
    let polls = std::rc::Rc::new(std::cell::Cell::new(0));
    let p = polls.clone();
    c.set_confirmer(Box::new(move |_, stopped| {
        for _ in 0..100 {
            p.set(p.get() + 1);
            if stopped() {
                return true; // even a yes at the same moment counts as no
            }
        }
        panic!("Esc twice was not seen while the question waited");
    }));
    brain.say("confirm.request", json!({"confirm_id": "k", "summary": "press enter", "countdown_s": 60}));
    c.pump(T).unwrap();
    assert_eq!(polls.get(), 4, "one Esc does not stop");
    assert!(c.stopped());
    assert_eq!(brain.expect("computer.input.nack")["scope"], json!("escape"));
    assert_eq!(brain.expect("confirm.reply")["approved"], json!(false));
}

/// Stop is pressed while a batch runs: the lines after it never run, and
/// the app's `cancel` answers for them.
#[test]
fn a_raised_stop_ends_the_batch_until_cancel() {
    use skynet_client_core::safety::{STOPPED_BY_USER, StopFlag};
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let stop = StopFlag::default();
    c.set_stop_flag(stop.clone());
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect(ev::FRAME_META);
    stop.raise();
    let click = |id: &str| json!({"cmd_id": id, "line": "click 10 20", "frame_seq": 1});
    brain.say(ev::COMMANDS, json!({"cmds": [click("a"), click("b")]}));
    c.pump(T).unwrap();
    assert!(brain.idle(), "nothing ran");
    c.cancel().unwrap();
    assert_eq!(brain.expect(ev::INPUT_NACK)["cmd_ids"], json!(["a", "b"]));
    let results = brain.expect(ev::COMMAND_RESULTS);
    assert_eq!(results["results"][0]["error"], json!(STOPPED_BY_USER));
    assert!(!stop.raised(), "handled");
    label(&mut brain, &mut c, "Paused");
    let r = command(&mut brain, &mut c, json!([click("c")]));
    assert_eq!(r[0]["ok"], json!(true), "the next request runs");
}

/// An app that hangs: after the first `answers` reads each one takes 8 s,
/// unless the session handed over its stop and it is raised.
struct HungApp {
    answers: usize,
    stop: skynet_client_core::safety::StopFlag,
}

impl Accessibility for HungApp {
    fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
        if self.answers > 0 {
            self.answers -= 1;
            return Ok(vec![button("OK", [10, 10, 80, 24], true)]);
        }
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            if self.stop.raised() {
                return Err(skynet_client_core::safety::STOPPED_BY_USER.into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("uia: the app did not answer in time, so its elements could not be read".into())
    }
    fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
        panic!("nothing is pressed after a stop");
    }
    fn watch_stop(&mut self, stop: skynet_client_core::safety::StopFlag) {
        self.stop = stop;
    }
}

/// Raises `stop` 100 ms from now; when it did.
fn stop_soon(stop: &skynet_client_core::safety::StopFlag) -> std::thread::JoinHandle<Instant> {
    let stop = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        stop.raise();
        Instant::now()
    })
}

#[test]
fn a_stop_while_the_app_hangs_reaches_the_brain_at_once() {
    use skynet_client_core::safety::{STOPPED_BY_USER, StopFlag};
    let hung = |answers| {
        let ax = HungApp { answers, stop: StopFlag::default() };
        let (mut c, mut brain, _) = session_on(Mode::Background, true, |b| b.ax = Box::new(ax));
        let stop = StopFlag::default();
        c.set_stop_flag(stop.clone());
        if answers > 0 {
            assert!(c.capture_once().unwrap());
            brain.expect("media");
            brain.expect(ev::FRAME_META);
            brain.expect(ev::AX_ELEMENTS);
        }
        (c, brain, stop)
    };

    // In the read for a frame: no error, the frame was sent.
    let (mut c, mut brain, stop) = hung(0);
    let raised = stop_soon(&stop);
    assert_eq!(c.capture_once(), Ok(true), "a stop is no failed capture");
    c.cancel().unwrap();
    brain.expect("media");
    brain.expect(ev::FRAME_META);
    brain.expect(ev::INPUT_NACK);
    let took = raised.join().unwrap().elapsed();
    assert!(took < Duration::from_secs(4), "the brain heard of the stop after {took:?}");

    // In the read for a request: the caller is told, so it does not send it.
    let (mut c, _brain, stop) = hung(0);
    let raised = stop_soon(&stop);
    assert_eq!(c.capture_for_request(), Err(STOPPED_BY_USER.into()));
    let took = raised.join().unwrap().elapsed();
    assert!(took < Duration::from_secs(4), "the read held on for {took:?}");

    // In the read before an element line, with another line waiting.
    let (mut c, mut brain, stop) = hung(1);
    let line = |id: &str| {
        json!({"cmd_id": id, "line": "press #1", "frame_seq": 1, "mode": "background",
               "element": {"table": "t1", "n": 1}})
    };
    brain.say(ev::COMMANDS, json!({"cmds": [line("a"), line("b")]}));
    let raised = stop_soon(&stop);
    c.pump(T).unwrap();
    c.cancel().unwrap();
    let results = brain.expect(ev::COMMAND_RESULTS);
    assert_eq!(results["results"][0]["error"], json!(STOPPED_BY_USER));
    assert_eq!(brain.expect(ev::INPUT_NACK)["cmd_ids"], json!(["b"]));
    let took = raised.join().unwrap().elapsed();
    assert!(took < Duration::from_secs(4), "the brain heard of the stop after {took:?}");
}

/// An app whose elements cannot be read costs the request its element list,
/// not the request: the frame goes out with an empty list marked as not
/// whole, commands run, and the app is asked less and less often.
#[test]
fn a_failed_element_read_costs_only_the_list_and_backs_off() {
    let ax = Unreadable::default();
    ax.fails.set(Some("uia: access denied"));
    let theirs = ax.clone();
    let (mut c, mut brain, h) = session_on(Mode::Background, true, |b| b.ax = Box::new(theirs));
    let (reads, fails, table) = (ax.reads, ax.fails, frame_table);

    assert_eq!(c.capture_for_request(), Ok(true), "the request may go out");
    c.send_text("save it").unwrap();
    let list = table(&mut brain);
    assert_eq!((&list["elements"], &list["truncated"]), (&json!([]), &json!(true)));
    assert_eq!(brain.expect("input.text.append")["text"], "save it");
    let failed = |c: &Client<MemTransport>| c.log.iter().filter(|l| l.contains("uia: access denied")).count();
    assert_eq!(failed(&c), 1);

    // A line by coordinates runs.
    let click = json!([{"cmd_id": "a", "line": "click 10 20", "frame_seq": 1, "mode": "background"}]);
    assert_eq!(command(&mut brain, &mut c, click)[0]["ok"], json!(true));
    assert!(!h.posted.borrow().is_empty());

    // Every frame still says where its list stands; the app is asked at
    // frames 1, 2 and 3, then after 1, 2, 4, 8 and 8 frames without a read.
    let mut asked = Vec::new();
    for frame in 2..=31 {
        let before = reads.get();
        assert_eq!(c.capture_once(), Ok(true));
        assert_eq!(table(&mut brain)["unchanged"], json!(true), "frame {frame}");
        if reads.get() > before {
            asked.push(frame);
        }
    }
    assert_eq!(asked, [2, 3, 5, 8, 13, 22, 31]);

    // A new request asks at once, and an app that answers is read every time.
    fails.set(None);
    let before = reads.get();
    c.capture_for_request().unwrap();
    let list = table(&mut brain);
    assert_eq!(list["elements"][0]["title"], "OK");
    assert!(list["truncated"].is_null());
    c.capture_once().unwrap();
    assert_eq!(reads.get(), before + 2);
    table(&mut brain);
    // The count begins again: the good list is kept twice, then emptied, and
    // the shortest wait comes first.
    fails.set(Some("uia: access denied"));
    for _ in 0..2 {
        c.capture_once().unwrap();
        frame_meta(&mut brain);
        assert!(brain.idle(), "the brain keeps the list it has");
    }
    for unchanged in [json!(null), json!(true)] {
        c.capture_once().unwrap();
        assert_eq!(table(&mut brain)["unchanged"], unchanged);
    }
    assert_eq!(reads.get(), before + 5, "two frames, the third failure, and one frame without a read");
    c.capture_once().unwrap();
    assert_eq!(reads.get(), before + 6);
}

/// The brain looks up what a click by position hits in the last list it got,
/// to ask before a "Delete": a read that fails now and then must not empty it.
#[test]
fn the_brain_keeps_a_good_list_until_the_third_failed_read_in_a_row() {
    let ax = Unreadable::default();
    let theirs = ax.clone();
    let (mut c, mut brain, _) = session_on(Mode::Background, true, |b| b.ax = Box::new(theirs));
    c.capture_for_request().unwrap();
    assert_eq!(frame_table(&mut brain)["elements"][0]["title"], "OK");
    // Once, and twice in a row, also when the second is a new request's; the
    // next frame is read each time.
    for failures in [1, 2, 1, 2] {
        ax.fails.set(Some("uia: the app did not answer"));
        for i in 0..failures {
            let sent = if i == 0 { c.capture_once() } else { c.capture_for_request() };
            assert_eq!(sent, Ok(true));
            frame_meta(&mut brain);
            assert!(brain.idle(), "no list replaces the good one");
        }
        ax.fails.set(None);
        let before = ax.reads.get();
        c.capture_once().unwrap();
        assert_eq!(ax.reads.get(), before + 1, "read on the very next frame");
        let list = frame_table(&mut brain);
        assert_eq!((&list["table"], &list["unchanged"]), (&json!("t1"), &json!(true)));
    }
    // The third in a row empties it.
    ax.fails.set(Some("uia: the app did not answer"));
    for _ in 0..2 {
        c.capture_once().unwrap();
        frame_meta(&mut brain);
        assert!(brain.idle());
    }
    c.capture_once().unwrap();
    let list = frame_table(&mut brain);
    assert_eq!((&list["elements"], &list["truncated"]), (&json!([]), &json!(true)));
    let before = ax.reads.get();
    c.capture_once().unwrap();
    frame_table(&mut brain);
    assert_eq!(ax.reads.get(), before, "the back-off began");
}

#[test]
fn a_table_without_a_window_that_did_not_answer_waits_until_the_third_time() {
    let ax = Unreadable::default();
    let theirs = ax.clone();
    let (mut c, mut brain, _) = session_on(Mode::Background, true, |b| b.ax = Box::new(theirs));
    c.capture_for_request().unwrap();
    frame_table(&mut brain);
    ax.missed.set(true);
    for _ in 0..2 {
        c.capture_once().unwrap();
        frame_meta(&mut brain);
        assert!(brain.idle(), "the brain keeps the list with that window");
    }
    c.capture_once().unwrap();
    assert_eq!(frame_table(&mut brain)["unchanged"], json!(true));
    c.capture_once().unwrap();
    frame_table(&mut brain);
    // It answers again: from then on a new silence counts from the start.
    ax.missed.set(false);
    c.capture_once().unwrap();
    frame_table(&mut brain);
    ax.missed.set(true);
    c.capture_once().unwrap();
    frame_meta(&mut brain);
    assert!(brain.idle());
}

/// Counts the reads of its elements; each fails with `fails` while that is set.
#[derive(Clone, Default)]
struct Unreadable {
    missed: std::rc::Rc<std::cell::Cell<bool>>,
    reads: std::rc::Rc<std::cell::Cell<u32>>,
    fails: std::rc::Rc<std::cell::Cell<Option<&'static str>>>,
}

impl Accessibility for Unreadable {
    fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.reads.set(self.reads.get() + 1);
        match self.fails.get() {
            Some(why) => Err(why.into()),
            None => Ok(vec![button("OK", [10, 10, 80, 24], true)]),
        }
    }
    fn missed_window(&self) -> bool {
        self.missed.get()
    }
    fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
        panic!("nothing is pressed that could not be read again");
    }
}

fn frame_table(brain: &mut Brain) -> Value {
    frame_meta(brain);
    brain.expect(ev::AX_ELEMENTS)
}

/// An unchanged screen is not sent again at once, but a request that comes
/// after a read that failed, or that was stopped, gets a list all the same.
#[test]
fn a_request_after_a_failed_or_stopped_read_reads_again_on_an_unchanged_screen() {
    use skynet_client_core::frame_gate::{COLS, ROWS};
    use skynet_client_core::safety::STOPPED_BY_USER;
    for why in ["uia: access denied", STOPPED_BY_USER] {
        let ax = Unreadable::default();
        let theirs = ax.clone();
        let (mut c, mut brain, _) = session_on(Mode::Background, true, |b| {
            b.ax = Box::new(theirs);
            b.capture = Box::new(desk::Desk {
                inner: fakes::FakeCapture { owner: Some(APP), ..Default::default() },
                state: std::rc::Rc::new(std::cell::RefCell::new(desk::State {
                    window: Some([100.0, 100.0, 400.0, 300.0]),
                    grid: Some(vec![80u8; COLS * ROWS]),
                    ..Default::default()
                })),
            });
        });
        c.cfg.heartbeat_s = 1000.0;
        ax.fails.set(Some(why));
        let first = c.capture_for_request();
        frame_meta(&mut brain);
        if why == STOPPED_BY_USER {
            assert_eq!(first, Err(why.into()));
        } else {
            assert_eq!(first, Ok(true));
            assert_eq!(brain.expect(ev::AX_ELEMENTS)["elements"], json!([]));
            assert_eq!(c.capture_once(), Ok(false), "the same picture is not sent again");
        }
        ax.fails.set(None);
        assert_eq!(c.capture_for_request(), Ok(true), "{why}");
        assert_eq!(frame_table(&mut brain)["elements"][0]["title"], "OK", "{why}");
        assert_eq!(ax.reads.get(), 2);
        // All is told: nothing to send again.
        assert_eq!(c.capture_for_request(), Ok(false));
    }
}

/// The read before an element line fails: the brain hears `stale_target`,
/// for which it takes a fresh frame and goes on, and the log says why.
#[test]
fn an_element_line_whose_app_cannot_be_read_is_stale() {
    let ax = Unreadable::default();
    let theirs = ax.clone();
    let (mut c, mut brain, _) = session_on(Mode::Background, true, |b| b.ax = Box::new(theirs));
    c.capture_once().unwrap();
    frame_table(&mut brain);
    ax.fails.set(Some("uia: access denied"));
    let press = json!([{"cmd_id": "a", "line": "press #1", "frame_seq": 1, "mode": "background",
                        "element": {"table": "t1", "n": 1}}]);
    assert_eq!(command(&mut brain, &mut c, press)[0]["error"], json!("stale_target"));
    assert!(c.log.iter().any(|l| l.contains("uia: access denied")), "{:?}", c.log);
}

/// The backend read only part of the app: the table says there is more, also
/// when the part that was read is the same as before.
#[test]
fn a_tree_that_was_cut_is_sent_as_truncated() {
    use std::cell::Cell;
    use std::rc::Rc;
    struct Cut(Rc<Cell<bool>>);
    impl Accessibility for Cut {
        fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
            Ok(vec![button("OK", [10, 10, 80, 24], true)])
        }
        fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
            unreachable!()
        }
        fn cut(&self) -> bool {
            self.0.get()
        }
    }
    let cut = Rc::new(Cell::new(false));
    let ax = Cut(cut.clone());
    let (mut c, mut brain, _) = session_on(Mode::Background, true, |b| b.ax = Box::new(ax));
    let mut table = |is_cut| {
        cut.set(is_cut);
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect(ev::FRAME_META);
        brain.expect(ev::AX_ELEMENTS)
    };
    let whole = table(false);
    assert!(whole["elements"].is_array() && whole["truncated"].is_null());
    let part = table(true);
    assert!(part["elements"].is_array(), "sent again: {part}");
    assert_eq!(part["truncated"], json!(true));
    assert_eq!(table(true)["unchanged"], json!(true));
    assert!(table(false)["truncated"].is_null());
    assert!(c.log.iter().any(|l| l == "not every element of the app was read"));
}

#[test]
fn a_confirmation_carries_the_gates_reason() {
    use std::sync::{Arc, Mutex};
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    c.cfg.confirm = ConfirmPolicy::Ask;
    let asked: Arc<Mutex<Vec<ConfirmRequest>>> = Arc::default();
    let a2 = asked.clone();
    c.set_confirmer(Box::new(move |r, _| {
        a2.lock().unwrap().push(r.clone());
        true
    }));
    brain.say("computer.safety.finished", json!({"cmd_id": "c_1", "outcome": "allow", "reason": ""}));
    c.pump(T).unwrap();
    let verdict = json!({"cmd_id": "c_2", "outcome": "confirm", "reason": "sends: control+enter"});
    brain.say("computer.safety.finished", verdict);
    c.pump(T).unwrap();
    let req = json!({"confirm_id": "k", "cmd_id": "c_2", "summary": "press control+enter", "countdown_s": 60});
    brain.say("confirm.request", req);
    c.pump(T).unwrap();
    assert_eq!(brain.expect("confirm.reply")["approved"], json!(true));
    // A request for a command with no verdict seen: no reason.
    brain.say("confirm.request", json!({"confirm_id": "k2", "cmd_id": "c_9", "summary": "click 1 1", "countdown_s": 60}));
    c.pump(T).unwrap();
    let asked = asked.lock().unwrap();
    assert_eq!(asked[0].reason.as_deref(), Some("sends: control+enter"));
    assert_eq!(asked[1].reason, None);
}

/// A 2x2 RGB PNG from Python's zlib (row 2 with the Up filter).
const PICTURE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFUlEQVR42mP4z8DA8J+BCUj8//8fAB/8Bf3VYIUKAAAAAElFTkSuQmCC";

#[test]
fn copy_puts_the_brains_picture_on_the_clipboard() {
    let copy = |mode: Mode, image: Value| {
        let (mut c, mut brain, _) = session(mode, mode == Mode::Background);
        let clip = fakes::FakeClipboard::default();
        c.set_clipboard(Box::new(clip.clone()));
        let cmd = json!([{"cmd_id": "c1", "line": "copy 10 20 2 2", "frame_seq": 1, "image": image}]);
        (command(&mut brain, &mut c, cmd)[0].clone(), clip)
    };
    let image = json!({"png": PICTURE, "width": 2, "height": 2});
    // Background: the PNG as it came, and the same pixels as a bitmap.
    let (r, clip) = copy(Mode::Background, image.clone());
    assert_eq!((r["ok"].clone(), r["observed"]["via"].clone()), (json!(true), json!("clipboard")), "{r}");
    assert_eq!(r["observed"]["copied"], "picture");
    let pictures = clip.pictures.borrow();
    let (png, dib) = &pictures[0];
    assert_eq!(png[..4], [0x89, b'P', b'N', b'G']);
    assert_eq!(dib.len(), 124 + 2 * 2 * 4);
    assert_eq!(&dib[124..128], &[255, 0, 255, 255], "bottom row first, BGRA");
    // Dry-run: acknowledged, the clipboard untouched.
    let (r, clip) = copy(Mode::DryRun, image.clone());
    assert_eq!((r["ok"].clone(), r["observed"]["via"].clone()), (json!(true), json!("dry-run")), "{r}");
    assert!(clip.pictures.borrow().is_empty());
    // Guide never acts; a copy without its picture fails, as does a damaged one.
    let (r, _) = copy(Mode::Guide, image);
    assert_eq!(r["ok"], json!(false));
    let (r, _) = copy(Mode::Background, Value::Null);
    assert_eq!(r["error"], json!("bad_command: copy came without a picture"));
    let (r, clip) = copy(Mode::Background, json!({"png": "aGVsbG8="}));
    assert!(r["error"].as_str().unwrap().starts_with("bad_command: the picture"), "{r}");
    assert!(clip.pictures.borrow().is_empty());
}

// ------------------------------------------------------------ takeover and stop

/// What the person does next, for the test to fill in: every poll takes all of it.
fn person(c: &mut Client<MemTransport>) -> fakes::Shared<UserEvent> {
    let events = fakes::Shared::<UserEvent>::default();
    let theirs = events.clone();
    c.set_user_monitor(Box::new(move || std::mem::take(&mut *theirs.borrow_mut())));
    events
}

fn label(brain: &mut Brain, c: &mut Client<MemTransport>, label: &str) {
    brain.say(ev::LABEL_UPDATED, json!({ "label": label }));
    c.pump(T).unwrap();
}

const KEY: UserEvent = UserEvent { kind: UserEventKind::KeyDown { escape: false }, tag: 0, t: 1.0 };

/// The app sends one line at a time, so nothing is queued while the model
/// thinks: the person's input is a takeover all the same, told once, and a
/// line already on its way is refused.
#[test]
fn drive_gives_way_while_the_brain_plans() {
    use skynet_client_core::safety::STOPPED_BY_USER;
    for busy in ["Thinking", "Working"] {
        let (mut c, mut brain, h) = drive_session();
        let user = person(&mut c);
        label(&mut brain, &mut c, busy);
        assert_eq!(c.poll_user().unwrap(), Decision::Ignore, "nobody touched anything");
        user.borrow_mut().push(CLICK);
        assert_eq!(c.poll_user().unwrap(), Decision::Interrupt, "{busy}");
        let nack = brain.expect(ev::INPUT_NACK);
        assert_eq!(nack, json!({"scope": "user-input", "cmd_ids": [], "released": []}), "{busy}");
        user.borrow_mut().extend([KEY, CLICK]);
        assert_eq!(c.poll_user().unwrap(), Decision::Ignore, "told once");
        assert!(brain.idle(), "{busy}");

        // Sent before the brain read the nack.
        label(&mut brain, &mut c, "Working");
        let late = command(&mut brain, &mut c, json!([cmd("late", "press a"), cmd("later", "click 10 10")]));
        assert!(late.iter().all(|r| r["error"] == json!(STOPPED_BY_USER)), "{late:?}");
        user.borrow_mut().push(KEY);
        assert_eq!(c.poll_user().unwrap(), Decision::Ignore, "still the same takeover");
        assert!(h.posted.borrow().is_empty());

        label(&mut brain, &mut c, "Paused");
        user.borrow_mut().push(KEY);
        assert_eq!(c.poll_user().unwrap(), Decision::Ignore, "nothing runs");
        label(&mut brain, &mut c, "Thinking");
        assert_eq!(command(&mut brain, &mut c, json!([cmd("next", "press b")]))[0]["ok"], json!(true));
        user.borrow_mut().push(KEY);
        assert_eq!(c.poll_user().unwrap(), Decision::Interrupt, "the next task gives way too");
    }
}

/// Input during a line, also the last one, is a takeover at once: the line's
/// own result still says that it ran.
#[test]
fn drive_gives_way_between_two_lines() {
    let (mut c, mut brain, h) = drive_session();
    c.set_user_monitor(monitor(vec![vec![], vec![KEY]]));
    brain.say(ev::COMMANDS, json!({"cmds": [cmd("c1", "press a")]}));
    c.pump(T).unwrap();
    assert_eq!(brain.expect(ev::INPUT_NACK), json!({"scope": "user-input", "cmd_ids": [], "released": []}));
    assert_eq!(brain.expect(ev::COMMAND_RESULTS)["results"][0]["ok"], json!(true));
    let before = h.posted.borrow().len();
    assert_eq!(command(&mut brain, &mut c, json!([cmd("c2", "press b")]))[0]["ok"], json!(false));
    assert_eq!(h.posted.borrow().len(), before, "nothing after the takeover");
}

/// Input that is no takeover: in Background and Guide (the person works in
/// their own windows), while SkyNet asks or listens, and what came before
/// the request's own label (the Enter or click that sent it).
#[test]
fn input_that_is_no_takeover_goes_on_as_before() {
    for mode in [Mode::Background, Mode::Guide] {
        let (mut c, mut brain, _) = session(mode, mode == Mode::Background);
        for busy in ["Thinking", "Working"] {
            label(&mut brain, &mut c, busy);
            assert_eq!(c.on_user_event(KEY).unwrap(), Decision::Ignore, "{mode:?}");
            assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Ignore, "{mode:?}");
        }
        assert!(brain.idle());
    }
    let (mut c, mut brain, _) = drive_session();
    for calm in ["Listening", "Waiting for you", "Paused"] {
        label(&mut brain, &mut c, "Working");
        label(&mut brain, &mut c, calm);
        assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Ignore, "{calm}");
    }
    let user = person(&mut c);
    user.borrow_mut().extend([KEY, CLICK]);
    label(&mut brain, &mut c, "Thinking");
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore, "the click that sent the request");
    assert!(brain.idle());
}

/// The hand leaves the mouse after the click on Send: in the first moment of
/// a request, while nothing is posted yet, only a click or key takes over.
/// Once a line runs the mouse counts as always.
#[test]
fn the_mouse_coming_to_rest_after_the_request_is_no_takeover() {
    let moves = |t: f64| (0..5).map(move |i| UserEvent { kind: UserEventKind::MouseMove, tag: 0, t: t + 0.01 * f64::from(i) });
    let (mut c, mut brain, _) = drive_session();
    let user = person(&mut c);
    c.send_text("open the menu").unwrap();
    brain.expect("input.text.append");
    label(&mut brain, &mut c, "Thinking");
    user.borrow_mut().extend(moves(1.0));
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
    user.borrow_mut().push(CLICK);
    assert_eq!(c.poll_user().unwrap(), Decision::Interrupt, "a click counts at once");

    let (mut c, mut brain, _) = drive_session();
    let user = person(&mut c);
    c.send_text("open the menu").unwrap();
    label(&mut brain, &mut c, "Thinking");
    brain.expect("input.text.append");
    brain.say(ev::COMMANDS, json!({"cmds": [cmd("c1", "press a")]}));
    user.borrow_mut().extend(moves(1.0));
    c.pump(T).unwrap();
    assert_eq!(brain.expect(ev::INPUT_NACK)["cmd_ids"], json!(["c1"]), "a line was about to run");
}

/// Between two of Live's steps in Drive the brain says Thinking: the mouse is
/// the person's as during a task.
#[test]
fn in_drive_a_move_between_two_live_steps_takes_over() {
    let (mut c, mut brain, _) = drive_session();
    let user = person(&mut c);
    for said in ["Working", "Listening", "Thinking"] {
        label(&mut brain, &mut c, said);
    }
    user.borrow_mut().extend(moves_at(1.0));
    assert_eq!(c.poll_user().unwrap(), Decision::Interrupt);
    assert_eq!(brain.expect(ev::INPUT_NACK), json!({"scope": "user-input", "cmd_ids": [], "released": []}));
    assert!(brain.idle(), "told once");
}

fn moves_at(t: f64) -> impl Iterator<Item = UserEvent> {
    (0..5).map(move |i| UserEvent { kind: UserEventKind::MouseMove, tag: 0, t: t + 0.01 * f64::from(i) })
}

/// Words said to Live are a request too: the hand may leave the mouse, and a
/// click or key still counts at once. Not words that come while SkyNet works
/// (those of the request, late, or its own voice): they excuse no motion.
#[test]
fn the_mouse_coming_to_rest_after_words_to_live_is_no_takeover() {
    let speech = ("live.activity", json!({"who": "user", "active": false}));
    let words = ("live.transcript", json!({"role": "user", "text": "open the menu", "final": true}));
    let its_own = ("live.transcript", json!({"role": "agent", "text": "Sure", "final": true}));
    for ((kind, data), early, rests) in
        [(&speech, true, true), (&words, true, true), (&its_own, true, false), (&words, false, false), (&speech, false, false)]
    {
        let (mut c, mut brain, _) = drive_session();
        let user = person(&mut c);
        if !early {
            label(&mut brain, &mut c, "Working");
        }
        brain.say(kind, data.clone());
        c.pump(T).unwrap();
        if early {
            label(&mut brain, &mut c, "Working");
        }
        user.borrow_mut().extend(moves_at(1.0));
        let moved = c.poll_user().unwrap();
        assert_eq!(moved, if rests { Decision::Ignore } else { Decision::Interrupt }, "{kind} {data} early {early}");
        if rests {
            user.borrow_mut().push(CLICK);
            assert_eq!(c.poll_user().unwrap(), Decision::Interrupt, "a click counts at once");
        }
    }
}

/// A key and a button the agent holds between two lines, while the model
/// thinks, come up on the takeover, and the nack names them.
#[test]
fn a_takeover_while_the_brain_plans_lets_go_of_what_is_held() {
    let (mut c, mut brain, h) = drive_session();
    label(&mut brain, &mut c, "Working");
    command(&mut brain, &mut c, json!([cmd("c1", "hold shift"), cmd("c2", "hold mouse")]));
    label(&mut brain, &mut c, "Thinking");
    assert_eq!(h.held.borrow().names(), ["shift", "mouse_left"]);
    assert_eq!(c.on_user_event(KEY).unwrap(), Decision::Interrupt);
    let nack = brain.expect(ev::INPUT_NACK);
    assert_eq!(nack, json!({"scope": "user-input", "cmd_ids": [], "released": ["shift", "mouse_left"]}));
    assert!(h.held.borrow().is_empty());
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert!(posted.ends_with(&["mouse_up left".into(), "key_up shift".into()]), "{posted:?}");
}

/// After Stop (the app's `cancel`) nothing the brain had already sent runs,
/// in any mode, and it is asked nothing. The brain's word that the task is
/// over ends that, and so does the person's next request and a new session.
#[test]
fn after_a_stop_nothing_on_its_way_runs_until_it_is_over() {
    use skynet_client_core::safety::STOPPED_BY_USER;
    type Over = fn(&mut Client<MemTransport>, &mut Brain);
    let over: [(&str, Over); 8] = [
        ("Paused", |c, b| label(b, c, "Paused")),
        ("Listening", |c, b| label(b, c, "Listening")),
        ("a request", |c, _| c.send_text("go on").unwrap()),
        ("a replay", |c, _| c.send_replay("again").unwrap()),
        ("a spoken request", |c, _| c.audio_end().unwrap()),
        ("Live", |c, _| c.live_start(None, false).unwrap()),
        ("a new session", |c, b| {
            b.say(ev::SESSION_CREATED, json!({"session": "s_2", "brain": "skynet/0.2"}));
            c.pump(T).unwrap();
        }),
        ("a request after Paused", |c, b| {
            label(b, c, "Paused");
            c.send_text("go on").unwrap();
        }),
    ];
    let modes = [Mode::Drive, Mode::Background, Mode::Guide];
    for (mode, (what, over)) in modes.into_iter().flat_map(|m| over.map(|o| (m, o))) {
        let what = format!("{mode:?}, {what}");
        // Guide never acts: there a line without input tells the same.
        let (late, next) = if mode == Mode::Guide { ("say \"a\"", "say \"b\"") } else { ("press a", "press b") };
        let cmd = |id: &str, line: &str, frame: u32| json!({"cmd_id": id, "line": line, "frame_seq": frame});
        let (mut c, mut brain, h) = if mode == Mode::Drive { drive_session() } else { session(mode, mode == Mode::Background) };
        if mode != Mode::Drive {
            assert!(c.capture_once().unwrap());
            while !brain.idle() {}
        }
        c.cfg.confirm = ConfirmPolicy::Approve;
        label(&mut brain, &mut c, "Working");
        c.cancel().unwrap();
        brain.expect(ev::INPUT_NACK);
        for busy in ["Working", "Thinking"] {
            label(&mut brain, &mut c, busy);
            let r = command(&mut brain, &mut c, json!([cmd("late", late, 1)]));
            assert_eq!(r[0]["error"], json!(STOPPED_BY_USER), "{what}");
        }
        brain.say("confirm.request", json!({"confirm_id": "k", "summary": "press enter", "countdown_s": 60}));
        c.pump(T).unwrap();
        assert_eq!(brain.expect("confirm.reply")["approved"], json!(false), "{what}: never yes after a stop");
        assert!(h.posted.borrow().is_empty(), "{what}");

        over(&mut c, &mut brain);
        assert!(c.capture_once().unwrap());
        while !brain.idle() {}
        let r = command(&mut brain, &mut c, json!([cmd("next", next, 2)]));
        assert_eq!(r[0]["ok"], json!(true), "{what}: {r:?}");
        assert_eq!(h.posted.borrow().is_empty(), mode == Mode::Guide, "{what}");
    }
}

/// The app of Private mode exits and the client still listens to the brain
/// for a while (the runner's `AFTER_CLOSE`), but sends no picture any more. A
/// stop in that time holds whatever the brain says next.
#[test]
fn a_stop_after_the_app_closed_is_not_undone_by_what_the_brain_says() {
    use skynet_client_core::safety::STOPPED_BY_USER;
    for said in ["Working", "Thinking", "Listening"] {
        let (mut c, mut brain, h) = session(Mode::Background, true);
        assert!(c.capture_once().unwrap());
        while !brain.idle() {}
        label(&mut brain, &mut c, "Working");
        h.alive.borrow_mut().clear();
        assert!(!matches!(c.capture_once(), Ok(true)), "no picture of an app that is gone");
        assert!(c.target_gone());
        c.cancel().unwrap();
        brain.expect(ev::INPUT_NACK);
        label(&mut brain, &mut c, said);
        // Not "the app is gone": the stop is what refuses it.
        let r = command(&mut brain, &mut c, json!([cmd("late", "press a")]));
        assert_eq!(r[0]["error"], json!(STOPPED_BY_USER), "{said}");
        assert!(h.posted.borrow().is_empty(), "{said}");
    }
}
/// A new request right after Stop, before the brain has answered it: a line
/// of the old task, planned on a picture from before the stop, still never
/// runs, and the new task's own lines do.
#[test]
fn a_line_from_before_the_stop_does_not_run_in_the_next_request() {
    let (mut c, mut brain, h) = drive_session();
    label(&mut brain, &mut c, "Working");
    c.cancel().unwrap();
    assert!(c.capture_for_request().unwrap());
    c.send_text("do this instead").unwrap();
    while !brain.idle() {}
    let old = command(&mut brain, &mut c, json!([cmd("old", "press a")]));
    assert_eq!(old[0]["ok"], json!(false), "{old:?}");
    assert!(h.posted.borrow().is_empty());
    let mut new = cmd("new", "press b");
    new["frame_seq"] = json!(2);
    assert_eq!(command(&mut brain, &mut c, json!([new]))[0]["ok"], json!(true));
}

/// Live's step ends (Listening) and the next one is on its way when the
/// person takes over: the Listening does not let that line run.
#[test]
fn a_listening_from_before_the_takeover_lets_nothing_run() {
    let (mut c, mut brain, h) = drive_session();
    label(&mut brain, &mut c, "Working");
    c.on_user_event(CLICK).unwrap();
    brain.expect(ev::INPUT_NACK);
    label(&mut brain, &mut c, "Listening");
    label(&mut brain, &mut c, "Working");
    assert_eq!(command(&mut brain, &mut c, json!([cmd("next", "press a")]))[0]["ok"], json!(false));
    assert!(h.posted.borrow().is_empty());
}

/// Esc twice ends the session also while a takeover waits for the brain.
#[test]
fn esc_twice_still_stops_everything_after_a_takeover() {
    let (mut c, mut brain, _) = drive_session();
    label(&mut brain, &mut c, "Working");
    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Interrupt);
    assert_eq!(c.on_user_event(esc(1.3)).unwrap(), Decision::KillAll);
    assert_eq!(brain.expect(ev::INPUT_NACK)["scope"], json!("user-input"));
    assert_eq!(brain.expect(ev::INPUT_NACK)["scope"], json!("escape"));
    // Nothing brings an ended session back.
    label(&mut brain, &mut c, "Paused");
    c.send_text("again").unwrap();
    brain.expect("input.text.append");
    assert_eq!(command(&mut brain, &mut c, json!([cmd("c", "press a")]))[0]["ok"], json!(false));
}

// ------------------------------------------------------------ busy screens

/// The model thinks for many frames on a screen that never stands still:
/// its lines still run, those by position on the frame it saw.
#[test]
fn lines_run_on_a_frame_from_many_frames_ago() {
    let (mut c, mut brain, h) = drive_session();
    for _ in 0..60 {
        assert!(c.capture_once().unwrap());
    }
    while !brain.idle() {}
    let r = command(
        &mut brain,
        &mut c,
        json!([cmd("k", "press a"), cmd("t", "type \"hi\""), cmd("h", "hold shift"), cmd("p", "click 10 20")]),
    );
    assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert!(posted.contains(&"mouse_move 10.5 20.5".to_string()), "{posted:?}");
    // Keys need no frame at all; a position does.
    let mut key = cmd("k2", "press b");
    key["frame_seq"] = json!(9999);
    let mut click = cmd("p2", "click 10 20");
    click["frame_seq"] = json!(9999);
    let r = command(&mut brain, &mut c, json!([key, click]));
    assert_eq!((&r[0]["ok"], &r[1]["error"]), (&json!(true), &json!("no_frame_mapping")));
}

/// The app's window moved while the model thought: a position on a picture
/// from long ago is not where it was, so the line is refused as stale.
#[test]
fn a_position_on_an_old_frame_of_a_moved_window_is_stale() {
    use skynet_client_core::displays::DisplayRule;
    let state = desk::State { window: Some([100.0, 100.0, 400.0, 300.0]), ..Default::default() };
    let (mut c, mut brain, state) = desk_session(DisplayRule::Fixed, true, state);
    c.capture_once().unwrap();
    state.borrow_mut().window = Some([300.0, 200.0, 400.0, 300.0]);
    for _ in 0..30 {
        c.capture_once().unwrap();
    }
    while !brain.idle() {}
    let click = |seq| json!([{"cmd_id": "p", "line": "click 10 20", "frame_seq": seq}]);
    assert_eq!(command(&mut brain, &mut c, click(1))[0]["error"], json!("stale_target"));
    assert_eq!(command(&mut brain, &mut c, click(3))[0]["ok"], json!(true), "the window where it is now");
}

/// A clock in the app gives every frame a new table: a number from the table
/// the model saw still means its element, which is read again before it acts.
#[test]
fn element_numbers_outlive_a_ticking_value() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let tree = |tick: u32, save: [i64; 4]| {
        let mut clock = button("Clock", [10, 60, 80, 24], true);
        clock.value = Some(tick.to_string());
        vec![button("Save", save, true), clock]
    };
    for tick in 0..60 {
        *h.tree.borrow_mut() = tree(tick, [10, 10, 80, 24]);
        c.capture_once().unwrap();
    }
    while !brain.idle() {}
    let press = json!([{"cmd_id": "a", "line": "press #1", "frame_seq": 1, "mode": "background",
                        "element": {"table": "t1", "n": 1}}]);
    let r = command(&mut brain, &mut c, press.clone());
    assert_eq!(r[0]["ok"], json!(true), "{r:?}");
    assert_eq!(*h.acted.borrow(), [("Save".to_string(), AxAction::Press)]);
    // It moved: the number says nothing any more.
    *h.tree.borrow_mut() = tree(60, [10, 200, 80, 24]);
    assert_eq!(command(&mut brain, &mut c, press)[0]["error"], json!("stale_target"));
    assert_eq!(h.acted.borrow().len(), 1);
}

/// A line opened another dialog with the same "OK" in the same place: the
/// gate judged the number by what the first one said.
#[test]
fn a_number_in_a_dialog_is_not_the_next_dialogs() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let dialog = |window: Option<u64>, said: &str| AxNode {
        role: "window".into(),
        title: Some("Confirm".into()),
        owner: Some(APP),
        rect: [0, 0, 300, 200],
        window,
        dialog: true,
        children: vec![
            AxNode { role: "text".into(), title: Some(said.into()), owner: Some(APP), rect: [10, 40, 200, 20], ..Default::default() },
            button("OK", [10, 150, 80, 24], true),
            AxNode { role: "field".into(), ..button("Name", [10, 100, 80, 24], true) },
        ],
        ..Default::default()
    };
    let lines = ["press #2", "type #1 \"x\"", "focus #1"];
    let line = |line: &str, table: &str| {
        let n = if line == lines[0] { 2 } else { 1 };
        json!([{"cmd_id": "a", "line": line, "frame_seq": 1, "mode": "background", "element": {"table": table, "n": n}}])
    };
    *h.tree.borrow_mut() = vec![dialog(Some(1), "Save the copy? 9 s left")];
    c.capture_once().unwrap();
    while !brain.idle() {}
    for other in [
        vec![dialog(Some(2), "Erase the disk?")],
        vec![dialog(Some(1), "Erase the disk?")], // the same window, used again
        vec![dialog(Some(2), "Save the copy? 9 s left")], // it asks once more
        vec![dialog(Some(2), "Erase the disk?"), dialog(Some(1), "Save the copy? 9 s left")], // over the first one
        vec![dialog(Some(1), "Erase the disk?"), dialog(Some(1), "Save the copy? 9 s left")], // in one page
    ] {
        *h.tree.borrow_mut() = other;
        for l in lines {
            assert_eq!(command(&mut brain, &mut c, line(l, "t1"))[0]["error"], json!("stale_target"), "{l}");
        }
    }
    assert!(h.acted.borrow().is_empty() && h.posted.borrow().is_empty());
    // It only counts down. (And its owner lists it once more, a text less.)
    *h.tree.borrow_mut() = vec![dialog(Some(1), "Save the copy? 8 s left"), dialog(Some(1), "")];
    assert_eq!(command(&mut brain, &mut c, line(lines[0], "t1"))[0]["ok"], json!(true));
    assert_eq!(h.acted.borrow().len(), 1);
    // The same button of another window of the app, behind it.
    *h.tree.borrow_mut() = vec![dialog(Some(1), "Save the copy? 8 s left"), dialog(Some(3), "Erase the disk?")];
    assert_eq!(command(&mut brain, &mut c, line(lines[0], "t1"))[0]["ok"], json!(true));
    // The next dialog looks the same: its numbers are new ones, and good.
    *h.tree.borrow_mut() = vec![dialog(Some(1), "Again?")];
    c.capture_once().unwrap();
    *h.tree.borrow_mut() = vec![dialog(Some(2), "Again?")];
    c.capture_once().unwrap();
    while !brain.idle() {}
    assert_eq!(command(&mut brain, &mut c, line(lines[0], "t2"))[0]["error"], json!("stale_target"));
    assert_eq!(command(&mut brain, &mut c, line(lines[0], "t3"))[0]["ok"], json!(true));
}

/// Each row of a list has a "Delete": after a while the number of one may
/// stand for another row that moved to its place, so it is refused.
#[test]
fn an_old_number_of_one_of_several_equal_names_is_stale() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    for tick in 0..20 {
        let mut clock = button("Clock", [10, 200, 80, 24], true);
        clock.value = Some(tick.to_string());
        *h.tree.borrow_mut() = vec![button("Delete", [10, 10, 80, 24], true), button("Delete", [10, 40, 80, 24], true), clock];
        c.capture_once().unwrap();
    }
    while !brain.idle() {}
    let press = |table: &str| {
        json!([{"cmd_id": "a", "line": "press #2", "frame_seq": 1, "mode": "background",
                "element": {"table": table, "n": 2}}])
    };
    assert_eq!(command(&mut brain, &mut c, press("t1"))[0]["error"], json!("stale_target"));
    assert!(h.acted.borrow().is_empty());
    assert_eq!(command(&mut brain, &mut c, press("t19"))[0]["ok"], json!(true), "just seen");
}

/// Hours with the app minimized, or with a brain that talks a lot, do not
/// grow the session: the reason for no picture is noted when it changes.
#[test]
fn the_sessions_history_stays_bounded() {
    use skynet_client_core::displays::DisplayRule;
    let state = desk::State { window: None, ..Default::default() };
    let (mut c, mut brain, state) = desk_session(DisplayRule::Fixed, true, state);
    let told = |c: &Client<MemTransport>| c.log.iter().filter(|l| l.starts_with("no frame")).count();
    for _ in 0..1000 {
        assert!(!c.capture_once().unwrap());
    }
    assert_eq!(told(&c), 1, "one reason, one line");
    assert!(!c.capture_for_request().unwrap());
    assert_eq!(told(&c), 2, "a request says it again");
    state.borrow_mut().window = Some([100.0, 100.0, 400.0, 300.0]);
    assert!(c.capture_once().unwrap());
    state.borrow_mut().window = None;
    assert!(!c.capture_once().unwrap());
    assert_eq!(told(&c), 3, "gone again after a picture");

    while !brain.idle() {}
    for i in 0..3000 {
        brain.say("say", json!({"text": format!("s{i}")}));
        brain.say("error", json!({"code": "x", "message": format!("e{i}")}));
        brain.say(ev::LABEL_UPDATED, json!({"label": "Waiting for you"}));
        brain.say(ev::COMMANDS, json!({"cmds": [{"cmd_id": format!("c{i}"), "line": "say \"x\"", "frame_seq": 1}]}));
        for _ in 0..4 {
            c.pump(T).unwrap();
        }
    }
    let sizes = [c.log.len(), c.said.len(), c.labels.len(), c.results.len()];
    assert!(sizes.iter().all(|n| (500..=1000).contains(n)), "{sizes:?}");
    assert_eq!(c.said.last().map(String::as_str), Some("s2999"), "the newest stay");
    assert_eq!(c.results.last().unwrap().cmd_id, "c2999");
}
