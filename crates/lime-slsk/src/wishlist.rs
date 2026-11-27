//! Wishlist: searches the server lets us repeat in the background. The
//! server says how often (`WishlistInterval`, sent after login); each time
//! the interval has passed, the next wish in turn is searched once.
//!
//! The owner may also order the list (most wanted first) and hold a wish
//! back until a given time ([`Wishlist::set_order`]): the next turn then
//! goes to the first wish in order that isn't held.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wish {
    pub term: String,
    /// Results of every run of this wish carry this token.
    pub token: u32,
    /// Not searched before this time (`None` = any time).
    pub hold_until: Option<Instant>,
}

#[derive(Debug, Clone, Default)]
pub struct Wishlist {
    wishes: Vec<Wish>,
    next: usize,
    interval: Option<Duration>,
    last: Option<Instant>,
}

impl Wishlist {
    /// The server's interval (seconds; 0 = wishlist searches off). The
    /// first wish goes out one full interval later, like every next one.
    pub fn set_interval(&mut self, secs: u32, now: Instant) {
        self.interval = (secs > 0).then(|| Duration::from_secs(u64::from(secs)));
        self.last = Some(now);
    }

    pub fn interval(&self) -> Option<Duration> {
        self.interval
    }

    pub fn wishes(&self) -> &[Wish] {
        &self.wishes
    }

    pub fn token_of(&self, term: &str) -> Option<u32> {
        self.wishes.iter().find(|w| w.term.eq_ignore_ascii_case(term)).map(|w| w.token)
    }

    /// Add a wish (case-insensitive duplicates are ignored). True if new.
    pub fn add(&mut self, term: &str, token: u32) -> bool {
        let term = term.trim();
        if term.is_empty() || self.token_of(term).is_some() {
            return false;
        }
        self.wishes.push(Wish { term: term.to_string(), token, hold_until: None });
        true
    }

    /// Remove a wish; its token.
    pub fn remove(&mut self, term: &str) -> Option<u32> {
        let i = self.wishes.iter().position(|w| w.term.eq_ignore_ascii_case(term.trim()))?;
        if i < self.next {
            self.next -= 1;
        }
        let w = self.wishes.remove(i);
        if self.next >= self.wishes.len() {
            self.next = 0;
        }
        Some(w.token)
    }

    /// Put the wishes in this order (terms not in the list keep their
    /// relative order after the listed ones) with their holds; the next
    /// turn starts again at the first wish.
    pub fn set_order(&mut self, order: &[(String, Option<Instant>)]) {
        let rank = |w: &Wish| order.iter().position(|(t, _)| t.trim().eq_ignore_ascii_case(&w.term)).unwrap_or(usize::MAX);
        self.wishes.sort_by_key(|w| rank(w));
        for w in &mut self.wishes {
            if let Some((_, h)) = order.iter().find(|(t, _)| t.trim().eq_ignore_ascii_case(&w.term)) {
                w.hold_until = *h;
            }
        }
        self.next = 0;
    }

    /// When the next wish may be searched (`None`: no interval or no
    /// wishes). With every wish held: when the first hold ends.
    pub fn next_due(&self) -> Option<Instant> {
        let iv = self.interval?;
        if self.wishes.is_empty() {
            return None;
        }
        let turn = self.last.map(|l| l + iv).unwrap_or_else(Instant::now);
        let free = self.wishes.iter().map(|w| w.hold_until.map_or(turn, |h| h.max(turn))).min()?;
        Some(free)
    }

    /// The wish to search now, if its turn has come: the next one in turn
    /// that isn't held (round robin over the order).
    pub fn due(&mut self, now: Instant) -> Option<Wish> {
        let iv = self.interval?;
        if self.wishes.is_empty() || self.last.is_some_and(|l| l + iv > now) {
            return None;
        }
        if self.next >= self.wishes.len() {
            self.next = 0;
        }
        let n = self.wishes.len();
        let i = (0..n).map(|k| (self.next + k) % n).find(|&i| self.wishes[i].hold_until.is_none_or(|h| h <= now))?;
        let w = self.wishes[i].clone();
        self.next = (i + 1) % n;
        self.last = Some(now);
        Some(w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_interval_round_robin() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut w = Wishlist::default();
        assert!(w.add("quiet harbour", 10));
        assert!(w.add("glass atlas", 11));
        assert!(!w.add("Quiet Harbour", 12));
        // No interval from the server yet: nothing goes out.
        assert!(w.due(at(1000)).is_none());
        w.set_interval(720, t0);
        assert!(w.due(at(719)).is_none());
        assert_eq!(w.due(at(720)).unwrap().term, "quiet harbour");
        assert!(w.due(at(1000)).is_none());
        assert_eq!(w.due(at(1440)).unwrap().token, 11);
        assert_eq!(w.due(at(2160)).unwrap().token, 10);
        // Removing keeps the turn order.
        assert_eq!(w.remove("GLASS ATLAS"), Some(11));
        assert_eq!(w.due(at(2880)).unwrap().token, 10);
        // Interval 0: off.
        w.set_interval(0, at(2880));
        assert!(w.due(at(99_999)).is_none());
        assert!(w.next_due().is_none());
    }

    #[test]
    fn order_and_holds() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut w = Wishlist::default();
        w.add("a", 1);
        w.add("b", 2);
        w.add("c", 3);
        w.set_interval(10, t0);
        // c first, b held until 100, then a.
        w.set_order(&[("c".into(), None), ("B".into(), Some(at(100))), ("a".into(), None)]);
        assert_eq!(w.wishes().iter().map(|x| x.token).collect::<Vec<_>>(), vec![3, 2, 1]);
        assert_eq!(w.due(at(10)).unwrap().token, 3);
        assert_eq!(w.due(at(20)).unwrap().token, 1, "b is held");
        assert_eq!(w.due(at(30)).unwrap().token, 3);
        // Everything held: nothing goes out, next_due says when.
        w.set_order(&[("a".into(), Some(at(500))), ("b".into(), Some(at(400))), ("c".into(), Some(at(600)))]);
        assert!(w.due(at(100)).is_none());
        assert_eq!(w.next_due(), Some(at(400)));
        assert_eq!(w.due(at(400)).unwrap().token, 2);
        // The interval still applies after a held stretch.
        assert!(w.due(at(405)).is_none());
    }
}
