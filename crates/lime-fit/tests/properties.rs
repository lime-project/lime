//! Property-style tests of the fit planner over random synthetic libraries.

use std::time::Instant;

use lime_fit::synth::{self, Rng};
use lime_fit::*;

const NOW: i64 = 1_790_000_000;
const GB: u64 = 1_000_000_000;

fn cfg(p: Preset) -> FitConfig {
    FitConfig::preset(p).at(NOW)
}

fn model() -> DefaultSizeModel {
    DefaultSizeModel::default()
}

/// Library size in bytes at its smallest tier, roughly (AAC 96).
fn approx_min_bytes(lib: &[TrackInput]) -> u64 {
    lib.iter().map(|t| t.duration_ms * 12).sum()
}

/// Random constraints and device state on a library.
fn decorate(lib: &mut [TrackInput], rng: &mut Rng) {
    for t in lib.iter_mut() {
        let r = rng.f64();
        if r < 0.02 {
            t.constraints.excluded = true;
        } else if r < 0.04 {
            t.constraints.must_include = true;
        } else if r < 0.06 {
            t.constraints.max_tier = Some(Tier::Aac160);
        } else if r < 0.08 {
            t.constraints.min_tier = Some(Tier::Aac192);
        }
        if rng.f64() < 0.1 {
            let tier = Tier::ALL[rng.range(1, 7) as usize];
            t.on_device = Some(OnDevice {
                tier,
                bytes: t.duration_ms * (10 + rng.range(0, 100)),
            });
        }
    }
}

fn check_plan(lib: &[TrackInput], plan: &Plan) {
    let s = &plan.summary;
    assert!(
        s.used_bytes <= s.budget_bytes,
        "used {} > budget {}",
        s.used_bytes,
        s.budget_bytes
    );
    assert!(s.budget_bytes <= s.capacity_bytes);
    let sum: u64 = plan.items.iter().map(|i| i.bytes).sum();
    assert_eq!(sum, s.used_bytes);
    assert_eq!(plan.items.len(), lib.len());
    for (t, it) in lib.iter().zip(&plan.items) {
        assert_eq!(t.id, it.id);
        if t.constraints.excluded {
            assert_eq!(
                it.tier,
                Tier::Excluded,
                "user-excluded track {} planned",
                t.id
            );
        }
        if t.constraints.must_include
            && !t.constraints.excluded
            && it.reason.limit != Limit::Unsupported
        {
            assert_ne!(
                it.tier,
                Tier::Excluded,
                "must-include track {} missing",
                t.id
            );
        }
        if t.constraints.max_tier == Some(Tier::Aac160) {
            assert!(
                matches!(
                    it.tier,
                    Tier::Excluded | Tier::Aac96 | Tier::Aac128 | Tier::Aac160
                ) || (it.tier == Tier::Original
                    && !t.format.codec.is_lossless()
                    && (t.format.bitrate_kbps as f64)
                        * if t.format.codec == Codec::Mp3 {
                            0.8
                        } else {
                            1.0
                        }
                        < 176.0),
                "max tier violated: {:?} for {:?}",
                it.tier,
                t.format
            );
        }
        // Lossy sources are never encoded above their own bitrate class.
        if !t.format.codec.is_lossless() {
            if let Some(k) = it.tier.aac_kbps() {
                let eq = t.format.bitrate_kbps as f64
                    * if t.format.codec == Codec::Opus {
                        1.35
                    } else {
                        1.0
                    };
                assert!(
                    k as f64 <= (eq * 1.1).max(96.0),
                    "upscaled {:?} to {k}",
                    t.format
                );
            }
            assert_ne!(it.tier, Tier::Alac);
        }
        if it.tier == Tier::Original {
            assert!(DeviceProfile::ipod_classic(1).can_play_original(&t.format));
        }
        assert!(plan.explain_at(it.id, NOW).is_some_and(|e| !e.is_empty()));
    }
}

#[test]
fn capacity_is_never_exceeded() {
    for seed in 0..24u64 {
        let mut rng = Rng::new(seed + 100);
        let n = 200 + rng.range(0, 1500) as usize;
        let mut lib = synth::library(n, seed, NOW);
        decorate(&mut lib, &mut rng);
        let total = approx_min_bytes(&lib);
        for frac in [0.05, 0.3, 0.8, 1.5, 4.0, 20.0] {
            let cap = (total as f64 * frac) as u64 + 50_000_000;
            let preset = Preset::ALL[(seed % 3) as usize];
            let dev = DeviceProfile::ipod_classic(cap);
            match fit(&lib, &dev, &cfg(preset), &model()) {
                Ok(plan) => check_plan(&lib, &plan),
                Err(FitError::MustIncludeTooLarge {
                    required_bytes,
                    budget_bytes,
                    ..
                }) => {
                    assert!(required_bytes > budget_bytes);
                }
                Err(e) => panic!("{e}"),
            }
        }
    }
}

#[test]
fn more_capacity_never_lowers_utility() {
    let mut worst = 0.0f64;
    for seed in 0..12u64 {
        let lib = synth::library(800, seed, NOW);
        let total = approx_min_bytes(&lib);
        for preset in Preset::ALL {
            let mut prev = f64::NEG_INFINITY;
            let mut prev_songs = 0;
            for step in 1..=40 {
                let cap = total * step / 8 + 10_000_000;
                let plan = fit(
                    &lib,
                    &DeviceProfile::ipod_classic(cap),
                    &cfg(preset),
                    &model(),
                )
                .unwrap();
                let obj = plan.summary.objective;
                if obj < prev {
                    worst = worst.max((prev - obj) / prev);
                }
                assert!(
                    obj >= prev * (1.0 - 1e-3),
                    "seed {seed} {preset:?}: utility fell from {prev} to {obj} at cap {cap}"
                );
                if preset == Preset::MostMusic {
                    assert!(plan.summary.songs + 2 >= prev_songs);
                }
                prev = prev.max(obj);
                prev_songs = plan.summary.songs;
            }
        }
    }
    println!("worst relative utility dip: {worst:.2e}");
}

#[test]
fn must_includes_are_present_or_a_clear_error() {
    let mut lib = synth::library(1000, 7, NOW);
    for t in lib.iter_mut().step_by(10) {
        t.constraints.must_include = true;
    }
    let need: u64 = approx_min_bytes(&lib) / 10;
    let plan = fit(
        &lib,
        &DeviceProfile::ipod_classic(need * 3),
        &cfg(Preset::Balanced),
        &model(),
    )
    .unwrap();
    for (t, it) in lib.iter().zip(&plan.items) {
        if t.constraints.must_include {
            assert_ne!(it.tier, Tier::Excluded);
            assert!(it.reason.must_include);
        }
    }
    check_plan(&lib, &plan);
    let err = fit(
        &lib,
        &DeviceProfile::ipod_classic(need / 3),
        &cfg(Preset::Balanced),
        &model(),
    )
    .unwrap_err();
    match &err {
        FitError::MustIncludeTooLarge {
            tracks,
            required_bytes,
            budget_bytes,
        } => {
            assert_eq!(*tracks, 100);
            assert!(required_bytes > budget_bytes);
        }
        e => panic!("unexpected {e}"),
    }
    assert!(err.to_string().contains("must be included"));
}

#[test]
fn replanning_the_synced_state_changes_nothing() {
    for preset in Preset::ALL {
        let lib = synth::library(3000, 11, NOW);
        let dev = DeviceProfile::ipod_classic(approx_min_bytes(&lib));
        let plan = fit(&lib, &dev, &cfg(preset), &model()).unwrap();
        // Files came out exactly as large as reserved: nothing to do.
        let mut same = lib.clone();
        for (t, it) in same.iter_mut().zip(&plan.items) {
            if it.tier != Tier::Excluded {
                t.on_device = Some(OnDevice {
                    tier: it.tier,
                    bytes: it.bytes - dev.per_file_overhead_bytes,
                });
            }
        }
        let again = fit(&same, &dev, &cfg(preset), &model()).unwrap();
        let c = again.summary.changes;
        assert_eq!(
            (c.copy, c.encode, c.replace, c.remove),
            (0, 0, 0, 0),
            "{preset:?}: {}",
            again.summary
        );
        // Files came out at the raw estimate (smaller than reserved): the
        // freed margin may add songs, but nothing on the device changes.
        let mut smaller = lib.clone();
        for (t, it) in smaller.iter_mut().zip(&plan.items) {
            if it.tier != Tier::Excluded {
                t.on_device = Some(OnDevice {
                    tier: it.tier,
                    bytes: it.estimated_bytes,
                });
            }
        }
        let again = fit(&smaller, &dev, &cfg(preset), &model()).unwrap();
        let c = again.summary.changes;
        assert_eq!(
            (c.replace, c.remove),
            (0, 0),
            "{preset:?}: {}",
            again.summary
        );
        assert_eq!(c.unchanged, plan.summary.songs);
    }
}

#[test]
fn small_library_changes_give_small_diffs() {
    let mut lib = synth::library(5000, 3, NOW);
    let dev = DeviceProfile::ipod_classic(approx_min_bytes(&lib) / 2);
    let c = cfg(Preset::Balanced);
    let plan = fit(&lib, &dev, &c, &model()).unwrap();
    for (t, it) in lib.iter_mut().zip(&plan.items) {
        if it.tier != Tier::Excluded {
            t.on_device = Some(OnDevice {
                tier: it.tier,
                bytes: it.estimated_bytes,
            });
        }
    }
    let on_device = plan.summary.songs;
    // 1 % new tracks, 1 % with new plays / ratings.
    let mut rng = Rng::new(99);
    let extra = synth::library(50, 1234, NOW);
    for (k, mut t) in extra.into_iter().enumerate() {
        t.id = 1_000_000 + k as i64;
        t.album_key = Some(9_999_999);
        t.date_added = NOW - 86_400;
        lib.push(t);
    }
    for _ in 0..50 {
        let i = rng.range(0, 5000) as usize;
        lib[i].play_count += 5;
        lib[i].last_played = Some(NOW - 3600);
        lib[i].rating = 80;
    }
    let again = fit(&lib, &dev, &c, &model()).unwrap();
    let ch = again.summary.changes;
    let churn = ch.replace + ch.remove;
    println!("{}\nchurn {churn} of {on_device}", again.summary);
    assert!(
        (churn as f64) < on_device as f64 * 0.05,
        "too much churn: {churn} of {on_device}"
    );
}

#[test]
fn source_rules() {
    let t = |id, codec, kbps, sr, depth| TrackInput {
        id,
        duration_ms: 240_000,
        source_bytes: kbps as u64 * 125 * 240,
        format: SourceFormat {
            codec,
            bitrate_kbps: kbps,
            sample_rate: sr,
            bit_depth: depth,
            channels: 2,
        },
        ..Default::default()
    };
    let lib = vec![
        t(1, Codec::Mp3, 128, 44_100, 0),
        t(2, Codec::Flac, 2600, 96_000, 24),
        t(3, Codec::Opus, 96, 48_000, 0),
        t(4, Codec::Wav, 1411, 44_100, 16),
        t(5, Codec::Flac, 900, 44_100, 16),
        t(6, Codec::Alac, 900, 44_100, 16),
        t(7, Codec::Vorbis, 0, 44_100, 0),
    ];
    let plan = fit(
        &lib,
        &DeviceProfile::ipod_classic(10 * GB),
        &cfg(Preset::Balanced),
        &model(),
    )
    .unwrap();
    assert_eq!(plan.tier_of(1), Some(Tier::Original)); // never upscaled
    assert_eq!(plan.tier_of(2), Some(Tier::Alac)); // hi-res is not playable as is
    assert_eq!(plan.tier_of(3), Some(Tier::Aac128)); // Opus 96 ≈ AAC 130
    assert_eq!(plan.tier_of(4), Some(Tier::Alac)); // smaller than the WAV, same quality
    assert_eq!(plan.tier_of(5), Some(Tier::Alac));
    assert_eq!(plan.tier_of(6), Some(Tier::Original));
    assert_eq!(plan.tier_of(7), Some(Tier::Aac96)); // unknown bitrate and size: lowest tier only
    let e = plan.explain_at(1, NOW).unwrap();
    assert!(e.contains("lossy"), "{e}");

    // Max tier: no lossless.
    let mut c = cfg(Preset::Balanced);
    c.global_max_tier = Some(Tier::Aac192);
    let plan = fit(&lib, &DeviceProfile::ipod_classic(10 * GB), &c, &model()).unwrap();
    assert_eq!(plan.tier_of(5), Some(Tier::Aac192));
    assert_eq!(plan.item(5).unwrap().reason.limit, Limit::CappedByMaxTier);
    assert_eq!(plan.tier_of(6), Some(Tier::Aac192));
}

#[test]
fn errors_and_edge_cases() {
    let lib = synth::library(10, 1, NOW);
    let mut dup = lib.clone();
    dup.push(lib[0].clone());
    assert_eq!(
        fit(
            &dup,
            &DeviceProfile::ipod_classic(GB),
            &cfg(Preset::Balanced),
            &model()
        )
        .unwrap_err(),
        FitError::DuplicateTrack(lib[0].id)
    );
    // Zero capacity: everything dropped, nothing over budget.
    let plan = fit(
        &lib,
        &DeviceProfile::ipod_classic(0),
        &cfg(Preset::Balanced),
        &model(),
    )
    .unwrap();
    assert_eq!(plan.summary.songs, 0);
    assert_eq!(plan.summary.dropped, 10);
    // Empty library.
    let plan = fit(
        &[],
        &DeviceProfile::ipod_classic(GB),
        &cfg(Preset::Balanced),
        &model(),
    )
    .unwrap();
    assert_eq!(plan.summary.songs, 0);
    // Unsupported track (unknown codec, no duration).
    let odd = vec![TrackInput {
        id: 5,
        ..Default::default()
    }];
    let plan = fit(
        &odd,
        &DeviceProfile::ipod_classic(GB),
        &cfg(Preset::Balanced),
        &model(),
    )
    .unwrap();
    assert_eq!(plan.item(5).unwrap().reason.limit, Limit::Unsupported);
    // Closure size model.
    let flat = |t: &TrackInput, tier: Tier, d: &DeviceProfile| match tier {
        Tier::Alac | Tier::Original => DefaultSizeModel::default().estimate(t, tier, d),
        _ => tier
            .aac_kbps()
            .map(|k| SizeEstimate::approx(k as u64 * t.duration_ms / 8)),
    };
    let plan = fit(
        &lib,
        &DeviceProfile::ipod_classic(GB),
        &cfg(Preset::Balanced),
        &flat,
    )
    .unwrap();
    check_plan(&lib, &plan);
}

#[test]
fn sync_session_never_overflows() {
    for seed in 0..6u64 {
        let mut rng = Rng::new(seed);
        let mut lib = synth::library(2000, seed, NOW);
        if seed % 2 == 0 {
            for t in lib.iter_mut().step_by(25) {
                t.constraints.must_include = true;
            }
        }
        let dev = DeviceProfile::ipod_classic(approx_min_bytes(&lib) / 3);
        let plan = fit(&lib, &dev, &cfg(Preset::Balanced), &model()).unwrap();
        let mut s = plan.session();
        let budget = s.budget_bytes();
        let hard = dev.capacity_bytes - dev.reserve_bytes;
        let mut soft = 0;
        let mut queue: Vec<TrackId> = plan.transfers().iter().map(|i| i.id).collect();
        let mut written: u64 = 0;
        let mut retries = 0;
        let mut dropped = 0;
        let mut downgrades = 0;
        while let Some(id) = queue.first().copied() {
            if !s.is_pending(id) {
                queue.remove(0);
                continue;
            }
            let tier = s.tier(id).unwrap();
            let est = plan.item(id).unwrap().estimated_bytes as f64;
            // Encodes come out between -10 % and +25 % of the estimate.
            let factor = if tier == plan.tier_of(id).unwrap() {
                0.9 + rng.f64() * 0.35
            } else {
                0.6
            };
            let actual = (est * factor) as u64;
            match s.report_done(id, actual) {
                Outcome::Accepted { downgraded } => {
                    downgrades += downgraded.len();
                    written += actual;
                    queue.remove(0);
                }
                Outcome::RetryAt { downgraded, .. } => {
                    downgrades += downgraded.len();
                    retries += 1;
                }
                Outcome::Drop { downgraded } => {
                    downgrades += downgraded.len();
                    dropped += 1;
                    queue.remove(0);
                }
            }
            assert!(
                s.committed_bytes() <= hard,
                "overflow: {} > {hard}",
                s.committed_bytes()
            );
            if s.committed_bytes() > budget {
                soft += 1;
            }
            if rng.f64() < 0.05 {
                s.absorb_slack();
                assert!(s.committed_bytes() <= hard);
            }
        }
        assert_eq!(s.pending_count(), 0);
        assert!(written <= hard);
        println!(
            "seed {seed}: {} transfers, retries {retries}, dropped {dropped}, downgrades {downgrades}, over budget (in safety margin) {soft}, free {}",
            plan.transfers().len(),
            fmt_bytes(s.expected_free_bytes())
        );
    }
}

#[test]
fn benchmark_150k() {
    let lib = synth::library(150_000, 42, NOW);
    let dev = DeviceProfile::ipod_classic(160 * GB);
    let t = Instant::now();
    let plan = fit(&lib, &dev, &cfg(Preset::Balanced), &model()).unwrap();
    let el = t.elapsed();
    println!("150k tracks planned in {el:?}\n{}", plan.summary);
    assert!(plan.summary.used_bytes <= plan.summary.budget_bytes);
    if !cfg!(debug_assertions) {
        assert!(el.as_secs_f64() < 1.0, "too slow: {el:?}");
    }
}
