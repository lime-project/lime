//! Tunable weights of the value model and solver.

use crate::Tier;

/// Ready-made weightings for the settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Preset {
    /// Fit as many songs as possible; quality only once everything fits.
    MostMusic,
    /// Include most of the library, upgrade quality where it is cheap and
    /// for well-liked music.
    #[default]
    Balanced,
    /// Favourites (high rating, many plays) get lossless / high bitrates
    /// first, at the cost of including fewer rarely played songs.
    BestQualityForFavourites,
}

impl Preset {
    pub const ALL: [Preset; 3] = [
        Preset::MostMusic,
        Preset::Balanced,
        Preset::BestQualityForFavourites,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Preset::MostMusic => "Most music",
            Preset::Balanced => "Balanced",
            Preset::BestQualityForFavourites => "Best quality for favourites",
        }
    }
}

/// All weights of the value model and the solver's safety knobs.
///
/// Utility of a track at a tier:
/// `dur_factor · (presence_weight · want + quality_weight · want^favourite_exponent · q(tier))`
/// with `dur_factor = (duration / 4 min)^duration_exponent` (clamped).
#[derive(Debug, Clone, PartialEq)]
pub struct FitConfig {
    /// Current time (unix seconds) for recency and "recently added".
    pub now: i64,

    // ---- want score ----
    /// Rating assumed for unrated tracks (0..1, 0.6 = 3 stars).
    pub unrated_rating: f64,
    /// Want change per star away from 3 stars is `w_rating · 0.5`.
    pub w_rating: f64,
    /// Weight of log-scaled play count (normalised to the library's 90th
    /// percentile of plays, capped at 1.5).
    pub w_plays: f64,
    /// Weight of play recency (exponential decay).
    pub w_recent: f64,
    pub recent_half_life_days: f64,
    /// Boost for unplayed tracks added within `new_window_days` (scaled
    /// down when most of the library is "new", e.g. after an import).
    pub w_new: f64,
    pub new_window_days: f64,
    /// Penalty weight of the skip ratio `skips / (plays + skips + 1)`.
    pub w_skips: f64,
    /// Floor of the want score (so disliked songs still fill empty space).
    pub min_want: f64,
    /// Blend of a track's want towards its album's mean want (0..1).
    pub album_smoothing: f64,
    /// Bonus for a complete album, as a fraction of the album's summed
    /// presence value. Partially included albums do not get it.
    pub album_completion_bonus: f64,
    /// How strongly tracks of an album are included together (0 = each
    /// track on its own value per byte, 1 = the album's aggregate).
    pub album_cohesion: f64,
    /// How strongly tracks of an album change tier together (0 = each
    /// track on its own value per byte, 1 = the album's aggregate).
    pub album_tier_cohesion: f64,
    /// Exponent of the duration factor (0 = every song counts the same,
    /// 1 = value per minute).
    pub duration_exponent: f64,

    // ---- utility ----
    pub presence_weight: f64,
    pub quality_weight: f64,
    /// Quality value grows with `want^favourite_exponent`, so favourites
    /// earn upgrades first.
    pub favourite_exponent: f64,
    /// Perceived quality by AAC-equivalent kbps, sorted by kbps; lossless is
    /// 1.0. Interpolated linearly, extrapolated to 0 at 0 kbps.
    pub quality_curve: Vec<(f64, f64)>,
    /// Multiplier on the quality of a lossy→lossy transcode.
    pub generation_loss: f64,
    /// A lossy source is only transcoded when the result is at least this
    /// fraction smaller than the original.
    pub min_transcode_saving: f64,

    // ---- stability ----
    /// Proportional utility bonus for keeping a track exactly as it is on
    /// the device (avoids re-encoding / re-copying churn).
    pub stability: f64,

    // ---- constraints ----
    /// Lowest tier for every track (relaxed per track when its source
    /// cannot reach it). Balanced and Best quality default to AAC 128; only
    /// Most music goes down to AAC 96.
    pub global_min_tier: Option<Tier>,
    pub global_max_tier: Option<Tier>,
    /// AAC tiers the encoder can produce (96 to 192 by default, the range
    /// the Windows AAC encoder documents). Build the list with
    /// [`FitConfig::with_aac_bitrates`] from the encoder's supported rates.
    pub aac_tiers: Vec<Tier>,

    // ---- safety ----
    /// Margin added to inexact size estimates (0.03 = +3 %).
    pub estimate_margin: f64,
    /// Fraction of the capacity never planned (on top of the reserve).
    pub safety_fraction: f64,
}

impl Default for FitConfig {
    fn default() -> Self {
        Self::preset(Preset::Balanced)
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl FitConfig {
    pub fn preset(p: Preset) -> Self {
        let base = FitConfig {
            now: now_unix(),
            unrated_rating: 0.6,
            w_rating: 1.0,
            w_plays: 0.6,
            w_recent: 0.35,
            recent_half_life_days: 120.0,
            w_new: 0.4,
            new_window_days: 45.0,
            w_skips: 0.6,
            min_want: 0.05,
            album_smoothing: 0.25,
            album_completion_bonus: 0.15,
            album_cohesion: 0.8,
            album_tier_cohesion: 0.85,
            duration_exponent: 0.35,
            presence_weight: 1.0,
            quality_weight: 0.6,
            favourite_exponent: 1.5,
            quality_curve: vec![
                (64.0, 0.30),
                (96.0, 0.55),
                (128.0, 0.74),
                (160.0, 0.85),
                (192.0, 0.91),
                (256.0, 0.95),
                (320.0, 0.97),
            ],
            generation_loss: 0.95,
            min_transcode_saving: 0.15,
            stability: 0.12,
            global_min_tier: Some(Tier::Aac128),
            global_max_tier: None,
            aac_tiers: vec![Tier::Aac96, Tier::Aac128, Tier::Aac160, Tier::Aac192],
            estimate_margin: 0.03,
            safety_fraction: 0.005,
        };
        match p {
            Preset::Balanced => base,
            Preset::MostMusic => FitConfig {
                global_min_tier: None,
                quality_weight: 0.25,
                favourite_exponent: 1.0,
                album_completion_bonus: 0.1,
                album_cohesion: 0.4,
                album_tier_cohesion: 1.0,
                ..base
            },
            Preset::BestQualityForFavourites => FitConfig {
                quality_weight: 3.0,
                favourite_exponent: 3.0,
                // Whole albums enter the device together (favourites are
                // upgraded per track, but nothing is left half-included).
                album_cohesion: 1.0,
                // Quality dominates the utility here, so keeping a file must
                // be worth more for small upgrades not to cause churn.
                stability: 0.3,
                album_tier_cohesion: 0.4,
                quality_curve: vec![
                    (64.0, 0.22),
                    (96.0, 0.45),
                    (128.0, 0.62),
                    (160.0, 0.74),
                    (192.0, 0.82),
                    (256.0, 0.88),
                    (320.0, 0.91),
                ],
                ..base
            },
        }
    }

    /// Only offer the AAC tiers whose bitrate is in `kbps` (e.g.
    /// `lime_encode::aac_bitrates()`).
    pub fn with_aac_bitrates(mut self, kbps: &[u32]) -> Self {
        self.aac_tiers = Tier::AAC
            .into_iter()
            .filter(|t| t.aac_kbps().is_some_and(|k| kbps.contains(&k)))
            .collect();
        self
    }

    /// Same config with a fixed clock (for tests and reproducible plans).
    pub fn at(mut self, now: i64) -> Self {
        self.now = now;
        self
    }
}
