//! Plan output: per-track assignments, summary, explanations.

use std::collections::HashMap;
use std::fmt;

use crate::solve::{disk_bytes, Opt, TrackFlags};
use crate::value::WantBreakdown;
use crate::{fmt_bytes, DeviceProfile, SourceFormat, Tier, TrackId, TrackInput};

/// What the sync has to do for one track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Already on the device at the planned tier.
    Unchanged,
    /// Copy the source file as is.
    Copy,
    /// Encode to the planned tier and copy.
    Encode,
    /// On the device at another tier: replace it (copy or encode).
    Replace { from: Tier },
    /// On the device but not planned: delete it.
    Remove,
    /// Not on the device and not planned.
    Skip,
}

/// Why a track is at its tier and not a better one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Limit {
    /// The best option the device can play for this source.
    Best,
    /// A better tier exists but a max-tier rule forbids it.
    CappedByMaxTier,
    /// The next better tier was not worth its extra space.
    NotWorthSpace {
        next: Tier,
        extra_bytes: u64,
        /// Value per byte of that upgrade relative to the plan's cut-off
        /// (what the space buys elsewhere); < 1.
        relative_value: f64,
    },
    /// Left off the device because of space.
    NoRoom {
        /// Bytes it would need at its cheapest tier.
        bytes_needed: u64,
        cheapest: Tier,
        relative_value: f64,
    },
    /// The user excluded it.
    UserExcluded,
    /// No tier can be produced (unknown codec, no duration, …).
    Unsupported,
}

/// Structured explanation of a plan item ([`Plan::explain`] renders it).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reason {
    pub limit: Limit,
    pub must_include: bool,
    /// Kept exactly as it is on the device.
    pub kept: bool,
    /// Added by the album completion pass.
    pub album_completed: bool,
    /// The source cannot reach the requested minimum tier.
    pub min_tier_unreachable: bool,
}

#[derive(Debug, Clone, Copy)]
struct Stats {
    rating: u8,
    plays: u32,
    skips: u32,
    last_played: Option<i64>,
    date_added: i64,
}

/// The decision for one track.
#[derive(Debug, Clone)]
pub struct PlanItem {
    pub id: TrackId,
    pub tier: Tier,
    /// Bytes reserved on the device (estimate + margin, cluster rounded).
    pub bytes: u64,
    /// Raw size estimate (or the actual size when kept on the device).
    pub estimated_bytes: u64,
    pub action: Action,
    pub utility: f64,
    pub want: WantBreakdown,
    pub reason: Reason,
    pub duration_ms: u64,
    pub source: SourceFormat,
    stats: Stats,
}

/// Count and size of the tracks at one tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierStat {
    pub tier: Tier,
    pub tracks: u32,
    pub bytes: u64,
    pub duration_ms: u64,
}

/// Difference between the plan and the device's current content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChangeStats {
    pub unchanged: u32,
    pub copy: u32,
    pub encode: u32,
    pub replace: u32,
    pub remove: u32,
    /// Estimated bytes to write (copies, encodes, replacements).
    pub transfer_bytes: u64,
    /// Bytes freed by removals and replacements.
    pub removed_bytes: u64,
}

/// Totals of a plan.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanSummary {
    pub capacity_bytes: u64,
    /// Capacity minus reserve and safety margin: what the plan may use.
    pub budget_bytes: u64,
    /// Bytes reserved by the plan (with estimate margins). Never above the budget.
    pub used_bytes: u64,
    /// Free space expected after the sync if the estimates are right.
    pub expected_free_bytes: u64,
    /// Free space if every estimate is off by the full margin.
    pub worst_case_free_bytes: u64,
    /// Per tier, best first (Original, ALAC, AAC 320 … AAC 96).
    pub tiers: Vec<TierStat>,
    pub songs: u32,
    pub duration_ms: u64,
    pub library_songs: u32,
    pub library_duration_ms: u64,
    /// Left off for lack of space.
    pub dropped: u32,
    pub user_excluded: u32,
    pub unsupported: u32,
    pub must_include: u32,
    pub albums_complete: u32,
    pub albums_partial: u32,
    pub changes: ChangeStats,
    /// Total utility of the plan (including album bonuses).
    pub objective: f64,
    /// Marginal value per MB at which space ran out (0 when everything fits
    /// at its best tier).
    pub cutoff_per_mb: f64,
}

pub(crate) struct Internals {
    pub opts: Vec<Opt>,
    pub start: Vec<u32>,
    pub cur: Vec<u32>,
    pub flags: Vec<TrackFlags>,
    pub wants: Vec<WantBreakdown>,
    pub index: HashMap<TrackId, u32>,
    pub device: DeviceProfile,
}

pub(crate) struct SolveStats {
    pub used: u64,
    pub cutoff: f64,
    pub objective: f64,
    pub albums_complete: u32,
    pub albums_partial: u32,
}

/// The planner's result. `items` are in the order of the input tracks.
#[derive(Debug, Clone)]
pub struct Plan {
    pub items: Vec<PlanItem>,
    pub summary: PlanSummary,
    pub(crate) opts: Vec<Opt>,
    pub(crate) start: Vec<u32>,
    pub(crate) cur: Vec<u32>,
    pub(crate) must: Vec<bool>,
    pub(crate) index: HashMap<TrackId, u32>,
    pub(crate) device: DeviceProfile,
}

const DAY: i64 = 86_400;

pub(crate) fn build(
    tracks: &[TrackInput],
    device: &DeviceProfile,
    budget: u64,
    int: Internals,
    st: SolveStats,
) -> Plan {
    let Internals {
        opts,
        start,
        cur,
        flags,
        wants,
        index,
        device: dev,
    } = int;
    let mut items = Vec::with_capacity(tracks.len());
    let mut tiers = [(0u32, 0u64, 0u64); Tier::ALL.len()];
    let mut ch = ChangeStats::default();
    let mut s = PlanSummary {
        capacity_bytes: device.capacity_bytes,
        budget_bytes: budget,
        used_bytes: st.used,
        expected_free_bytes: 0,
        worst_case_free_bytes: device.capacity_bytes.saturating_sub(st.used),
        tiers: Vec::new(),
        songs: 0,
        duration_ms: 0,
        library_songs: tracks.len() as u32,
        library_duration_ms: tracks.iter().map(|t| t.duration_ms).sum(),
        dropped: 0,
        user_excluded: 0,
        unsupported: 0,
        must_include: 0,
        albums_complete: st.albums_complete,
        albums_partial: st.albums_partial,
        changes: ChangeStats::default(),
        objective: st.objective,
        cutoff_per_mb: st.cutoff * 1e6,
    };
    let mut expected_used = 0u64;
    let rel = |r: f64| if st.cutoff > 0.0 { r / st.cutoff } else { 0.0 };
    for (i, t) in tracks.iter().enumerate() {
        let (s0, e0) = (start[i] as usize, start[i + 1] as usize);
        let o = opts[cur[i] as usize];
        let f = flags[i];
        let on = t.on_device;
        let action = match (o.tier, on) {
            (Tier::Excluded, Some(_)) => Action::Remove,
            (Tier::Excluded, None) => Action::Skip,
            (tier, Some(od)) if od.tier == tier => Action::Unchanged,
            (_, Some(od)) => Action::Replace { from: od.tier },
            (Tier::Original, None) => Action::Copy,
            (_, None) => Action::Encode,
        };
        match action {
            Action::Unchanged => ch.unchanged += 1,
            Action::Copy => ch.copy += 1,
            Action::Encode => ch.encode += 1,
            Action::Replace { .. } => ch.replace += 1,
            Action::Remove => ch.remove += 1,
            Action::Skip => {}
        }
        if matches!(
            action,
            Action::Copy | Action::Encode | Action::Replace { .. }
        ) {
            ch.transfer_bytes += o.est;
        }
        if matches!(action, Action::Remove | Action::Replace { .. }) {
            ch.removed_bytes += on.map_or(0, |od| od.bytes);
        }
        if o.tier != Tier::Excluded {
            let exact = matches!(action, Action::Unchanged) || o.tier == Tier::Original;
            expected_used += if exact {
                o.bytes
            } else {
                disk_bytes(o.est, true, 0.0, &dev)
            };
            let e = &mut tiers[o.tier.index()];
            e.0 += 1;
            e.1 += o.bytes;
            e.2 += t.duration_ms;
            s.songs += 1;
            s.duration_ms += t.duration_ms;
        }
        if f.must {
            s.must_include += 1;
        }

        let limit = if f.user_excluded {
            s.user_excluded += 1;
            Limit::UserExcluded
        } else if f.unsupported {
            s.unsupported += 1;
            Limit::Unsupported
        } else if o.tier == Tier::Excluded {
            s.dropped += 1;
            let cheapest = opts[s0 + 1];
            let best_ratio = opts[s0 + 1..e0]
                .iter()
                .map(|x| x.util / x.bytes.max(1) as f64)
                .fold(0.0, f64::max);
            Limit::NoRoom {
                bytes_needed: cheapest.bytes,
                cheapest: cheapest.tier,
                relative_value: rel(best_ratio),
            }
        } else {
            // The next larger option with more utility.
            let next = opts[s0..e0]
                .iter()
                .filter(|x| x.util > o.util && x.bytes > o.bytes)
                .min_by_key(|x| x.bytes);
            match next {
                Some(x) => Limit::NotWorthSpace {
                    next: x.tier,
                    extra_bytes: x.bytes - o.bytes,
                    relative_value: rel((x.util - o.util) / (x.bytes - o.bytes) as f64),
                },
                None if f.capped => Limit::CappedByMaxTier,
                None => Limit::Best,
            }
        };
        items.push(PlanItem {
            id: t.id,
            tier: o.tier,
            bytes: o.bytes,
            estimated_bytes: o.est,
            action,
            utility: o.util,
            want: wants[i],
            reason: Reason {
                limit,
                must_include: f.must,
                kept: action == Action::Unchanged,
                album_completed: f.album_completed && o.tier != Tier::Excluded,
                min_tier_unreachable: f.min_unreachable,
            },
            duration_ms: t.duration_ms,
            source: t.format,
            stats: Stats {
                rating: t.rating,
                plays: t.play_count,
                skips: t.skip_count,
                last_played: t.last_played,
                date_added: t.date_added,
            },
        });
    }
    s.changes = ch;
    s.expected_free_bytes = device.capacity_bytes.saturating_sub(expected_used);
    for tier in Tier::ON_DEVICE {
        let e = tiers[tier.index()];
        s.tiers.push(TierStat {
            tier,
            tracks: e.0,
            bytes: e.1,
            duration_ms: e.2,
        });
    }
    let must = flags.iter().map(|f| f.must).collect();
    Plan {
        items,
        summary: s,
        opts,
        start,
        cur,
        must,
        index,
        device: dev,
    }
}

impl Plan {
    /// `(track id, tier)` for every input track (excluded ones included).
    pub fn assignments(&self) -> impl Iterator<Item = (TrackId, Tier)> + '_ {
        self.items.iter().map(|i| (i.id, i.tier))
    }

    pub fn item(&self, id: TrackId) -> Option<&PlanItem> {
        self.index.get(&id).map(|&i| &self.items[i as usize])
    }

    pub fn tier_of(&self, id: TrackId) -> Option<Tier> {
        self.item(id).map(|i| i.tier)
    }

    /// Tracks to delete from the device. Do these first.
    pub fn removals(&self) -> impl Iterator<Item = &PlanItem> + '_ {
        self.items.iter().filter(|i| i.action == Action::Remove)
    }

    /// Tracks to write, in the recommended order: replacements that shrink
    /// first (they free space), then everything else by descending utility
    /// so the most wanted music lands first if the sync is interrupted.
    pub fn transfers(&self) -> Vec<&PlanItem> {
        let mut v: Vec<&PlanItem> = self
            .items
            .iter()
            .filter(|i| {
                matches!(
                    i.action,
                    Action::Copy | Action::Encode | Action::Replace { .. }
                )
            })
            .collect();
        v.sort_by(|a, b| {
            let shrink =
                |i: &PlanItem| matches!(i.action, Action::Replace { from } if from > i.tier);
            shrink(b)
                .cmp(&shrink(a))
                .then(b.utility.total_cmp(&a.utility))
                .then(a.id.cmp(&b.id))
        });
        v
    }

    /// Human readable "why is this track at this tier?".
    pub fn explain(&self, id: TrackId) -> Option<String> {
        self.explain_at(id, crate::FitConfig::default().now)
    }

    /// [`Plan::explain`] with an explicit clock (unix seconds).
    pub fn explain_at(&self, id: TrackId, now: i64) -> Option<String> {
        let it = self.item(id)?;
        let mut out = String::new();
        let src = it.source.describe();
        match it.tier {
            Tier::Excluded => out.push_str(&format!("Not on the device ({src} source).")),
            Tier::Original => out.push_str(&format!("Original file ({src}), copied as is.")),
            t => out.push_str(&format!("{t}, encoded from the {src} source.")),
        }
        // Listening signals.
        let st = it.stats;
        let mut sig: Vec<String> = Vec::new();
        if st.rating > 0 {
            let stars = ((st.rating as u32 + 10) / 20).min(5) as usize;
            sig.push(format!("rated {}", "\u{2605}".repeat(stars.max(1))));
        } else {
            sig.push("unrated".into());
        }
        sig.push(match st.plays {
            0 => "never played".into(),
            1 => "played once".into(),
            p => format!("played {p} times"),
        });
        if let Some(lp) = st.last_played {
            if st.plays > 0 {
                let d = ((now - lp) / DAY).max(0);
                sig.push(match d {
                    0 => "last played today".into(),
                    1 => "last played yesterday".into(),
                    d => format!("last played {d} days ago"),
                });
            }
        }
        if st.skips > 0 {
            sig.push(if st.skips == 1 {
                "skipped once".into()
            } else {
                format!("skipped {} times", st.skips)
            });
        }
        if it.want.new > 0.0 {
            let d = ((now - st.date_added) / DAY).max(0);
            sig.push(format!("added {d} days ago"));
        }
        let w = it.want.total;
        let level = if w >= 1.6 {
            "a favourite"
        } else if w >= 1.15 {
            "liked more than average"
        } else if w >= 0.85 {
            "average"
        } else if w >= 0.45 {
            "liked less than average"
        } else {
            "rarely wanted"
        };
        out.push_str(&format!(
            " {}: {level} (score {w:.2}).",
            capitalize(&sig.join(", "))
        ));
        if it.want.album.abs() >= 0.05 {
            out.push_str(if it.want.album > 0.0 {
                " Its album is liked, which raises it."
            } else {
                " Its album is less liked, which lowers it."
            });
        }
        let r = it.reason;
        if r.must_include {
            out.push_str(" Always included (from a chosen playlist).");
        }
        if r.min_tier_unreachable {
            out.push_str(" The source cannot reach the minimum quality you asked for; using the best available.");
        }
        out.push(' ');
        out.push_str(&match r.limit {
            Limit::Best if it.source.codec.is_lossless() => {
                if it.tier == Tier::Original || it.tier == Tier::Alac {
                    "This is full lossless quality.".to_string()
                } else {
                    "This is the best quality available for it.".to_string()
                }
            }
            Limit::Best => "Re-encoding a lossy source cannot improve it, so this is the best it gets.".into(),
            Limit::CappedByMaxTier => "A higher quality is not allowed by your quality limit.".into(),
            Limit::NotWorthSpace {
                next,
                extra_bytes,
                relative_value,
            } => format!(
                "{next} would take {} more; that upgrade is worth only {:.0}% of what the same space buys for other songs.",
                fmt_bytes(extra_bytes),
                (relative_value * 100.0).min(99.0)
            ),
            Limit::NoRoom {
                bytes_needed,
                cheapest,
                relative_value,
            } => format!(
                "Even at {cheapest} it would need {}, worth only {:.0}% of what that space buys for other songs.",
                fmt_bytes(bytes_needed),
                (relative_value * 100.0).min(99.0)
            ),
            Limit::UserExcluded => "You excluded it from syncing.".into(),
            Limit::Unsupported => "No format this device plays can be made from it.".into(),
        });
        if r.kept {
            out.push_str(" It is already on the device like this, so it is left alone.");
        } else if let Action::Replace { from } = it.action {
            out.push_str(&format!(
                " It is on the device as {from} and will be replaced."
            ));
        }
        if r.album_completed {
            out.push_str(" Added to complete its album.");
        }
        Some(out)
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn hours(ms: u64) -> String {
    format!("{:.1} h", ms as f64 / 3_600_000.0)
}

impl fmt::Display for PlanSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "Device {} \u{b7} budget {} \u{b7} planned {} \u{b7} expected free {} (worst case {})",
            fmt_bytes(self.capacity_bytes),
            fmt_bytes(self.budget_bytes),
            fmt_bytes(self.used_bytes),
            fmt_bytes(self.expected_free_bytes),
            fmt_bytes(self.worst_case_free_bytes),
        )?;
        let pct = if self.library_songs > 0 {
            100.0 * self.songs as f64 / self.library_songs as f64
        } else {
            0.0
        };
        writeln!(
            f,
            "Songs {} of {} ({pct:.1}%) \u{b7} {} of {} \u{b7} dropped {} \u{b7} excluded by you {} \u{b7} unsupported {} \u{b7} must-include {}",
            self.songs,
            self.library_songs,
            hours(self.duration_ms),
            hours(self.library_duration_ms),
            self.dropped,
            self.user_excluded,
            self.unsupported,
            self.must_include,
        )?;
        writeln!(
            f,
            "Albums complete {} \u{b7} partial {} \u{b7} cut-off {:.4}/MB",
            self.albums_complete, self.albums_partial, self.cutoff_per_mb
        )?;
        for t in &self.tiers {
            if t.tracks == 0 {
                continue;
            }
            writeln!(
                f,
                "  {:<9} {:>7} songs {:>10} {:>9}",
                t.tier.label(),
                t.tracks,
                fmt_bytes(t.bytes),
                hours(t.duration_ms)
            )?;
        }
        let c = &self.changes;
        write!(
            f,
            "Changes: {} unchanged \u{b7} {} copy \u{b7} {} encode \u{b7} {} replace \u{b7} {} remove \u{b7} {} to write",
            c.unchanged,
            c.copy,
            c.encode,
            c.replace,
            c.remove,
            fmt_bytes(c.transfer_bytes)
        )
    }
}
