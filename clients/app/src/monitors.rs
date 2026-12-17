//! Which monitor SkyNet shares, decided here and tested on any OS; `main.rs`
//! lists the monitors (skynet-windows) and draws the picker.
//!
//! On the whole screen it is the monitor under the pointer when a request
//! starts, as on macOS. In Private mode the user picks in Settings: follow
//! the app (the monitor showing its top window, checked every frame) or one
//! monitor, remembered by its stable key; while that monitor is not
//! connected, capture follows the app.

use skynet_client_core::displays::{DisplayRule, Monitor};

use crate::Settings;

/// The picker's first row.
pub const FOLLOW: &str = "Follow the app (the monitor it is on)";

/// How the session picks its monitor under these settings. `private`:
/// the session runs in Private mode.
pub fn rule(s: &Settings, private: bool) -> DisplayRule {
    match (private, s.private_monitor.trim()) {
        (false, _) => DisplayRule::Pointer,
        (true, "") => DisplayRule::FollowApp,
        (true, key) => DisplayRule::Monitor(key.to_string()),
    }
}

/// The picker: its rows and the selected one.
#[derive(Debug, Clone, PartialEq)]
pub struct Picker {
    pub rows: Vec<String>,
    pub index: usize,
}

/// Follow the app first, then each monitor ("DELL P2419H · 1920 × 1080 ·
/// 100 %"); a saved monitor that is not connected stays listed, so saving
/// does not drop it.
pub fn picker(s: &Settings, monitors: &[Monitor]) -> Picker {
    let mut rows = vec![FOLLOW.to_string()];
    rows.extend(monitors.iter().map(Monitor::label));
    let key = s.private_monitor.trim();
    let index = if key.is_empty() {
        0
    } else if let Some(i) = monitors.iter().position(|m| m.key == key) {
        i + 1
    } else {
        let name = s.private_monitor_name.trim();
        rows.push(format!("{} (not connected)", if name.is_empty() { "Saved monitor" } else { name }));
        rows.len() - 1
    };
    Picker { rows, index }
}

/// Settings after the user picked row `index` of `picker(s, monitors)`.
pub fn pick(mut s: Settings, monitors: &[Monitor], index: usize) -> Settings {
    match index.checked_sub(1).map(|i| monitors.get(i)) {
        None => {
            s.private_monitor.clear();
            s.private_monitor_name.clear();
        }
        Some(Some(m)) => {
            s.private_monitor = m.key.clone();
            s.private_monitor_name = m.name.clone();
        }
        // The saved monitor that is not connected: kept as it was.
        Some(None) => {}
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desk() -> Vec<Monitor> {
        let m = |id, key: &str, name: &str, rect, dpi, primary| Monitor {
            id,
            key: key.into(),
            name: name.into(),
            rect,
            dpi,
            primary,
        };
        vec![
            m(1, "path-main", "Display 1", [0, 0, 3840, 2160], 144, true),
            m(2, "path-dell", "DELL P2419H", [-1920, 300, 0, 1380], 96, false),
        ]
    }

    #[test]
    fn the_picker_lists_follow_then_each_monitor() {
        let s = Settings::default();
        let p = picker(&s, &desk());
        assert_eq!(
            p.rows,
            vec![
                FOLLOW.to_string(),
                "Display 1 · 3840 × 2160 · 150 % · main".to_string(),
                "DELL P2419H · 1920 × 1080 · 100 %".to_string(),
            ]
        );
        assert_eq!(p.index, 0, "follow the app by default");
        assert_eq!(rule(&s, true), DisplayRule::FollowApp);
        assert_eq!(rule(&s, false), DisplayRule::Pointer, "the whole screen: the pointer's monitor");
    }

    #[test]
    fn a_pick_is_kept_by_key_and_survives_an_unplugged_monitor() {
        let s = pick(Settings::default(), &desk(), 2);
        assert_eq!((s.private_monitor.as_str(), s.private_monitor_name.as_str()), ("path-dell", "DELL P2419H"));
        assert_eq!(rule(&s, true), DisplayRule::Monitor("path-dell".into()));
        assert_eq!(rule(&s, false), DisplayRule::Pointer, "only Private mode uses the pick");
        assert_eq!(picker(&s, &desk()).index, 2);
        // The DELL is unplugged: still listed and selected, and saving keeps it.
        let p = picker(&s, &desk()[..1]);
        assert_eq!((p.rows.last().unwrap().as_str(), p.index), ("DELL P2419H (not connected)", 2));
        assert_eq!(pick(s.clone(), &desk()[..1], p.index), s);
        // Back to following the app.
        let s = pick(s, &desk(), 0);
        assert_eq!((s.private_monitor.as_str(), s.private_monitor_name.as_str()), ("", ""));
        assert_eq!(rule(&s, true), DisplayRule::FollowApp);
    }
}
