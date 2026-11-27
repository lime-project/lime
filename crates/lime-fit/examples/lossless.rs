//! All-lossless library fit: `cargo run --release -p lime-fit --example lossless [n]`
use lime_fit::*;

fn main() {
    let now = 1_790_000_000;
    let n: usize = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10_000);
    let mut lib = synth::library(n, 7, now);
    let mut rng = synth::Rng::new(99);
    for t in &mut lib {
        // 85% CD-quality FLAC, 15% hi-res 24/96 FLAC.
        let hires = rng.f64() < 0.15;
        let kbps = if hires { 2_200 + rng.range(0, 900) as u32 } else { 750 + rng.range(0, 300) as u32 };
        t.format.codec = Codec::Flac;
        t.format.bitrate_kbps = kbps;
        t.format.sample_rate = if hires { 96_000 } else { 44_100 };
        t.format.bit_depth = if hires { 24 } else { 16 };
        t.source_bytes = kbps as u64 * 125 * t.duration_ms / 1000 + 20_000;
    }
    let total: u64 = lib.iter().map(|t| t.source_bytes).sum();
    let hours: f64 = lib.iter().map(|t| t.duration_ms as f64).sum::<f64>() / 3.6e6;
    println!("{n} lossless songs, {:.0} GB of FLAC, {hours:.0} h\n", total as f64 / 1e9);
    let model = DefaultSizeModel::default();
    for preset in [Preset::Balanced, Preset::BestQualityForFavourites, Preset::MostMusic] {
        println!("=== {} ===", preset.label());
        for gb in [8u64, 16, 32, 64, 120, 160] {
            let cfg = FitConfig::preset(preset).at(now);
            let dev = DeviceProfile::ipod_classic(gb * 1_000_000_000);
            let plan = fit(&lib, &dev, &cfg, &model).expect("fit");
            if std::env::var_os("FULL").is_some() {
                println!("--- {gb} GB ---\n{}", plan.summary);
                continue;
            }
            let s = &plan.summary;
            let tiers: Vec<String> = s
                .tiers
                .iter()
                .filter(|t| t.tracks > 0)
                .map(|t| format!("{} {}", t.tier.label(), t.tracks))
                .collect();
            println!(
                "{gb:>4} GB: {:>5} songs ({:>5.1}%) | albums {} complete / {} partial | {}",
                s.songs,
                100.0 * s.songs as f64 / s.library_songs as f64,
                s.albums_complete,
                s.albums_partial,
                tiers.join(", ")
            );
        }
    }
}
