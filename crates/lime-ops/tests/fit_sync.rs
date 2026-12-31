//! End-to-end planner sync against a temp-dir fake iPod classic and a
//! folder, with FLAC fixtures generated here (nothing real is touched).

use lime_db::Db;
use lime_encode::TranscodeCache;
use lime_fit::{Action, Tier};
use lime_ipod::hash::verify_hash58_for_guid;
use lime_ipod::devicedb::mhod;
use lime_ipod::sync::location_to_path;
use lime_ipod::DeviceDb;
use lime_ops::fit::{self, ExecCtx, FitProgress, Prepared, SyncSettings};
use lime_tags::TagEdit;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// This system has an AAC encoder (Windows, macOS; not Linux yet).
fn has_aac() -> bool {
    !lime_encode::aac_bitrates().is_empty()
}

const GUID: [u8; 8] = [0x00, 0x0A, 0x27, 0x00, 0x1A, 0x2B, 0x3C, 0x4D];
const SECS: usize = 8;

/// 16-bit stereo 44.1 kHz FLAC: a tone plus noise (so it does not compress
/// to nothing), different per track.
fn write_flac(path: &Path, seed: u32) {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    let rate = 44_100usize;
    let n = rate * SECS;
    let mut x = seed.wrapping_mul(2_654_435_761).max(1);
    let mut samples = Vec::with_capacity(n * 2);
    let f = 220.0 + 55.0 * seed as f64;
    for i in 0..n {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        let noise = (x % 4001) as i32 - 2000;
        let tone = (8000.0 * (i as f64 * f * std::f64::consts::TAU / rate as f64).sin()) as i32;
        let noise2 = ((x >> 7) % 4001) as i32 - 2000;
        samples.push(tone + noise);
        samples.push(tone / 2 + noise2);
    }
    let cfg = flacenc::config::Encoder::default().into_verified().unwrap();
    let src = flacenc::source::MemSource::from_samples(&samples, 2, 16, rate);
    let stream = flacenc::encode_with_fixed_block_size(&cfg, src, 4096).unwrap();
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).unwrap();
    let mut b = sink.as_slice().to_vec();
    let max = [b[10], b[11]];
    b[8..10].copy_from_slice(&max);
    let len = u32::from_be_bytes([0, b[5], b[6], b[7]]) as usize;
    let end = 8 + len;
    let mut out = b[..end].to_vec();
    out[4] &= 0x7F;
    out.push(0x81);
    out.extend_from_slice(&4096u32.to_be_bytes()[1..]);
    out.resize(out.len() + 4096, 0);
    out.extend_from_slice(&b[end..]);
    std::fs::write(path, out).unwrap();
}

struct Env {
    tmp: tempfile::TempDir,
    db: Db,
    cache: TranscodeCache,
}

/// 3 albums × 3 FLAC tracks, scanned into a fresh library; album "Loved"
/// is rated 5 stars and played a lot.
fn library() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Music");
    let mut k = 0;
    for (album, artist) in [("Loved", "Alpha"), ("Middle", "Beta"), ("Rare", "Gamma")] {
        let dir = lib.join(artist).join(album);
        std::fs::create_dir_all(&dir).unwrap();
        for n in 1..=3u16 {
            k += 1;
            let p = dir.join(format!("{n:02} Song {k}.flac"));
            write_flac(&p, k);
            lime_tags::write(
                &p,
                &TagEdit {
                    title: Some(Some(format!("Song {k}"))),
                    artist: Some(Some(artist.into())),
                    album: Some(Some(album.into())),
                    track_no: Some(Some(n)),
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
    let mut db = Db::open(&tmp.path().join("library.db")).unwrap();
    lime_scan::scan(&mut db, &[lib], |_| {}).unwrap();
    assert_eq!(db.track_count().unwrap(), 9);
    for id in lime_ops::all_track_ids(&db).unwrap() {
        let d = db.track(id).unwrap().unwrap();
        if d.album.as_deref() == Some("Loved") {
            db.set_rating(id, 100).unwrap();
            db.set_stats(id, &lime_db::TrackStats { play_count: 40, skip_count: 0, last_played: Some(lime_db::now_unix() - 86_400), last_skipped: None, date_added: None }).unwrap();
        }
    }
    let cache = TranscodeCache::open(tmp.path().join("cache"), 1 << 30).unwrap();
    Env { tmp, db, cache }
}

fn fake_classic(root: &Path) -> lime_ipod::DeviceInfo {
    std::fs::create_dir_all(root.join("iPod_Control/Device")).unwrap();
    std::fs::write(root.join("iPod_Control/Device/SysInfo"), "iPodFamily: 11\nModelNumStr: xA623\nFirewireGuid: 0x000A27001A2B3C4D\n").unwrap();
    lime_ipod::device::probe_with(root, false).unwrap()
}

fn prepare_ipod(env: &Env, dev: &lime_ipod::DeviceInfo) -> Prepared {
    tiny(fit::prepare_ipod(&env.db, dev).unwrap())
}

/// A tiny test device: no fixed database reserve.
fn tiny(mut p: Prepared) -> Prepared {
    p.state_mut().fixed_reserve = 0;
    p
}

fn sync(env: &mut Env, prep: Prepared, settings: &SyncSettings, cancel_after: Option<usize>) -> (fit::FitPlan, fit::FitReport) {
    let lib = fit::load_library(&env.db).unwrap();
    let mut model = fit::EncodeSizeModel::new(&lib, &prep.state().encode);
    let fp = fit::plan(&lib, prep.state(), settings, &mut model).unwrap();
    let cancel = AtomicBool::new(false);
    let mut progress = |p: &FitProgress| {
        if let Some(n) = cancel_after {
            if p.done >= n {
                cancel.store(true, Ordering::Relaxed);
            }
        }
    };
    let backups = env.tmp.path().join("ipod-backups");
    let mut ctx = ExecCtx { cache: &env.cache, workers: 2, cancel: &cancel, progress: &mut progress, backups: &backups };
    let rep = fit::execute(&mut env.db, prep, &lib, &fp, settings, &mut ctx).unwrap();
    (fp, rep)
}

fn music_files(dir: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                v.extend(music_files(&p));
            } else {
                v.push(p);
            }
        }
    }
    v
}

/// The device database must be signed, parse back, and describe exactly
/// the music files on the device.
fn check_device(dev: &lime_ipod::DeviceInfo) -> DeviceDb {
    let bytes = std::fs::read(dev.db_path()).unwrap();
    assert!(verify_hash58_for_guid(&bytes, &GUID), "hash58 must verify");
    let db = DeviceDb::parse(&bytes).unwrap();
    let mut in_db: Vec<PathBuf> = db.tracks.iter().map(|t| location_to_path(&dev.root, t.location().unwrap()).unwrap()).collect();
    let mut on_disk = music_files(&dev.music_dir());
    in_db.sort();
    on_disk.sort();
    assert_eq!(in_db, on_disk, "database and files agree");
    for t in &db.tracks {
        let p = location_to_path(&dev.root, t.location().unwrap()).unwrap();
        assert_eq!(t.size, std::fs::metadata(&p).unwrap().len());
    }
    db
}

#[test]
fn ipod_classic_end_to_end() {
    let mut env = library();
    let dev = fake_classic(&env.tmp.path().join("IPOD"));
    assert_eq!(dev.capabilities.writability, lime_ipod::Writability::ReadWrite);

    // Capacity for about two thirds of the library at lossless quality.
    let settings = SyncSettings { capacity_gb: Some(0.0055), reserve_mb: 0, ..Default::default() };
    let prep = prepare_ipod(&env, &dev);
    assert!(prep.state().managed.is_empty());
    let (fp, rep) = sync(&mut env, prep, &settings, None);
    println!("{}\n{}\n{rep:?}", fp.plan.summary, fit::describe_plan(&fp));
    assert!(rep.failed.is_empty(), "{:?}", rep.failed);
    assert!(rep.wrote_db && !rep.cancelled);
    let s = &fp.plan.summary;
    let tiers: std::collections::HashSet<Tier> = fp.plan.items.iter().map(|i| i.tier).filter(|t| *t != Tier::Excluded).collect();
    if has_aac() {
        assert!(s.songs >= 5 && s.songs <= 9, "{s}");
        assert!(tiers.len() >= 2 || s.songs == 9, "a mix of tiers: {tiers:?}");
    } else {
        // No AAC encoder on this system (Linux for now): lossless only.
        assert!(s.songs >= 1, "{s}");
        assert!(tiers.iter().all(|t| *t == Tier::Alac), "{tiers:?}");
    }
    assert_eq!(rep.added, rep.written.len());

    let db = check_device(&dev);
    assert_eq!(db.tracks.len(), rep.written.len());
    // Capacity respected: real files (cluster rounded) + artwork reserve.
    let used: u64 = db.tracks.iter().map(|t| t.size.div_ceil(32768) * 32768 + 4096).sum();
    assert!(used + fp.art_reserve <= fp.device.capacity_bytes, "used {used} + art {} > {}", fp.art_reserve, fp.device.capacity_bytes);
    assert!(rep.artwork_images == 0 || dev.artwork_dir().join("ArtworkDB").exists());

    // Every file is at its planned tier, with gapless and Sound Check.
    let manifest = lime_ops::ipod::IpodManifest::load(&dev);
    for (id, tier) in &rep.written {
        let key = lime_ops::ext_ids::track_key(&env.db, *id).unwrap();
        let t = db.track_by_dbid(key).expect("on the device");
        let it = fp.plan.item(*id).unwrap();
        println!("track {id}: planned {} est {} -> written {tier} {} bytes", it.tier, it.estimated_bytes, t.size);
        if rep.downgraded + rep.retried == 0 {
            assert_eq!(it.tier, *tier, "encoded at the planned tier");
        }
        assert_eq!(manifest.tracks[&format!("{key:016X}")].tier, fit::tier_id(*tier));
        let file = location_to_path(&dev.root, t.location().unwrap()).unwrap();
        let info = lime_ipod::audioinfo::analyze(&file);
        assert!(t.soundcheck > 0, "Sound Check set");
        assert_eq!(Some(t.soundcheck), info.soundcheck, "Sound Check matches the file's iTunNORM");
        let frames = (SECS * 44_100) as u64;
        match tier {
            Tier::Alac => {
                assert_eq!(t.get(mhod::FILETYPE), Some("Apple Lossless audio file"));
                assert_eq!(t.audio_format, 0);
                assert_eq!((t.pregap, t.postgap, t.sample_count), (0, 0, frames));
            }
            t2 if t2.aac_kbps().is_some() => {
                let k = t2.aac_kbps().unwrap() as f64;
                assert!((t.bitrate_kbps as f64 - k).abs() <= k * 0.1, "{t2}: {} kbps", t.bitrate_kbps);
                assert_eq!(t.get(mhod::FILETYPE), Some("AAC audio file"));
                assert_eq!(t.audio_format, 51);
                assert_eq!(t.pregap, 2112);
                assert_eq!(t.sample_count, frames);
                let g = info.gapless.expect("iTunSMPB in the file");
                assert_eq!((t.pregap, t.postgap, t.sample_count), (g.pregap, g.postgap, g.sample_count));
            }
            other => panic!("unexpected tier {other}"),
        }
    }
    // The favourite album is on the device.
    let lib = fit::load_library(&env.db).unwrap();
    let loved: Vec<i64> = lib.tracks.iter().filter(|t| t.path.to_string_lossy().contains("Loved")).map(|t| t.input.id).collect();
    assert!(loved.iter().all(|id| fp.plan.tier_of(*id) != Some(Tier::Excluded)));
    println!("why: {}", fp.plan.explain(loved[0]).unwrap());

    // Second sync: nothing to do, nothing written.
    let before = std::fs::read(dev.db_path()).unwrap();
    let prep = prepare_ipod(&env, &dev);
    assert_eq!(prep.state().managed.len(), rep.written.len());
    let (fp2, rep2) = sync(&mut env, prep, &settings, None);
    let c = fp2.plan.summary.changes;
    assert_eq!((c.copy, c.encode, c.replace, c.remove), (0, 0, 0, 0), "{}", fp2.plan.summary);
    assert_eq!((rep2.added, rep2.replaced, rep2.removed, rep2.updated), (0, 0, 0, 0));
    assert!(!rep2.wrote_db, "a no-op sync does not touch the device");
    assert_eq!(std::fs::read(dev.db_path()).unwrap(), before);

    // A second, empty device: cancelled after the first file, the database
    // is still valid, signed and matches the files.
    let dev2 = fake_classic(&env.tmp.path().join("IPOD2"));
    let bigger = SyncSettings { capacity_gb: Some(0.05), preset: "favourites".into(), ..settings.clone() };
    let prep = prepare_ipod(&env, &dev2);
    let (_, rep3) = sync(&mut env, prep, &bigger, Some(1));
    assert!(rep3.cancelled);
    assert!(rep3.added >= 1 && rep3.added < 9, "{rep3:?}");
    assert_eq!(check_device(&dev2).tracks.len(), rep3.added);
    let dev = dev2;

    // Finish it: everything fits now; then a removal when a song is excluded.
    let prep = prepare_ipod(&env, &dev);
    let (fp4, rep4) = sync(&mut env, prep, &bigger, None);
    assert!(!rep4.cancelled && rep4.failed.is_empty(), "{rep4:?}");
    assert_eq!(fp4.plan.summary.changes.unchanged as usize, rep3.added, "the cancelled run's files are kept");
    assert_eq!(fp4.plan.summary.songs, 9);
    let db4 = check_device(&dev);
    assert_eq!(db4.tracks.len(), 9);
    let victim = loved[0];
    env.db.set_checked(&[victim], false).unwrap();
    let prep = prepare_ipod(&env, &dev);
    let (fp5, rep5) = sync(&mut env, prep, &bigger, None);
    assert_eq!(fp5.plan.item(victim).unwrap().action, Action::Remove);
    assert_eq!(rep5.removed, 1);
    assert_eq!(check_device(&dev).tracks.len(), 8);

    // Each sync backed up the database first; the newest backup holds the
    // 9-song database from before the removal and restores it.
    let root = env.tmp.path().join("ipod-backups");
    let backups = lime_ops::ipod_backup::list_backups(&root, &dev);
    assert!(backups.len() >= 2, "{backups:?}");
    assert_eq!(backups[0].song_count, Some(9));
    lime_ops::ipod_backup::restore(&root, &dev, &backups[0]).unwrap();
    // (The removed song's file is gone, so only the database is compared.)
    assert_eq!(DeviceDb::read_file(&dev.db_path()).unwrap().tracks.len(), 9);
}

#[test]
fn folder_end_to_end() {
    let mut env = library();
    let dest = env.tmp.path().join("USB");
    std::fs::create_dir_all(&dest).unwrap();
    let settings = SyncSettings { capacity_gb: Some(0.004), reserve_mb: 0, folder_format: "ipod".into(), ..Default::default() };
    let prep = tiny(fit::prepare(&env.db, &dest).unwrap());
    assert!(!prep.is_ipod());
    let (fp, rep) = sync(&mut env, prep, &settings, None);
    println!("{}\n{rep:?}", fp.plan.summary);
    assert!(rep.failed.is_empty() && rep.added > 0);
    let files: Vec<PathBuf> = music_files(&dest).into_iter().filter(|p| p.extension().is_some_and(|e| e == "m4a")).collect();
    assert_eq!(files.len(), rep.added);
    let used: u64 = files.iter().map(|p| std::fs::metadata(p).unwrap().len()).sum();
    assert!(used <= fp.device.capacity_bytes);
    // Second run: no-op.
    let prep = tiny(fit::prepare(&env.db, &dest).unwrap());
    let (fp2, rep2) = sync(&mut env, prep, &settings, None);
    let c = fp2.plan.summary.changes;
    assert_eq!((c.copy, c.encode, c.replace, c.remove), (0, 0, 0, 0), "{}", fp2.plan.summary);
    assert!(!rep2.wrote_db);
    // "universal" players take the FLAC files as they are.
    let dest2 = env.tmp.path().join("USB2");
    let uni = SyncSettings { folder_format: "universal".into(), capacity_gb: Some(1.0), always_playlists: vec![], ..settings };
    let prep = tiny(fit::prepare(&env.db, &dest2).unwrap());
    let (fp3, rep3) = sync(&mut env, prep, &uni, None);
    assert!(fp3.plan.items.iter().all(|i| i.tier == Tier::Original), "{}", fp3.plan.summary);
    assert_eq!(rep3.added, 9);
    let flacs = music_files(&dest2).into_iter().filter(|p| p.extension().is_some_and(|e| e == "flac")).count();
    assert_eq!(flacs, 9);
    // Switching the same folder to "lossy" re-encodes nothing that is
    // already lossy and replaces the FLAC copies.
    if !has_aac() {
        return; // "lossy" needs an AAC encoder
    }
    let lossy = SyncSettings { folder_format: "lossy".into(), ..uni };
    let prep = tiny(fit::prepare(&env.db, &dest2).unwrap());
    let (fp4, rep4) = sync(&mut env, prep, &lossy, None);
    assert!(fp4.plan.items.iter().all(|i| i.tier.aac_kbps().is_some()), "{}", fp4.plan.summary);
    assert_eq!(rep4.replaced, 9, "{rep4:?}");
    assert!(music_files(&dest2).iter().all(|p| p.extension().is_none_or(|e| e != "flac")), "FLAC copies replaced");
}
