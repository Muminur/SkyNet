//! When a running task looks at the screen: every 250 ms, and soon after each
//! command, since the brain waits to see what it did. The headless clients
//! (`runner`) and the Windows app (its session) both go by this.
//!
//! Times are since any one start the caller picks.

use std::time::Duration;

/// How often a running task looks at the screen. Unchanged frames are not
/// sent again when the backend can tell (`Frame::grid`).
pub const FRAME_EVERY: Duration = Duration::from_millis(250);
/// After a command the next look comes this soon: the app needs a moment to
/// draw what it did.
pub const AFTER_COMMAND: Duration = Duration::from_millis(50);
/// The looks after that one follow this closely, until two are the same.
const UNTIL_STILL: Duration = Duration::from_millis(80);
/// A screen that goes on changing (a video, a clock) is looked at that closely
/// for this long after the command.
const UNTIL_STILL_AT_MOST: Duration = Duration::from_millis(600);
/// A command that has changed nothing for this long is not waited for: the
/// usual looks will find what it does later.
const NOTHING_CHANGED: Duration = Duration::from_millis(200);
/// The change that a usual look finds this long after the command, the first
/// since, is taken for what it did: close looks follow it too. (The brain
/// waits 1.5 s for it.)
const LATE: Duration = Duration::from_millis(1500);
/// Two looks in a row that find the last change unchanged, the second at least
/// this long after it, and the screen is at rest. One is not enough: an app that
/// draws in two parts 150 ms apart would be told to be done after the first.
const AT_REST: Duration = Duration::from_millis(160);
/// The brain is told that the screen is at rest (`Looks::tells_rest`) only this
/// soon after the last change: by then it goes on without being told.
const WORTH_TELLING: Duration = Duration::from_millis(300);
/// The looks follow closely up to this long after the last change, also when
/// the screen was at rest before: the brain waits 300 ms where the change was
/// too small to be what the command did (a button that lights up), and the page
/// that comes in that time is to be seen before the brain goes on.
const LAST_CLOSE: Duration = Duration::from_millis(290);

/// What one look at the screen found (`Client::last_look`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Look {
    /// No picture: it failed, or there was nothing SkyNet may show.
    #[default]
    Nothing,
    Changed,
    /// The same picture as the last one sent.
    Same,
    /// A picture, from a backend that cannot tell whether it changed.
    Unknown,
}

pub struct Looks {
    due: Duration,
    /// The last command, while the looks after it still follow closely.
    after: Option<After>,
}

struct After {
    command: Duration,
    /// When the look was due that the command brought forward. The looks every
    /// `FRAME_EVERY` go on from it, so none of them comes later for the extra ones.
    rhythm: Duration,
    /// Since when the looks follow closely; None: they do not (nothing changed so far).
    close: Option<Duration>,
    /// When the look began that found the last change, and whether one since
    /// then found the same picture.
    changed: Option<Duration>,
    same: bool,
    /// A look since then showed that the screen is at rest.
    rested: bool,
}

impl Default for Looks {
    fn default() -> Self {
        Looks { due: FRAME_EVERY, after: None }
    }
}

impl Looks {
    /// When the next look is due.
    pub fn due(&self) -> Duration {
        self.due
    }

    /// A look was taken just now for something else (it went with a request),
    /// or none is wanted: the usual rhythm from here, without extra looks.
    pub fn start(&mut self, now: Duration) {
        *self = Looks { due: now + FRAME_EVERY, after: None };
    }

    /// The look that is due is an extra one, after a command: it may wait for
    /// what the brain has already sent.
    pub fn extra(&self, now: Duration) -> bool {
        self.after.as_ref().is_some_and(|a| now < a.rhythm)
    }

    /// Whether a look taken at `now` that finds the same picture again shows
    /// that the screen is at rest after a command, and the brain is to be told
    /// (`Client::capture_after`): it waits for that. Never without a command
    /// that changed something.
    pub fn tells_rest(&self, now: Duration) -> bool {
        self.after.as_ref().is_some_and(|a| {
            a.same && !a.rested && a.changed.is_some_and(|c| (AT_REST..WORTH_TELLING).contains(&now.saturating_sub(c)))
        })
    }

    pub fn command_ran(&mut self, now: Duration) {
        let rhythm = self.after.as_ref().map_or(self.due, |a| a.rhythm);
        self.due = self.due.min(now + AFTER_COMMAND);
        self.after = Some(After { command: now, rhythm, close: Some(now), changed: None, same: false, rested: false });
    }

    /// A look took from `began` to `now`. One that took long (an app slow to
    /// tell its elements) is followed by as long a break, so the brain and
    /// the user are not kept waiting by one look after another.
    pub fn looked(&mut self, began: Duration, now: Duration, found: Look) {
        let took = now.saturating_sub(began);
        self.due = now + FRAME_EVERY.max(took);
        let Some(after) = &mut self.after else { return };
        while after.rhythm <= now || after.rhythm < now + took {
            after.rhythm += FRAME_EVERY;
        }
        let first = after.command + AFTER_COMMAND;
        if began < first {
            // It was due anyway, too soon to show all that the command did.
            if found == Look::Changed {
                after.changed = Some(began);
            }
            self.due = first.max(now + took);
            return;
        }
        let mut next = now + UNTIL_STILL.max(took);
        let goes_on = match found {
            Look::Changed => {
                if after.changed.is_none() && after.close.is_none() {
                    after.close = Some(began); // what the command did, seen late
                }
                (after.changed, after.same, after.rested) = (Some(began), false, false);
                after.close.is_some_and(|since| now.saturating_sub(since) < UNTIL_STILL_AT_MOST)
            }
            Look::Same => match after.changed {
                Some(changed) => {
                    after.rested |= after.same && began.saturating_sub(changed) >= AT_REST;
                    after.same = true;
                    // The look that can tell, then the last one: neither later than it must be
                    // (a usual one may have come between), and none right before the last.
                    let aim = changed + if after.rested { LAST_CLOSE } else { AT_REST };
                    if next > aim || after.rested && next + UNTIL_STILL / 2 > aim {
                        next = aim.max(if took > UNTIL_STILL { now + took } else { now });
                    }
                    began < changed + LAST_CLOSE && next.saturating_sub(changed) < WORTH_TELLING
                }
                None => {
                    // Nothing new at all may only mean that the app has not drawn yet.
                    if now.saturating_sub(after.command) >= NOTHING_CHANGED {
                        after.close = None;
                    }
                    now.saturating_sub(after.command) < LATE
                }
            },
            // Without a way to compare, every look would be sent.
            Look::Nothing | Look::Unknown => false,
        };
        self.due = self.due.min(after.rhythm);
        if !goes_on {
            self.after = None;
        } else if after.close.is_some() {
            self.due = self.due.min(next);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The looks (their times) up to `until`, each taking `took`, after a
    /// command at 0 that came just after a look. `found` says what a look at a
    /// time finds.
    fn looks_after_a_command(took: Duration, until: Duration, found: impl Fn(Duration) -> Look) -> Vec<u64> {
        let mut looks = Looks::default(); // the next one at 250
        looks.command_ran(ms(0));
        let mut at = vec![];
        while looks.due() < until {
            let began = looks.due();
            at.push(began.as_millis() as u64);
            looks.looked(began, began + took, found(began));
        }
        at
    }

    #[test]
    fn the_looks_after_a_command_go_on_until_the_screen_is_at_rest() {
        // The app draws at once: seen at 50, still at 130 and at 210, then every 250 ms.
        let once = |t: Duration| if t < ms(100) { Look::Changed } else { Look::Same };
        assert_eq!(looks_after_a_command(ms(0), ms(1100), once), [50, 130, 210, 250, 340, 500, 750, 1000]);
        // It draws in steps for 200 ms: each step is seen, and the end of it.
        let steps = |t: Duration| if t < ms(250) { Look::Changed } else { Look::Same };
        assert_eq!(looks_after_a_command(ms(0), ms(700), steps), [50, 130, 210, 250, 330, 370, 450, 500]);
        // Nothing happens: three extra looks, and the usual rhythm.
        assert_eq!(looks_after_a_command(ms(0), ms(700), |_| Look::Same), [50, 130, 210, 250, 500]);
        // With the elements read after a picture that goes out (60 ms) the last one still comes in time.
        assert_eq!(looks_after_a_command(ms(60), ms(700), once), [50, 190, 250, 340, 500]);
    }

    /// When the brain is told that the screen is at rest after a command at 0
    /// that came just after a look: the looks that say so, and when each change
    /// was seen. `drawn`: when the app draws.
    fn rest_told(took: Duration, drawn: &[u64], command: bool) -> (Vec<u64>, Vec<u64>) {
        let mut looks = Looks::default();
        if command {
            looks.command_ran(ms(0));
        }
        let (mut told, mut seen, mut shown) = (vec![], vec![], 0);
        while looks.due() < ms(3000) {
            let began = looks.due();
            let at = began.as_millis() as u64;
            let now = drawn.iter().filter(|d| **d <= at).count();
            let found = if now > shown { Look::Changed } else { Look::Same };
            if now > shown {
                (shown, _) = (now, seen.push(at));
            } else if looks.tells_rest(began) {
                told.push(at);
            }
            looks.looked(began, began + took, found);
        }
        (told, seen)
    }

    #[test]
    fn the_brain_is_told_once_that_the_screen_is_at_rest() {
        // Two equal looks after the last change, 80 ms apart.
        assert_eq!(rest_told(ms(0), &[20], true), (vec![210], vec![50]));
        assert_eq!(rest_told(ms(0), &[20, 100], true), (vec![290], vec![50, 130]));
        // In two parts 150 ms apart: not after the first one.
        for first in 0..500 {
            let (told, seen) = rest_told(ms(0), &[first, first + 150], true);
            assert!(told.iter().all(|t| *t > first + 150), "{first}: {told:?} {seen:?}");
        }
        // An app that takes its time: seen by a usual look, then as closely.
        let (told, seen) = rest_told(ms(0), &[400], true);
        assert_eq!((told, seen), (vec![660], vec![500]));
        // Slow to look at: the brain does not wait that long, so nothing is told.
        assert_eq!(rest_told(ms(120), &[20], true).0, [] as [u64; 0]);
    }

    /// A button lights up, and its page comes within the 300 ms the brain waits
    /// after that: it is seen before they are over, at whatever moment of the
    /// usual rhythm the command came.
    #[test]
    fn what_follows_a_small_change_is_seen_in_time() {
        for since_look in (0..250).step_by(5) {
            for page in (60..330).step_by(10) {
                let mut looks = Looks { due: ms(1000 - since_look + 250), ..Looks::default() };
                looks.command_ran(ms(1000));
                let mut seen: Vec<Duration> = vec![]; // the button, then the page
                while seen.len() < 2 {
                    let at = looks.due();
                    let drawn = if at >= ms(1000 + page) { 2 } else { 1 };
                    let found = if drawn > seen.len() { Look::Changed } else { Look::Same };
                    if found == Look::Changed {
                        seen.resize(drawn, at);
                    }
                    looks.looked(at, at, found);
                }
                if ms(1000 + page) <= seen[0] + LAST_CLOSE {
                    assert!(seen[1] < seen[0] + WORTH_TELLING, "{since_look} {page}: {seen:?}");
                }
            }
        }
    }

    #[test]
    fn nothing_is_told_of_a_screen_nobody_changed() {
        // No command, or none that did anything, or nothing for so long that it was not the command.
        assert_eq!(rest_told(ms(0), &[300, 900], false).0, [] as [u64; 0]);
        assert_eq!(rest_told(ms(0), &[], true).0, [] as [u64; 0]);
        assert_eq!(rest_told(ms(0), &[2300], true).0, [] as [u64; 0]);
        // A request, whose picture was just taken, starts the usual rhythm.
        let mut looks = Looks::default();
        looks.command_ran(ms(0));
        looks.looked(ms(50), ms(50), Look::Changed);
        looks.looked(ms(130), ms(130), Look::Same);
        assert!(looks.tells_rest(ms(210)));
        assert!(!looks.tells_rest(ms(350)), "a look that was held up: the brain has gone on");
        looks.start(ms(140));
        assert!(!looks.tells_rest(ms(210)));
        // A screen that never rests is never told to.
        let mut looks = Looks::default();
        looks.command_ran(ms(0));
        while looks.due() < ms(3000) {
            let at = looks.due();
            assert!(!looks.tells_rest(at));
            looks.looked(at, at, Look::Changed);
        }
    }

    #[test]
    fn a_screen_that_never_rests_is_not_looked_at_that_closely_for_long() {
        let at = looks_after_a_command(ms(10), ms(2000), |_| Look::Changed);
        let close = at.windows(2).filter(|w| w[1] - w[0] < 150).count();
        assert!(close <= 7, "{at:?}");
        let last = at.windows(2).rev().find(|w| w[1] - w[0] < 150).unwrap();
        assert!(last[1] <= 700, "{at:?}");
    }

    /// Without a way to compare two pictures each look is sent: one after the
    /// command is enough. The same when there is nothing to see.
    #[test]
    fn a_backend_that_cannot_compare_gets_one_early_look() {
        for found in [Look::Unknown, Look::Nothing] {
            assert_eq!(looks_after_a_command(ms(0), ms(700), |_| found), [50, 250, 500], "{found:?}");
        }
    }

    /// An app that is slow to tell its elements is not asked without a break.
    #[test]
    fn a_long_look_is_followed_by_as_long_a_break() {
        let at = looks_after_a_command(ms(200), ms(2000), |_| Look::Changed);
        assert!(at.windows(2).all(|w| w[1] - w[0] >= 400), "{at:?}");
        assert_eq!(looks_after_a_command(ms(400), ms(1500), |_| Look::Same), [50, 850]);
    }

    /// Whatever a look finds, the usual looks stay: none comes later.
    #[test]
    fn the_next_look_is_never_later_than_before() {
        for bits in 0..64u32 {
            let n = std::cell::Cell::new(0);
            let at = looks_after_a_command(ms(0), ms(900), |_| {
                n.set(n.get() + 1);
                if bits >> (n.get() - 1).min(5) & 1 == 1 { Look::Changed } else { Look::Same }
            });
            assert_eq!(at[0], 50);
            assert!([250, 500, 750].iter().all(|t| at.windows(2).any(|w| (w[0]..=w[1]).contains(t) && w[1] - w[0] <= 250)), "{bits:b}: {at:?}");
            assert!(at.iter().filter(|t| **t <= 300).count() <= 5, "{bits:b}: {at:?}");
        }
    }

    /// How long after a command is acknowledged the picture that shows what it
    /// did goes out, for apps that draw at once or later, and a command at any
    /// moment of the 250 ms rhythm: as it was in the app (looks every 250 ms
    /// only) and now. The figures are printed (`--nocapture`).
    #[test]
    fn the_effect_of_a_command_is_seen_sooner() {
        for (draws, before_mean, now_most) in [(10, 130, 50), (100, 220, 170), (200, 320, 270), (400, 520, 640)] {
            let (mut before, mut now) = (vec![], vec![]);
            for since_look in (0..250).step_by(10) {
                // The rhythm alone: the first look at or after the drawing.
                let mut t = 250 - since_look;
                while t < draws {
                    t += 250;
                }
                before.push(t);
                let mut looks = Looks::default();
                looks.looked(ms(0), ms(1000 - since_look), Look::Same);
                looks.due = ms(1000 - since_look + 250);
                looks.command_ran(ms(1000));
                let mut shown = false;
                while !shown {
                    let t = looks.due();
                    shown = t >= ms(1000 + draws);
                    looks.looked(t, t, if shown { Look::Changed } else { Look::Same });
                    if shown {
                        now.push(t.as_millis() as u64 - 1000);
                    }
                }
            }
            let mean = |v: &[u64]| v.iter().sum::<u64>() / v.len() as u64;
            let most = |v: &[u64]| v.iter().copied().max().unwrap();
            println!(
                "drawn {draws} ms after the command: seen after {} ms on average (at most {}), before {} (at most {})",
                mean(&now), most(&now), mean(&before), most(&before)
            );
            assert!(now.iter().zip(&before).all(|(n, b)| n <= b), "{draws}: {now:?} {before:?}");
            assert!(most(&now) <= now_most, "{draws}: {now:?}");
            assert!(mean(&before) >= before_mean, "{draws}: {before:?}");
        }
    }
}
