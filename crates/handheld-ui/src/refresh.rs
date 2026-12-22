//! Partial vs. full refresh policy (PRD NFR-1).

use crate::RedrawScope;

/// Decides partial vs. full refresh. A full (anti-ghosting) refresh happens
/// when explicitly requested and, if configured, every `max_partials`
/// partial refreshes (`None` = never automatically).
pub struct RefreshScheduler {
    max_partials: Option<u16>,
    partials_since_full: u16,
}

impl RefreshScheduler {
    pub const fn new(max_partials: u16) -> Self {
        Self { max_partials: Some(max_partials), partials_since_full: 0 }
    }

    /// Full refreshes only on request (boot, left-third tap in the launcher).
    pub const fn manual_only() -> Self {
        Self { max_partials: None, partials_since_full: 0 }
    }

    pub fn partials_since_full(&self) -> u16 {
        self.partials_since_full
    }

    /// The waveform to use for a `requested` redraw.
    pub fn next(&mut self, requested: RedrawScope) -> RedrawScope {
        let due = self.max_partials.is_some_and(|m| self.partials_since_full >= m);
        if requested == RedrawScope::Full || due {
            self.partials_since_full = 0;
            RedrawScope::Full
        } else {
            self.partials_since_full = self.partials_since_full.saturating_add(1);
            RedrawScope::Partial
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_26th_partial_becomes_full() {
        let mut s = RefreshScheduler::new(25);
        for _ in 0..25 {
            assert_eq!(s.next(RedrawScope::Partial), RedrawScope::Partial);
        }
        assert_eq!(s.next(RedrawScope::Partial), RedrawScope::Full);
        assert_eq!(s.next(RedrawScope::Partial), RedrawScope::Partial);
    }

    #[test]
    fn manual_only_never_forces_full() {
        let mut s = RefreshScheduler::manual_only();
        for _ in 0..1000 {
            assert_eq!(s.next(RedrawScope::Partial), RedrawScope::Partial);
        }
        assert_eq!(s.next(RedrawScope::Full), RedrawScope::Full);
    }

    #[test]
    fn explicit_full_resets_counter() {
        let mut s = RefreshScheduler::new(25);
        for _ in 0..10 {
            s.next(RedrawScope::Partial);
        }
        assert_eq!(s.next(RedrawScope::Full), RedrawScope::Full);
        for _ in 0..25 {
            assert_eq!(s.next(RedrawScope::Partial), RedrawScope::Partial);
        }
    }
}
