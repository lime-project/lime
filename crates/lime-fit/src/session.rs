//! Incremental re-planning while the sync runs.

use std::collections::HashMap;

use crate::plan::{Action, Plan};
use crate::solve::{disk_bytes, Opt};
use crate::{DeviceProfile, Tier, TrackId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum St {
    /// Nothing (more) to transfer: unchanged, removed, skipped, dropped, failed.
    Fixed,
    /// Still to be encoded / copied.
    Pending,
    /// Written; its actual size is accounted.
    Done,
}

/// What to do with a finished encode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Copy it to the device. `downgraded` lists pending tracks whose tier
    /// was lowered (or set to `Excluded`) to make room.
    Accepted { downgraded: Vec<(TrackId, Tier)> },
    /// It came out too large: encode it again at `tier` and report again.
    RetryAt {
        tier: Tier,
        downgraded: Vec<(TrackId, Tier)>,
    },
    /// Do not copy it; there is no room for it.
    Drop { downgraded: Vec<(TrackId, Tier)> },
}

/// Tracks the device budget during a sync using actual sizes as encodes
/// finish. Created by [`Plan::session`].
///
/// Invariant: `actual sizes of finished items + estimates (with margin) of
/// pending items + kept items <= budget`. When an encode comes out larger
/// than estimated, the lowest-value pending items (value lost per byte
/// freed) are downgraded one option at a time, or the finished item itself
/// is retried lower / dropped when that is cheaper. Must-include tracks are
/// never dropped while a smaller tier exists. Only when nothing pending can
/// give way does it dip into the plan's safety margin (never past
/// capacity minus reserve); beyond that the item is dropped, even a
/// must-include.
#[derive(Debug, Clone)]
pub struct SyncSession {
    budget: u64,
    /// Capacity minus reserve: only crossed never (the budget's safety
    /// margin may be used when nothing else can give way).
    hard_limit: u64,
    capacity: u64,
    committed: u64,
    opts: Vec<Opt>,
    start: Vec<u32>,
    cur: Vec<u32>,
    /// Accounted bytes of each item (option bytes, or actual when done).
    cost: Vec<u64>,
    must: Vec<bool>,
    state: Vec<St>,
    ids: Vec<TrackId>,
    index: HashMap<TrackId, u32>,
    device: DeviceProfile,
    /// (item, option before a session downgrade), for [`SyncSession::absorb_slack`].
    history: Vec<(u32, u32)>,
}

/// Re-encoding a finished item costs time: prefer degrading pending ones.
const RETRY_PENALTY: f64 = 4.0;

impl Plan {
    /// Start tracking a sync of this plan.
    pub fn session(&self) -> SyncSession {
        let n = self.items.len();
        let mut state = Vec::with_capacity(n);
        let mut cost = Vec::with_capacity(n);
        for (i, it) in self.items.iter().enumerate() {
            state.push(match it.action {
                Action::Copy | Action::Encode | Action::Replace { .. } => St::Pending,
                _ => St::Fixed,
            });
            cost.push(self.opts[self.cur[i] as usize].bytes);
        }
        SyncSession {
            budget: self.summary.budget_bytes,
            hard_limit: self
                .summary
                .capacity_bytes
                .saturating_sub(self.device.reserve_bytes)
                .max(self.summary.budget_bytes),
            capacity: self.summary.capacity_bytes,
            committed: cost.iter().sum(),
            opts: self.opts.clone(),
            start: self.start.clone(),
            cur: self.cur.clone(),
            cost,
            must: self.must.clone(),
            state,
            ids: self.items.iter().map(|i| i.id).collect(),
            index: self.index.clone(),
            device: self.device,
            history: Vec::new(),
        }
    }
}

impl SyncSession {
    /// Current tier of a track (may be lower than planned after downgrades).
    pub fn tier(&self, id: TrackId) -> Option<Tier> {
        self.index
            .get(&id)
            .map(|&i| self.opts[self.cur[i as usize] as usize].tier)
    }

    /// True while the track still has to be written.
    pub fn is_pending(&self, id: TrackId) -> bool {
        self.index
            .get(&id)
            .is_some_and(|&i| self.state[i as usize] == St::Pending)
    }

    pub fn pending_count(&self) -> usize {
        self.state.iter().filter(|&&s| s == St::Pending).count()
    }

    /// Bytes accounted: actual for written items, estimate + margin for pending.
    pub fn committed_bytes(&self) -> u64 {
        self.committed
    }

    pub fn budget_bytes(&self) -> u64 {
        self.budget
    }

    /// Free space at the end of the sync if pending estimates hold.
    pub fn expected_free_bytes(&self) -> u64 {
        self.capacity.saturating_sub(self.committed)
    }

    /// A pending item could not be written (encode error, I/O error):
    /// release its space.
    pub fn report_failed(&mut self, id: TrackId) {
        let Some(&i) = self.index.get(&id) else {
            return;
        };
        let i = i as usize;
        if self.state[i] == St::Pending {
            self.committed -= self.cost[i];
            self.cost[i] = 0;
            self.state[i] = St::Fixed;
        }
    }

    /// An encode / copy finished with `actual_bytes`. Returns whether to
    /// copy it, and which pending items were downgraded to keep the device
    /// from overflowing.
    pub fn report_done(&mut self, id: TrackId, actual_bytes: u64) -> Outcome {
        let mut downgraded = Vec::new();
        let Some(&i) = self.index.get(&id) else {
            return Outcome::Accepted { downgraded };
        };
        let i = i as usize;
        if self.state[i] != St::Pending {
            return Outcome::Accepted { downgraded };
        }
        let actual = disk_bytes(actual_bytes, true, 0.0, &self.device);
        self.committed = self.committed - self.cost[i] + actual;
        self.cost[i] = actual;

        let mut self_choice: Option<u32> = None;
        while self.committed > self.budget {
            // Cheapest loss of value per byte freed.
            let mut best: Option<(f64, usize, u32)> = None;
            for j in 0..self.cur.len() {
                let candidate_self = j == i && self_choice.is_none();
                if self.state[j] != St::Pending && !candidate_self {
                    continue;
                }
                let c = self.opts[self.cur[j] as usize];
                let cost = self.cost[j];
                for k in self.start[j]..self.start[j + 1] {
                    let o = self.opts[k as usize];
                    // Never "retry" at the same tier: it would come out the same size.
                    if k == self.cur[j]
                        || o.bytes >= cost
                        || (o.tier == Tier::Excluded && self.must[j])
                    {
                        continue;
                    }
                    let mut r = (c.util - o.util) / (cost - o.bytes) as f64;
                    if candidate_self {
                        r = r * RETRY_PENALTY + 1e-12;
                    }
                    if best.is_none_or(|(br, _, _)| r < br) {
                        best = Some((r, j, k));
                    }
                }
            }
            let Some((_, j, k)) = best else { break };
            let o = self.opts[k as usize];
            self.committed -= self.cost[j] - o.bytes;
            self.cost[j] = o.bytes;
            if j == i && self_choice.is_none() {
                self_choice = Some(k);
                self.cur[i] = k;
            } else {
                self.history.push((j as u32, self.cur[j]));
                self.cur[j] = k;
                if j != i {
                    downgraded.push((self.ids[j], o.tier));
                }
            }
            if o.tier == Tier::Excluded {
                self.state[j] = St::Fixed;
            }
        }
        match self_choice {
            None if self.committed <= self.hard_limit => {
                // Within the budget, or (when nothing else can give way, e.g.
                // a must-include at its smallest tier) within the safety margin.
                self.state[i] = St::Done;
                Outcome::Accepted { downgraded }
            }
            None => {
                self.committed -= self.cost[i];
                self.cost[i] = 0;
                self.state[i] = St::Fixed;
                Outcome::Drop { downgraded }
            }
            Some(_) => {
                let tier = self.opts[self.cur[i] as usize].tier;
                if tier == Tier::Excluded || self.committed > self.hard_limit {
                    if self.state[i] != St::Fixed {
                        self.committed -= self.cost[i];
                        self.cost[i] = 0;
                        self.state[i] = St::Fixed;
                    }
                    if self.opts[self.start[i] as usize].tier == Tier::Excluded {
                        self.cur[i] = self.start[i];
                    }
                    Outcome::Drop { downgraded }
                } else {
                    // Stays pending at the lower tier, accounted by its estimate.
                    Outcome::RetryAt { tier, downgraded }
                }
            }
        }
    }

    /// When encodes come out smaller than estimated, restore earlier session
    /// downgrades (most recent first) that fit again. Returns the restored
    /// `(id, tier)` pairs; they are pending at the restored tier.
    pub fn absorb_slack(&mut self) -> Vec<(TrackId, Tier)> {
        let mut restored = Vec::new();
        let mut keep = Vec::new();
        while let Some((j, prev)) = self.history.pop() {
            let j = j as usize;
            let was_pending_or_dropped = self.state[j] == St::Pending
                || (self.state[j] == St::Fixed
                    && self.opts[self.cur[j] as usize].tier == Tier::Excluded);
            let o = self.opts[prev as usize];
            if was_pending_or_dropped
                && o.bytes > self.cost[j]
                && self.committed + (o.bytes - self.cost[j]) <= self.budget
            {
                self.committed += o.bytes - self.cost[j];
                self.cost[j] = o.bytes;
                self.cur[j] = prev;
                self.state[j] = St::Pending;
                restored.push((self.ids[j], o.tier));
            } else {
                keep.push((j as u32, prev));
            }
        }
        keep.reverse();
        self.history = keep;
        restored
    }
}
