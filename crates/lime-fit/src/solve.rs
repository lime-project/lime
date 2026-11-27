//! The multiple-choice knapsack solver: convex-hull greedy + fix-ups.

use std::collections::HashMap;

use crate::plan::{self, Internals, Plan};
use crate::value::{self, WantBreakdown};
use crate::{DeviceProfile, FitConfig, FitError, SizeEstimate, SizeModel, Tier, TrackInput};

/// One way to put a track on the device.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Opt {
    pub tier: Tier,
    /// Bytes accounted on the device (estimate + margin, cluster rounded,
    /// per-file overhead). 0 for `Excluded`.
    pub bytes: u64,
    /// Raw size estimate from the size model (or actual size on device).
    pub est: u64,
    pub util: f64,
    /// `util` without the stability bonus (used for sort order only).
    pub base: f64,
}

/// Per-track facts gathered while building the options.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TrackFlags {
    pub must: bool,
    pub user_excluded: bool,
    pub unsupported: bool,
    pub min_unreachable: bool,
    /// A better tier exists but `max_tier` forbids it.
    pub capped: bool,
    /// Added by the album completion pass.
    pub album_completed: bool,
}

/// A hull step of one track: move from option `from` to option `to`.
#[derive(Debug, Clone, Copy)]
struct Step {
    track: u32,
    from: u32,
    to: u32,
    dbytes: u64,
    dutil: f64,
    ratio: f64,
    /// `ratio` quantised to 1.5 % buckets: near-equal steps are ordered by
    /// album so whole albums move between tiers together.
    bucket: i32,
}

/// Relative width of a ratio bucket.
const BUCKET: f64 = 1.03;

/// ln(value per byte) of a step from the raw size estimates (before margin
/// and cluster rounding, whose noise would otherwise scatter equal-value
/// steps of one album over several buckets).
fn ln_ratio(dutil: f64, est_a: u64, est_b: u64, dbytes: u64) -> f64 {
    let d = if est_b > est_a { est_b - est_a } else { dbytes };
    (dutil / d.max(1) as f64).ln()
}

/// Sort buckets: the step's own ratio blended (in log space) with the
/// album's aggregate ratio for the same tier transition (including the
/// inclusion step from `Excluded`), so albums enter the device and move
/// between tiers together. Buckets never increase along a track's hull so
/// its steps stay in order.
fn assign_buckets(
    steps: &mut [Step],
    sstart: &[u32],
    opts: &[Opt],
    albums: &[Vec<u32>],
    track_album: &[u32],
    presence_cohesion: f64,
    tier_cohesion: f64,
) {
    let beta_in = presence_cohesion.clamp(0.0, 1.0);
    let beta = tier_cohesion.clamp(0.0, 1.0);
    let lnb = BUCKET.ln();
    let n = track_album.len();
    let mut album_ln: Vec<f64> = vec![0.0; steps.len()];
    let mut have_album = vec![false; steps.len()];
    if beta > 0.0 || beta_in > 0.0 {
        let mut acc: Vec<(Tier, Tier, f64, u64)> = Vec::with_capacity(8);
        for members in albums.iter().filter(|m| m.len() >= 2) {
            acc.clear();
            for &m in members {
                for k in sstart[m as usize]..sstart[m as usize + 1] {
                    let s = steps[k as usize];
                    let (a, b) = (opts[s.from as usize], opts[s.to as usize]);
                    let d = b.est.saturating_sub(a.est).max(1);
                    let du = b.base - a.base;
                    match acc.iter_mut().find(|x| x.0 == a.tier && x.1 == b.tier) {
                        Some(x) => {
                            x.2 += du;
                            x.3 += d;
                        }
                        None => acc.push((a.tier, b.tier, du, d)),
                    }
                }
            }
            for &m in members {
                for k in sstart[m as usize]..sstart[m as usize + 1] {
                    let s = steps[k as usize];
                    let (a, b) = (opts[s.from as usize].tier, opts[s.to as usize].tier);
                    if let Some(x) = acc.iter().find(|x| x.0 == a && x.1 == b && x.2 > 0.0) {
                        album_ln[k as usize] = (x.2 / x.3 as f64).ln();
                        have_album[k as usize] = true;
                    }
                }
            }
        }
    }
    for i in 0..n {
        let mut prev = i32::MAX;
        for k in sstart[i] as usize..sstart[i + 1] as usize {
            let s = steps[k];
            let (a, b) = (opts[s.from as usize], opts[s.to as usize]);
            let own = ln_ratio(s.dutil, a.est, b.est, s.dbytes);
            let w = if a.tier == Tier::Excluded {
                beta_in
            } else {
                beta
            };
            let dbase = b.base - a.base;
            let l = if have_album[k] && track_album[i] != NO_ALBUM && dbase > 0.0 {
                // Blend the bonus-free ratios, then apply this track's own
                // stability shift in full so kept files keep their place.
                let own_base = ln_ratio(dbase, a.est, b.est, s.dbytes);
                (1.0 - w) * own_base + w * album_ln[k] + (own - own_base)
            } else {
                own
            };
            let bucket = ((l / lnb).floor() as i32).min(prev);
            steps[k].bucket = bucket;
            prev = bucket;
        }
    }
}

const NO_ALBUM: u32 = u32::MAX;

/// Relative objective gain below which the current device content is kept.
const CHURN_TOLERANCE: f64 = 1e-3;

pub(crate) fn disk_bytes(raw: u64, exact: bool, margin: f64, d: &DeviceProfile) -> u64 {
    if raw == 0 {
        return 0;
    }
    let b = if exact {
        raw
    } else {
        (raw as f64 * (1.0 + margin)).ceil() as u64
    };
    let c = d.cluster_bytes.max(1);
    b.div_ceil(c) * c + d.per_file_overhead_bytes
}

/// One producible tier: `(tier, quality, size estimate)`.
type Cand = (Tier, f64, SizeEstimate);

/// Up to eight candidates without heap allocation.
#[derive(Clone, Copy)]
struct Cands {
    v: [Cand; 8],
    n: usize,
}

impl Default for Cands {
    fn default() -> Self {
        Cands {
            v: [(Tier::Excluded, 0.0, SizeEstimate::exact(0)); 8],
            n: 0,
        }
    }
}

impl Cands {
    fn push(&mut self, c: Cand) {
        if self.n < self.v.len() {
            self.v[self.n] = c;
            self.n += 1;
        }
    }
    fn iter(&self) -> std::slice::Iter<'_, Cand> {
        self.v[..self.n].iter()
    }
    fn filter(&self, keep: impl Fn(Tier) -> bool) -> Cands {
        let mut out = Cands::default();
        for &c in self.iter() {
            if keep(c.0) {
                out.push(c);
            }
        }
        out
    }
}

fn rank_of(tier: Tier, lossless: bool, eq_kbps: f64) -> u8 {
    match tier {
        Tier::Original if !lossless => {
            if eq_kbps >= 288.0 {
                6
            } else if eq_kbps >= 224.0 {
                5
            } else if eq_kbps >= 176.0 {
                4
            } else if eq_kbps >= 144.0 {
                3
            } else if eq_kbps >= 112.0 {
                2
            } else {
                1
            }
        }
        t => t.rank(),
    }
}

/// Append the options of one track to `opts` (sorted by bytes, excluded
/// first unless must-include). Returns its flags.
#[allow(clippy::too_many_arguments)]
fn build_options<M: SizeModel + ?Sized>(
    t: &TrackInput,
    want: f64,
    cfg: &FitConfig,
    d: &DeviceProfile,
    model: &M,
    opts: &mut Vec<Opt>,
) -> TrackFlags {
    let f = &t.format;
    let mut flags = TrackFlags {
        user_excluded: t.constraints.excluded,
        must: t.constraints.must_include && !t.constraints.excluded,
        ..Default::default()
    };
    let start = opts.len();
    if !flags.user_excluded {
        let lossless = f.codec.is_lossless();
        let eff = f.effective_kbps(t.source_bytes, t.duration_ms);
        let eq_kbps = eff * f.codec.efficiency();
        let src_q = if lossless {
            1.0
        } else {
            value::lossy_quality(cfg, eq_kbps)
        };
        let playable = d.can_play_original(f);

        // (tier, quality, size) candidates allowed by the source and
        // producible according to the size model. A playable lossy source
        // is only transcoded when that saves real space.
        let saving_limit = t.source_bytes as f64 * (1.0 - cfg.min_transcode_saving);
        let mut cands = Cands::default();
        let mut offer = |tier: Tier, q: f64| {
            let Some(est) = model.estimate(t, tier, d) else {
                return;
            };
            if est.bytes == 0 {
                return;
            }
            if !lossless && playable && tier != Tier::Original && est.bytes as f64 > saving_limit {
                return;
            }
            cands.push((tier, q, est));
        };
        if playable && t.source_bytes > 0 {
            offer(Tier::Original, src_q);
        }
        if lossless && !(playable && matches!(f.codec, crate::Codec::Alac | crate::Codec::Flac)) {
            offer(Tier::Alac, 1.0);
        }
        // Unplayable lossy sources (Opus, Vorbis, WMA) must be transcoded:
        // allow AAC up to ~10 % above their AAC-equivalent bitrate, never a
        // clearly higher tier.
        let lossy_cap = (eq_kbps * 1.1).max(96.0);
        for tier in Tier::AAC.into_iter().filter(|t| cfg.aac_tiers.contains(t)) {
            let k = tier.aac_kbps().unwrap_or(0) as f64;
            if lossless {
                offer(tier, value::lossy_quality(cfg, k));
            } else if playable || k <= lossy_cap {
                let q = value::lossy_quality(cfg, k).min(src_q) * cfg.generation_loss;
                offer(tier, q);
            }
        }

        // Tier constraints.
        let rank = |tier: Tier| rank_of(tier, lossless, eq_kbps);
        let min_rank = cfg
            .global_min_tier
            .map_or(0, Tier::rank)
            .max(t.constraints.min_tier.map_or(0, Tier::rank));
        let max_rank = cfg
            .global_max_tier
            .map_or(7, Tier::rank)
            .min(t.constraints.max_tier.map_or(7, Tier::rank))
            .max(1);
        let min_rank = min_rank.min(max_rank);
        let within_max = cands.filter(|t| rank(t) <= max_rank);
        let best_within = within_max.iter().map(|c| c.1).fold(0.0, f64::max);
        flags.capped = cands
            .iter()
            .any(|&(t, q, _)| rank(t) > max_rank && q > best_within + 1e-9);
        let within = within_max.filter(|t| rank(t) >= min_rank);
        let mut chosen = Cands::default();
        if within.n > 0 {
            chosen = within;
        } else if let Some(&best) = within_max
            .iter()
            .max_by(|x, y| rank(x.0).cmp(&rank(y.0)).then(x.1.total_cmp(&y.1)))
        {
            flags.min_unreachable = min_rank > 0;
            chosen.push(best);
        } else if let Some(&low) = cands.iter().min_by_key(|&&(t, _, _)| rank(t)) {
            chosen.push(low);
        }

        let (a, b) = value::utility_coeffs(cfg, want, t.duration_ms);
        let keep_tier = t.on_device.map(|o| o.tier);
        for &(tier, q, est) in chosen.iter() {
            let base = a + b * q;
            let mut util = base;
            let (bytes, raw) = match t.on_device {
                Some(od) if keep_tier == Some(tier) && od.bytes > 0 => {
                    util *= 1.0 + cfg.stability;
                    (disk_bytes(od.bytes, true, 0.0, d), od.bytes)
                }
                _ => (
                    disk_bytes(est.bytes, est.exact, cfg.estimate_margin, d),
                    est.bytes,
                ),
            };
            opts.push(Opt {
                tier,
                bytes,
                est: raw,
                util,
                base,
            });
        }
    }
    if opts.len() == start {
        flags.unsupported = !flags.user_excluded;
        flags.must = false;
    }
    if !flags.must {
        opts.push(Opt {
            tier: Tier::Excluded,
            bytes: 0,
            est: 0,
            util: 0.0,
            base: 0.0,
        });
    }
    opts[start..].sort_by(|x, y| {
        x.bytes
            .cmp(&y.bytes)
            .then(y.util.total_cmp(&x.util))
            .then(x.tier.cmp(&y.tier))
    });
    flags
}

/// Spend the slack on the best remaining single-track moves (upgrades or
/// inclusions that fit), best value per byte first.
fn fill(opts: &[Opt], start: &[u32], cur: &mut [u32], used: &mut u64, budget: u64) {
    let n = cur.len();
    for _round in 0..4 {
        let slack = budget - *used;
        if slack == 0 {
            break;
        }
        let mut moves: Vec<(f64, u32, u32)> = Vec::new();
        for i in 0..n {
            let c = opts[cur[i] as usize];
            let mut best: Option<(f64, u32)> = None;
            for j in start[i]..start[i + 1] {
                let o = opts[j as usize];
                if o.util <= c.util || o.bytes < c.bytes || o.bytes - c.bytes > slack {
                    continue;
                }
                let db = (o.bytes - c.bytes) as f64;
                let r = if db == 0.0 {
                    f64::INFINITY
                } else {
                    (o.util - c.util) / db
                };
                if best.is_none_or(|(br, _)| r > br) {
                    best = Some((r, j));
                }
            }
            if let Some((r, j)) = best {
                moves.push((r, i as u32, j));
            }
        }
        if moves.is_empty() {
            break;
        }
        moves.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
        let mut applied = false;
        for (_, i, j) in moves {
            let i = i as usize;
            let (c, o) = (opts[cur[i] as usize], opts[j as usize]);
            if o.bytes >= c.bytes && *used + (o.bytes - c.bytes) <= budget {
                *used += o.bytes - c.bytes;
                cur[i] = j;
                applied = true;
            }
        }
        if !applied {
            break;
        }
    }
}

/// Objective of a solution (utilities + complete-album bonuses) and the
/// number of complete / partial albums.
fn score(
    opts: &[Opt],
    cur: &[u32],
    albums: &[Vec<u32>],
    eligible: &[bool],
    bonus: &[f64],
) -> (f64, u32, u32) {
    let mut objective: f64 = cur.iter().map(|&c| opts[c as usize].util).sum();
    let (mut complete, mut partial) = (0u32, 0u32);
    for (a, members) in albums.iter().enumerate() {
        let (mut elig, mut inc) = (0usize, 0usize);
        for &m in members {
            if eligible[m as usize] {
                elig += 1;
                if opts[cur[m as usize] as usize].tier != Tier::Excluded {
                    inc += 1;
                }
            }
        }
        if elig < 2 {
            continue;
        }
        if inc == elig {
            complete += 1;
            objective += bonus[a];
        } else if inc > 0 {
            partial += 1;
        }
    }
    (objective, complete, partial)
}

/// Plan which tracks go on the device and at which tier.
///
/// `tracks` is the whole candidate library (user-excluded tracks may be
/// included; they are reported as such). The returned plan's items are in
/// the same order as `tracks`.
pub fn fit<M: SizeModel + ?Sized>(
    tracks: &[TrackInput],
    device: &DeviceProfile,
    cfg: &FitConfig,
    model: &M,
) -> Result<Plan, FitError> {
    let n = tracks.len();
    let mut index: HashMap<i64, u32> = HashMap::with_capacity(n);
    for (i, t) in tracks.iter().enumerate() {
        if index.insert(t.id, i as u32).is_some() {
            return Err(FitError::DuplicateTrack(t.id));
        }
    }
    let safety = (device.capacity_bytes as f64 * cfg.safety_fraction) as u64;
    let budget = device
        .capacity_bytes
        .saturating_sub(device.reserve_bytes)
        .saturating_sub(safety);

    // ---- want scores and albums ----
    let stats = value::library_stats(tracks, cfg);
    let mut wants: Vec<WantBreakdown> =
        tracks.iter().map(|t| value::want(t, cfg, &stats)).collect();
    let mut album_of_key: HashMap<u64, u32> = HashMap::new();
    let mut albums: Vec<Vec<u32>> = Vec::new();
    let mut track_album = vec![NO_ALBUM; n];
    for (i, t) in tracks.iter().enumerate() {
        if let Some(k) = t.album_key {
            let a = *album_of_key.entry(k).or_insert_with(|| {
                albums.push(Vec::new());
                (albums.len() - 1) as u32
            });
            albums[a as usize].push(i as u32);
            track_album[i] = a;
        }
    }
    if cfg.album_smoothing > 0.0 {
        for members in &albums {
            if members.len() < 2 {
                continue;
            }
            let mean = members
                .iter()
                .map(|&i| wants[i as usize].total)
                .sum::<f64>()
                / members.len() as f64;
            for &i in members {
                let w = &mut wants[i as usize];
                let new = (1.0 - cfg.album_smoothing) * w.total + cfg.album_smoothing * mean;
                w.album = new - w.total;
                w.total = new;
            }
        }
    }

    // ---- options ----
    let mut opts: Vec<Opt> = Vec::with_capacity(n * 6);
    let mut start: Vec<u32> = Vec::with_capacity(n + 1);
    let mut flags: Vec<TrackFlags> = Vec::with_capacity(n);
    for (i, t) in tracks.iter().enumerate() {
        start.push(opts.len() as u32);
        flags.push(build_options(
            t,
            wants[i].total,
            cfg,
            device,
            model,
            &mut opts,
        ));
    }
    start.push(opts.len() as u32);

    // Base state: excluded, or the smallest option for must-includes.
    let mut cur: Vec<u32> = start[..n].to_vec();
    let mut used: u64 = 0;
    let mut must_count = 0usize;
    for i in 0..n {
        if flags[i].must {
            used += opts[start[i] as usize].bytes;
            must_count += 1;
        }
    }
    if used > budget {
        return Err(FitError::MustIncludeTooLarge {
            tracks: must_count,
            required_bytes: used,
            budget_bytes: budget,
        });
    }

    // ---- upper convex hull steps ----
    let mut steps: Vec<Step> = Vec::with_capacity(n * 3);
    let mut hull: Vec<u32> = Vec::with_capacity(8);
    let mut sstart: Vec<u32> = Vec::with_capacity(n + 1);
    for i in 0..n {
        sstart.push(steps.len() as u32);
        let (s, e) = (start[i], start[i + 1]);
        hull.clear();
        hull.push(s);
        for j in s + 1..e {
            let pj = opts[j as usize];
            let last = opts[*hull.last().unwrap() as usize];
            if pj.util <= last.util || pj.bytes == last.bytes {
                continue;
            }
            while hull.len() >= 2 {
                let a = opts[hull[hull.len() - 2] as usize];
                let b = opts[hull[hull.len() - 1] as usize];
                // slope(a,b) <= slope(b,j)  → b is not on the upper hull
                let lhs = (b.util - a.util) * (pj.bytes - b.bytes) as f64;
                let rhs = (pj.util - b.util) * (b.bytes - a.bytes) as f64;
                if lhs <= rhs {
                    hull.pop();
                } else {
                    break;
                }
            }
            hull.push(j);
        }
        for w in hull.windows(2) {
            let (a, b) = (opts[w[0] as usize], opts[w[1] as usize]);
            let dbytes = b.bytes - a.bytes;
            let dutil = b.util - a.util;
            steps.push(Step {
                track: i as u32,
                from: w[0],
                to: w[1],
                dbytes,
                dutil,
                ratio: dutil / dbytes as f64,
                bucket: 0,
            });
        }
    }
    sstart.push(steps.len() as u32);
    assign_buckets(
        &mut steps,
        &sstart,
        &opts,
        &albums,
        &track_album,
        cfg.album_cohesion,
        cfg.album_tier_cohesion,
    );
    // Group order: albums (or single tracks) by mean want, best first.
    let mut gmean = vec![0.0f64; n];
    let mut gid = vec![0u32; n];
    for i in 0..n {
        gmean[i] = wants[i].total;
        gid[i] = (albums.len() + i) as u32;
    }
    for (a, members) in albums.iter().enumerate() {
        let mean = members
            .iter()
            .map(|&m| wants[m as usize].total)
            .sum::<f64>()
            / members.len() as f64;
        for &m in members {
            gmean[m as usize] = mean;
            gid[m as usize] = a as u32;
        }
    }
    // Rank tracks by (group mean want desc, group, track) once, then sort
    // the steps by a packed integer key: bucket desc, track rank, option.
    let mut order: Vec<u32> = (0..n as u32).collect();
    order.sort_unstable_by(|&x, &y| {
        let (x, y) = (x as usize, y as usize);
        gmean[y]
            .total_cmp(&gmean[x])
            .then(gid[x].cmp(&gid[y]))
            .then(x.cmp(&y))
    });
    let mut trank = vec![0u32; n];
    for (r, &t) in order.iter().enumerate() {
        trank[t as usize] = r as u32;
    }
    drop(order);
    steps.sort_unstable_by_key(|s| {
        let b = (i32::MAX as i64 - s.bucket as i64) as u64 as u128;
        (b << 64) | ((trank[s.track as usize] as u128) << 32) | s.from as u128
    });

    // ---- greedy ----
    let mut blocked = vec![false; n];
    let mut taken: Vec<u32> = Vec::with_capacity(steps.len());
    let mut cutoff = 0.0f64;
    let mut cutoff_set = false;
    for (si, s) in steps.iter().enumerate() {
        let t = s.track as usize;
        if blocked[t] || cur[t] != s.from {
            continue;
        }
        if used + s.dbytes <= budget {
            cur[t] = s.to;
            used += s.dbytes;
            taken.push(si as u32);
        } else {
            blocked[t] = true;
            if !cutoff_set {
                cutoff = s.ratio;
                cutoff_set = true;
            }
        }
    }

    // ---- album completion ----
    let is_in = |cur: &[u32], i: usize| opts[cur[i] as usize].tier != Tier::Excluded;
    let elig_v: Vec<bool> = (0..n)
        .map(|i| start[i + 1] - start[i] > 1 || flags[i].must)
        .collect();
    let eligible = |i: usize| elig_v[i];
    let mut locked = vec![false; n];
    let mut complete = vec![false; albums.len()];
    let mut bonus = vec![0.0f64; albums.len()];
    struct Cand {
        album: u32,
        score: f64,
    }
    let mut cands: Vec<Cand> = Vec::new();
    if cfg.album_completion_bonus > 0.0 || cutoff_set {
        for (a, members) in albums.iter().enumerate() {
            let elig: Vec<usize> = members
                .iter()
                .map(|&m| m as usize)
                .filter(|&m| eligible(m))
                .collect();
            if elig.len() < 2 {
                continue;
            }
            bonus[a] = cfg.album_completion_bonus
                * elig
                    .iter()
                    .map(|&i| value::utility_coeffs(cfg, wants[i].total, tracks[i].duration_ms).0)
                    .sum::<f64>();
            let inc = elig.iter().filter(|&&i| is_in(&cur, i)).count();
            if inc == elig.len() {
                complete[a] = true;
                for &i in &elig {
                    locked[i] = true;
                }
            } else if inc > 0 && cutoff_set {
                let mut gain = bonus[a];
                let mut bytes = 0u64;
                for &i in elig.iter().filter(|&&i| !is_in(&cur, i)) {
                    let o = opts[start[i] as usize + 1];
                    gain += o.util;
                    bytes += o.bytes;
                }
                let net = gain - cutoff * bytes as f64;
                if net > 0.0 {
                    cands.push(Cand {
                        album: a as u32,
                        score: net / bytes.max(1) as f64,
                    });
                }
            }
        }
    }
    cands.sort_by(|x, y| y.score.total_cmp(&x.score).then(x.album.cmp(&y.album)));
    let mut active = vec![true; taken.len()];
    let mut cursor = taken.len();
    let mut missing: Vec<usize> = Vec::new();
    let mut popped: Vec<usize> = Vec::new();
    for c in &cands {
        let a = c.album as usize;
        missing.clear();
        let mut inc = 0;
        for &m in &albums[a] {
            let m = m as usize;
            if !eligible(m) {
                continue;
            }
            if is_in(&cur, m) {
                inc += 1;
            } else {
                missing.push(m);
            }
        }
        if inc == 0 || missing.is_empty() {
            continue;
        }
        let mut gain = bonus[a];
        let mut add = 0u64;
        for &m in &missing {
            let o = opts[start[m] as usize + 1];
            gain += o.util;
            add += o.bytes;
            cur[m] = start[m] + 1;
        }
        used += add;
        popped.clear();
        let mut loss = 0.0;
        let mut k = cursor;
        let mut ok = true;
        while used > budget {
            if k == 0 {
                ok = false;
                break;
            }
            k -= 1;
            if !active[k] {
                continue;
            }
            let s = steps[taken[k] as usize];
            let t = s.track as usize;
            if cur[t] != s.to {
                continue;
            }
            if s.from == start[t] && (locked[t] || track_album[t] == a as u32) {
                continue;
            }
            cur[t] = s.from;
            used -= s.dbytes;
            loss += s.dutil;
            active[k] = false;
            popped.push(k);
            if loss >= gain {
                ok = false;
                break;
            }
        }
        if ok && gain > loss {
            cursor = k;
            complete[a] = true;
            for &m in &albums[a] {
                if eligible(m as usize) {
                    locked[m as usize] = true;
                }
            }
            for &m in &missing {
                flags[m].album_completed = true;
            }
        } else {
            for &p in popped.iter().rev() {
                let s = steps[taken[p] as usize];
                cur[s.track as usize] = s.to;
                used += s.dbytes;
                active[p] = true;
            }
            for &m in &missing {
                cur[m] = start[m];
            }
            used -= add;
        }
    }

    // ---- fill the remaining slack ----
    fill(&opts, &start, &mut cur, &mut used, budget);
    let (mut objective, mut albums_complete, mut albums_partial) =
        score(&opts, &cur, &albums, &elig_v, &bonus);

    // ---- incumbent: the device as it is (plus fill) ----
    // The greedy is a heuristic; never propose a plan that is worse (with
    // the stability bonus) than leaving the device alone. This makes
    // re-planning an unchanged library a no-op.
    if tracks.iter().any(|t| t.on_device.is_some()) {
        let mut inc: Vec<u32> = start[..n].to_vec();
        for (i, t) in tracks.iter().enumerate() {
            if let Some(od) = t.on_device {
                if let Some(j) =
                    (start[i]..start[i + 1]).find(|&j| opts[j as usize].tier == od.tier)
                {
                    inc[i] = j;
                }
            }
        }
        let mut inc_used: u64 = inc.iter().map(|&c| opts[c as usize].bytes).sum();
        if inc_used <= budget {
            fill(&opts, &start, &mut inc, &mut inc_used, budget);
            let (obj, ac, ap) = score(&opts, &inc, &albums, &elig_v, &bonus);
            // Rewriting the device costs time: a different plan has to be
            // noticeably better (0.1 % of the objective, a handful of songs)
            // than keeping what is there.
            if obj * (1.0 + CHURN_TOLERANCE) >= objective {
                cur = inc;
                used = inc_used;
                objective = obj;
                albums_complete = ac;
                albums_partial = ap;
                for f in flags.iter_mut() {
                    f.album_completed = false;
                }
            }
        }
    }

    debug_assert!(used <= budget);
    debug_assert_eq!(
        used,
        cur.iter().map(|&c| opts[c as usize].bytes).sum::<u64>()
    );

    Ok(plan::build(
        tracks,
        device,
        budget,
        Internals {
            opts,
            start,
            cur,
            flags,
            wants,
            index,
            device: *device,
        },
        plan::SolveStats {
            used,
            cutoff,
            objective,
            albums_complete,
            albums_partial,
        },
    ))
}
