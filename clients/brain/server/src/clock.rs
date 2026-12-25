//! Seconds since session start on the monotonic clock (`clock.SessionClock`).

use std::time::Instant;

#[derive(Debug, Clone, Copy)]
pub struct SessionClock {
    /// A test's own time (`set`), one for all copies of this clock.
    #[cfg(test)]
    fixed: &'static std::sync::Mutex<Option<f64>>,
    t0: Instant,
}

impl SessionClock {
    pub fn new() -> SessionClock {
        SessionClock {
            #[cfg(test)]
            fixed: Box::leak(Box::default()),
            t0: Instant::now(),
        }
    }

    /// The time stands at `t` from now on.
    #[cfg(test)]
    pub fn set(&self, t: f64) {
        *self.fixed.lock().unwrap() = Some(t);
    }

    pub fn now(&self) -> f64 {
        #[cfg(test)]
        if let Some(t) = *self.fixed.lock().unwrap() {
            return t;
        }
        self.t0.elapsed().as_secs_f64()
    }
}

impl Default for SessionClock {
    fn default() -> Self {
        SessionClock::new()
    }
}
