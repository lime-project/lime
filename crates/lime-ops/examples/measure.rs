//! Developer tool (never shipped): what Lime's background loudness analysis
//! does, in the foreground — measure songs with the ReplayGain 2.0
//! analyser and store the results in the library's `loudness` table (music
//! files are never written).
//!
//! ```text
//! cargo run -p lime-ops --example measure --release -- --db PATH [--max N]
//! ```
//!
//! `--db` is required so a test library is never confused with your own.

type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Res {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let val = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).map(String::as_str);
    let db_path = val("--db").ok_or("usage: measure --db PATH [--max N]")?;
    let max: usize = match val("--max") {
        Some(n) => n.parse().map_err(|_| format!("--max: bad number {n:?}"))?,
        None => usize::MAX,
    };
    let db = lime_db::Db::open(std::path::Path::new(db_path))?;
    let mut n = 0;
    while n < max {
        let k = lime_ops::analyze::measure_next(&db)?;
        if k == 0 {
            break;
        }
        n += k;
        let (done, total) = db.loudness_progress()?;
        eprintln!("  measured {done} of {total}");
    }
    println!("{n} songs measured");
    Ok(())
}
