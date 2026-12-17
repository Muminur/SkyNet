//! Run each streamed line once (`brain/stream_guard.py`).
//!
//! Transports can hand over the same text twice: a chunk delivered again,
//! chunks out of order, a reconnect or retried turn that starts the reply
//! over. Providers that can see repeats yield positioned [`Delta`]s; the
//! guard turns them back into the reply's text, in order and once, and says
//! when a restarted reply disagrees with lines that already ran
//! (`diverged`): the turn then stops. Plain deltas (no offset) pass through
//! unchanged. Offsets count characters, as Python's `len` does.

use std::collections::BTreeMap;

pub const MAX_PENDING: usize = 256;

/// A text delta and, when the provider knows it, where it belongs.
#[derive(Debug, Clone, PartialEq)]
pub struct Delta {
    pub text: String,
    /// Characters into this attempt's reply; None: a plain delta.
    pub offset: Option<usize>,
    pub attempt: u32,
}

impl Delta {
    pub fn plain(text: impl Into<String>) -> Delta {
        Delta {
            text: text.into(),
            offset: None,
            attempt: 0,
        }
    }

    pub fn at(text: impl Into<String>, offset: usize, attempt: u32) -> Delta {
        Delta {
            text: text.into(),
            offset: Some(offset),
            attempt,
        }
    }
}

impl From<String> for Delta {
    fn from(s: String) -> Delta {
        Delta::plain(s)
    }
}

#[derive(Debug, Default)]
pub struct StreamGuard {
    /// What was passed on: the reply as the parser sees it.
    text: Vec<char>,
    attempt: u32,
    got: Vec<char>,
    pending: BTreeMap<usize, Vec<char>>,
    pub repeats: u32,
    pub reordered: u32,
    pub restarts: u32,
    pub diverged: Option<String>,
}

const DIFFERENT: &str = "the same part of the reply arrived with different text";

impl StreamGuard {
    pub fn new() -> StreamGuard {
        StreamGuard::default()
    }

    /// Chunks still waiting for a gap that was never filled.
    pub fn missing(&self) -> usize {
        self.pending.len()
    }

    /// The new text to pass on ("" when the chunk adds nothing yet).
    pub fn feed(&mut self, chunk: &Delta) -> String {
        if self.diverged.is_some() {
            return String::new();
        }
        let s: Vec<char> = chunk.text.chars().collect();
        let Some(o) = chunk.offset else {
            self.got.extend(s);
            return self.emit();
        };
        if chunk.attempt < self.attempt {
            self.repeats += 1;
            return String::new();
        }
        if chunk.attempt > self.attempt {
            self.attempt = chunk.attempt;
            self.restarts += 1;
            self.got.clear();
            self.pending.clear();
        }
        let end = o + s.len();
        let have = self.got.len();
        if end <= have {
            if self.got[o..end] != s[..] {
                return self.stop(DIFFERENT);
            }
            self.repeats += 1;
            return String::new();
        }
        if o > have {
            if let Some(p) = self.pending.get(&o) {
                if *p != s {
                    return self.stop(DIFFERENT);
                }
                self.repeats += 1;
                return String::new();
            }
            if self.pending.len() >= MAX_PENDING {
                return self.stop("too many chunks out of order");
            }
            self.pending.insert(o, s);
            self.reordered += 1;
            return String::new();
        }
        if self.got[o..] != s[..have - o] {
            return self.stop(DIFFERENT);
        }
        self.got.extend_from_slice(&s[have - o..]);
        self.drain();
        self.emit()
    }

    fn drain(&mut self) {
        while !self.pending.is_empty() {
            let have = self.got.len();
            let ready: Vec<usize> = self.pending.keys().copied().filter(|o| *o <= have).collect();
            if ready.is_empty() {
                return;
            }
            for o in ready {
                let s = self.pending.remove(&o).unwrap();
                let n = self.got.len();
                if o + s.len() <= n {
                    if self.got[o..o + s.len()] != s[..] {
                        self.stop(DIFFERENT);
                        return;
                    }
                    continue;
                }
                if self.got[o..] != s[..n - o] {
                    self.stop(DIFFERENT);
                    return;
                }
                self.got.extend_from_slice(&s[n - o..]);
            }
        }
    }

    fn emit(&mut self) -> String {
        if self.diverged.is_some() {
            return String::new();
        }
        let n = self.text.len();
        if self.got.len() <= n {
            if self.text[..self.got.len()] != self.got[..] {
                return self.stop("the model started its reply over with different lines");
            }
            return String::new();
        }
        if self.got[..n] != self.text[..] {
            return self.stop("the model started its reply over with different lines");
        }
        let new: String = self.got[n..].iter().collect();
        self.text = self.got.clone();
        new
    }

    fn stop(&mut self, why: &str) -> String {
        self.diverged = Some(why.into());
        self.pending.clear();
        String::new()
    }
}

/// `providers/fake.unreliable`: `text` cut into chunks the way a bad
/// transport hands them over (repeats, swapped neighbours, a late copy, and
/// with `restart_after` the reply started over). Deterministic per seed; the
/// shuffle is this port's own (Python's uses its random module).
pub fn unreliable(text: &str, chunk: usize, seed: u64, restart_after: Option<usize>) -> Vec<Delta> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut rand = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let chars: Vec<char> = text.chars().collect();
    let parts: Vec<Delta> = chars
        .chunks(chunk.max(1))
        .enumerate()
        .map(|(i, c)| Delta::at(c.iter().collect::<String>(), i * chunk.max(1), 0))
        .collect();
    let mut out = vec![];
    for p in &parts {
        out.push(p.clone());
        if rand() < 0.25 {
            out.push(p.clone());
        }
    }
    let mut i = 0;
    while i + 1 < out.len() {
        if rand() < 0.5 {
            out.swap(i, i + 1);
        }
        i += 3;
    }
    if parts.len() > 2 {
        let early = parts[(rand() * (parts.len() / 2) as f64) as usize].clone();
        let at = out.len() - 1;
        out.insert(at, early);
    }
    if let Some(n) = restart_after {
        out.truncate(n);
        out.extend(parts.iter().map(|p| Delta::at(p.text.clone(), p.offset.unwrap_or(0), 1)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_deltas_pass_through() {
        let mut g = StreamGuard::new();
        assert_eq!(g.feed(&Delta::plain("scroll 1 1 0 9\n")), "scroll 1 1 0 9\n");
        assert_eq!(g.feed(&Delta::plain("scroll 1 1 0 9\n")), "scroll 1 1 0 9\n");
    }

    #[test]
    fn unreliable_streams_come_out_once_in_order() {
        let text = "move 1 2\nclick 1 2\ntype \"h\u{e9}llo\"\ndone\n";
        for seed in 0..50 {
            for restart in [None, Some(3)] {
                let mut g = StreamGuard::new();
                let out: String = unreliable(text, 4, seed, restart).iter().map(|d| g.feed(d)).collect();
                assert_eq!(out, text, "seed {seed}");
                assert!(g.diverged.is_none() && g.missing() == 0);
            }
        }
    }
}
