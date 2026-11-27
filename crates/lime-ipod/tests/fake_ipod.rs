//! End-to-end tests against a fake iPod directory tree in a temp dir.

use lime_ipod::artwork::{read_artwork_db, RgbaImage};
use lime_ipod::hash::{verify_hash58, verify_hash58_for_guid, FixedKey};
use lime_ipod::devicedb::{mhod, DeviceDb, Playlist, PlaylistItem, Track, WriteOptions};
use lime_ipod::sync::{apply_sync, location_to_path, plan_sync, LibraryPlaylist, LibraryTrack, MediaKind, Phase, SyncHooks, SyncOp, SyncOptions};
use lime_ipod::names::{CONTROL_DIR, DB_DIR, IOS_CONTROL_DIR, MP4_FREEFORM_MEAN, SHUFFLE_DB_FILE};
use lime_ipod::{probe, shuffledb, Error, Writability};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn sample_db(n: usize) -> DeviceDb {
    let mut db = DeviceDb::new("Test iPod");
    for i in 0..n {
        let mut t = Track {
            dbid: 0x1000 + i as u64,
            filetype: *b"MP3 ",
            size: 1000 + i as u64,
            duration_ms: 180_000 + i as u32,
            track_no: i as u32 + 1,
            track_count: n as u32,
            year: 1999,
            bitrate_kbps: 192,
            sample_rate: 44100,
            rating: 60,
            play_count: i as u32,
            date_added: 3_000_000_000,
            ..Default::default()
        };
        t.set(mhod::TITLE, format!("Song {i} — ünïcødé ♫"));
        t.set(mhod::ARTIST, "Artist");
        t.set(mhod::ALBUM, "Album");
        t.set(mhod::LOCATION, format!(":iPod_Control:Music:F00:T{i:03}.mp3"));
        db.add_track(t);
    }
    let mut pl = Playlist::new("Favourites", 0xABCDEF);
    pl.items = db.tracks.iter().rev().take(2).map(|t| PlaylistItem { track_id: t.id, added: 5 }).collect();
    db.playlists.push(pl);
    db
}

#[test]
fn roundtrip_tracks_and_playlists() {
    let db = sample_db(25);
    let bytes = db.serialize(&WriteOptions::default());
    let back = DeviceDb::parse(&bytes).unwrap();
    assert_eq!(back.tracks.len(), 25);
    for (a, b) in db.tracks.iter().zip(&back.tracks) {
        assert_eq!(a.id, b.id);
        assert_eq!(a.dbid, b.dbid);
        assert_eq!(a.strings, b.strings);
        assert_eq!((a.size, a.duration_ms, a.track_no, a.year, a.rating, a.play_count), (b.size, b.duration_ms, b.track_no, b.year, b.rating, b.play_count));
        assert_eq!(b.sample_rate, 44100);
    }
    assert_eq!(back.playlists.len(), 2);
    assert!(back.playlists[0].master);
    assert_eq!(back.playlists[0].name, "Test iPod");
    assert_eq!(back.playlists[0].items.len(), 25);
    assert_eq!(back.playlists[1].name, "Favourites");
    assert_eq!(back.playlists[1].dbid, 0xABCDEF);
    assert_eq!(back.playlists[1].track_ids(), db.playlists[1].track_ids());
    // re-serialising the parsed DB is byte-identical
    assert_eq!(back.serialize(&WriteOptions::default()), bytes);
}

#[test]
fn byte_layout_matches_spec() {
    let db = sample_db(2);
    let b = db.serialize(&WriteOptions::default());
    assert_eq!(&b[0..4], b"mhbd");
    assert_eq!(u32_at(&b, 4), 0xF4);
    assert_eq!(u32_at(&b, 8) as usize, b.len());
    assert_eq!(u32_at(&b, 0x0C), 1);
    assert_eq!(u32_at(&b, 0x10), 0x35);
    assert_eq!(u32_at(&b, 0x14), 3);
    assert_eq!(b[0x20], 2);
    assert_eq!(u16::from_le_bytes([b[0xA4], b[0xA5]]), 0x19);
    // section order: tracks (1), podcasts (3), playlists (2)
    let mut off = 0xF4;
    let mut kinds = vec![];
    for _ in 0..3 {
        assert_eq!(&b[off..off + 4], b"mhsd");
        assert_eq!(u32_at(&b, off + 4), 0x60);
        kinds.push(u32_at(&b, off + 0x0C));
        off += u32_at(&b, off + 8) as usize;
    }
    assert_eq!(kinds, vec![1, 3, 2]);
    assert_eq!(off, b.len());
    // mhlt + first mhit
    let lt = 0xF4 + 0x60;
    assert_eq!(&b[lt..lt + 4], b"mhlt");
    assert_eq!(u32_at(&b, lt + 4), 0x5C);
    assert_eq!(u32_at(&b, lt + 8), 2);
    let it = lt + 0x5C;
    assert_eq!(&b[it..it + 4], b"mhit");
    assert_eq!(u32_at(&b, it + 4), 0x248);
    assert_eq!(u32_at(&b, it + 0x0C), 4); // title, artist, album, location
    assert_eq!(u32_at(&b, it + 0x10), 100);
    assert_eq!(u32_at(&b, it + 0x14), 1);
    // file type is a LE u32 of the big-endian four-cc: "MP3 " -> " 3PM"
    assert_eq!(&b[it + 0x18..it + 0x1C], b" 3PM");
    assert_eq!(b[it + 0x100], 1);
    assert_eq!(u32_at(&b, it + 0x3C), 44100 << 16);
    assert_eq!(f32::from_bits(u32_at(&b, it + 0x88)), 44100.0);
    assert_eq!(u32_at(&b, it + 0xD0), 1);
    // first mhod = title, UTF-16
    let m = it + 0x248;
    assert_eq!(&b[m..m + 4], b"mhod");
    assert_eq!(u32_at(&b, m + 4), 0x18);
    assert_eq!(u32_at(&b, m + 0x0C), 1);
    assert_eq!(u32_at(&b, m + 0x18), 1);
    let slen = u32_at(&b, m + 0x1C) as usize;
    assert_eq!(u32_at(&b, m + 8) as usize, 0x28 + slen);
    assert_eq!(u32_at(&b, m + 0x20), 1);
    let title: Vec<u16> = b[m + 0x28..m + 0x28 + slen].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(String::from_utf16(&title).unwrap(), "Song 0 — ünïcødé ♫");
    // location mhod is written after the other strings (spec order)
    let mut p = m;
    let mut types = vec![];
    for _ in 0..4 {
        types.push(u32_at(&b, p + 0x0C));
        p += u32_at(&b, p + 8) as usize;
    }
    assert_eq!(types, vec![1, 4, 3, 2]);
}

#[test]
fn playlist_bytes() {
    let db = sample_db(3);
    let b = db.serialize(&WriteOptions { podcast_section: false, ..Default::default() });
    // find type-2 section
    let mut off = 0xF4;
    loop {
        if u32_at(&b, off + 0x0C) == 2 {
            break;
        }
        off += u32_at(&b, off + 8) as usize;
    }
    let lp = off + 0x60;
    assert_eq!(&b[lp..lp + 4], b"mhlp");
    assert_eq!(u32_at(&b, lp + 8), 2);
    let yp = lp + 0x5C;
    assert_eq!(&b[yp..yp + 4], b"mhyp");
    assert_eq!(u32_at(&b, yp + 4), 0x8C);
    assert_eq!(u32_at(&b, yp + 0x0C), 1);
    assert_eq!(u32_at(&b, yp + 0x10), 3);
    assert_eq!(b[yp + 0x14], 1, "master is hidden");
    let name = yp + 0x8C;
    let ip = name + u32_at(&b, name + 8) as usize;
    assert_eq!(&b[ip..ip + 4], b"mhip");
    assert_eq!(u32_at(&b, ip + 4), 0x4C);
    assert_eq!(u32_at(&b, ip + 0x0C), 1);
    assert_eq!(u32_at(&b, ip + 0x18), 100);
    let pm = ip + 0x4C;
    assert_eq!(u32_at(&b, pm + 0x0C), 100);
    assert_eq!(u32_at(&b, pm + 8), 0x18 + 0x14);
}

#[test]
fn utf8_strings() {
    let db = sample_db(1);
    let b = db.serialize(&WriteOptions { utf8: true, podcast_section: true });
    let m = 0xF4 + 0x60 + 0x5C + 0x248;
    assert_eq!(u32_at(&b, m + 0x18), 2);
    let back = DeviceDb::parse(&b).unwrap();
    assert_eq!(back.tracks[0].title(), db.tracks[0].title());
}

#[test]
fn preserves_unknown_data() {
    let mut db = sample_db(2);
    // unknown header field, unknown binary mhod, unknown section
    db.tracks[0].raw_header = vec![0u8; 0x248];
    db.tracks[0].raw_header[0x200] = 0x5A;
    let mut raw = vec![0u8; 0x18 + 0x54];
    raw[0..4].copy_from_slice(b"mhod");
    raw[4..8].copy_from_slice(&0x18u32.to_le_bytes());
    raw[8..12].copy_from_slice(&((0x18 + 0x54) as u32).to_le_bytes());
    raw[0x0C..0x10].copy_from_slice(&32u32.to_le_bytes());
    raw[0x30] = 0x77;
    db.tracks[0].extra_mhods.push(raw.clone());
    let mut sec = vec![0u8; 0x60 + 8];
    sec[0..4].copy_from_slice(b"mhsd");
    sec[4..8].copy_from_slice(&0x60u32.to_le_bytes());
    sec[8..12].copy_from_slice(&0x68u32.to_le_bytes());
    sec[0x0C..0x10].copy_from_slice(&9u32.to_le_bytes());
    sec[0x60..].copy_from_slice(b"GENIUSxx");
    db.other_sections.push(lime_ipod::devicedb::RawSection { kind: 9, bytes: sec.clone() });
    db.tracks_changed = false;

    let bytes = db.serialize(&WriteOptions::default());
    let back = DeviceDb::parse(&bytes).unwrap();
    assert_eq!(back.tracks[0].raw_header[0x200], 0x5A);
    assert_eq!(back.tracks[0].extra_mhods, vec![raw]);
    assert_eq!(back.other_sections.len(), 1);
    assert_eq!(back.other_sections[0].bytes, sec);
    // section 9 is written last
    assert_eq!(&bytes[bytes.len() - 8..], b"GENIUSxx");

    // once tracks change, track-referencing sections are dropped
    let mut changed = back.clone();
    changed.remove_track(changed.tracks[1].id);
    let b2 = changed.serialize(&WriteOptions::default());
    assert!(DeviceDb::parse(&b2).unwrap().other_sections.is_empty());
}

#[test]
fn rejects_bad_input() {
    assert!(matches!(DeviceDb::parse(b"nope"), Err(Error::Format(_))));
    let mut b = sample_db(1).serialize(&WriteOptions::default());
    b.push(0);
    assert!(DeviceDb::parse(&b).is_err(), "length mismatch must be rejected");
}

// ------------------------------------------------------------- sync tests

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    src: PathBuf,
}

fn fixture(sysinfo: &str) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("IPOD");
    let src = tmp.path().join("library");
    std::fs::create_dir_all(root.join("iPod_Control").join("Device")).unwrap();
    std::fs::write(root.join("iPod_Control/Device/SysInfo"), sysinfo).unwrap();
    std::fs::create_dir_all(&src).unwrap();
    Fixture { _tmp: tmp, root, src }
}

fn lib_track(dir: &Path, key: u64, name: &str, ext: &str, bytes: usize) -> LibraryTrack {
    let p = dir.join(format!("{name}.{ext}"));
    std::fs::write(&p, vec![key as u8; bytes]).unwrap();
    let md = std::fs::metadata(&p).unwrap();
    LibraryTrack {
        key,
        path: p,
        title: Some(name.to_string()),
        artist: Some("The Band".into()),
        album: Some("Record".into()),
        duration_ms: 1000,
        bitrate_kbps: 128,
        sample_rate: 44100,
        file_size: md.len(),
        file_mtime: lime_ipod::sync::mtime_unix(&md),
        date_added: 1_600_000_000,
        ..Default::default()
    }
}

#[test]
fn full_sync_on_fake_video_ipod() {
    let fx = fixture("iPodFamily: 6\n");
    let dev = probe(&fx.root).unwrap();
    let mut tracks = vec![
        lib_track(&fx.src, 11, "One", "mp3", 3000),
        lib_track(&fx.src, 12, "Two", "m4a", 4000),
        lib_track(&fx.src, 13, "Three", "mp3", 5000),
        lib_track(&fx.src, 14, "Four", "flac", 5000),
    ];
    let playlists = vec![LibraryPlaylist { key: 900, name: "Mix".into(), track_keys: vec![13, 11] }];
    let mut db = lime_ipod::sync::read_device_db(&dev, "Fake").unwrap();
    let plan = plan_sync(&db, &tracks, true);
    assert_eq!(plan.adds(), 3);
    assert_eq!(plan.skipped.len(), 1, "flac skipped");
    assert_eq!(plan.bytes_to_copy, 12000);

    // free-space check
    let tight = SyncOptions { free_space_override: Some(1000), reserve_bytes: 0, ..Default::default() };
    assert!(matches!(
        apply_sync(&dev, &mut db, &tracks, &playlists, &plan, &tight, &mut SyncHooks::default()),
        Err(Error::InsufficientSpace { .. })
    ));

    let mut phases = vec![];
    let mut progress = |p: &lime_ipod::sync::Progress| phases.push(p.phase.clone());
    let mut art = |t: &LibraryTrack| (t.key != 12).then(|| RgbaImage::solid(300, 300, [200, 10, 10, 255]));
    let opts = SyncOptions { free_space_override: Some(1 << 30), ..Default::default() };
    let mut hooks = SyncHooks { artwork: Some(&mut art), progress: Some(&mut progress), cancel: None };
    let rep = apply_sync(&dev, &mut db, &tracks, &playlists, &plan, &opts, &mut hooks).unwrap();
    assert_eq!(rep.added, 3);
    assert_eq!(rep.bytes_copied, 12000);
    assert_eq!(rep.artwork_images, 2);
    assert!(phases.contains(&Phase::Copying) && phases.contains(&Phase::WritingDatabase));

    // files placed under Music/Fnn with 4-char names
    let back = DeviceDb::read_file(&dev.db_path()).unwrap();
    assert_eq!(back.tracks.len(), 3);
    for t in &back.tracks {
        let loc = t.location().unwrap();
        let parts: Vec<&str> = loc.split(':').collect();
        assert_eq!(&parts[..3], &["", "iPod_Control", "Music"]);
        assert!(parts[3].starts_with('F') && parts[3].len() == 3);
        let stem = parts[4].split('.').next().unwrap();
        assert_eq!(stem.len(), 4);
        let p = location_to_path(&fx.root, loc).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), t.size);
    }
    assert_eq!(back.tracks.iter().map(|t| t.dbid).collect::<Vec<_>>(), vec![11, 12, 13]);
    assert_eq!(back.playlists[1].name, "Mix");
    assert_eq!(back.playlists[1].track_ids(), vec![back.track_by_dbid(13).unwrap().id, back.track_by_dbid(11).unwrap().id]);
    // artwork linked
    let t1 = back.track_by_dbid(11).unwrap();
    assert_eq!(t1.artwork_count, 1);
    assert_eq!(back.track_by_dbid(12).unwrap().artwork_count, 0);
    let adb = std::fs::read(dev.artwork_dir().join("ArtworkDB")).unwrap();
    let imgs = read_artwork_db(&adb).unwrap();
    assert_eq!(imgs.len(), 2);
    assert!(imgs.iter().any(|i| i.image_id == t1.artwork_id && i.track_dbid == 11));
    // 5G video album art: 1028 (100x100) and 1029 (200x200); photo formats skipped
    assert!(dev.artwork_dir().join("F1028_1.ithmb").exists());
    assert!(dev.artwork_dir().join("F1029_1.ithmb").exists());
    assert!(!dev.artwork_dir().join("F1027_1.ithmb").exists());

    // second plan: nothing to do
    let plan2 = plan_sync(&back, &tracks, true);
    assert!(plan2.ops.is_empty(), "{:?}", plan2.ops);
    assert_eq!(plan2.unchanged, 3);

    // drop "One", change "Two"'s file, retitle "Three"
    let old_one = location_to_path(&fx.root, back.track_by_dbid(11).unwrap().location().unwrap()).unwrap();
    let old_two = location_to_path(&fx.root, back.track_by_dbid(12).unwrap().location().unwrap()).unwrap();
    tracks.remove(0);
    std::fs::write(&tracks[0].path, vec![1u8; 4500]).unwrap();
    tracks[0].file_size = 4500;
    tracks[1].title = Some("Three (Remastered)".into());
    let mut db = back;
    let plan3 = plan_sync(&db, &tracks, true);
    assert!(plan3.ops.contains(&SyncOp::Remove { track_id: db.track_by_dbid(11).unwrap().id, dbid: 11 }));
    assert!(plan3.ops.iter().any(|o| matches!(o, SyncOp::Replace { key: 12, .. })));
    assert!(plan3.ops.iter().any(|o| matches!(o, SyncOp::UpdateMeta { key: 13, .. })));
    // Only files this sync wrote may be deleted.
    assert_eq!(rep.written.len(), 3);
    let ours = rep.written.clone();
    let may = |d: u64, l: &str| ours.iter().any(|(k, lo, _)| *k == d && lo == l);
    let opts = SyncOptions { may_delete: Some(&may), ..opts };
    let rep3 = apply_sync(&dev, &mut db, &tracks, &playlists, &plan3, &opts, &mut SyncHooks::default()).unwrap();
    assert_eq!((rep3.removed, rep3.replaced, rep3.updated), (1, 1, 1));
    assert!(!old_one.exists());
    assert!(!old_two.exists());
    let back3 = DeviceDb::read_file(&dev.db_path()).unwrap();
    assert_eq!(back3.tracks.len(), 2);
    assert_eq!(back3.track_by_dbid(12).unwrap().size, 4500);
    assert_eq!(back3.track_by_dbid(13).unwrap().title(), Some("Three (Remastered)"));
    assert_eq!(back3.playlists[1].items.len(), 1);
    assert_eq!(back3.tracks[0].id, 100, "ids renumbered densely");
}

#[test]
fn cancel_writes_consistent_db() {
    let fx = fixture("iPodFamily: 7\n");
    let dev = probe(&fx.root).unwrap();
    let tracks = vec![lib_track(&fx.src, 1, "A", "mp3", 100), lib_track(&fx.src, 2, "B", "mp3", 100)];
    let mut db = DeviceDb::new("x");
    let plan = plan_sync(&db, &tracks, true);
    let cancel = AtomicBool::new(true);
    let opts = SyncOptions { free_space_override: Some(1 << 30), ..Default::default() };
    let mut hooks = SyncHooks { cancel: Some(&cancel), ..Default::default() };
    let rep = apply_sync(&dev, &mut db, &tracks, &[], &plan, &opts, &mut hooks).unwrap();
    assert!(rep.cancelled);
    assert_eq!(rep.added, 0);
    let back = DeviceDb::read_file(&dev.db_path()).unwrap();
    assert!(back.tracks.is_empty());
    // no partial files left
    for e in walk(&dev.music_dir()) {
        assert!(!e.to_string_lossy().ends_with("lime-part"));
    }
}

fn walk(p: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                v.extend(walk(&e.path()));
            } else {
                v.push(e.path());
            }
        }
    }
    v
}

#[test]
fn shuffle_sync_writes_shuffle_db() {
    let fx = fixture("");
    std::fs::create_dir_all(fx.root.join(CONTROL_DIR).join(DB_DIR)).unwrap();
    std::fs::write(fx.root.join(CONTROL_DIR).join(DB_DIR).join(SHUFFLE_DB_FILE), b"bdhs").unwrap();
    let dev = probe(&fx.root).unwrap();
    let mut tracks = vec![lib_track(&fx.src, 5, "S1", "mp3", 10), lib_track(&fx.src, 6, "S2", "m4a", 10)];
    tracks[1].kind = MediaKind::Podcast;
    let mut db = DeviceDb::new("Shuffle");
    let plan = plan_sync(&db, &tracks, true);
    let opts = SyncOptions { free_space_override: Some(1 << 30), ..Default::default() };
    apply_sync(&dev, &mut db, &tracks, &[], &plan, &opts, &mut SyncHooks::default()).unwrap();
    let sd = std::fs::read(fx.root.join(CONTROL_DIR).join(DB_DIR).join(SHUFFLE_DB_FILE)).unwrap();
    let paths = shuffledb::parse_new_paths(&sd).unwrap();
    assert_eq!(paths.len(), 2);
    assert!(paths[0].starts_with("/iPod_Control/Music/F0"));
    assert_eq!(u32_at(&sd, 0x20), 1, "one non-podcast track");
    // podcast playlist present in the DB
    let back = DeviceDb::read_file(&dev.db_path()).unwrap();
    assert!(back.playlists.iter().any(|p| p.podcast && p.items.len() == 1));
    assert!(back.track_by_dbid(6).unwrap().podcast);
}

#[test]
fn hash58_classic_signed_with_builtin_key() {
    let fx = fixture("iPodFamily: 11\nFirewireGuid: 0x000A270012345678\n");
    let dev = probe(&fx.root).unwrap();
    assert_eq!(dev.capabilities.writability, Writability::ReadWrite);
    let tracks = vec![lib_track(&fx.src, 1, "A", "mp3", 100), lib_track(&fx.src, 2, "B", "m4a", 200)];
    let mut db = DeviceDb::new("Classic");
    let plan = plan_sync(&db, &tracks, true);
    let opts = SyncOptions { free_space_override: Some(1 << 30), ..Default::default() };
    apply_sync(&dev, &mut db, &tracks, &[], &plan, &opts, &mut SyncHooks::default()).unwrap();
    let bytes = std::fs::read(dev.db_path()).unwrap();
    let guid = [0x00, 0x0A, 0x27, 0x00, 0x12, 0x34, 0x56, 0x78];
    assert!(verify_hash58_for_guid(&bytes, &guid));
    assert!(!verify_hash58_for_guid(&bytes, &[0x00, 0x0A, 0x27, 0x00, 0x12, 0x34, 0x56, 0x79]));
    assert_eq!(u16::from_le_bytes([bytes[0x30], bytes[0x31]]), 1);
    assert_eq!(bytes[0x70] & 1, 1);
    let back = DeviceDb::parse(&bytes).unwrap();
    assert_eq!(back.tracks.len(), 2);
    assert_eq!(&back.tracks[0].filetype, b"MP3 ");
    assert_eq!(&back.tracks[1].filetype, b"M4A ");
    assert_eq!(back.tracks[1].audio_format, 51);
    // a second sync with no changes re-signs consistently
    let mut db2 = DeviceDb::read_file(&dev.db_path()).unwrap();
    let plan2 = plan_sync(&db2, &tracks, true);
    assert_eq!(plan2.unchanged, 2);
    apply_sync(&dev, &mut db2, &tracks, &[], &plan2, &opts, &mut SyncHooks::default()).unwrap();
    assert!(verify_hash58_for_guid(&std::fs::read(dev.db_path()).unwrap(), &guid));
}

#[test]
fn hash58_without_guid_is_refused() {
    let fx = fixture("iPodFamily: 11\n");
    let dev = lime_ipod::device::probe_with(&fx.root, false).unwrap();
    assert_eq!(dev.capabilities.writability, Writability::NeedsHash58Key);
    let tracks = vec![lib_track(&fx.src, 1, "A", "mp3", 100)];
    let mut db = DeviceDb::new("Classic");
    let plan = plan_sync(&db, &tracks, true);
    let opts = SyncOptions { free_space_override: Some(1 << 30), ..Default::default() };
    let err = apply_sync(&dev, &mut db, &tracks, &[], &plan, &opts, &mut SyncHooks::default());
    assert!(matches!(err, Err(Error::Unsupported(_))));
    assert!(!dev.music_dir().exists(), "nothing copied when refused");
}

#[test]
fn hash58_custom_provider_still_honoured() {
    let fx = fixture("iPodFamily: 11\nFirewireGuid: 0x000A270012345678\n");
    let dev = probe(&fx.root).unwrap();
    let tracks = vec![lib_track(&fx.src, 1, "A", "mp3", 100)];
    let mut db = DeviceDb::new("Classic");
    let plan = plan_sync(&db, &tracks, true);
    let key = FixedKey(b"test-key-material".to_vec());
    let opts = SyncOptions { hash58_key: Some(&key), free_space_override: Some(1 << 30), ..Default::default() };
    apply_sync(&dev, &mut db, &tracks, &[], &plan, &opts, &mut SyncHooks::default()).unwrap();
    let bytes = std::fs::read(dev.db_path()).unwrap();
    assert!(verify_hash58(&bytes, b"test-key-material"));
    assert_eq!(bytes[0x30], 1);
    assert_eq!(DeviceDb::parse(&bytes).unwrap().tracks.len(), 1);
}

#[test]
fn nano6_is_read_only() {
    let fx = fixture("iPodFamily: 17\n");
    let dev = probe(&fx.root).unwrap();
    let db = DeviceDb::new("n");
    let plan = plan_sync(&db, &[], true);
    let opts = SyncOptions { free_space_override: Some(1 << 30), ..Default::default() };
    assert!(matches!(lime_ipod::sync::preflight(&dev, &plan, &opts), Err(Error::Unsupported(_))));
}

#[test]
fn play_counts_file_merge_and_delete() {
    use lime_ipod::playcounts::*;
    let fx = fixture("iPodFamily: 6\n");
    let dev = probe(&fx.root).unwrap();
    let mut db = sample_db(2);
    std::fs::create_dir_all(dev.db_dir()).unwrap();
    let same = PlayCountEntry { rating: Some(60), ..Default::default() };
    let pc = build_play_counts(&[PlayCountEntry { plays: 3, ..same }, same]);
    std::fs::write(dev.db_dir().join("Play Counts"), pc).unwrap();
    let d = merge_play_counts_file(&mut db, &dev.db_dir(), 1_700_000_000);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].dbid, 0x1000);
    assert_eq!(db.tracks[0].play_count, 3);
    delete_device_stats(&dev.db_dir()).unwrap();
    assert!(!dev.db_dir().join("Play Counts").exists());
}

/// Minimal M4A (moov with one AAC sound track + iTunSMPB/iTunNORM freeform
/// items, then mdat) so the sync reads gapless and Sound Check from it.
fn tiny_m4a() -> Vec<u8> {
    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }
    fn ff(name: &str, value: &str) -> Vec<u8> {
        let mean = [&[0u8; 4][..], MP4_FREEFORM_MEAN.as_bytes()].concat();
        let nm = [&[0u8; 4][..], name.as_bytes()].concat();
        let data = [&[0, 0, 0, 1, 0, 0, 0, 0][..], value.as_bytes()].concat();
        bx(b"----", &[bx(b"mean", &mean), bx(b"name", &nm), bx(b"data", &data)].concat())
    }
    let mut mvhd = vec![0u8; 100];
    mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&44100u32.to_be_bytes());
    mdhd[16..20].copy_from_slice(&(441000u32 + 2112 + 312).to_be_bytes());
    let mut hdlr = vec![0u8; 24];
    hdlr[8..12].copy_from_slice(b"soun");
    let stsd = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &bx(b"mp4a", &[0u8; 28])].concat();
    let mdia = bx(b"mdia", &[bx(b"mdhd", &mdhd), bx(b"hdlr", &hdlr), bx(b"minf", &bx(b"stbl", &bx(b"stsd", &stsd)))].concat());
    let ilst = bx(
        b"ilst",
        &[
            ff("iTunSMPB", " 00000000 00000840 00000138 000000000006BAA8 00000000"),
            ff("iTunNORM", " 00000500 00000600 00000000 00000000 00000000 00000000 00000000 00000000 00000000 00000000"),
        ]
        .concat(),
    );
    let moov = bx(b"moov", &[bx(b"mvhd", &mvhd), bx(b"trak", &mdia), bx(b"udta", &bx(b"meta", &[vec![0u8; 4], ilst].concat()))].concat());
    [bx(b"ftyp", b"M4A \0\0\0\0M4A mp42"), moov, bx(b"mdat", &[0u8; 256])].concat()
}

#[test]
fn classic_end_to_end_artwork_gapless_soundcheck() {
    let fx = fixture("iPodFamily: 11\nFirewireGuid: 0x000A27001A2B3C4D\n");
    let dev = probe(&fx.root).unwrap();
    assert_eq!(dev.display_name(), "iPod classic");
    let p = fx.src.join("Song.m4a");
    std::fs::write(&p, tiny_m4a()).unwrap();
    let md = std::fs::metadata(&p).unwrap();
    let lt = LibraryTrack {
        key: 77,
        path: p,
        title: Some("Song".into()),
        album: Some("Gapless Album".into()),
        duration_ms: 10_000,
        sample_rate: 44100,
        codec: Some("AAC".into()),
        file_size: md.len(),
        file_mtime: lime_ipod::sync::mtime_unix(&md),
        ..Default::default()
    };
    let tracks = vec![lt];
    let mut db = DeviceDb::new("Classic");
    let plan = plan_sync(&db, &tracks, true);
    let mut art = |_: &LibraryTrack| Some(RgbaImage::solid(500, 500, [10, 200, 10, 255]));
    let opts = SyncOptions { free_space_override: Some(1 << 30), ..Default::default() };
    let mut hooks = SyncHooks { artwork: Some(&mut art), progress: None, cancel: None };
    let rep = apply_sync(&dev, &mut db, &tracks, &[], &plan, &opts, &mut hooks).unwrap();
    assert_eq!((rep.added, rep.artwork_images), (1, 1));

    let bytes = std::fs::read(dev.db_path()).unwrap();
    assert!(verify_hash58_for_guid(&bytes, &[0x00, 0x0A, 0x27, 0x00, 0x1A, 0x2B, 0x3C, 0x4D]));
    let back = DeviceDb::parse(&bytes).unwrap();
    let t = &back.tracks[0];
    assert_eq!(t.soundcheck, 0x600);
    assert_eq!((t.pregap, t.postgap, t.sample_count), (2112, 312, 441000));
    assert_eq!(&t.filetype, b"M4A ");
    assert_eq!(t.audio_format, 51);
    assert_eq!(t.artwork_count, 1);
    // raw mhit offsets (spec 04 §5.3.1)
    let it = bytes.windows(4).position(|w| w == b"mhit").unwrap();
    assert_eq!(u32_at(&bytes, it + 0x4C), 0x600);
    assert_eq!(u32_at(&bytes, it + 0xB8), 2112);
    assert_eq!(u32_at(&bytes, it + 0xBC), 441000);
    assert_eq!(u32_at(&bytes, it + 0xC8), 312);
    assert_eq!(u32_at(&bytes, it + 0x160), t.artwork_id);

    // classic album-art formats only (no photo/TV formats)
    let mut names: Vec<String> = std::fs::read_dir(dev.artwork_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    assert_eq!(names, ["ArtworkDB", "F1055_1.ithmb", "F1060_1.ithmb", "F1061_1.ithmb"]);
    let f1060 = std::fs::read(dev.artwork_dir().join("F1060_1.ithmb")).unwrap();
    assert_eq!(f1060.len(), 320 * 320 * 2);
    let f1061 = std::fs::read(dev.artwork_dir().join("F1061_1.ithmb")).unwrap();
    assert_eq!(f1061.len(), 56 * 56 * 2);
    let imgs = read_artwork_db(&std::fs::read(dev.artwork_dir().join("ArtworkDB")).unwrap()).unwrap();
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0].track_dbid, 77);
    assert_eq!(imgs[0].image_id, t.artwork_id);
    assert_eq!(imgs[0].thumbs.len(), 3);
}

/// Audit F2: only device-layout locations are accepted.
#[test]
fn device_locations_are_validated() {
    use lime_ipod::sync::valid_location;
    let ios = format!(":{IOS_CONTROL_DIR}:Music:F123:X.flac");
    for ok in [":iPod_Control:Music:F00:ABCD.mp3", ":IPOD_CONTROL:MUSIC:f49:libgpod_1.M4A", ios.as_str()] {
        assert!(valid_location(ok), "{ok}");
    }
    for bad in [
        ":..:Documents:ipod-victim.docx",
        ":iPod_Control:Music:..:x.mp3",
        ":iPod_Control:Music:F00:..",
        ":iPod_Control:Music:F00:a:b.mp3",
        r":\\localhost\C$\Users\x\victim.docx",
        r":C:\Windows\x.mp3",
        "iPod_Control:Music:F00:ABCD.mp3",
        ":iPod_Control:Music:F00:AB CD.mp3",
        ":iPod_Control:Music:F00:ABCD",
        ":iPod_Control:Music:F0:ABCD.mp3",
        ":iPod_Control:Music:F0000:ABCD.mp3",
        ":iPod_Control:Music:F00:CON.mp3",
        ":iPod_Control:Artwork:F00:ABCD.mp3",
        ":iPod_Control:Music:F00:ABCD.toolong",
        "",
    ] {
        assert!(!valid_location(bad), "{bad}");
        assert!(location_to_path(Path::new("X:\\"), bad).is_none());
    }
}

/// Audit F2/F3: hostile device database locations and junctions on the device are
/// never deleted through, even when the caller allows every delete.
#[test]
fn hostile_locations_and_junctions_are_not_deleted() {
    let fx = fixture("iPodFamily: 6\n");
    let dev = probe(&fx.root).unwrap();
    let outside = fx.root.parent().unwrap().join("Documents");
    std::fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("victim.mp3");
    std::fs::write(&victim, b"precious").unwrap();
    let mut db = DeviceDb::new("iPod");
    for (dbid, loc) in [(1u64, ":..:Documents:victim.mp3".to_string()), (2, format!(":{}", victim.display())), (3, ":iPod_Control:Music:F01:VICT.mp3".into())] {
        let mut t = lime_ipod::Track { dbid, ..Default::default() };
        t.set(lime_ipod::devicedb::mhod::LOCATION, loc);
        db.add_track(t);
    }
    // F01 is a junction to the victim's folder.
    std::fs::create_dir_all(dev.music_dir()).unwrap();
    let junction = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(dev.music_dir().join("F01"))
        .arg(&outside)
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    std::fs::copy(&victim, outside.join("VICT.mp3")).unwrap();
    let plan = plan_sync(&db, &[], true);
    assert_eq!(plan.removes(), 3);
    let all = |_: u64, _: &str| true;
    let opts = SyncOptions { free_space_override: Some(1 << 30), may_delete: Some(&all), ..Default::default() };
    let r = apply_sync(&dev, &mut db, &[], &[], &plan, &opts, &mut SyncHooks::default()).unwrap();
    assert_eq!(r.removed, if junction { 0 } else { 1 }, "{:?}", r.warnings);
    assert!(victim.exists());
    assert!(outside.join("VICT.mp3").exists());
    for loc in [":..:Documents:victim.mp3", ":iPod_Control:Music:F01:VICT.mp3"] {
        assert!(lime_ipod::sync::delete_device_file(&dev, loc).is_err() || !junction);
    }
    assert!(victim.exists() && outside.join("VICT.mp3").exists());
}
