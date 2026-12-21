//! When to hand the agent's voice to the sound device, OS-neutral and tested
//! anywhere (`win::audio::Speaker` plays it). The voice arrives in bursts
//! over the network; writing each burst the moment it lands lets the device
//! run dry between them and stutter.

use std::time::Duration;

/// 24 kHz frames of cushion before playback (re)starts: 80 ms.
pub const CUSHION: u32 = 1_920;

/// With no new audio for this long, what is left is the tail: play it.
pub const TAIL: Duration = Duration::from_millis(120);

/// Frames to write now. `free`: room in the device buffer; `pending`: frames
/// waiting; `queued`: frames the device has not played yet; `quiet`: time
/// since the last chunk came in. A device that ran dry waits for a cushion
/// (or the tail); one that is playing gets whatever fits.
pub fn frames_to_write(free: u32, pending: u32, queued: u32, quiet: Duration) -> u32 {
    if queued == 0 && pending < CUSHION && quiet < TAIL {
        return 0;
    }
    free.min(pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_dry_device_waits_for_a_cushion() {
        assert_eq!(frames_to_write(4_800, 960, 0, 10 * MS), 0, "40 ms is not enough to start on");
        assert_eq!(frames_to_write(4_800, CUSHION, 0, 10 * MS), CUSHION, "80 ms starts it");
        assert_eq!(frames_to_write(4_800, 9_600, 0, Duration::ZERO), 4_800, "never more than fits");
    }

    #[test]
    fn a_playing_device_gets_what_there_is() {
        assert_eq!(frames_to_write(4_800, 240, 2_000, Duration::ZERO), 240);
        assert_eq!(frames_to_write(100, 240, 4_700, Duration::ZERO), 100);
        assert_eq!(frames_to_write(4_800, 0, 0, 500 * MS), 0, "nothing to play");
    }

    #[test]
    fn the_tail_of_a_reply_plays() {
        assert_eq!(frames_to_write(4_800, 500, 0, TAIL), 500, "the last words are not held back");
    }
}
