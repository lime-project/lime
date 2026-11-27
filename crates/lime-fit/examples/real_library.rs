//! Plans the real Lime library (opened READ-ONLY) for several iPod sizes:
//! `cargo run --release -p lime-fit --example real_library [path/to/library.db] [preset]`
//! preset: most | balanced | favourites (default: all three).
use std::time::Instant;

use lime_fit::*;
use rusqlite::{Connection, OpenFlags};

fn load(path: &str) -> rusqlite::Result<Vec<(TrackInput, String)>> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    let mut st = conn.prepare(
        "SELECT id, size, duration_ms, codec, bitrate, sample_rate, bit_depth, channels,
                rating, play_count, skip_count, last_played, date_added,
                COALESCE(NULLIF(album_artist,''), artist, ''), COALESCE(album, ''),
                COALESCE(artist,'') || ' - ' || COALESCE(title,'')
         FROM tracks WHERE checked != 0",
    )?;
    let rows = st.query_map([], |r| {
        let codec: Option<String> = r.get(3)?;
        let bitrate: Option<i64> = r.get(4)?;
        let depth: Option<i64> = r.get(6)?;
        let bitrate = bitrate.unwrap_or(0).max(0) as u32;
        let depth = depth.unwrap_or(0).clamp(0, 64) as u8;
        let aa: String = r.get(13)?;
        let album: String = r.get(14)?;
        Ok((
            TrackInput {
                id: r.get(0)?,
                source_bytes: r.get::<_, i64>(1)?.max(0) as u64,
                duration_ms: r.get::<_, i64>(2)?.max(0) as u64,
                format: SourceFormat {
                    codec: Codec::from_name(codec.as_deref().unwrap_or(""), depth, bitrate),
                    bitrate_kbps: bitrate,
                    sample_rate: r.get::<_, Option<i64>>(5)?.unwrap_or(0).max(0) as u32,
                    bit_depth: depth,
                    channels: r.get::<_, Option<i64>>(7)?.unwrap_or(0).clamp(0, 255) as u8,
                },
                rating: r.get::<_, i64>(8)?.clamp(0, 100) as u8,
                play_count: r.get::<_, i64>(9)?.max(0) as u32,
                skip_count: r.get::<_, i64>(10)?.max(0) as u32,
                last_played: r.get(11)?,
                date_added: r.get(12)?,
                album_key: album_key(&aa, &album),
                on_device: None,
                constraints: TrackConstraints::default(),
            },
            r.get::<_, String>(15)?,
        ))
    })?;
    rows.collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .filter(|a| !a.is_empty() && a != "-")
        .unwrap_or_else(|| {
            format!(
                r"{}\Lime\library.db",
                std::env::var("APPDATA").unwrap_or_default()
            )
        });
    let presets: Vec<Preset> = match args.next().as_deref() {
        Some("most") => vec![Preset::MostMusic],
        Some("balanced") => vec![Preset::Balanced],
        Some("favourites") => vec![Preset::BestQualityForFavourites],
        _ => Preset::ALL.to_vec(),
    };
    let t = Instant::now();
    let rows = load(&path).expect("read library (read-only)");
    let tracks: Vec<TrackInput> = rows.iter().map(|r| r.0.clone()).collect();
    println!(
        "{} tracks loaded read-only from {path} in {:?}",
        tracks.len(),
        t.elapsed()
    );
    let model = DefaultSizeModel::default();
    for preset in presets {
        println!("\n===== {} =====", preset.label());
        let cfg = FitConfig::preset(preset);
        for gb in [8u64, 16, 32, 80, 160] {
            // Marketing GB; ~1.5 % goes to the firmware partition / FAT.
            let mut dev = DeviceProfile::ipod_classic(gb * 985_000_000);
            dev.reserve_bytes = 128_000_000;
            let t = Instant::now();
            match fit(&tracks, &dev, &cfg, &model) {
                Ok(plan) => {
                    println!(
                        "\n--- {gb} GB iPod ({:.1} ms) ---",
                        t.elapsed().as_secs_f64() * 1000.0
                    );
                    println!("{}", plan.summary);
                    // Albums whose included tracks are not all at one tier.
                    let mut tiers: std::collections::HashMap<u64, std::collections::HashSet<Tier>> =
                        Default::default();
                    for (it, t) in plan.items.iter().zip(&tracks) {
                        if let (Some(k), true) = (t.album_key, it.tier != Tier::Excluded) {
                            tiers.entry(k).or_default().insert(it.tier);
                        }
                    }
                    println!(
                        "Albums with mixed tiers: {} of {}",
                        tiers.values().filter(|s| s.len() > 1).count(),
                        tiers.len()
                    );
                    // A few explanations: the first 2 tracks at the two most common tiers and a dropped one.
                    let mut shown = std::collections::HashSet::new();
                    for (it, row) in plan.items.iter().zip(&rows) {
                        if shown.insert(it.tier) && shown.len() <= 4 {
                            println!(
                                "  e.g. {}: {}",
                                row.1,
                                plan.explain(it.id).unwrap_or_default()
                            );
                        }
                    }
                }
                Err(e) => println!("\n--- {gb} GB: {e}"),
            }
        }
    }
}
