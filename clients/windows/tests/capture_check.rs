//! A real full-screen frame on this desktop: it must cover the whole primary
//! monitor, taskbar included, at any display scale. Ignored by default (it
//! captures the screen); run on Windows with:
//! `cargo test -p skynet-windows --test capture_check -- --ignored --nocapture`

#[cfg(windows)]
#[test]
#[ignore]
fn full_screen_frames_cover_the_whole_monitor() {
    use skynet_client_core::privacy::{CaptureScope, plan_capture};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    skynet_windows::win::init().unwrap();
    let mut b = skynet_windows::win::backends(None, false).unwrap();
    let displays = b.capture.displays();
    let d = displays.first().expect("a display");
    // SAFETY: plain metrics; the process is per-monitor DPI aware after init().
    let (pw, ph) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let bounds = b.capture.display_bounds(d.id).unwrap();
    let plan = plan_capture(&CaptureScope::FullScreen { display: d.id }, bounds, &[]).unwrap();
    let frame = b.capture.grab(d.id, &plan).unwrap();
    println!("physical primary {pw}x{ph}; display {d:?}; bounds {bounds:?}; frame {}x{}", frame.width, frame.height);
    // The frame may be downscaled, but never cropped: same aspect, and the
    // region is the whole monitor.
    assert_eq!((bounds[2] as i32, bounds[3] as i32), (pw, ph), "the region is the physical monitor");
    let aspect = |w: f64, h: f64| w / h;
    assert!((aspect(frame.width as f64, frame.height as f64) - aspect(pw as f64, ph as f64)).abs() < 0.01);
}

/// Every monitor of this desktop, by its stable id: listed with its name,
/// size and scale, captured whole (negative origins and mixed DPI
/// included), the pointer on one of them. Ignored by default; with two or
/// more monitors, run:
/// `cargo test -p skynet-windows --test capture_check -- --ignored --nocapture`
#[cfg(windows)]
#[test]
#[ignore]
fn every_monitor_captures_whole_at_its_own_place() {
    use skynet_client_core::displays::under;
    use skynet_client_core::privacy::{CaptureScope, plan_capture};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};

    skynet_windows::win::init().unwrap();
    let mut b = skynet_windows::win::backends(None, false).unwrap();
    let monitors = b.capture.monitors();
    // SAFETY: a plain metric.
    let count = unsafe { GetSystemMetrics(SM_CMONITORS) };
    assert_eq!(monitors.len() as i32, count, "one entry per monitor");
    assert!(monitors[0].primary && monitors[0].id == 1, "display 1 is the primary");
    for m in &monitors {
        let bounds = b.capture.display_bounds(m.id).unwrap();
        assert_eq!(bounds, m.bounds());
        let plan = plan_capture(&CaptureScope::FullScreen { display: m.id }, bounds, &[]).unwrap();
        let frame = b.capture.grab(m.id, &plan).unwrap();
        println!("{} (id {}, key {}): rect {:?}, frame {}x{}", m.label(), m.id, m.key, m.rect, frame.width, frame.height);
        let aspect = |w: f64, h: f64| w / h;
        assert!((aspect(frame.width as f64, frame.height as f64) - aspect(bounds[2], bounds[3])).abs() < 0.01);
        assert!(frame.grid.as_ref().is_some_and(|g| !g.is_empty()), "the change gate has a grid");
    }
    let p = b.capture.pointer().expect("the pointer");
    let on = under(&monitors, p.0, p.1).expect("a monitor under the pointer");
    println!("pointer {p:?} on {}", on.label());
}
