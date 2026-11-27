//! Developer tool (never shipped): dry run of the fit planner for a sync
//! target, with per-track explanations. Nothing is written.
//!
//! ```text
//! cargo run -p lime-ops --example sync_plan --release -- TARGET [--db PATH]
//!     [--preset most|balanced|favourites] [--min-tier T] [--max-tier T]
//!     [--capacity GB] [--reserve MB] [--include-unchecked]
//!     [--explain] [--explain-id ID]... [--cache DIR]
//! ```
//!
//! TARGET is an iPod root (has iPod_Control), "ipod" (the first detected
//! iPod) or a folder. `--db` defaults to Lime's library database.

use lime_db::Db;
use lime_ops::fit;
use std::path::PathBuf;
use std::time::Instant;

type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

const VALUE_FLAGS: &[&str] = &["--db", "--preset", "--min-tier", "--max-tier", "--capacity", "--reserve", "--explain-id", "--cache"];

struct Args {
    pos: Vec<String>,
    vals: Vec<(String, String)>,
    flags: Vec<String>,
}

impl Args {
    fn parse() -> Res<Args> {
        let mut a = Args { pos: Vec::new(), vals: Vec::new(), flags: Vec::new() };
        let mut it = std::env::args().skip(1);
        while let Some(s) = it.next() {
            if VALUE_FLAGS.contains(&s.as_str()) {
                let v = it.next().ok_or_else(|| format!("{s} needs a value"))?;
                a.vals.push((s, v));
            } else if s.starts_with("--") {
                a.flags.push(s);
            } else {
                a.pos.push(s);
            }
        }
        Ok(a)
    }
    fn val(&self, k: &str) -> Option<&str> {
        self.vals.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }
    fn on(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
    fn ids(&self, k: &str) -> Res<Vec<i64>> {
        self.vals.iter().filter(|(n, _)| n == k).map(|(_, v)| v.parse().map_err(|_| format!("{k}: bad id {v:?}").into())).collect()
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Res {
    let a = Args::parse()?;
    let target = a.pos.first().ok_or("usage: sync_plan TARGET [options] (iPod root, \"ipod\" or folder)")?;
    let target = if target.eq_ignore_ascii_case("ipod") {
        lime_ipod::detect_devices().into_iter().next().ok_or("no iPod found")?.root
    } else {
        PathBuf::from(target)
    };
    let db_path = match a.val("--db") {
        Some(p) => PathBuf::from(p),
        None => Db::default_path().ok_or("no %APPDATA%")?,
    };
    let db = Db::open(&db_path)?;
    let t = Instant::now();
    let prep = fit::prepare(&db, &target)?;
    let lib = fit::load_library(&db)?;
    let state = prep.state().clone();
    let settings = settings(&db, &state.key, &a)?;
    eprintln!("read {} library tracks and the target in {:.2}s", lib.tracks.len(), t.elapsed().as_secs_f64());
    let (_, encode, _) = state.setup(&settings);
    let mut model = fit::EncodeSizeModel::new(&lib, &encode);
    let t = Instant::now();
    let mut fp = fit::plan(&lib, &state, &settings, &mut model)?;
    // Exact sizes for encodes already in the transcode cache, then re-plan.
    let cache = match a.val("--cache") {
        Some(d) => lime_encode::TranscodeCache::open(d, 20_000_000_000)?,
        None => fit::default_cache()?,
    };
    let probe: Vec<(i64, lime_fit::Tier)> = fp.plan.transfers().iter().map(|i| (i.id, i.tier)).collect();
    if model.probe_cache(&cache, probe) > 0 {
        fp = fit::plan(&lib, &state, &settings, &mut model)?;
    }
    let gb = lime_fit::fmt_bytes;
    println!("{} ({}): preset {}, planned in {:.0} ms", state.name, if prep.is_ipod() { "iPod" } else { "folder" }, settings.preset().label(), t.elapsed().as_secs_f64() * 1000.0);
    println!(
        "volume {} total, {} free; Lime music on it now {}; other data {}; planning with {} (reserve {}, artwork {})",
        gb(state.total_bytes),
        gb(state.free_bytes),
        gb(state.managed_bytes()),
        gb(state.other_bytes()),
        gb(fp.device.capacity_bytes),
        gb(fp.device.reserve_bytes - fp.art_reserve),
        gb(fp.art_reserve)
    );
    println!("{}", fp.plan.summary);
    println!("{}", fit::describe_plan(&fp));
    let mut ids = a.ids("--explain-id")?;
    if a.on("--explain") {
        ids.extend(fp.plan.items.iter().filter(|i| i.action != lime_fit::Action::Skip || i.tier == lime_fit::Tier::Excluded).map(|i| i.id));
    }
    for id in ids {
        let (Some(it), Some(t)) = (fp.plan.item(id), lib.get(id)) else {
            println!("  {id}: not a library track");
            continue;
        };
        println!("  [{:>6}] {:<10} {:<22} {}\n           {}", id, it.tier.label(), format!("{:?}", it.action), t.label, fp.plan.explain(id).unwrap_or_default());
    }
    for r in &fit::removal_preview(&prep, &fp) {
        println!("  {}: {} - {}", if r.needs_confirmation { "remove (needs confirmation)" } else { "remove" }, r.path, r.reason);
    }
    println!("dry run: nothing written");
    Ok(())
}

/// Stored settings for the target, overridden by the command-line options.
fn settings(db: &Db, key: &str, a: &Args) -> Res<fit::SyncSettings> {
    let mut s = fit::load_settings(db, key);
    if let Some(p) = a.val("--preset") {
        fit::preset_from_id(p).ok_or_else(|| format!("--preset: unknown preset {p:?} (most, balanced, favourites)"))?;
        s.preset = p.to_ascii_lowercase();
    }
    for (flag, slot) in [("--min-tier", &mut s.min_tier), ("--max-tier", &mut s.max_tier)] {
        if let Some(t) = a.val(flag) {
            if t == "none" || t == "default" {
                *slot = None;
            } else {
                let tier = fit::tier_from_id(t).ok_or_else(|| format!("{flag}: unknown tier {t:?} (aac96 … aac320, alac)"))?;
                *slot = Some(fit::tier_id(tier).to_string());
            }
        }
    }
    if let Some(gb) = a.val("--capacity") {
        s.capacity_gb = Some(gb.parse().map_err(|_| format!("--capacity: bad number {gb:?}"))?);
    }
    if let Some(mb) = a.val("--reserve") {
        s.reserve_mb = mb.parse().map_err(|_| format!("--reserve: bad number {mb:?}"))?;
    }
    if a.on("--include-unchecked") {
        s.exclude_unchecked = false;
    }
    Ok(s)
}
