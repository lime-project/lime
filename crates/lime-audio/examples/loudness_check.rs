//! Developer tool (never shipped): run files through the real playback
//! chain (decode → ReplayGain → resample/convert → EQ → volume → limiter)
//! on a headless engine and measure what comes out (EBU R128 integrated
//! loudness, sample and true peak) against the raw decode and the gain the
//! tags ask for.
//!
//! ```text
//! cargo run -p lime-audio --example loudness_check --release -- FILE... [--settings]
//!     [--mode track|album|off|auto] [--processing apply|apply-clip|clip|none]
//!     [--preamp DB] [--preamp-norg DB] [--no-limiter] [--rate HZ] [--channels N] [--measured] [--csv]
//! cargo run -p lime-audio --example loudness_check --release -- --verify-tags FILE...
//!     (tagged ReplayGain vs Lime's ReplayGain 2.0 measurement)
//! ```
//!
//! Nothing is played audibly and nothing is written: files are only read,
//! `settings.json` is only read (with `--settings`).

use lime_audio::loudness::Meter;
use lime_audio::replaygain::{self, RgInfo, RgMode, RgProcessing, RgSettings};
use lime_audio::{Engine, Event, PlaybackOrder, QueueEntry, Settings, TrackSource};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};


type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

const VALUE_FLAGS: &[&str] = &["--mode", "--processing", "--preamp", "--preamp-norg", "--rate", "--channels"];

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
    fn num<T: std::str::FromStr>(&self, k: &str) -> Res<Option<T>> {
        self.val(k).map(|v| v.parse::<T>().map_err(|_| format!("{k}: bad number {v:?}").into())).transpose()
    }
}

fn main() {
    let r = Args::parse().and_then(|a| cmd(&a));
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-12).log10()
}

/// Playback settings as the app would build them from `settings.json`
/// (`--settings`) or from the command-line flags.
fn playback_settings(a: &Args) -> Res<(RgSettings, bool, f32, String)> {
    let mut rg = RgSettings::default();
    let mut limiter = true;
    let mut volume_db = 0.0f32;
    let mut origin = "flags".to_string();
    if a.on("--settings") {
        let p = std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Lime").join("settings.json")).ok_or("no %APPDATA%")?;
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&p)?)?;
        // Mirrors lime::settings::Settings defaults for missing keys.
        let defaults = lime_audio_defaults();
        let s = |k: &str| v.get(k).cloned().or_else(|| defaults.get(k).cloned()).unwrap_or(serde_json::Value::Null);
        // Mirrors lime::app::rg_settings.
        rg.mode = match s("sound_check").as_str().unwrap_or("track") {
            "none" => RgMode::None,
            "album" => RgMode::Album,
            "auto" => RgMode::ByPlaybackOrder,
            _ => RgMode::Track,
        };
        // Mirrors lime::settings::Settings::migrate (+4 dB from before the
        // +7.5 dB default moves to it).
        let mut pre = s("rg_preamp").as_f64().unwrap_or(7.5);
        if pre == 4.0 && v.get("rg_preamp_rev").and_then(|r| r.as_u64()).unwrap_or(0) < 1 {
            pre = 7.5;
        }
        rg.preamp_with_rg = (pre as f32).clamp(-6.0, 12.0);
        rg.preamp_without_rg = (s("rg_preamp_norg").as_f64().unwrap_or(0.0) as f32).clamp(-12.0, 12.0);
        rg.processing = match s("rg_processing").as_str().unwrap_or("apply_clip") {
            "apply" => RgProcessing::ApplyGain,
            "clip" => RgProcessing::PreventClippingOnly,
            _ => RgProcessing::ApplyGainPreventClipping,
        };
        limiter = s("limiter").as_bool().unwrap_or(true);
        let vol = s("volume").as_f64().unwrap_or(1.0) as f32;
        volume_db = if vol <= 0.0 { -100.0 } else { 40.0 * vol.log10() };
        if s("eq_enabled").as_bool() == Some(true) {
            eprintln!("note: the EQ is enabled in settings.json; this check measures with a flat EQ");
        }
        origin = format!("{}", p.display());
    }
    if let Some(m) = a.val("--mode") {
        rg.mode = match m {
            "off" | "none" => RgMode::None,
            "album" => RgMode::Album,
            "auto" | "order" => RgMode::ByPlaybackOrder,
            _ => RgMode::Track,
        };
    }
    if let Some(p) = a.val("--processing") {
        rg.processing = match p {
            "none" => RgProcessing::None,
            "apply" => RgProcessing::ApplyGain,
            "clip" => RgProcessing::PreventClippingOnly,
            _ => RgProcessing::ApplyGainPreventClipping,
        };
    }
    if let Some(p) = a.num::<f32>("--preamp")? {
        rg.preamp_with_rg = p;
    }
    if let Some(p) = a.num::<f32>("--preamp-norg")? {
        rg.preamp_without_rg = p;
    }
    if a.on("--no-limiter") {
        limiter = false;
    }
    Ok((rg, limiter, volume_db, origin))
}

fn lime_audio_defaults() -> serde_json::Value {
    serde_json::json!({ "limiter": true, "volume": 1.0, "eq_enabled": false, "sound_check": "track", "rg_preamp": 7.5 })
}

/// Render one file through a headless engine; returns (output loudness,
/// lowest limiter gain).
fn render(path: &Path, info: RgInfo, settings: Settings, rate: u32, ch: usize) -> Res<(lime_audio::Loudness, f32)> {
    let e = Engine::headless(rate, ch, settings);
    e.set_queue_entries(vec![QueueEntry::from(TrackSource { path: path.to_path_buf(), replaygain: info })]);
    e.play(0);
    let mut meter = Meter::new(rate, ch)?;
    let mut buf = vec![0f32; 4096 * ch];
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut got_any = false;
    loop {
        if Instant::now() > deadline {
            return Err("timeout".into());
        }
        let avail = e.buffered_frames();
        if avail == 0 {
            // Let the End mark fire once everything was played.
            let mut z = vec![0f32; ch];
            e.render(&mut z);
            let ev = e.take_events();
            if ev.iter().any(|x| matches!(x, Event::QueueEnded)) {
                break;
            }
            if let Some(err) = e.take_errors().into_iter().next() {
                return Err(err.message.into());
            }
            if got_any && !e.is_decoding() && e.buffered_frames() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let n = avail.min(4096);
        let out = &mut buf[..n * ch];
        e.render(out);
        meter.add(out)?;
        got_any = true;
    }
    let gr = e.take_limiter_min_gain();
    Ok((meter.result()?, gr))
}

/// `--verify-tags`: decode each file (in parallel) and compare its tagged
/// track gain with the ReplayGain 2.0 gain measured from the audio.
fn verify_tags(files: &[String]) -> Res {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(12);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let rows = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(f) = files.get(i) else { return };
                let p = Path::new(f);
                let tag = lime_tags::read(p).ok().map(|m| (m.rg_track_gain, m.rg_track_peak));
                let r = lime_audio::analyze(p);
                rows.lock().unwrap().push((i, f.clone(), tag, r));
            });
        }
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort_by_key(|r| r.0);
    println!("file	tag_gain	tag_peak	lufs	measured_gain	true_peak	delta_db");
    for (_, f, tag, r) in rows {
        let (tg, tp) = tag.unwrap_or((None, None));
        match r {
            Ok(l) => println!(
                "{f}	{}	{}	{:.2}	{:+.2}	{:.4}	{}",
                tg.map_or("-".into(), |g| format!("{g:+.2}")),
                tp.map_or("-".into(), |g| format!("{g:.4}")),
                l.integrated_lufs,
                l.gain_db,
                l.true_peak,
                tg.map_or("-".into(), |g| format!("{:+.2}", g as f64 - l.gain_db))
            ),
            Err(e) => println!("{f}	ERROR {e}"),
        }
    }
    Ok(())
}

fn cmd(a: &Args) -> Res {
    if a.on("--verify-tags") {
        return verify_tags(&a.pos);
    }
    if a.pos.is_empty() {
        return Err("loudness_check FILE... [--settings] [--mode track|album|off|auto] [--processing apply|apply-clip|clip|none] \
                    [--preamp DB] [--preamp-norg DB] [--no-limiter] [--rate HZ] [--channels N] [--measured] [--csv] | --verify-tags FILE..."
            .into());
    }
    let (rg, limiter, volume_db, origin) = playback_settings(a)?;
    let dev = lime_audio::output_devices().into_iter().find(|d| d.is_default).and_then(|d| d.format);
    let rate = a.num::<u32>("--rate")?.or(dev.map(|f| f.0)).unwrap_or(48_000);
    let ch = a.num::<usize>("--channels")?.or(dev.map(|f| f.1 as usize)).unwrap_or(2);
    eprintln!(
        "settings ({origin}): mode {:?}, processing {:?}, preamp {:+.1} dB (no RG {:+.1}), limiter {}, volume {:+.1} dB; output {rate} Hz × {ch}",
        rg.mode, rg.processing, rg.preamp_with_rg, rg.preamp_without_rg, if limiter { "on" } else { "off" }, volume_db
    );
    let csv = a.on("--csv");
    if csv {
        println!("file,rate,ch,tg,tp,ag,ap,raw_lufs,raw_sp,raw_tp,expected_db,out_lufs,out_sp,out_tp,measured_db,diff_db,limiter_gr_db");
    } else {
        println!(
            "{:<44} {:>6} {:>2} {:>7} {:>6} {:>7} {:>6} {:>7} {:>6} {:>7} {:>7} {:>6} {:>7} {:>6} {:>6}",
            "file", "rate", "ch", "TG", "TP", "AG", "AP", "rawLUFS", "rawTP", "expect", "outLUFS", "outSP", "applied", "diff", "limGR"
        );
    }
    let mut worst = 0f64;
    for f in &a.pos {
        let p = Path::new(f);
        let m = match lime_tags::read(p) {
            Ok(m) => m,
            Err(e) => {
                println!("{f}: ERROR reading tags: {e}");
                continue;
            }
        };
        let mut info = RgInfo { track_gain: m.rg_track_gain, track_peak: m.rg_track_peak, album_gain: m.rg_album_gain, album_peak: m.rg_album_peak };
        let raw = match lime_audio::analyze(p) {
            Ok(r) => r,
            Err(e) => {
                println!("{f}: ERROR decoding: {e}");
                continue;
            }
        };
        if a.on("--measured") {
            // What the background analysis stores (Settings::rg_use_measured).
            info = raw.as_track_rg();
        }
        let k = replaygain::scale(&info, &rg, PlaybackOrder::Default) as f64;
        let vol = if volume_db <= -100.0 { 0.0 } else { 10f64.powf(volume_db.min(0.0) as f64 / 20.0) };
        let expected = db(k * vol);
        let settings = Settings { replaygain: rg, volume_db, limiter, ..Settings::default() };
        let (out, gr) = render(p, info, settings, rate, ch)?;
        // Mono is measured as dual mono (as played on two speakers), so the
        // mono → stereo duplication needs no correction.
        let src_ch = m.channels.unwrap_or(2) as usize;
        let measured = out.integrated_lufs - raw.integrated_lufs;
        let diff = measured - expected;
        worst = worst.max(diff.abs());
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let o = |v: Option<f32>| v.map_or("-".to_string(), |x| format!("{x:.3}"));
        if csv {
            println!(
                "\"{f}\",{},{},{},{},{},{},{:.2},{:.4},{:.4},{:.2},{:.2},{:.4},{:.4},{:.2},{:.2},{:.2}",
                m.sample_rate.unwrap_or(0),
                src_ch,
                o(info.track_gain),
                o(info.track_peak),
                o(info.album_gain),
                o(info.album_peak),
                raw.integrated_lufs,
                raw.sample_peak,
                raw.true_peak,
                expected,
                out.integrated_lufs,
                out.sample_peak,
                out.true_peak,
                measured,
                diff,
                db(gr as f64)
            );
        } else {
            let short: String = name.chars().take(44).collect();
            println!(
                "{:<44} {:>6} {:>2} {:>7} {:>6} {:>7} {:>6} {:>7.2} {:>6.3} {:>+7.2} {:>7.2} {:>6.3} {:>+7.2} {:>+6.2} {:>6.2}",
                short,
                m.sample_rate.unwrap_or(0),
                src_ch,
                info.track_gain.map_or("-".into(), |x| format!("{x:+.2}")),
                info.track_peak.map_or("-".into(), |x| format!("{x:.3}")),
                info.album_gain.map_or("-".into(), |x| format!("{x:+.2}")),
                info.album_peak.map_or("-".into(), |x| format!("{x:.3}")),
                raw.integrated_lufs,
                raw.true_peak,
                expected,
                out.integrated_lufs,
                out.sample_peak,
                measured,
                diff,
                db(gr as f64)
            );
        }
    }
    eprintln!("worst |measured - expected| = {worst:.2} dB");
    Ok(())
}
