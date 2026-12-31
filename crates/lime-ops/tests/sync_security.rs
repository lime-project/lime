//! Regression tests for the sync security audit (F1–F3): hostile
//! manifests / device database locations and links on the target never lead to
//! deletes outside it, and files Lime cannot confirm it wrote are only
//! removed after the user confirmed the listed paths.

use lime_ops::fit::{self, ExecCtx, FitProgress, FitReport, Prepared, SyncSettings};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn victim(p: &Path) -> PathBuf {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"precious user data").unwrap();
    p.to_path_buf()
}

fn run(db: &mut lime_db::Db, prep: Prepared, base: &Path) -> FitReport {
    let lib = fit::load_library(db).unwrap();
    let settings = SyncSettings::default();
    let mut model = fit::EncodeSizeModel::new(&lib, &prep.state().encode);
    let fp = fit::plan(&lib, prep.state(), &settings, &mut model).unwrap();
    let cache = lime_encode::TranscodeCache::open(base.join("cache"), 1 << 30).unwrap();
    let cancel = AtomicBool::new(false);
    let mut progress = |_: &FitProgress| {};
    let backups = base.join("ipod-backups");
    let mut ctx = ExecCtx { cache: &cache, workers: 1, cancel: &cancel, progress: &mut progress, backups: &backups };
    fit::execute(db, prep, &lib, &fp, &settings, &mut ctx).unwrap()
}

fn preview(db: &lime_db::Db, prep: &Prepared) -> Vec<fit::Removal> {
    let lib = fit::load_library(db).unwrap();
    let settings = SyncSettings::default();
    let mut model = fit::EncodeSizeModel::new(&lib, &prep.state().encode);
    let fp = fit::plan(&lib, prep.state(), &settings, &mut model).unwrap();
    fit::removal_preview(prep, &fp)
}

/// Audit F1/F2 (folder): `..` / absolute manifest paths are ignored even
/// with removals confirmed; a valid orphan inside the folder is listed and
/// only removed after confirmation.
#[test]
fn folder_orphans_need_confirmation_and_never_escape() {
    let t = tempfile::tempdir().unwrap();
    let base = t.path();
    let dest = base.join("usbstick");
    let v1 = victim(&base.join("Documents/novel.docx"));
    let v2 = victim(&base.join("Other/abs.txt"));
    let v3 = victim(&base.join("Other/playlist-victim.m3u8"));
    let orphan = victim(&dest.join("Artist/Album/01 Gone.mp3"));
    let manifest = serde_json::json!({
        "version": 1,
        "files": {
            "../Documents/novel.docx": {"track_id": 999999, "src_size": 1, "src_mtime": 1, "dst_size": 18},
            v2.to_string_lossy(): {"track_id": 999998, "src_size": 1, "src_mtime": 1, "dst_size": 18},
            "Artist/Album/01 Gone.mp3": {"track_id": 999997, "src_size": 1, "src_mtime": 1, "dst_size": 18}
        },
        "playlists": [v3.to_string_lossy(), "../Other/playlist-victim.m3u8"]
    });
    std::fs::write(dest.join(".lime-sync.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
    let mut db = lime_db::Db::open(&base.join("library.db")).unwrap();

    let prep = fit::prepare(&db, &dest).unwrap();
    let list = preview(&db, &prep);
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].path, "Artist/Album/01 Gone.mp3");
    assert!(list[0].needs_confirmation);
    let rep = run(&mut db, prep, base);
    assert_eq!(rep.removed, 0);
    assert!(orphan.exists(), "not removed without confirmation");

    let mut prep = fit::prepare(&db, &dest).unwrap();
    prep.set_confirm_removals(true);
    let rep = run(&mut db, prep, base);
    assert_eq!(rep.removed, 1);
    assert!(!orphan.exists(), "removed after confirmation");
    for v in [&v1, &v2, &v3] {
        assert!(v.exists(), "{} deleted", v.display());
    }
    assert!(dest.join("Artist/Album").exists(), "folders Lime did not create are not pruned");
}

fn fake_classic(root: &Path) -> lime_ipod::DeviceInfo {
    std::fs::create_dir_all(root.join("iPod_Control/Device")).unwrap();
    std::fs::create_dir_all(root.join(lime_ipod::names::CONTROL_DIR).join(lime_ipod::names::DB_DIR)).unwrap();
    std::fs::write(root.join("iPod_Control/Device/SysInfo"), "iPodFamily: 11\nModelNumStr: xA623\nFirewireGuid: 0x000A27001A2B3C4D\n").unwrap();
    lime_ipod::device::probe_with(root, false).unwrap()
}

/// Audit F2/F3 (iPod): device database locations outside the device layout
/// (`:..:`, UNC) are never deleted, even confirmed; Lime-keyed orphans with
/// valid locations are only removed after confirmation.
#[test]
fn ipod_hostile_locations_and_orphans() {
    let t = tempfile::tempdir().unwrap();
    let base = t.path();
    let root = base.join("IPOD");
    let dev = fake_classic(&root);
    let v1 = victim(&base.join("Documents/ipod-victim.docx"));
    let v2 = victim(&base.join("Documents/unc-victim.docx"));
    let orphan = victim(&dev.music_dir().join("F00/ABCD.mp3"));
    let abs = std::path::absolute(&v2).unwrap().to_string_lossy().to_string();
    // An absolute path off the device: a UNC share on Windows, a rooted
    // path elsewhere (":" is the iPod separator, so "::" starts at "/").
    #[cfg(windows)]
    let outside = {
        let (drive, rest) = abs.split_once(":\\").unwrap();
        format!(":\\\\localhost\\{drive}$\\{rest}")
    };
    #[cfg(not(windows))]
    let outside = format!(":{}", abs.replace('/', ":"));
    let mut db0 = lime_ipod::DeviceDb::new("iPod");
    for (n, loc) in [
        (1u64, ":..:Documents:ipod-victim.docx".to_string()),
        (2, outside),
        (3, ":iPod_Control:Music:F00:ABCD.mp3".to_string()),
    ] {
        let mut tr = lime_ipod::Track { dbid: lime_ops::ext_ids::LOCAL_KEY_PREFIX | n, ..Default::default() };
        tr.set(lime_ipod::devicedb::mhod::LOCATION, loc);
        db0.add_track(tr);
    }
    lime_ipod::sync::write_device_db(&dev, &db0, None).unwrap();
    let mut db = lime_db::Db::open(&base.join("library.db")).unwrap();

    let prep = fit::prepare_ipod(&db, &dev).unwrap();
    let list = preview(&db, &prep);
    assert_eq!(list.len(), 3);
    assert!(list.iter().all(|r| r.needs_confirmation));
    let rep = run(&mut db, prep, base);
    assert_eq!(rep.removed, 0);
    assert!(orphan.exists());

    let mut prep = fit::prepare_ipod(&db, &dev).unwrap();
    prep.set_confirm_removals(true);
    let rep = run(&mut db, prep, base);
    assert_eq!(rep.removed, 1, "{:?}", rep.warnings);
    assert!(!orphan.exists());
    assert!(v1.exists() && v2.exists());
    let back = lime_ipod::DeviceDb::read_file(&dev.db_path()).unwrap();
    assert_eq!(back.tracks.len(), 2, "tracks with invalid locations stay in the database");
}

/// Audit F3: a device whose Music folder is a junction is refused.
#[test]
fn ipod_linked_music_folder_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let base = t.path();
    let root = base.join("IPOD");
    let dev = fake_classic(&root);
    let outside = base.join("Elsewhere");
    let v = victim(&outside.join("F00/ABCD.mp3"));
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(dev.music_dir())
        .arg(&outside)
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("mklink /J unavailable; skipping");
        return;
    }
    assert!(lime_ipod::sync::music_root(&dev).is_err());
    assert!(lime_ipod::sync::delete_device_file(&dev, ":iPod_Control:Music:F00:ABCD.mp3").is_err());
    assert!(v.exists());
}
