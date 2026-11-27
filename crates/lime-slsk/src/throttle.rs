//! Outgoing search rate limit. The server disconnects (and may ban)
//! clients that search too often; searches over the limit wait their turn
//! instead of being sent at once.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct SearchThrottle {
    /// At most this many searches …
    max: usize,
    /// … in any window of this length,
    window: Duration,
    /// and at least this long between two searches.
    gap: Duration,
    sent: VecDeque<Instant>,
}

impl Default for SearchThrottle {
    /// 12 searches a minute, one a second at most.
    fn default() -> Self {
        SearchThrottle::new(12, Duration::from_secs(60), Duration::from_secs(1))
    }
}

impl SearchThrottle {
    pub fn new(max: usize, window: Duration, gap: Duration) -> SearchThrottle {
        SearchThrottle { max: max.max(1), window, gap, sent: VecDeque::new() }
    }

    /// The earliest time the next search may go out.
    pub fn next_slot(&self, now: Instant) -> Instant {
        let mut t = now;
        if let Some(&last) = self.sent.back() {
            t = t.max(last + self.gap);
        }
        if self.sent.len() >= self.max {
            // The oldest search that still counts must leave the window.
            let oldest = self.sent[self.sent.len() - self.max];
            t = t.max(oldest + self.window);
        }
        t
    }

    /// May a search go out now?
    pub fn ready(&self, now: Instant) -> bool {
        self.next_slot(now) <= now
    }

    /// A search went out at `at`.
    pub fn record(&mut self, at: Instant) {
        self.sent.push_back(at);
        while self.sent.len() > self.max {
            self.sent.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_and_window() {
        let t0 = Instant::now();
        let s = |x: u64| t0 + Duration::from_millis(x);
        let mut th = SearchThrottle::new(3, Duration::from_secs(10), Duration::from_secs(1));
        assert!(th.ready(t0));
        th.record(t0);
        // Gap: not before 1 s.
        assert!(!th.ready(s(500)));
        assert_eq!(th.next_slot(s(500)), s(1000));
        th.record(s(1000));
        th.record(s(2000));
        // Three in the window: the fourth waits until the first leaves it.
        assert_eq!(th.next_slot(s(3000)), s(10_000));
        assert!(!th.ready(s(9_999)));
        assert!(th.ready(s(10_000)));
        th.record(s(10_000));
        assert_eq!(th.next_slot(s(10_000)), s(11_000));
    }
}
