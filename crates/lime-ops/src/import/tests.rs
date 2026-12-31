use super::*;
use crate::mb::HttpResponse;

fn flac(path: &Path, secs: f64) {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    let rate = 8000usize;
    let samples: Vec<i32> = (0..(secs * rate as f64) as usize).map(|i| (i % 50) as i32 - 25).collect();
    let cfg = flacenc::config::Encoder::default().into_verified().unwrap();
    let src = flacenc::source::MemSource::from_samples(&samples, 1, 16, rate);
    let stream = flacenc::encode_with_fixed_block_size(&cfg, src, 4096).unwrap();
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).unwrap();
    let mut b = lime_rip::encode::add_flac_padding(sink.as_slice(), 4096);
    lime_rip::encode::fix_flac_streaminfo(&mut b);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b).unwrap();
}

fn tagged(path: &Path, artist: &str, album: &str, title: &str, n: u16) {
    flac(path, 2.0);
    let e = lime_tags::TagEdit {
        title: Some(Some(title.into())),
        artist: Some(Some(artist.into())),
        album: Some(Some(album.into())),
        track_no: Some(Some(n)),
        ..Default::default()
    };
    lime_tags::write(path, &e).unwrap();
}

struct Env {
    _t: tempfile::TempDir,
    watch: PathBuf,
    lib: PathBuf,
    data: PathBuf,
}

fn env() -> Env {
    let t = tempfile::tempdir().unwrap();
    let watch = t.path().join("Downloads").join("Music");
    let lib = t.path().join("Library");
    let data = t.path().join("data");
    for d in [&watch, &lib, &data] {
        std::fs::create_dir_all(d).unwrap();
    }
    Env { watch, lib, data, _t: t }
}

fn opts(e: &Env, mode: Mode) -> ImportOptions {
    let mut o = ImportOptions::new(mode, e.data.join("journals"), e.data.join("work"));
    o.library_root = Some(e.lib.clone());
    o.allowed_roots = vec![e.watch.clone()];
    o.cover_art = false;
    o
}

fn album_in(dir: &Path) -> PathBuf {
    let a = dir.join("Band - Record");
    tagged(&a.join("01 One.flac"), "Band", "Record", "One", 1);
    tagged(&a.join("02 Two.flac"), "Band", "Record", "Two", 2);
    std::fs::write(a.join("cover.jpg"), lime_tags::fixtures::jpeg()).unwrap();
    std::fs::write(a.join("Record.cue"), b"FILE \"01 One.flac\" WAVE\n").unwrap();
    std::fs::write(a.join("Record.log"), b"rip log").unwrap();
    a
}

#[test]
fn in_place_import_is_remembered_and_undoable() {
    let e = env();
    let a = album_in(&e.watch);
    let mut db = Db::open_in_memory().unwrap();
    let r = import_path(&mut db, &a, &opts(&e, Mode::InPlace), None).unwrap();
    assert_eq!(r.track_ids.len(), 2, "{:?}", r.failed);
    assert_eq!(r.summary, "Imported 2 songs (Record by Band)");
    assert!(db.id_for_path(&a.join("01 One.flac").to_string_lossy()).unwrap().is_some());
    // Second time: nothing new.
    let again = import_path(&mut db, &a, &opts(&e, Mode::InPlace), None).unwrap();
    assert!(again.summary.is_empty() && again.skipped == 2);
    let u = undo(&mut db, r.batch_id.unwrap()).unwrap();
    assert_eq!(u.removed_from_library, 2);
    assert_eq!(db.track_count().unwrap(), 0);
    assert!(a.join("01 One.flac").exists(), "in-place undo leaves the files");
    assert!(undo(&mut db, r.batch_id.unwrap()).is_err(), "only once");
    // Undone files are not imported again by the watcher.
    assert!(import_path(&mut db, &a, &opts(&e, Mode::InPlace), None).unwrap().summary.is_empty());
}

#[test]
fn copy_organizes_with_sidecars_and_leaves_sources() {
    let e = env();
    let a = album_in(&e.watch);
    let mut db = Db::open_in_memory().unwrap();
    let r = import_path(&mut db, &a, &opts(&e, Mode::Copy), None).unwrap();
    assert_eq!(r.track_ids.len(), 2, "{:?}", r.failed);
    let dest = e.lib.join("Band").join("Record");
    for f in ["01 One.flac", "02 Two.flac", "cover.jpg", "Record.cue", "Record.log"] {
        assert!(dest.join(f).exists(), "{f} copied");
        assert!(a.join(f).exists(), "{f} source kept");
    }
    let p = db.path_of(r.track_ids[0]).unwrap().unwrap();
    assert!(within(&e.lib, Path::new(&p)));
    let u = undo(&mut db, r.batch_id.unwrap()).unwrap();
    assert_eq!((u.removed_from_library, u.files_restored), (2, 5));
    assert!(!dest.exists(), "copies and created folders removed");
    assert!(a.join("01 One.flac").exists());
}

#[test]
fn move_deletes_sources_only_after_placing_and_undo_restores() {
    let e = env();
    let a = album_in(&e.watch);
    let mut db = Db::open_in_memory().unwrap();
    let r = import_path(&mut db, &a, &opts(&e, Mode::Move), None).unwrap();
    assert_eq!(r.track_ids.len(), 2);
    let dest = e.lib.join("Band").join("Record");
    assert!(dest.join("01 One.flac").exists() && dest.join("Record.log").exists());
    assert!(!a.exists(), "emptied album folder removed");
    assert!(e.watch.exists(), "never the watch folder itself");
    let u = undo(&mut db, r.batch_id.unwrap()).unwrap();
    assert_eq!(u.files_restored, 5);
    assert!(a.join("01 One.flac").exists() && a.join("cover.jpg").exists());
    assert!(!dest.exists());
    // The restored files are remembered, not re-imported.
    assert!(import_path(&mut db, &a, &opts(&e, Mode::Move), None).unwrap().summary.is_empty());
}

#[test]
fn zip_is_extracted_and_imported() {
    let e = env();
    let src = tempfile::tempdir().unwrap();
    tagged(&src.path().join("01 One.flac"), "Zed", "Zipped", "One", 1);
    tagged(&src.path().join("02 Two.flac"), "Zed", "Zipped", "Two", 2);
    let one = std::fs::read(src.path().join("01 One.flac")).unwrap();
    let two = std::fs::read(src.path().join("02 Two.flac")).unwrap();
    let z = e.watch.join("Zed - Zipped.zip");
    crate::zipread::write_zip(&z, &[("Zed - Zipped/01 One.flac", &one, true), ("Zed - Zipped/02 Two.flac", &two, false), ("Zed - Zipped/folder.jpg", &lime_tags::fixtures::jpeg(), false)]).unwrap();
    let mut db = Db::open_in_memory().unwrap();
    let r = import_path(&mut db, &z, &opts(&e, Mode::Copy), None).unwrap();
    assert_eq!(r.track_ids.len(), 2, "{:?}", r.failed);
    assert!(e.lib.join("Zed").join("Zipped").join("02 Two.flac").exists());
    assert!(e.lib.join("Zed").join("Zipped").join("folder.jpg").exists());
    assert!(z.exists(), "the zip itself is kept");
    assert!(std::fs::read_dir(e.data.join("work")).map(|d| d.count()).unwrap_or(0) == 0, "scratch cleaned");
    assert!(import_path(&mut db, &z, &opts(&e, Mode::Copy), None).unwrap().summary.is_empty(), "zip remembered");
    // In place: extracted next to the zip, inside the watch folder.
    let e2 = env();
    let z2 = e2.watch.join("A.zip");
    crate::zipread::write_zip(&z2, &[("01 One.flac", &one, true)]).unwrap();
    let mut db2 = Db::open_in_memory().unwrap();
    let r2 = import_path(&mut db2, &z2, &opts(&e2, Mode::InPlace), None).unwrap();
    assert_eq!(r2.track_ids.len(), 1);
    assert!(e2.watch.join("A").join("01 One.flac").exists());
}

#[test]
fn nothing_outside_the_watch_folders() {
    let e = env();
    let other = e.lib.parent().unwrap().join("Elsewhere");
    let a = album_in(&other);
    let mut db = Db::open_in_memory().unwrap();
    assert!(import_path(&mut db, &a, &opts(&e, Mode::Move), None).is_err());
    assert!(a.join("01 One.flac").exists());
    let mut o = opts(&e, Mode::Copy);
    o.library_root = None;
    assert!(import_path(&mut db, &e.watch, &o, None).is_err(), "organize needs a library folder");
}

#[test]
fn helpers() {
    assert!(is_partial(Path::new("x.flac.part")) && is_partial(Path::new("a.crdownload")) && !is_partial(Path::new("a.flac")));
    assert!(is_disc_folder("CD2") && is_disc_folder("Disc 1") && !is_disc_folder("CD Box"));
    assert_eq!(parse_folder("Radiohead - OK Computer (1997) [FLAC]"), (Some("Radiohead".into()), "OK Computer".into()));
    assert_eq!(parse_folder("Dummy"), (None, "Dummy".into()));
    #[cfg(windows)]
    {
        assert_eq!(album_dir(Path::new(r"C:\a\Album\CD1\01.flac")), PathBuf::from(r"C:\a\Album"));
        assert!(within(Path::new(r"C:\Music"), Path::new(r"c:\music\x")) && !within(Path::new(r"C:\Music"), Path::new(r"C:\Musical")));
    }
    #[cfg(not(windows))]
    {
        assert_eq!(album_dir(Path::new("/a/Album/CD1/01.flac")), PathBuf::from("/a/Album"));
        assert!(within(Path::new("/Music"), Path::new("/Music/x")) && !within(Path::new("/Music"), Path::new("/Musical")));
    }
}

/// Untagged download matched with the recorded MusicBrainz responses.
#[test]
fn poor_tags_go_to_review_or_fill_when_confident() {
    let fx: Vec<(String, String)> = serde_json::from_str(include_str!("../../tests/fixtures/mb_ok_computer.json")).unwrap();
    let get = |u: &str| -> std::result::Result<HttpResponse, String> {
        if u.starts_with("https://coverartarchive.org/release/") {
            // A real (decodable) JPEG: covers are re-encoded from pixels.
            let mut v = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut v, 85).encode_image(&image::RgbImage::from_pixel(32, 32, image::Rgb([200, 40, 40]))).unwrap();
            return Ok(HttpResponse { status: 200, body: v });
        }
        fx.iter().find(|(k, _)| k == u).map(|(_, b)| HttpResponse { status: 200, body: b.clone().into_bytes() }).ok_or_else(|| format!("not recorded: {u}"))
    };
    let f = Fetcher::online(&get, false);
    let make = |w: &Path| {
        let a = w.join("Radiohead - OK Computer");
        flac(&a.join("01 Airbag.flac"), 2.0);
        flac(&a.join("02 Paranoid Android.flac"), 2.0);
        flac(&a.join("06 Karma Police.flac"), 2.0);
        a
    };

    // Review only: files untouched until applied.
    let e = env();
    let a = make(&e.watch);
    let mut db = Db::open_in_memory().unwrap();
    let r = import_path(&mut db, &a, &opts(&e, Mode::InPlace), Some(&f)).unwrap();
    assert_eq!(r.reviews.len(), 1, "{:?}", r.failed);
    let rv = &r.reviews[0];
    assert_eq!(rv.release.title, "OK Computer");
    assert_eq!(rv.files.len(), 3);
    assert!(rv.files.iter().any(|fp| fp.changes.iter().any(|c| c.field == "album" && c.old.is_none() && c.new == "OK Computer")));
    assert_eq!(r.auto_filled, 0);
    assert!(lime_tags::read(&a.join("01 Airbag.flac")).unwrap().album.is_none(), "not written without review");
    let b = db.import_batch(r.batch_id.unwrap()).unwrap().unwrap();
    assert_eq!(reviews_of(&b).len(), 1);
    let n = apply_review(&mut db, b.id, &[true], None, &Template::Default).unwrap();
    assert!(n >= 9);
    let m = lime_tags::read(&a.join("06 Karma Police.flac")).unwrap();
    assert_eq!((m.album.as_deref(), m.artist.as_deref(), m.track_no), (Some("OK Computer"), Some("Radiohead"), Some(6)));
    assert!(db.import_batch(b.id).unwrap().unwrap().review.is_none());

    // Confident + automatic: empty fields filled, an existing different
    // title is kept for review; copies are re-organized by the new tags.
    let e = env();
    let a = make(&e.watch);
    lime_tags::write(&a.join("02 Paranoid Android.flac"), &lime_tags::TagEdit { title: Some(Some("Paranoid Andriod (my rip)".into())), ..Default::default() }).unwrap();
    let mut db = Db::open_in_memory().unwrap();
    let mut o = opts(&e, Mode::Copy);
    o.auto_tags = true;
    o.cover_art = true;
    let r = import_path(&mut db, &a, &o, Some(&f)).unwrap();
    assert_eq!(r.covers_added, 1, "front cover fetched for the coverless album");
    assert!(e.lib.join("Radiohead").join("OK Computer").join("cover.jpg").exists());
    assert!(r.auto_filled >= 9, "{r:?}");
    let placed = e.lib.join("Radiohead").join("OK Computer");
    assert!(placed.join("01 Airbag.flac").exists(), "{:?}", std::fs::read_dir(&e.lib).unwrap().flatten().map(|d| d.path()).collect::<Vec<_>>());
    assert!(lime_tags::read(&a.join("01 Airbag.flac")).unwrap().album.is_none(), "copy mode never writes to the source");
    assert_eq!(r.reviews.len(), 1);
    let ch: Vec<&TagChange> = r.reviews[0].files.iter().flat_map(|f| f.changes.iter()).collect();
    assert_eq!(ch.len(), 1, "{ch:?}");
    assert_eq!((ch[0].field.as_str(), ch[0].new.as_str()), ("title", "Paranoid Android"));
    // Undo removes the copies (both the first placement and the re-organize).
    let u = undo(&mut db, r.batch_id.unwrap()).unwrap();
    assert!(u.failed.is_empty(), "{:?}", u.failed);
    assert!(!e.lib.join("Radiohead").exists() && !e.lib.join("Unknown Artist").exists());
}

/// Audit F14: a decoder panic is an error for that file, and a panicking
/// import does not kill the watch-folder thread.
#[test]
fn import_survives_decoder_panics() {
    let d = tempfile::tempdir().unwrap();
    let bad = d.path().join("bad.flac");
    std::fs::write(&bad, b"fLaC\0\0\0\x22garbage").unwrap();
    assert!(read_tags_guarded(&bad).is_err());

    let root = d.path().join("watch");
    std::fs::create_dir_all(&root).unwrap();
    for n in ["a.flac", "b.flac"] {
        std::fs::write(root.join(n), b"x").unwrap();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let _w = watcher::ImportWatcher::start(std::slice::from_ref(&root), true, move |_, unit| {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(unit.clone());
        panic!("simulated decoder panic in {}", unit.display());
    })
    .unwrap();
    let mut got: Vec<PathBuf> = (0..2).map(|_| rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap()).collect();
    got.sort();
    assert_eq!(got, vec![root.join("a.flac"), root.join("b.flac")], "second unit still processed after first panicked");
}
