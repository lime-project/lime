//! Playback orders (spec 06 §2.3).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackOrder {
    #[default]
    Default,
    RepeatPlaylist,
    RepeatTrack,
    Random,
    ShuffleTracks,
}

impl PlaybackOrder {
    /// Orders that keep album continuity (used by RG "by playback order").
    pub fn is_ordered(self) -> bool {
        matches!(self, Self::Default | Self::RepeatPlaylist | Self::RepeatTrack)
    }
}

/// Small xorshift RNG; deterministic per seed, good enough for shuffling.
#[derive(Debug, Clone)]
pub(crate) struct Rng(u64);

impl Rng {
    pub fn seeded() -> Self {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Rng(t | 1)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Tracks position within a list according to an order.
#[derive(Debug, Clone)]
pub(crate) struct Sequencer {
    pub order: PlaybackOrder,
    len: usize,
    rng: Rng,
    /// Shuffle permutation and current position in it.
    perm: Vec<usize>,
    history: Vec<usize>,
}

impl Sequencer {
    pub fn new(order: PlaybackOrder, len: usize) -> Self {
        let mut s = Self { order, len, rng: Rng::seeded(), perm: Vec::new(), history: Vec::new() };
        s.reshuffle();
        s
    }

    fn reshuffle(&mut self) {
        self.perm = (0..self.len).collect();
        for i in (1..self.perm.len()).rev() {
            let j = self.rng.below(i + 1);
            self.perm.swap(i, j);
        }
    }

    /// Next item. `manual` = user pressed Next (Repeat(track) still moves).
    pub fn next(&mut self, cur: usize, manual: bool) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        self.history.push(cur);
        match self.order {
            PlaybackOrder::Default => (cur + 1 < self.len).then_some(cur + 1),
            PlaybackOrder::RepeatPlaylist => Some((cur + 1) % self.len),
            PlaybackOrder::RepeatTrack if !manual => Some(cur),
            PlaybackOrder::RepeatTrack => Some((cur + 1) % self.len),
            PlaybackOrder::Random => Some(self.rng.below(self.len)),
            PlaybackOrder::ShuffleTracks => {
                let pos = self.perm.iter().position(|&x| x == cur).unwrap_or(0);
                if pos + 1 < self.perm.len() {
                    Some(self.perm[pos + 1])
                } else {
                    self.reshuffle();
                    self.perm.first().copied()
                }
            }
        }
    }

    /// First item when nothing from the list has been played yet.
    pub fn first(&mut self) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        match self.order {
            PlaybackOrder::Random => Some(self.rng.below(self.len)),
            PlaybackOrder::ShuffleTracks => self.perm.first().copied(),
            _ => Some(0),
        }
    }

    pub fn prev(&mut self, cur: usize) -> Option<usize> {
        match self.order {
            PlaybackOrder::Default => cur.checked_sub(1),
            PlaybackOrder::RepeatPlaylist | PlaybackOrder::RepeatTrack => {
                Some(if cur == 0 { self.len.saturating_sub(1) } else { cur - 1 })
            }
            PlaybackOrder::Random => self.history.pop(),
            PlaybackOrder::ShuffleTracks => {
                let pos = self.perm.iter().position(|&x| x == cur)?;
                pos.checked_sub(1).map(|p| self.perm[p])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orders() {
        let mut s = Sequencer::new(PlaybackOrder::Default, 3);
        assert_eq!(s.next(1, false), Some(2));
        assert_eq!(s.next(2, false), None);
        assert_eq!(s.prev(0), None);
        let mut r = Sequencer::new(PlaybackOrder::RepeatPlaylist, 3);
        assert_eq!(r.next(2, false), Some(0));
        let mut t = Sequencer::new(PlaybackOrder::RepeatTrack, 3);
        assert_eq!(t.next(1, false), Some(1));
        assert_eq!(t.next(1, true), Some(2));
        let mut sh = Sequencer::new(PlaybackOrder::ShuffleTracks, 5);
        let mut seen = vec![sh.perm[0]];
        for _ in 0..4 {
            let n = sh.next(*seen.last().unwrap(), false).unwrap();
            seen.push(n);
        }
        seen.sort();
        assert_eq!(seen, vec![0, 1, 2, 3, 4]);
    }
}
