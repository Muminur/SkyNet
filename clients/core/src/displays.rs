//! Monitors, OS-neutral: what each one is (a stable id, a name, its rect on
//! the virtual desktop, its DPI), which one a point is on, and which one a
//! session captures.
//!
//! The rule follows the macOS client: on the whole screen, the monitor the
//! user is working on (the pointer's) when a request starts; in Private
//! mode, the monitor showing the app's top window, or the one monitor the
//! user picked in Settings.

use crate::protocol::DisplayInfo;

/// One monitor. Rects are global points: on Windows (per-monitor DPI aware)
/// physical pixels of the virtual desktop, so origins left of or above the
/// primary monitor are negative and monitors of mixed DPI share one space.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// The id frames and commands use (`DisplayInfo::id`). It stays with
    /// this monitor while the process runs ([`MonitorIds`]).
    pub id: u32,
    /// Stable across runs and replugging: what Settings stores. Windows:
    /// the monitor's device path, else its GDI device name.
    pub key: String,
    /// What the user sees: the monitor's own name, else "Display N".
    pub name: String,
    /// `[left, top, right, bottom]`.
    pub rect: [i32; 4],
    /// Effective DPI; 96 is 100 %.
    pub dpi: u32,
    pub primary: bool,
}

impl Monitor {
    /// A monitor a backend only knows as a protocol display.
    pub fn from_display(d: &DisplayInfo, primary: bool) -> Monitor {
        let (x, y) = (d.origin[0].round() as i32, d.origin[1].round() as i32);
        Monitor {
            id: d.id,
            key: format!("display:{}", d.id),
            name: format!("Display {}", d.id),
            rect: [x, y, x + d.width_pt.round() as i32, y + d.height_pt.round() as i32],
            dpi: (96.0 * d.scale).round() as u32,
            primary,
        }
    }

    pub fn width(&self) -> i32 {
        self.rect[2] - self.rect[0]
    }

    pub fn height(&self) -> i32 {
        self.rect[3] - self.rect[1]
    }

    /// `[x, y, w, h]`, as `Capture::display_bounds` gives it.
    pub fn bounds(&self) -> [f64; 4] {
        [self.rect[0] as f64, self.rect[1] as f64, self.width() as f64, self.height() as f64]
    }

    /// The display as the brain sees it. Points are the same physical
    /// pixels as the rect, so the scale is 1 (the DPI is in the label).
    pub fn info(&self) -> DisplayInfo {
        DisplayInfo {
            id: self.id,
            width_pt: self.width() as f64,
            height_pt: self.height() as f64,
            scale: 1.0,
            origin: [self.rect[0] as f64, self.rect[1] as f64],
        }
    }

    /// Half-open: a point on the shared edge of two monitors is on the
    /// right (or lower) one.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.rect[0] as f64 && x < self.rect[2] as f64 && y >= self.rect[1] as f64 && y < self.rect[3] as f64
    }

    fn distance(&self, x: f64, y: f64) -> f64 {
        let dx = (self.rect[0] as f64 - x).max(0.0).max(x - self.rect[2] as f64);
        let dy = (self.rect[1] as f64 - y).max(0.0).max(y - self.rect[3] as f64);
        dx.hypot(dy)
    }

    /// The display scale in percent (96 DPI is 100 %).
    pub fn scale_percent(&self) -> u32 {
        (self.dpi * 100 + 48) / 96
    }

    /// For the picker: "DELL U2720Q · 3840 × 2160 · 150 % · main".
    pub fn label(&self) -> String {
        let mut s = format!(
            "{} · {} × {} · {} %",
            self.name,
            self.width(),
            self.height(),
            self.scale_percent()
        );
        if self.primary {
            s.push_str(" · main");
        }
        s
    }
}

/// The monitor `(x, y)` is on, else the nearest one (a point in a gap
/// between monitors of different sizes), as on macOS. Ties: the earlier.
pub fn under(monitors: &[Monitor], x: f64, y: f64) -> Option<&Monitor> {
    monitors.iter().find(|m| m.contains(x, y)).or_else(|| {
        monitors
            .iter()
            .min_by(|a, b| a.distance(x, y).total_cmp(&b.distance(x, y)))
    })
}

/// Ids that stay with their monitor while the process runs: a monitor seen
/// before (by key) keeps its id; a new one gets the next id. The first
/// layout numbers the primary monitor 1, then left to right, top to bottom.
/// An id is never reused, so a frame of a monitor that went away can never
/// be mapped onto another one.
#[derive(Debug, Clone, Default)]
pub struct MonitorIds {
    keys: Vec<String>,
}

impl MonitorIds {
    /// `found` with ids set, the primary first, then left to right.
    pub fn assign(&mut self, mut found: Vec<Monitor>) -> Vec<Monitor> {
        found.sort_by_key(|m| (!m.primary, m.rect[0], m.rect[1]));
        let mut used: Vec<String> = Vec::new();
        for m in &mut found {
            // Two monitors with one key (mirrors, a missing device path):
            // the second gets its own.
            let mut key = m.key.clone();
            let mut n = 2;
            while used.contains(&key) {
                key = format!("{}#{n}", m.key);
                n += 1;
            }
            used.push(key.clone());
            m.key = key.clone();
            m.id = match self.keys.iter().position(|k| *k == key) {
                Some(i) => i as u32 + 1,
                None => {
                    self.keys.push(key);
                    self.keys.len() as u32
                }
            };
        }
        found
    }
}

/// How a session picks the monitor it captures.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum DisplayRule {
    /// The display in the session's scope, as set.
    #[default]
    Fixed,
    /// The whole screen: the monitor under the pointer when a request
    /// starts (the one the user is working on).
    Pointer,
    /// Private mode: the monitor showing most of the app's top window,
    /// checked again for every frame, so capture follows the app.
    FollowApp,
    /// One monitor by key. Private mode shares only the app's windows on
    /// it. While it is not connected, as `FollowApp` (or `Pointer` on the
    /// whole screen).
    Monitor(String),
}

/// What [`choose`] knows of the moment.
#[derive(Debug, Clone, Copy, Default)]
pub struct Moment {
    /// The pointer, global points.
    pub pointer: Option<(f64, f64)>,
    /// Private mode: the monitor that shows most of the app's top window.
    pub app: Option<u32>,
    /// Private mode or the whole screen.
    pub private: bool,
}

/// The display to capture under `rule`; `current` when the rule cannot
/// tell (no pointer, no window of the app on any monitor).
pub fn choose(rule: &DisplayRule, current: u32, monitors: &[Monitor], now: Moment) -> u32 {
    let pointer = || now.pointer.and_then(|(x, y)| under(monitors, x, y)).map(|m| m.id);
    let follow = || if now.private { now.app } else { pointer() };
    match rule {
        DisplayRule::Fixed => Some(current),
        DisplayRule::Pointer => pointer(),
        DisplayRule::FollowApp => follow(),
        DisplayRule::Monitor(key) => monitors.iter().find(|m| m.key == *key).map(|m| m.id).or_else(follow),
    }
    .unwrap_or(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(key: &str, rect: [i32; 4], dpi: u32, primary: bool) -> Monitor {
        Monitor {
            id: 0,
            key: key.into(),
            name: key.into(),
            rect,
            dpi,
            primary,
        }
    }

    /// A 4K laptop panel at 150 % as primary, a 1080p monitor at 100 % to
    /// its left (negative origin, lower), and a portrait one above-right.
    fn desk() -> Vec<Monitor> {
        vec![
            m("left", [-1920, 400, 0, 1480], 96, false),
            m("main", [0, 0, 3840, 2160], 144, true),
            m("top", [3840, -600, 5040, 1320], 120, false),
        ]
    }

    #[test]
    fn ids_start_at_the_primary_and_stay_with_their_monitor() {
        let mut ids = MonitorIds::default();
        let first = ids.assign(desk());
        let id = |l: &[Monitor], k: &str| l.iter().find(|m| m.key == k).unwrap().id;
        assert_eq!(first[0].key, "main", "the primary first");
        assert_eq!((id(&first, "main"), id(&first, "left"), id(&first, "top")), (1, 2, 3));
        // The left monitor is unplugged, then a new one arrives, then it comes back.
        let without: Vec<Monitor> = desk().into_iter().filter(|m| m.key != "left").collect();
        let second = ids.assign(without);
        assert_eq!((id(&second, "main"), id(&second, "top")), (1, 3), "the others keep theirs");
        let mut with_new = desk();
        with_new[0].key = "new".into();
        assert_eq!(id(&ids.assign(with_new), "new"), 4, "never a gone monitor's id");
        assert_eq!(id(&ids.assign(desk()), "left"), 2, "back with its own id");
        // The primary moves to another monitor: ids stay, the list starts with the new primary.
        let mut swapped = desk();
        swapped[1].primary = false;
        swapped[2].primary = true;
        let l = ids.assign(swapped);
        assert_eq!((l[0].key.as_str(), l[0].id), ("top", 3));
    }

    #[test]
    fn two_monitors_with_one_key_get_their_own() {
        let mut ids = MonitorIds::default();
        let l = ids.assign(vec![m("same", [0, 0, 10, 10], 96, true), m("same", [10, 0, 20, 10], 96, false)]);
        assert_eq!((l[0].key.as_str(), l[1].key.as_str()), ("same", "same#2"));
        assert_ne!(l[0].id, l[1].id);
    }

    #[test]
    fn a_point_is_on_its_monitor_or_the_nearest() {
        let mut ids = MonitorIds::default();
        let l = ids.assign(desk());
        let at = |x, y| under(&l, x, y).map(|m| m.key.as_str());
        assert_eq!(at(-1.0, 500.0), Some("left"), "negative origin");
        assert_eq!(at(0.0, 500.0), Some("main"), "the shared edge belongs to the right one");
        assert_eq!(at(4000.0, -100.0), Some("top"));
        assert_eq!(at(-500.0, 100.0), Some("left"), "in the gap above the left monitor: the nearest");
        assert_eq!(at(3000.0, 3000.0), Some("main"));
        assert_eq!(under(&[], 0.0, 0.0), None);
    }

    #[test]
    fn labels_say_name_size_scale_and_main() {
        let mut ids = MonitorIds::default();
        let l = ids.assign(desk());
        assert_eq!(l[0].label(), "main · 3840 × 2160 · 150 % · main");
        assert_eq!(l[2].label(), "top · 1200 × 1920 · 125 %");
        assert_eq!(l[1].info().origin, [-1920.0, 400.0]);
        assert_eq!(l[1].bounds(), [-1920.0, 400.0, 1920.0, 1080.0]);
        let back = Monitor::from_display(&l[1].info(), false);
        assert_eq!((back.rect, back.dpi), (l[1].rect, 96));
    }

    #[test]
    fn the_rule_picks_the_pointer_the_app_or_the_chosen_monitor() {
        let mut ids = MonitorIds::default();
        let l = ids.assign(desk()); // main 1, left 2, top 3
        let screen = |p| Moment { pointer: p, app: None, private: false };
        let private = |app| Moment { pointer: Some((-10.0, 500.0)), app, private: true };
        assert_eq!(choose(&DisplayRule::Fixed, 3, &l, screen(Some((-10.0, 500.0)))), 3);
        assert_eq!(choose(&DisplayRule::Pointer, 1, &l, screen(Some((-10.0, 500.0)))), 2);
        assert_eq!(choose(&DisplayRule::Pointer, 1, &l, screen(None)), 1, "no pointer: unchanged");
        assert_eq!(choose(&DisplayRule::FollowApp, 1, &l, private(Some(3))), 3, "the app, not the pointer");
        assert_eq!(choose(&DisplayRule::FollowApp, 1, &l, private(None)), 1);
        let pick = DisplayRule::Monitor("left".into());
        assert_eq!(choose(&pick, 1, &l, private(Some(3))), 2, "the chosen one wins");
        let gone = DisplayRule::Monitor("unplugged".into());
        assert_eq!(choose(&gone, 1, &l, private(Some(3))), 3, "not connected: follow the app");
        assert_eq!(choose(&gone, 1, &l, screen(Some((4000.0, 0.0)))), 3, "or the pointer");
    }
}
