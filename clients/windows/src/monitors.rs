//! The monitors as Windows reports them, OS-neutral and tested anywhere:
//! EnumDisplayMonitors with GetMonitorInfoW (rect, primary flag, GDI device
//! name) and GetDpiForMonitor (effective DPI), joined with QueryDisplayConfig
//! (the monitor's own name and device path) into `displays::Monitor`s with
//! ids that stay with each monitor (`displays::MonitorIds`).
//!
//! The process is per-monitor DPI aware (v2), so every rect is in physical
//! pixels of one virtual desktop: monitors left of or above the primary have
//! negative origins, and monitors at 100 % and 150 % share one coordinate
//! space. Frames, input and the overlay all use these coordinates.

use std::time::{Duration, Instant};

use skynet_client_core::displays::{Monitor, MonitorIds};

/// One monitor from EnumDisplayMonitors + GetMonitorInfoW + GetDpiForMonitor.
#[derive(Debug, Clone, PartialEq)]
pub struct RawMonitor {
    /// HMONITOR as an integer.
    pub handle: isize,
    /// GDI device name, `\\.\DISPLAY1`.
    pub device: String,
    /// `rcMonitor`: `[left, top, right, bottom]`.
    pub rect: [i32; 4],
    pub primary: bool,
    /// Effective DPI; 0 when GetDpiForMonitor failed.
    pub dpi: u32,
}

/// One active display path from QueryDisplayConfig: its source's GDI
/// device name and its target monitor's friendly name and device path.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PathName {
    pub device: String,
    pub friendly: String,
    pub path: String,
}

/// The monitors' names between two looks at the screen. Windows is asked for
/// them (QueryDisplayConfig) when the list of monitors changed, and every
/// [`NAMES_ASK_AGAIN`]: another monitor on the same port may look the same. When it
/// does not answer, or leaves a name out, the last good name stays: a
/// monitor's key is its device path, and with another key it would count as
/// another monitor. It is then asked again, ever more rarely.
#[derive(Debug, Default)]
pub struct Names {
    asked: Option<(Vec<RawMonitor>, Instant)>,
    names: Vec<PathName>,
    /// The monitors that `names` belong to.
    of: Vec<RawMonitor>,
    /// Looks left before the next try, and before the one after that.
    skip: u32,
    next_skip: u32,
}

/// The most looks (four a second) between two tries for names that are missing.
const NAMES_SKIP_MOST: u32 = 64;
const NAMES_ASK_AGAIN: Duration = Duration::from_secs(5);

impl Names {
    /// The names of `raw` at `now`; `query` asks Windows (None: no answer).
    pub fn of(
        &mut self,
        raw: &[RawMonitor],
        now: Instant,
        query: impl FnOnce() -> Option<Vec<PathName>>,
    ) -> &[PathName] {
        let known = self.asked.as_ref().filter(|(r, _)| r == raw);
        if known.is_none() || (self.next_skip == 0 && known.is_some_and(|(_, at)| now.saturating_duration_since(*at) >= NAMES_ASK_AGAIN)) {
            self.asked = Some((raw.to_vec(), now));
            (self.skip, self.next_skip) = (0, 1);
        } else if self.next_skip == 0 {
            return &self.names; // all of them are known
        } else if self.skip > 0 {
            self.skip -= 1;
            return &self.names;
        }
        let fresh = query().unwrap_or_default();
        let mut names = Vec::new();
        let mut whole = true;
        for r in raw {
            let named = |list: &[PathName]| list.iter().find(|n| n.device.eq_ignore_ascii_case(&r.device)).cloned();
            let now = named(&fresh);
            if let Some(n) = now.as_ref().filter(|n| !n.path.trim().is_empty()) {
                names.push(n.clone());
                continue;
            }
            whole = false;
            // Only for a monitor still in its place: another one may have
            // been plugged in under the same device name.
            let stayed = |o: &&RawMonitor| o.device == r.device && (o.handle == r.handle || o.rect == r.rect);
            names.extend(self.of.iter().find(stayed).and_then(|_| named(&self.names)).or(now));
        }
        self.names = names;
        self.of = raw.to_vec();
        (self.skip, self.next_skip) = if whole {
            (0, 0)
        } else {
            (self.next_skip, (self.next_skip * 2).min(NAMES_SKIP_MOST))
        };
        &self.names
    }
}

/// "Display 2" for `\\.\DISPLAY2`.
fn generic_name(device: &str) -> String {
    match device.trim_start_matches(r"\\.\").strip_prefix("DISPLAY") {
        Some(n) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => format!("Display {n}"),
        _ => "Display".to_string(),
    }
}

/// The monitors, with names, keys and ids (`ids` remembers them across
/// calls), the primary first, each with its handle.
pub fn describe(raw: &[RawMonitor], names: &[PathName], ids: &mut MonitorIds) -> Vec<(isize, Monitor)> {
    let found: Vec<Monitor> = raw
        .iter()
        .map(|r| {
            let named = names.iter().find(|n| n.device.eq_ignore_ascii_case(&r.device));
            let friendly = named.map(|n| n.friendly.trim()).filter(|f| !f.is_empty());
            let path = named.map(|n| n.path.trim()).filter(|p| !p.is_empty());
            Monitor {
                id: 0,
                // The device path names the monitor and its port, and does
                // not change when another monitor is plugged in; the GDI
                // name is the fallback.
                key: path.unwrap_or(&r.device).to_string(),
                name: friendly.map(str::to_string).unwrap_or_else(|| generic_name(&r.device)),
                rect: r.rect,
                dpi: if r.dpi == 0 { 96 } else { r.dpi },
                primary: r.primary,
            }
        })
        .collect();
    let monitors = ids.assign(found);
    // The handle of each, matched back by rect and device (keys may have
    // been made unique, rects of mirrored monitors are equal).
    let mut left: Vec<&RawMonitor> = raw.iter().collect();
    monitors
        .into_iter()
        .map(|m| {
            let i = left.iter().position(|r| r.rect == m.rect && r.primary == m.primary).unwrap_or(0);
            let handle = if left.is_empty() { 0 } else { left.remove(i).handle };
            (handle, m)
        })
        .collect()
}

/// Which open monitor streams a re-enumerated layout invalidates (#748):
/// a stream (keyed by the monitor's id) survives only while the monitor
/// with that id still exists with the same handle and rect.
pub fn stale_ids(old: &[(isize, Monitor)], new: &[(isize, Monitor)]) -> Vec<u32> {
    old.iter()
        .filter(|(h, m)| !new.iter().any(|(nh, n)| n.id == m.id && nh == h && n.rect == m.rect))
        .map(|(_, m)| m.id)
        .collect()
}

/// The virtual desktop: `[x, y, width, height]` around every monitor.
pub fn virtual_desktop(monitors: &[Monitor]) -> Option<[i32; 4]> {
    let x1 = monitors.iter().map(|m| m.rect[0]).min()?;
    let y1 = monitors.iter().map(|m| m.rect[1]).min()?;
    let x2 = monitors.iter().map(|m| m.rect[2]).max()?;
    let y2 = monitors.iter().map(|m| m.rect[3]).max()?;
    Some([x1, y1, x2 - x1, y2 - y1])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(handle: isize, n: u32, rect: [i32; 4], primary: bool, dpi: u32) -> RawMonitor {
        RawMonitor {
            handle,
            device: format!(r"\\.\DISPLAY{n}"),
            rect,
            primary,
            dpi,
        }
    }

    /// A 150 % 4K primary, a 100 % 1080p monitor to its left and lower.
    fn desk() -> Vec<RawMonitor> {
        vec![
            raw(20, 2, [-1920, 300, 0, 1380], false, 96),
            raw(10, 1, [0, 0, 3840, 2160], true, 144),
        ]
    }

    fn names() -> Vec<PathName> {
        vec![
            PathName {
                device: r"\\.\DISPLAY2".into(),
                friendly: "DELL P2419H".into(),
                path: r"\\?\DISPLAY#DELA0F4#5&1&UID4353".into(),
            },
            PathName {
                // A laptop panel often has no friendly name.
                device: r"\\.\display1".into(),
                friendly: String::new(),
                path: r"\\?\DISPLAY#SHP14D0#4&2&UID8388688".into(),
            },
        ]
    }

    #[test]
    fn monitors_get_names_keys_dpi_and_stable_ids() {
        let mut ids = MonitorIds::default();
        let l = describe(&desk(), &names(), &mut ids);
        assert_eq!(l.len(), 2);
        let (h, main) = &l[0];
        assert_eq!((*h, main.id, main.primary), (10, 1, true), "display 1 is the primary");
        assert_eq!(main.name, "Display 1", "no friendly name: the generic one");
        assert_eq!(main.key, r"\\?\DISPLAY#SHP14D0#4&2&UID8388688");
        assert_eq!(main.label(), "Display 1 · 3840 × 2160 · 150 % · main");
        let (h, side) = &l[1];
        assert_eq!((*h, side.id), (20, 2));
        assert_eq!(side.label(), "DELL P2419H · 1920 × 1080 · 100 %");
        assert_eq!(side.info().origin, [-1920.0, 300.0], "a negative origin, in physical pixels");
        // Without QueryDisplayConfig: GDI names as keys; a failed DPI read is 100 %.
        let mut ids = MonitorIds::default();
        let mut bare = desk();
        bare[0].dpi = 0;
        let l = describe(&bare, &[], &mut ids);
        assert_eq!((l[1].1.key.as_str(), l[1].1.name.as_str(), l[1].1.dpi), (r"\\.\DISPLAY2", "Display 2", 96));
    }

    #[test]
    fn a_replugged_monitor_keeps_its_id_and_only_moved_streams_close() {
        let mut ids = MonitorIds::default();
        let before = describe(&desk(), &names(), &mut ids);
        // The side monitor is unplugged: its stream closes, the primary's stays.
        let only_main = describe(&desk()[1..], &names(), &mut ids);
        assert_eq!(stale_ids(&before, &only_main), vec![2]);
        assert_eq!(only_main[0].1.id, 1);
        // Plugged back in on another port number and handle, moved above: same monitor, same id.
        let mut again = desk();
        again[0] = raw(30, 3, [0, -1080, 1920, 0], false, 96);
        let mut n = names();
        n[0].device = r"\\.\DISPLAY3".into();
        let after = describe(&again, &n, &mut ids);
        let side = after.iter().find(|(_, m)| !m.primary).unwrap();
        assert_eq!((side.0, side.1.id), (30, 2));
        assert_eq!(stale_ids(&before, &after), vec![2], "its old stream does not survive the move");
        assert!(stale_ids(&after, &after).is_empty());
    }

    #[test]
    fn names_are_asked_for_once_per_layout_and_survive_a_failed_query() {
        let asked = std::cell::Cell::new(0);
        let ask = |answer: Option<Vec<PathName>>| {
            asked.set(asked.get() + 1);
            answer
        };
        let (mut n, mut ids) = (Names::default(), MonitorIds::default());
        let t = Instant::now();
        let first = describe(&desk(), n.of(&desk(), t, || ask(Some(names()))), &mut ids);
        for _ in 0..100 {
            assert_eq!(n.of(&desk(), t, || ask(None)), names());
        }
        assert_eq!(asked.get(), 1, "the list of monitors is the same");
        // Another scale: asked again, without an answer. Same names, keys and ids.
        let mut scaled = desk();
        scaled[0].dpi = 120;
        for _ in 0..200 {
            let after = describe(&scaled, n.of(&scaled, t, || ask(None)), &mut ids);
            for ((_, a), (_, b)) in after.iter().zip(&first) {
                assert_eq!((a.id, &a.key, &a.name), (b.id, &b.key, &b.name));
            }
        }
        assert!((3..=12).contains(&asked.get()), "asked {} times", asked.get());
        // It answers again: then never asked any more.
        for _ in 0..200 {
            n.of(&scaled, t, || ask(Some(names())));
        }
        let settled = asked.get();
        n.of(&scaled, t, || ask(None));
        assert_eq!(asked.get(), settled);
        // A while later once more; no answer changes nothing.
        assert_eq!(n.of(&scaled, t + NAMES_ASK_AGAIN, || ask(None)), names());
        assert_eq!(asked.get(), settled + 1);
        // A name left out counts as no answer for that monitor alone.
        scaled[1].dpi = 168;
        let mut half = names();
        half[1].path.clear();
        let after = describe(&scaled, n.of(&scaled, t, || ask(Some(half))), &mut ids);
        assert_eq!((after[0].1.id, &after[0].1.key), (1, &first[0].1.key));
    }

    #[test]
    fn another_monitor_under_the_same_device_name_does_not_get_the_old_name() {
        let (mut n, mut ids) = (Names::default(), MonitorIds::default());
        let t = Instant::now();
        describe(&desk(), n.of(&desk(), t, || Some(names())), &mut ids);
        // On the same port, of the same size, with the same handle.
        let mut twin = names();
        twin[0].path = r"\\?\DISPLAY#BNQ7F31#5&1&UID4353".into();
        let after = describe(&desk(), n.of(&desk(), t + NAMES_ASK_AGAIN, || Some(twin.clone())), &mut ids);
        assert_eq!((after[1].1.id, &after[1].1.key), (3, &twin[0].path));
        let mut other = desk();
        other[0] = raw(77, 2, [3840, 0, 5120, 1024], false, 96);
        let after = describe(&other, n.of(&other, t, || None), &mut ids);
        let new = after.iter().find(|(_, m)| !m.primary).unwrap();
        assert_eq!((new.1.id, new.1.key.as_str()), (4, r"\\.\DISPLAY2"), "not taken for the DELL");
        assert_eq!(after[0].1.id, 1, "the one that stayed is itself");
    }

    #[test]
    fn the_virtual_desktop_spans_every_monitor() {
        let mut ids = MonitorIds::default();
        let l: Vec<Monitor> = describe(&desk(), &names(), &mut ids).into_iter().map(|(_, m)| m).collect();
        assert_eq!(virtual_desktop(&l), Some([-1920, 0, 5760, 2160]));
        assert_eq!(virtual_desktop(&[]), None);
    }
}
