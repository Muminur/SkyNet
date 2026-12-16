//! Seconds since session start on the monotonic clock (`clock.SessionClock`).

use std::time::Instant;

#[derive(Debug, Clone, Copy)]
pub struct SessionClock {
    t0: Instant,
}

impl SessionClock {
    pub fn new() -> SessionClock {
        SessionClock { t0: Instant::now() }
    }

    pub fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }
}

impl Default for SessionClock {
    fn default() -> Self {
        SessionClock::new()
    }
}
