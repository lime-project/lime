//! 150k-track synthetic benchmark: `cargo run --release -p lime-fit --example bench`
use std::time::Instant;

use lime_fit::*;

fn main() {
    let now = 1_790_000_000;
    let n: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(150_000);
    let t0 = Instant::now();
    let lib = synth::library(n, 42, now);
    println!("generated {n} tracks in {:?}", t0.elapsed());
    let model = DefaultSizeModel::default();
    for gb in [16u64, 80, 160, 1000] {
        for preset in Preset::ALL {
            let cfg = FitConfig::preset(preset).at(now);
            let dev = DeviceProfile::ipod_classic(gb * 1_000_000_000);
            let t = Instant::now();
            let plan = fit(&lib, &dev, &cfg, &model).expect("fit");
            let el = t.elapsed();
            let s = &plan.summary;
            println!(
                "{gb:>5} GB {:<28} {:>8.1} ms  songs {:>6}/{}  used {}  albums {}+{} partial",
                preset.label(),
                el.as_secs_f64() * 1000.0,
                s.songs,
                s.library_songs,
                fmt_bytes(s.used_bytes),
                s.albums_complete,
                s.albums_partial
            );
        }
    }
    // Re-plan with everything on the device (the steady-state sync case).
    let cfg = FitConfig::default().at(now);
    let dev = DeviceProfile::ipod_classic(80_000_000_000);
    let plan = fit(&lib, &dev, &cfg, &model).unwrap();
    let mut lib2 = lib.clone();
    for (t, it) in lib2.iter_mut().zip(&plan.items) {
        if it.tier != Tier::Excluded {
            t.on_device = Some(OnDevice {
                tier: it.tier,
                bytes: it.estimated_bytes,
            });
        }
    }
    let t = Instant::now();
    let plan2 = fit(&lib2, &dev, &cfg, &model).unwrap();
    println!(
        "re-plan with device state: {:.1} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );
    println!("{}", plan2.summary);
}
