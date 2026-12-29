//! How long the pictures of the screen take, counted and told once a minute
//! in the local log: numbers only, never what was seen. OS-neutral.

use std::time::{Duration, Instant};

/// How often the log gets a line, at most.
pub const EVERY: Duration = Duration::from_secs(60);

/// One step's times since the last line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Span {
    pub count: u32,
    pub all: Duration,
    pub longest: Duration,
}

impl Span {
    pub fn add(&mut self, took: Duration) {
        self.count += 1;
        self.all += took;
        self.longest = self.longest.max(took);
    }
}

impl std::fmt::Display for Span {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let each = ms(self.all) / self.count.max(1) as f64;
        write!(f, "{} x {each:.1} ms (at most {:.1})", self.count, ms(self.longest))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Timings {
    since: Option<Instant>,
    /// How often the screen was looked at, and how often nothing in the
    /// picture had changed, so the finished one was used again.
    pub looks: u32,
    pub reused: u32,
    /// Pixels fetched from the graphics card, and how often they were the ones
    /// that were there: some Windows versions send pictures of a still window.
    pub read: Span,
    pub same: u32,
    /// Put together, scaled down and sampled for the change gate.
    pub compose: Span,
    pub encode: Span,
    /// Queued pictures that were older than the look that found them, by how much.
    pub queued: Span,
    /// Of those, how many a newer picture then replaced.
    pub replaced: u32,
    /// Pictures Windows sent, those that came between two looks included.
    pub sent: u32,
}

impl Timings {
    /// The line for the log when one is due; counting then starts over.
    pub fn line(&mut self, now: Instant) -> Option<String> {
        if self.looks == 0 {
            return None;
        }
        let since = *self.since.get_or_insert(now);
        if now.saturating_duration_since(since) < EVERY {
            return None;
        }
        let line = self.to_string();
        *self = Timings { since: Some(now), ..Default::default() };
        Some(line)
    }
}

impl std::fmt::Display for Timings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} looks, {} unchanged; read back {}, {} of them the same as before; composed {}, encoded {}; queued pictures older than the look {}, {} \
             replaced; Windows sent {} pictures",
            self.looks, self.reused, self.read, self.same, self.compose, self.encode, self.queued, self.replaced, self.sent
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_a_minute_and_none_without_a_look() {
        let t = Instant::now();
        let mut times = Timings::default();
        assert_eq!(times.line(t), None, "nothing to tell");
        let mut lines = Vec::new();
        for i in 0..4 * 125 {
            times.looks += 1;
            if i % 4 == 0 {
                times.encode.add(Duration::from_millis(if i == 0 { 20 } else { 10 }));
            } else {
                times.reused += 1;
            }
            lines.extend(times.line(t + Duration::from_millis(250 * i)));
        }
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("241 looks, 180 unchanged; "), "{}", lines[0]);
        assert!(lines[0].contains("encoded 61 x 10.2 ms (at most 20.0)"), "{}", lines[0]);
        assert!(lines[1].starts_with("240 looks, "), "{}", lines[1]);
    }
}
