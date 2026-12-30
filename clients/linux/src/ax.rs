//! The core's `Accessibility` over AT-SPI: read the bound target's tree, and
//! act on its elements without the pointer (Action, Component.GrabFocus,
//! EditableText). Generic over the D-Bus seam so it is tested on any OS.

use std::time::Instant;

use skynet_client_core::backend::{Accessibility, AxAction};
use skynet_client_core::privacy::{AxNode, ProcessProbe, TargetBinding};
use skynet_client_core::protocol::AxElement;
use skynet_client_core::safety::{STOPPED_BY_USER, StopFlag};

use crate::atspi::{self, Listed, PRESS_ACTIONS, Source, Until, WALK_DEADLINE};

pub struct AtspiAx<S: Source> {
    pub src: S,
    probe: Box<dyn ProcessProbe>,
    /// Objects behind the last tree read (the session re-reads right before acting).
    listed: Vec<Listed>,
    last_target: Option<TargetBinding>,
    /// The last read left elements out (`Accessibility::cut`).
    cut: bool,
    /// It lacks a window (`Accessibility::missed_window`).
    missed_window: bool,
    /// The user's stop, raised by the monitor's thread while a read runs.
    stop: StopFlag,
}

impl<S: Source> AtspiAx<S> {
    pub fn new(src: S, probe: Box<dyn ProcessProbe>) -> Self {
        AtspiAx {
            src,
            probe,
            listed: Vec::new(),
            last_target: None,
            cut: false,
            missed_window: false,
            stop: StopFlag::default(),
        }
    }
}

impl<S: Source> Accessibility for AtspiAx<S> {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        let began = Instant::now();
        let until = Until {
            deadline: WALK_DEADLINE,
            elapsed: &|| began.elapsed(),
            stop: &self.stop,
        };
        let read = atspi::read_tree(&mut self.src, target, self.probe.as_ref(), region, frame, &until)?;
        self.listed = read.listed;
        self.cut = read.cut;
        self.missed_window = read.missed_window;
        self.last_target = Some(target);
        Ok(read.roots)
    }

    fn cut(&self) -> bool {
        self.cut
    }

    fn missed_window(&self) -> bool {
        self.missed_window
    }

    fn watch_stop(&mut self, stop: StopFlag) {
        self.stop = stop;
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        if self.stop.raised() {
            return Err(STOPPED_BY_USER.into());
        }
        if self.last_target != Some(target) || self.probe.start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        let found = atspi::find(&self.listed, element).ok_or("stale_target")?;
        let (found, has_text) = (found.obj.clone(), found.has_text);
        match action {
            AxAction::Press => atspi::press(&mut self.src, &found, &PRESS_ACTIONS, &self.stop).map(|_| "ax-press"),
            AxAction::Focus => self.src.grab_focus(&found).map(|_| "ax-focus"),
            AxAction::Insert(text) => atspi::insert(&mut self.src, &found, has_text, text, &self.stop).map(|_| "ax-insert"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atspi::tests::{Alive, FakeBus, obj};
    use skynet_client_core::privacy::element_table;
    use std::collections::HashMap;

    /// Its caret and length would fail, not be told as missing (ATK's bridge).
    #[test]
    fn a_field_without_the_text_interface_is_not_asked_for_a_caret() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        for has_text in [true, false] {
            let mut bus = FakeBus::fixture();
            let (info, _, text) = bus.nodes.get_mut(&obj(":1.5", "/name")).unwrap();
            if !has_text {
                info.interfaces.retain(|i| !i.ends_with(".Text"));
                *text = Some(String::new());
            }
            let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
            let roots = ax.tree(target, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
            let (table, _) = element_table(&roots, target, [400, 300]);
            let name = table.iter().find(|e| e.title.as_deref() == Some("Name")).unwrap();
            let before = ax.src.calls;
            assert_eq!(ax.act(target, name, &AxAction::Insert("x".into())), Ok("ax-insert"));
            // The caret, the length, and the two that read the text back.
            assert_eq!(ax.src.calls - before, if has_text { 8 } else { 4 });
            assert_eq!(ax.src.acted.len(), 1);
        }
    }

    /// The session keeps the brain's last list when a window is missing: it
    /// asks the backend as it has it, after each read.
    #[test]
    fn a_missed_window_is_told_until_it_is_read_again() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        let root = obj(":1.5", "/org/a11y/atspi/accessible/root");
        bus.add(obj(":1.5", "/ask"), "dialog", 16, "Delete?", [110, 200, 90, 60], vec![], None);
        bus.nodes.get_mut(&root).unwrap().1.push(obj(":1.5", "/ask"));
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        for lost in [None, Some("at-spi: org.freedesktop.DBus.Error.Failed: x"), None] {
            ax.src.nodes.get_mut(&obj(":1.5", "/ask")).unwrap().0.name_lost = lost.map(String::from);
            let backend: &mut dyn Accessibility = &mut ax;
            backend.tree(target, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
            assert_eq!((backend.missed_window(), backend.cut()), (lost.is_some(), lost.is_some()));
        }
    }

    /// A window behind a dialog has the same button at the same place, disabled.
    #[test]
    fn acts_on_the_button_that_is_enabled_as_the_table_says() {
        use crate::atspi::state;
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        // First in the tree: the disabled one.
        let (mut behind, kids, text) = bus.nodes[&obj(":1.5", "/go")].clone();
        behind.states = vec![(1 << state::SHOWING) | (1 << state::VISIBLE), 0];
        bus.nodes.insert(obj(":1.5", "/behind"), (behind, kids, text));
        bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap().1.insert(0, obj(":1.5", "/behind"));
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        let roots = ax.tree(target, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let go: Vec<_> = table.iter().filter(|e| e.title.as_deref() == Some("Go")).collect();
        assert_eq!(go.len(), 2, "both are in the table, at one place");
        for el in go {
            let meant = if el.enabled == Some(false) { "/behind" } else { "/go" };
            ax.act(target, el, &AxAction::Focus).unwrap();
            assert_eq!(ax.src.acted.pop(), Some(("focus".into(), obj(":1.5", meant))));
        }
    }

    #[test]
    fn acts_on_the_listed_object_and_refuses_stale_ones() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut ax = AtspiAx::new(FakeBus::fixture(), Box::new(Alive(HashMap::from([(10, 7)]))));
        let region = [100.0, 100.0, 400.0, 300.0];
        let roots = ax.tree(target, region, [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let go = table.iter().find(|e| e.title.as_deref() == Some("Go")).unwrap().clone();
        let name = table
            .iter()
            .find(|e| e.title.as_deref() == Some("Name"))
            .unwrap()
            .clone();
        assert_eq!(ax.act(target, &go, &AxAction::Press), Ok("ax-press"));
        assert_eq!(ax.act(target, &name, &AxAction::Focus), Ok("ax-focus"));
        assert_eq!(ax.act(target, &name, &AxAction::Insert("hi".into())), Ok("ax-insert"));
        assert_eq!(
            ax.src.acted,
            vec![
                ("press".into(), obj(":1.5", "/go")),
                ("focus".into(), obj(":1.5", "/name")),
                ("insert hi".into(), obj(":1.5", "/name"))
            ]
        );
        let mut moved = go.clone();
        moved.x += 5;
        assert_eq!(ax.act(target, &moved, &AxAction::Press), Err("stale_target".into()));
        let other = TargetBinding { pid: 20, start_time: 9 };
        assert_eq!(ax.act(other, &go, &AxAction::Press), Err("stale_target".into()));
        // A password field is never in the table, so it can not be typed into.
        let pw = AxElement {
            role: "field".into(),
            title: Some("Password".into()),
            x: 10,
            y: 40,
            w: 200,
            h: 24,
            ..Default::default()
        };
        assert_eq!(
            ax.act(target, &pw, &AxAction::Insert("x".into())),
            Err("stale_target".into())
        );
    }

    #[test]
    fn a_stop_reaches_reads_and_actions_and_a_read_that_left_elements_out_says_so() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut ax = AtspiAx::new(FakeBus::fixture(), Box::new(Alive(HashMap::from([(10, 7)]))));
        let (region, frame) = ([100.0, 100.0, 400.0, 300.0], [400, 300]);
        let roots = ax.tree(target, region, frame).unwrap();
        assert!(!ax.cut());
        let (table, _) = element_table(&roots, target, frame);
        let go = table.iter().find(|e| e.title.as_deref() == Some("Go")).unwrap().clone();
        ax.src.hung = vec![obj(":1.5", "/hidden")];
        ax.tree(target, region, frame).unwrap();
        assert!(ax.cut(), "the app stopped answering part way");
        ax.src.hung.clear();
        ax.tree(target, region, frame).unwrap();
        assert!(!ax.cut());

        let stop = StopFlag::default();
        ax.watch_stop(stop.clone());
        stop.raise();
        let reads = ax.src.info_reads.len();
        assert_eq!(ax.tree(target, region, frame), Err(STOPPED_BY_USER.into()));
        assert_eq!(ax.src.info_reads.len(), reads);
        assert_eq!(ax.act(target, &go, &AxAction::Press), Err(STOPPED_BY_USER.into()));
        assert!(ax.src.acted.is_empty(), "nothing is done after the stop");
    }
}
