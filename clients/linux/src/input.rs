//! Planned events to Linux input operations, and the background-mode rule.
//!
//! Background mode never touches the pointer or the keyboard: on Linux it
//! acts only through AT-SPI on the bound target's elements (`press #N`,
//! `type #N`, `focus #N`), so coordinate input is refused there. Drive mode
//! posts system input through XTest (X11) or the RemoteDesktop portal
//! (Wayland); both use the operations below.

use skynet_client_core::backend::Input;
use skynet_client_core::lines::Button;
use skynet_client_core::plan::PlannedEvent;
use skynet_client_core::privacy::TargetBinding;
use skynet_client_core::protocol::Mode;

use crate::keysyms;

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Absolute pointer position in global points (X11 root pixels).
    Motion {
        x: f64,
        y: f64,
    },
    Button {
        button: Button,
        press: bool,
    },
    /// X button 4 to 7, `count` clicks.
    Scroll {
        x_button: u8,
        count: u32,
    },
    Key {
        keysym: u32,
        press: bool,
    },
    Sleep {
        ms: u64,
    },
}

pub fn ops(events: &[PlannedEvent]) -> Result<Vec<Op>, String> {
    let mut out = Vec::new();
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => out.push(Op::Motion { x: *x, y: *y }),
            PlannedEvent::MouseDown { button } => out.push(Op::Button {
                button: *button,
                press: true,
            }),
            PlannedEvent::MouseUp { button } => out.push(Op::Button {
                button: *button,
                press: false,
            }),
            PlannedEvent::Scroll { dx, dy } => {
                for (b, n) in keysyms::scroll_buttons(*dx, *dy) {
                    out.push(Op::Scroll { x_button: b, count: n });
                }
            }
            PlannedEvent::KeyDown { key } => out.push(Op::Key {
                keysym: keysyms::keysym(key)?,
                press: true,
            }),
            PlannedEvent::KeyUp { key } => out.push(Op::Key {
                keysym: keysyms::keysym(key)?,
                press: false,
            }),
            PlannedEvent::Unicode { text } => {
                for c in text.chars() {
                    let keysym = keysyms::char_keysym(c).ok_or("bad_command: control character in text")?;
                    out.push(Op::Key { keysym, press: true });
                    out.push(Op::Key { keysym, press: false });
                }
            }
            PlannedEvent::Sleep { ms } => out.push(Op::Sleep { ms: *ms }),
        }
    }
    Ok(out)
}

pub const BACKGROUND_REFUSAL: &str = "bad_command: background mode on Linux acts on elements only (press #N, type #N, focus #N); pointer and keys need drive mode";

/// Background and dry-run input: posts nothing. Drive mode gets a real backend.
pub struct ElementsOnly;

impl Input for ElementsOnly {
    fn name(&self) -> &'static str {
        "at-spi"
    }
    fn post(
        &mut self,
        _events: &[PlannedEvent],
        mode: Mode,
        _target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        match mode {
            Mode::Background => Err(BACKGROUND_REFUSAL.into()),
            Mode::Drive => Err("bad_command: drive mode was not set up for this session".into()),
            Mode::DryRun | Mode::Guide => Err("bad_command: this mode posts nothing".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "scroll down" as the brain sends it: nine lines, three clicks down.
    #[test]
    fn a_scroll_line_goes_the_way_it_names() {
        use skynet_client_core::plan::{Mapping, plan};
        let map = Mapping { region: [0.0, 0.0, 1920.0, 1080.0], frame: [1920, 1080] };
        for (amount, x_button, count) in
            [("0 360", 5, 3), ("0 -240", 4, 2), ("0 5", 5, 1), ("200 0", 7, 2), ("-200 0", 6, 2), ("0 2147483647", 5, 100)]
        {
            let line = skynet_client_core::lines::parse(&format!("scroll 960 540 {amount}")).unwrap();
            let o = ops(&plan(&line, &map).unwrap()).unwrap();
            assert_eq!(o[1..], [Op::Scroll { x_button, count }], "{amount}");
        }
    }

    #[test]
    fn events_to_ops() {
        let ev = vec![
            PlannedEvent::MouseMove { x: 10.5, y: 20.5 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
            PlannedEvent::Scroll { dx: 0, dy: -6 },
            PlannedEvent::KeyDown { key: "ctrl".into() },
            PlannedEvent::KeyUp { key: "ctrl".into() },
            PlannedEvent::Unicode { text: "é\n".into() },
            PlannedEvent::Sleep { ms: 5 },
        ];
        let o = ops(&ev).unwrap();
        assert_eq!(o[0], Op::Motion { x: 10.5, y: 20.5 });
        assert_eq!(o[3], Op::Scroll { x_button: 5, count: 2 });
        assert_eq!(
            o[4],
            Op::Key {
                keysym: 0xffe3,
                press: true
            }
        );
        assert_eq!(
            &o[6..10],
            &[
                Op::Key {
                    keysym: 0xe9,
                    press: true
                },
                Op::Key {
                    keysym: 0xe9,
                    press: false
                },
                Op::Key {
                    keysym: 0xff0d,
                    press: true
                },
                Op::Key {
                    keysym: 0xff0d,
                    press: false
                },
            ]
        );
        assert!(ops(&[PlannedEvent::KeyDown { key: "hyper".into() }]).is_err());
        assert!(ops(&[PlannedEvent::Unicode { text: "\u{7}".into() }]).is_err());
    }

    #[test]
    fn background_never_posts_coordinates() {
        let mut i = ElementsOnly;
        let r = i.post(&[PlannedEvent::MouseMove { x: 1.0, y: 1.0 }], Mode::Background, None);
        assert_eq!(r, Err(BACKGROUND_REFUSAL.into()));
        assert!(i.post(&[], Mode::Guide, None).is_err());
    }
}
