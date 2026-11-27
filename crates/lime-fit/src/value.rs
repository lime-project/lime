//! The value model: how much the user wants a track, and how much a tier's
//! quality is worth.

use crate::{FitConfig, TrackInput};

const DAY: f64 = 86_400.0;

/// Components of a track's want score (all already weighted; `total` is
/// their sum after flooring and album smoothing).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WantBreakdown {
    /// Rating contribution (negative for 1–2 stars).
    pub rating: f64,
    pub plays: f64,
    pub recency: f64,
    pub new: f64,
    /// Skip penalty (subtracted, shown positive).
    pub skips: f64,
    /// Change from blending towards the album mean.
    pub album: f64,
    pub total: f64,
}

pub(crate) struct LibraryStats {
    play_ref: f64,
    new_scale: f64,
}

pub(crate) fn library_stats(tracks: &[TrackInput], cfg: &FitConfig) -> LibraryStats {
    let mut plays: Vec<u32> = tracks
        .iter()
        .map(|t| t.play_count)
        .filter(|&p| p > 0)
        .collect();
    let play_ref = if plays.is_empty() {
        1.0
    } else {
        let k = (plays.len() * 9) / 10;
        let k = k.min(plays.len() - 1);
        let (_, v, _) = plays.select_nth_unstable(k);
        (*v as f64).max(1.0)
    };
    let window = cfg.new_window_days * DAY;
    let new = tracks
        .iter()
        .filter(|t| t.play_count == 0 && ((cfg.now - t.date_added) as f64) < window)
        .count();
    let frac = if tracks.is_empty() {
        0.0
    } else {
        new as f64 / tracks.len() as f64
    };
    LibraryStats {
        play_ref,
        new_scale: (2.0 * (1.0 - frac)).clamp(0.0, 1.0),
    }
}

/// Want score before album smoothing.
pub(crate) fn want(t: &TrackInput, cfg: &FitConfig, st: &LibraryStats) -> WantBreakdown {
    let r = if t.rating > 0 {
        (t.rating.min(100) as f64) / 100.0
    } else {
        cfg.unrated_rating
    };
    let rating = cfg.w_rating * 2.5 * (r - 0.6);
    let plays = if t.play_count > 0 {
        cfg.w_plays * ((1.0 + t.play_count as f64).ln() / (1.0 + st.play_ref).ln()).min(1.5)
    } else {
        0.0
    };
    let recency = match t.last_played {
        Some(lp) if t.play_count > 0 || lp > 0 => {
            let age = ((cfg.now - lp) as f64 / DAY).max(0.0);
            cfg.w_recent
                * (-age * std::f64::consts::LN_2 / cfg.recent_half_life_days.max(1.0)).exp()
        }
        _ => 0.0,
    };
    let age_added = ((cfg.now - t.date_added) as f64 / DAY).max(0.0);
    let new = if t.play_count == 0 && age_added < cfg.new_window_days {
        cfg.w_new * st.new_scale * (1.0 - age_added / cfg.new_window_days.max(1.0))
    } else {
        0.0
    };
    let skips = if t.skip_count > 0 {
        cfg.w_skips * t.skip_count as f64 / (t.play_count as f64 + t.skip_count as f64 + 1.0)
    } else {
        0.0
    };
    let total = (1.0 + rating + plays + recency + new - skips).max(cfg.min_want);
    WantBreakdown {
        rating,
        plays,
        recency,
        new,
        skips,
        album: 0.0,
        total,
    }
}

/// Perceived quality (0..1) of lossy audio at `kbps` AAC-equivalent.
pub(crate) fn lossy_quality(cfg: &FitConfig, kbps: f64) -> f64 {
    let c = &cfg.quality_curve;
    if c.is_empty() {
        return (kbps / 256.0).clamp(0.0, 0.97);
    }
    if kbps <= c[0].0 {
        return (c[0].1 * kbps / c[0].0).max(0.0);
    }
    for w in c.windows(2) {
        let ((x0, y0), (x1, y1)) = (w[0], w[1]);
        if kbps <= x1 {
            return y0 + (y1 - y0) * (kbps - x0) / (x1 - x0);
        }
    }
    c[c.len() - 1].1.min(0.99)
}

/// `(presence factor, quality factor)` of a track so that
/// `utility = a + b · quality`.
///
/// Presence scales with `duration^duration_exponent` (a song is a song),
/// quality linearly with duration (you hear it for the whole track). The
/// latter makes the value per byte of an upgrade independent of the track's
/// length, so songs of equal want get the same tier.
pub(crate) fn utility_coeffs(cfg: &FitConfig, want: f64, duration_ms: u64) -> (f64, f64) {
    let rel = (duration_ms as f64 / 240_000.0).clamp(0.1, 4.0);
    (
        rel.max(0.25).powf(cfg.duration_exponent) * cfg.presence_weight * want,
        rel * cfg.quality_weight * want.powf(cfg.favourite_exponent),
    )
}
