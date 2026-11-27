use lime_sync::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

struct Fx {
    _tmp: tempfile::TempDir,
    src: PathBuf,
    dest: PathBuf,
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("lib");
    let dest = tmp.path().join("USB");
    std::fs::create_dir_all(&src).unwrap();
    Fx { _tmp: tmp, src, dest }
}

#[allow(clippy::too_many_arguments)]
fn track(dir: &Path, id: u64, artist: &str, album: &str, title: &str, no: u32, ext: &str, len: usize) -> SyncTrack {
    let src = dir.join(format!("{id}.{ext}"));
    std::fs::write(&src, vec![id as u8; len]).unwrap();
    SyncTrack {
        id,
        src,
        title: Some(title.into()),
        artist: Some(artist.into()),
        album: Some(album.into()),
        track_no: Some(no),
        duration_ms: 61_500,
        ..Default::default()
    }
}

fn opts(dest: &Path) -> SyncOptions<'static> {
    SyncOptions {
        dest_root: dest.to_path_buf(),
        record_dir: Some(dest.parent().unwrap().join("records")),
        free_space_override: Some(1 << 30),
        ..Default::default()
    }
}

fn run(tracks: &[SyncTrack], pls: &[SyncPlaylist], o: &SyncOptions) -> Report {
    sync(tracks, pls, o, &mut |_| {}, None).unwrap()
}

#[test]
fn mirror_skip_move_delete() {
    let f = fx();
    let mut tracks = vec![
        track(&f.src, 1, "AC/DC", "Back in Black", "Hells Bells", 1, "mp3", 100),
        track(&f.src, 2, "AC/DC", "Back in Black", "Shoot to Thrill", 2, "mp3", 200),
        track(&f.src, 3, "Björk", "Post", "Army of Me", 1, "flac", 300),
    ];
    let pls = vec![SyncPlaylist { name: "Road: Trip?".into(), track_ids: vec![3, 1, 99] }];
    let o = opts(&f.dest);

    let mut phases = vec![];
    let r = sync(&tracks, &pls, &o, &mut |p| phases.push(p.phase.clone()), None).unwrap();
    assert_eq!(r.copied, 3);
    assert_eq!(r.bytes_copied, 600);
    assert!(phases.contains(&Phase::Copying) && phases.last() == Some(&Phase::Done));
    let p1 = f.dest.join("AC_DC/Back in Black/01 Hells Bells.mp3");
    assert_eq!(std::fs::read(&p1).unwrap().len(), 100);
    assert!(f.dest.join("Björk/Post/01 Army of Me.flac").exists());
    let m3u = std::fs::read_to_string(f.dest.join("Road_ Trip_.m3u8")).unwrap();
    assert_eq!(
        m3u,
        "#EXTM3U\n#EXTINF:62,Björk - Army of Me\nBjörk/Post/01 Army of Me.flac\n#EXTINF:62,AC/DC - Hells Bells\nAC_DC/Back in Black/01 Hells Bells.mp3\n"
    );
    let manifest = Manifest::load(&f.dest);
    assert_eq!(manifest.files.len(), 3);
    assert_eq!(manifest.files["AC_DC/Back in Black/01 Hells Bells.mp3"].track_id, 1);

    // nothing changed
    let r = run(&tracks, &pls, &o);
    assert_eq!((r.copied, r.unchanged, r.moved, r.deleted), (0, 3, 0, 0));

    // source changed → recopy; retag → move
    std::fs::write(&tracks[1].src, vec![9u8; 250]).unwrap();
    tracks[0].title = Some("Hells Bells (Live)".into());
    let p = plan(&tracks, &o);
    assert!(p.ops.iter().any(|op| matches!(op, Op::Move { track_id: 1, .. })));
    assert!(p.ops.iter().any(|op| matches!(op, Op::Copy { track_id: 2, overwrite: true, .. })));
    let r = run(&tracks, &pls, &o);
    assert_eq!((r.copied, r.moved, r.unchanged), (1, 1, 1));
    assert!(!p1.exists());
    assert!(f.dest.join("AC_DC/Back in Black/01 Hells Bells (Live).mp3").exists());
    assert_eq!(std::fs::read(f.dest.join("AC_DC/Back in Black/02 Shoot to Thrill.mp3")).unwrap().len(), 250);

    // foreign files are never touched
    std::fs::write(f.dest.join("foreign.txt"), b"keep me").unwrap();
    std::fs::write(f.dest.join("Björk/Post/other.mp3"), b"x").unwrap();

    // deselect Björk: kept without delete_removed, removed with it
    let rest = tracks[..2].to_vec();
    let r = run(&rest, &[], &o);
    assert_eq!(r.deleted, 0);
    assert!(f.dest.join("Björk/Post/01 Army of Me.flac").exists());
    assert!(!f.dest.join("Road_ Trip_.m3u8").exists(), "stale playlist removed");
    let o2 = SyncOptions { delete_removed: true, ..opts(&f.dest) };
    let r = run(&rest, &[], &o2);
    assert_eq!(r.deleted, 1);
    assert!(!f.dest.join("Björk/Post/01 Army of Me.flac").exists());
    assert!(f.dest.join("Björk/Post/other.mp3").exists());
    assert!(f.dest.join("foreign.txt").exists());

    // once the foreign file is gone the empty dirs get pruned on the next delete
    std::fs::remove_file(f.dest.join("Björk/Post/other.mp3")).unwrap();
    let r = run(&rest[..1], &[], &o2);
    assert_eq!(r.deleted, 1);
    assert!(!f.dest.join("AC_DC/Back in Black/02 Shoot to Thrill.mp3").exists());
}

#[test]
fn prunes_empty_dirs() {
    let f = fx();
    let t = vec![track(&f.src, 1, "Solo", "One", "X", 1, "mp3", 10), track(&f.src, 2, "Other", "Two", "Y", 1, "mp3", 10)];
    let o = SyncOptions { delete_removed: true, ..opts(&f.dest) };
    run(&t, &[], &o);
    run(&t[1..], &[], &o);
    assert!(!f.dest.join("Solo").exists());
    assert!(f.dest.join("Other/Two/01 Y.mp3").exists());
}

#[test]
fn collisions_get_suffix() {
    let f = fx();
    let t = vec![track(&f.src, 1, "A", "B", "Same", 1, "mp3", 10), track(&f.src, 2, "a", "b", "same", 1, "mp3", 20)];
    let p = plan(&t, &opts(&f.dest));
    assert_eq!(p.dest_of[&1], "A/B/01 Same.mp3");
    assert_eq!(p.dest_of[&2], "a/b/01 same (2).mp3");
}

#[test]
fn playlist_subdir_relative_paths() {
    let f = fx();
    let t = vec![track(&f.src, 1, "A", "B", "C", 1, "mp3", 10)];
    let o = SyncOptions { playlist_dir: "Playlists".into(), ..opts(&f.dest) };
    run(&t, &[SyncPlaylist { name: "P".into(), track_ids: vec![1] }], &o);
    let s = std::fs::read_to_string(f.dest.join("Playlists/P.m3u8")).unwrap();
    assert!(s.contains("\n../A/B/01 C.mp3\n"));
}

#[test]
fn free_space_and_cancel() {
    let f = fx();
    let t = vec![track(&f.src, 1, "A", "B", "C", 1, "mp3", 5000)];
    let o = SyncOptions { free_space_override: Some(100), ..opts(&f.dest) };
    assert!(matches!(sync(&t, &[], &o, &mut |_| {}, None), Err(Error::InsufficientSpace { needed: 5000, available: 100 })));

    let cancel = AtomicBool::new(true);
    let r = sync(&t, &[], &opts(&f.dest), &mut |_| {}, Some(&cancel)).unwrap();
    assert!(r.cancelled);
    assert_eq!(r.copied, 0);
    assert!(!f.dest.join("A").join("B").join("01 C.mp3").exists());
    assert!(f.dest.join(MANIFEST_NAME).exists());
}

#[test]
fn hash_mode_ignores_mtime_only_changes() {
    let f = fx();
    let t = vec![track(&f.src, 1, "A", "B", "C", 1, "mp3", 64)];
    let o = SyncOptions { compare: CompareMode::Hash, ..opts(&f.dest) };
    assert_eq!(run(&t, &[], &o).copied, 1);
    let file = std::fs::File::options().write(true).open(&t[0].src).unwrap();
    file.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000)).unwrap();
    drop(file);
    assert_eq!(run(&t, &[], &o).unchanged, 1);
    // size+mtime mode would recopy
    let r = run(&t, &[], &opts(&f.dest));
    assert_eq!(r.copied, 1);
    // content change is caught by hash mode
    std::fs::write(&t[0].src, vec![7u8; 64]).unwrap();
    assert_eq!(run(&t, &[], &o).copied, 1);
}

struct FakeEncoder;
impl Transcoder for FakeEncoder {
    fn transcode(&self, src: &Path, dst: &Path, p: &TranscodeProfile) -> std::io::Result<()> {
        let mut data = format!("ENC:{}:", p.name).into_bytes();
        data.extend(std::fs::read(src)?);
        std::fs::write(dst, data)
    }
}

#[test]
fn transcoder_hook() {
    let f = fx();
    let t = vec![track(&f.src, 1, "A", "B", "Lossless", 1, "flac", 10), track(&f.src, 2, "A", "B", "Lossy", 2, "mp3", 10)];
    let enc = FakeEncoder;
    let prof = TranscodeProfile { name: "mp3-v0".into(), target_ext: "mp3".into(), bitrate_kbps: None, convert_exts: vec!["flac".into()] };
    let o = SyncOptions { transcoder: Some((&enc, prof.clone())), ..opts(&f.dest) };
    let r = run(&t, &[], &o);
    assert_eq!(r.copied, 2);
    let out = std::fs::read(f.dest.join("A/B/01 Lossless.mp3")).unwrap();
    assert!(out.starts_with(b"ENC:mp3-v0:"));
    assert_eq!(std::fs::read(f.dest.join("A/B/02 Lossy.mp3")).unwrap().len(), 10);
    assert_eq!(run(&t, &[], &o).unchanged, 2);
    // profile change re-encodes
    let o2 = SyncOptions { transcoder: Some((&enc, TranscodeProfile { name: "mp3-320".into(), ..prof })), ..opts(&f.dest) };
    assert_eq!(run(&t, &[], &o2).copied, 2);

    // passthrough copies as-is
    let pt = Passthrough;
    let pprof = TranscodeProfile { name: "none".into(), target_ext: String::new(), bitrate_kbps: None, convert_exts: vec![] };
    let o3 = SyncOptions { transcoder: Some((&pt, pprof)), dest_root: f.dest.join("pt"), ..opts(&f.dest) };
    run(&t, &[], &o3);
    assert_eq!(std::fs::read(f.dest.join("pt/A/B/01 Lossless.flac")).unwrap().len(), 10);
}

#[test]
fn missing_source_reported() {
    let f = fx();
    let mut t = track(&f.src, 1, "A", "B", "C", 1, "mp3", 10);
    t.src = f.src.join("gone.mp3");
    let p = plan(&[t], &opts(&f.dest));
    assert_eq!(p.missing.len(), 1);
    assert!(p.ops.is_empty());
}

#[test]
fn legacy_manifest_is_read_then_replaced() {
    let f = fx();
    let t = vec![track(&f.src, 1, "A", "B", "C", 1, "mp3", 64)];
    assert_eq!(run(&t, &[], &opts(&f.dest)).copied, 1);
    // Simulate a destination last synced before the rename (aMuse → Lime).
    std::fs::rename(f.dest.join(MANIFEST_NAME), f.dest.join(LEGACY_MANIFEST_NAME)).unwrap();
    assert!(!Manifest::load(&f.dest).files.is_empty());
    let r = run(&t, &[], &opts(&f.dest));
    assert_eq!(r.copied, 0, "files from the legacy manifest are recognised");
    assert!(f.dest.join(MANIFEST_NAME).exists());
    assert!(!f.dest.join(LEGACY_MANIFEST_NAME).exists());
}

// ------------------------------------------------- hostile destinations --

fn victim(p: &Path) -> PathBuf {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"precious user data").unwrap();
    p.to_path_buf()
}

fn write_manifest(dest: &Path, v: serde_json::Value) {
    std::fs::create_dir_all(dest).unwrap();
    std::fs::write(dest.join(MANIFEST_NAME), serde_json::to_vec(&v).unwrap()).unwrap();
}

/// Audit F1: `..`, absolute and UNC-style manifest paths are rejected on
/// load and never deleted, even with every delete option on.
#[test]
fn manifest_paths_outside_dest_are_never_deleted() {
    let f = fx();
    let base = f.dest.parent().unwrap().to_path_buf();
    let v_rel = victim(&base.join("Documents/thesis.docx"));
    let v_file = victim(&base.join("Elsewhere/photo.jpg"));
    let v_pl = victim(&base.join("Elsewhere/taxes.pdf"));
    let v_pl2 = victim(&base.join("Elsewhere/list.m3u8"));
    write_manifest(
        &f.dest,
        serde_json::json!({
            "version": 1,
            "files": {
                "../Documents/thesis.docx": {"track_id": 42, "src_size": 1, "src_mtime": 1, "dst_size": 18},
                v_file.to_string_lossy(): {"track_id": 43, "src_size": 1, "src_mtime": 1, "dst_size": 18},
                "a/../../Elsewhere/photo.jpg": {"track_id": 44, "src_size": 1, "src_mtime": 1, "dst_size": 18},
                "CON/x.mp3": {"track_id": 45, "src_size": 1, "src_mtime": 1, "dst_size": 18}
            },
            "playlists": [v_pl.to_string_lossy(), "../Elsewhere/list.m3u8"]
        }),
    );
    let o = SyncOptions { delete_removed: true, remove_unverified: true, ..opts(&f.dest) };
    let p = plan(&[], &o);
    assert!(p.ops.is_empty(), "{:?}", p.ops);
    assert!(p.unverified.is_empty());
    assert_eq!(p.rejected.len(), 6);
    let r = execute(&[], &[SyncPlaylist { name: "x".into(), track_ids: vec![] }], &p, &o, &mut |_| {}, None).unwrap();
    assert_eq!(r.deleted, 0);
    for v in [&v_rel, &v_file, &v_pl, &v_pl2] {
        assert!(v.exists(), "{} deleted", v.display());
    }
    // The invalid entries are dropped from the rewritten manifest.
    assert!(Manifest::load_checked(&f.dest).1.is_empty());
}

/// Audit F1b / F3: a junction placed inside the destination is never
/// followed, even for a file Lime's record lists.
#[test]
fn junction_in_dest_is_not_followed() {
    let f = fx();
    let base = f.dest.parent().unwrap().to_path_buf();
    let v = victim(&base.join("Private/diary.txt"));
    std::fs::create_dir_all(&f.dest).unwrap();
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(f.dest.join("Artist"))
        .arg(base.join("Private"))
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("mklink /J unavailable; skipping");
        return;
    }
    write_manifest(&f.dest, serde_json::json!({"version": 1, "files": {"Artist/diary.txt": {"track_id": 7, "src_size": 1, "src_mtime": 1, "dst_size": 18}}}));
    // Even a record claiming the file does not make the link followable.
    let mut rec = Record::load(opts(&f.dest).record_dir.as_deref(), &f.dest);
    rec.add_file("Artist/diary.txt", 18);
    rec.save().unwrap();
    let o = SyncOptions { delete_removed: true, remove_unverified: true, ..opts(&f.dest) };
    let p = plan(&[], &o);
    let r = execute(&[], &[], &p, &o, &mut |_| {}, None).unwrap();
    assert_eq!(r.deleted, 0);
    assert!(v.exists());
    // Copies into the junction are refused too.
    let t = vec![track(&f.src, 1, "Artist", "Album", "Song", 1, "mp3", 10)];
    let r = run(&t, &[], &opts(&f.dest));
    assert_eq!(r.copied, 0);
    assert!(!base.join("Private/Album").exists());
}

/// Files the manifest lists but Lime's local record does not are only
/// deleted after an explicit opt-in.
#[test]
fn unverified_files_need_opt_in() {
    let f = fx();
    let t = vec![track(&f.src, 1, "A", "B", "One", 1, "mp3", 10), track(&f.src, 2, "A", "B", "Two", 2, "mp3", 10)];
    run(&t, &[], &opts(&f.dest));
    // Another computer (no record), deselect track 2.
    let other = SyncOptions { delete_removed: true, record_dir: Some(f.dest.parent().unwrap().join("other-records")), ..opts(&f.dest) };
    let p = plan(&t[..1], &other);
    assert_eq!(p.deletes(), 0);
    assert_eq!(p.unverified, vec!["A/B/02 Two.mp3".to_string()]);
    let r = execute(&t[..1], &[], &p, &other, &mut |_| {}, None).unwrap();
    assert_eq!(r.deleted, 0);
    assert!(f.dest.join("A/B/02 Two.mp3").exists());
    let o = SyncOptions { remove_unverified: true, ..other };
    let r = sync(&t[..1], &[], &o, &mut |_| {}, None).unwrap();
    assert_eq!(r.deleted, 1);
    assert!(!f.dest.join("A/B/02 Two.mp3").exists());
    // No record at all: nothing is verified.
    let none = SyncOptions { delete_removed: true, record_dir: None, ..opts(&f.dest) };
    assert_eq!(plan(&[], &none).deletes(), 0);
}

/// A file replaced on the destination (size differs from what Lime wrote)
/// is not deleted as Lime's.
#[test]
fn changed_file_is_not_deleted() {
    let f = fx();
    let t = vec![track(&f.src, 1, "A", "B", "One", 1, "mp3", 10)];
    run(&t, &[], &opts(&f.dest));
    std::fs::write(f.dest.join("A/B/01 One.mp3"), b"user replaced this file").unwrap();
    let o = SyncOptions { delete_removed: true, ..opts(&f.dest) };
    let p = plan(&[], &o);
    assert_eq!(p.deletes(), 0);
    assert_eq!(p.unverified.len(), 1);
    run(&[], &[], &o);
    assert!(f.dest.join("A/B/01 One.mp3").exists());
}

/// Only folders Lime created are pruned.
#[test]
fn prune_keeps_folders_lime_did_not_create() {
    let f = fx();
    std::fs::create_dir_all(f.dest.join("Mine")).unwrap();
    let t = vec![track(&f.src, 1, "Mine", "Album", "X", 1, "mp3", 10)];
    let o = SyncOptions { delete_removed: true, ..opts(&f.dest) };
    run(&t, &[], &o);
    run(&[], &[], &o);
    assert!(!f.dest.join("Mine/Album").exists(), "Lime's folder pruned");
    assert!(f.dest.join("Mine").exists(), "the user's folder stays");
}
