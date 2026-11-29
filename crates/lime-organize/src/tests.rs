use super::*;
use std::fs;

fn meta(artist: &str, album: &str, title: &str, track: u16) -> TrackMeta {
    TrackMeta {
        artist: Some(artist.into()),
        album: Some(album.into()),
        title: Some(title.into()),
        track_no: (track > 0).then_some(track),
        ..Default::default()
    }
}

fn rel(o: &Options, p: &Path) -> String {
    p.strip_prefix(&o.root).unwrap().to_string_lossy().replace('\\', "/")
}

#[test]
fn default_layout() {
    // Platform-native paths: off Windows, "C:\in\x.mp3" is a single file name.
    let o = Options::new(std::env::temp_dir().join("Lib"));
    let src_buf = std::env::temp_dir().join("in").join("x.mp3");
    let src = src_buf.as_path();
    let t = |m: &TrackMeta| rel(&o, &target_path(m, src, &o).unwrap());
    assert_eq!(t(&meta("A", "B", "T", 3)), "A/B/03 T.mp3");
    let mut m = meta("A", "B", "T", 3);
    m.album_artist = Some("AA".into());
    assert_eq!(t(&m), "AA/B/03 T.mp3");
    m.compilation = true;
    assert_eq!(t(&m), "Compilations/B/03 T.mp3");
    assert_eq!(t(&TrackMeta::default()), "Unknown Artist/Unknown Album/x.mp3");
    // Disc prefix: disc > 0 and count != 1 (unknown count still counts).
    let mut m = meta("A", "B", "T", 5);
    m.disc_no = Some(1);
    assert_eq!(t(&m), "A/B/1-05 T.mp3");
    m.disc_total = Some(1);
    assert_eq!(t(&m), "A/B/05 T.mp3");
    m.disc_total = Some(2);
    m.disc_no = Some(2);
    m.track_no = Some(123);
    assert_eq!(t(&m), "A/B/2-123 T.mp3");
    // Sort fields when asked.
    let mut o2 = Options::new("C:\\Lib");
    o2.use_sort_fields = true;
    let mut m = meta("The Band", "B", "T", 1);
    m.sort_artist = Some("Band, The".into());
    assert_eq!(rel(&o2, &target_path(&m, src, &o2).unwrap()), "Band, The/B/01 T.mp3");
}

#[test]
fn sanitizing() {
    assert_eq!(sanitize_component("AC/DC: Live?", 120), "AC_DC_ Live_");
    assert_eq!(sanitize_component("  trailing dots... ", 120), "trailing dots");
    assert_eq!(sanitize_component(".hidden", 120), "_hidden");
    assert_eq!(sanitize_component("CON", 120), "CON_");
    assert_eq!(sanitize_component("nul.txt", 120), "nul_.txt");
    assert_eq!(sanitize_component("Console", 120), "Console");
    assert_eq!(sanitize_component("...", 120), "_");
    assert_eq!(sanitize_component("a\tb", 120), "a_b");
    assert_eq!(sanitize_component("abcdefghij", 5), "abcde");
    assert_eq!(sanitize_component("abc. def", 5), "abc");
    let o = Options::new("C:\\Lib");
    let m = meta("AC/DC", "Who Made Who?", "<Title>", 1);
    assert_eq!(rel(&o, &target_path(&m, Path::new("x.flac"), &o).unwrap()), "AC_DC/Who Made Who_/01 _Title_.flac");
}

#[test]
fn length_limits() {
    let o = Options::new("C:\\Lib").legacy_short_names();
    let long = "x".repeat(100);
    let p = target_path(&meta(&long, &long, &long, 1), Path::new("a.m4a"), &o).unwrap();
    let comps: Vec<String> = p.strip_prefix(&o.root).unwrap().iter().map(|c| c.to_string_lossy().into_owned()).collect();
    assert_eq!(comps[0].len(), 40);
    assert_eq!(comps[1].len(), 40);
    assert_eq!(comps[2].len(), 40);
    assert!(comps[2].ends_with(".m4a") && comps[2].starts_with("01 x"));
    // Total budget.
    let mut o = Options::new("C:\\Lib");
    o.path_max = 100;
    let p = target_path(&meta(&long, &long, &long, 1), Path::new("a.m4a"), &o).unwrap();
    assert!(p.to_string_lossy().encode_utf16().count() <= 100, "{}", p.display());
    assert!(p.to_string_lossy().ends_with(".m4a"));
    o.path_max = 20;
    assert!(target_path(&meta(&long, &long, &long, 1), Path::new("a.m4a"), &o).is_none());
}

#[test]
fn custom_template() {
    let mut o = Options::new("C:\\Lib");
    o.template = Template::Custom("%genre%/$if2(%album artist%,%artist%)/[%date% - ]%album%/%tracknumber%. %title%".into());
    let mut m = meta("A/B", "Alb", "T", 7);
    m.genre = Some("Rock".into());
    m.year = Some(1999);
    assert_eq!(rel(&o, &target_path(&m, Path::new("s.ogg"), &o).unwrap()), "Rock/A_B/1999 - Alb/07. T.ogg");
    o.template = Template::Custom("%tracknumberprefix%%title%".into());
    assert_eq!(rel(&o, &target_path(&m, Path::new("s.ogg"), &o).unwrap()), "07 T.ogg");
}

fn touch(p: &Path, content: &[u8]) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

#[test]
fn plan_collisions_and_skips() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("Lib");
    let a = root.join("mess").join("a.mp3");
    let b = root.join("mess").join("b.mp3");
    let c = root.join("mess").join("c.mp3");
    let outside = d.path().join("outside.mp3");
    for p in [&a, &b, &c, &outside] {
        touch(p, b"data");
    }
    // An unrelated existing file occupies the first name; an existing
    // folder with different case must be reused.
    touch(&root.join("artist").join("Album").join("01 Song.mp3"), b"other");
    let o = Options::new(&root);
    let m = meta("Artist", "Album", "Song", 1);
    let items = vec![
        Item { id: 1, path: a.clone(), meta: m.clone() },
        Item { id: 2, path: b.clone(), meta: m.clone() },
        Item { id: 3, path: c.clone(), meta: meta("Artist", "Album", "Other", 2) },
        Item { id: 4, path: outside.clone(), meta: m.clone() },
        Item { id: 5, path: a.clone(), meta: m.clone() },
        Item { id: 6, path: root.join("missing.mp3"), meta: m.clone() },
    ];
    let p = plan(&items, &o);
    let names: Vec<String> = p.moves.iter().map(|m| rel(&o, &m.to)).collect();
    assert_eq!(names, ["artist/Album/01 Song 1.mp3", "artist/Album/01 Song 2.mp3", "artist/Album/02 Other.mp3"]);
    let reasons: Vec<(i64, SkipReason)> = p.skipped.iter().map(|s| (s.id, s.reason.clone())).collect();
    assert_eq!(
        reasons,
        [(4, SkipReason::OutsideRoot), (5, SkipReason::Duplicate), (6, SkipReason::SourceMissing)]
    );
    // Already in place.
    let o2 = Options::new(&root);
    let placed = root.join("artist").join("Album").join("01 Song.mp3");
    let p2 = plan(&[Item { id: 9, path: placed, meta: m }], &o2);
    assert!(p2.moves.is_empty());
    assert_eq!(p2.skipped[0].reason, SkipReason::InPlace);
}

#[test]
fn execute_and_undo() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("Lib");
    let a = root.join("old").join("sub").join("a.mp3");
    let b = root.join("old").join("b.flac");
    touch(&a, b"AAAA");
    touch(&b, b"BBBB");
    let o = Options::new(&root);
    let items = vec![
        Item { id: 1, path: a.clone(), meta: meta("X", "Y", "One", 1) },
        Item { id: 2, path: b.clone(), meta: meta("X", "Z", "Two", 2) },
    ];
    let p = plan(&items, &o);
    assert_eq!(p.moves.len(), 2);
    let jp = d.path().join("journal").join("j.json");
    let r = execute(&p, Some(&jp));
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    assert_eq!(r.done.len(), 2);
    assert_eq!(fs::read(root.join("X").join("Y").join("01 One.mp3")).unwrap(), b"AAAA");
    assert_eq!(fs::read(root.join("X").join("Z").join("02 Two.flac")).unwrap(), b"BBBB");
    // Emptied folders removed, root kept.
    assert!(!root.join("old").exists());
    assert!(root.is_dir());
    let j = load_journal(&jp).unwrap();
    assert_eq!(j, r.journal);
    assert_eq!(j.entries.len(), 2);
    assert_eq!(j.created_dirs.len(), 3); // X, X/Y, X/Z
    assert_eq!(j.removed_dirs.len(), 2); // old/sub, old

    let u = undo(&j);
    assert!(u.failed.is_empty(), "{:?}", u.failed);
    assert_eq!(fs::read(&a).unwrap(), b"AAAA");
    assert_eq!(fs::read(&b).unwrap(), b"BBBB");
    assert!(!root.join("X").exists());
}

#[test]
fn execute_never_overwrites() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("Lib");
    let a = root.join("a.mp3");
    touch(&a, b"A");
    let o = Options::new(&root);
    let p = plan(&[Item { id: 1, path: a.clone(), meta: meta("X", "Y", "T", 1) }], &o);
    // Something appears at the target after planning.
    touch(&p.moves[0].to, b"intruder");
    let r = execute(&p, None);
    assert_eq!(r.failed.len(), 1);
    assert_eq!(fs::read(&a).unwrap(), b"A");
    assert_eq!(fs::read(&p.moves[0].to).unwrap(), b"intruder");
}

#[test]
fn consolidate_copies_outside_files() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("Lib");
    fs::create_dir_all(&root).unwrap();
    let ext = d.path().join("elsewhere").join("song.wav");
    let inside_file = root.join("in.wav");
    touch(&ext, b"PCM");
    touch(&inside_file, b"IN");
    let o = Options::consolidate(&root);
    let items = vec![
        Item { id: 1, path: ext.clone(), meta: meta("Q", "R", "S", 0) },
        Item { id: 2, path: inside_file.clone(), meta: meta("Q", "R", "S", 0) },
    ];
    let p = plan(&items, &o);
    assert_eq!(p.moves.len(), 1);
    assert_eq!(p.moves[0].op, Op::Copy);
    assert_eq!(p.skipped[0].reason, SkipReason::InsideRoot);
    let r = execute(&p, None);
    assert!(r.failed.is_empty());
    assert_eq!(fs::read(root.join("Q").join("R").join("S.wav")).unwrap(), b"PCM");
    assert!(ext.exists(), "consolidate keeps the original");
    let u = undo(&r.journal);
    assert!(u.failed.is_empty());
    assert!(!root.join("Q").exists());
    assert!(ext.exists());
}

#[test]
fn cross_volume_fallback_path() {
    // Exercise copy + verify + delete directly (a second volume isn't
    // available in tests).
    let d = tempfile::tempdir().unwrap();
    let from = d.path().join("f.bin");
    let to = d.path().join("t.bin");
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(&from, &data).unwrap();
    exec::move_file(&from, &to, true).unwrap();
    assert!(!from.exists());
    assert_eq!(fs::read(&to).unwrap(), data);
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1, "no temp files left");
    // The executor with forced copy behaves the same.
    let root = d.path().join("Lib");
    let src = root.join("x.mp3");
    touch(&src, b"xyz");
    let o = Options::new(&root);
    let p = plan(&[Item { id: 1, path: src.clone(), meta: meta("A", "B", "C", 1) }], &o);
    let r = exec::execute_inner(&p, None, true);
    assert!(r.failed.is_empty());
    assert_eq!(fs::read(root.join("A").join("B").join("01 C.mp3")).unwrap(), b"xyz");
    assert!(!src.exists());
}

#[test]
fn case_only_rename() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("Lib");
    let src = root.join("a").join("b").join("01 t.mp3");
    touch(&src, b"z");
    let o = Options::new(&root);
    let p = plan(&[Item { id: 1, path: src.clone(), meta: meta("a", "b", "T", 1) }], &o);
    assert_eq!(p.moves.len(), 1);
    assert_eq!(rel(&o, &p.moves[0].to), "a/b/01 T.mp3");
    let r = execute(&p, None);
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    let names: Vec<String> =
        fs::read_dir(root.join("a").join("b")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["01 T.mp3"]);
}

#[test]
fn organize_real_tagged_files() {
    use lime_tags::fixtures;
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("Lib");
    fs::create_dir_all(root.join("incoming")).unwrap();
    let f = fixtures::flac().write_to(&root.join("incoming"), "whatever");
    lime_tags::write(
        &f,
        &lime_tags::TagEdit {
            artist: Some(Some("Tagged Artist".into())),
            album: Some(Some("Tagged Album".into())),
            title: Some(Some("Tagged: Title".into())),
            track_no: Some(Some(4)),
            ..Default::default()
        },
    )
    .unwrap();
    let item = Item::from_file(7, &f).unwrap();
    let p = plan(&[item], &Options::new(&root));
    let r = execute(&p, None);
    assert!(r.failed.is_empty());
    let target = root.join("Tagged Artist").join("Tagged Album").join("04 Tagged_ Title.flac");
    assert_eq!(lime_tags::read(&target).unwrap().title.as_deref(), Some("Tagged: Title"));
    assert!(!root.join("incoming").exists());
}

/// Audit F9: undo of a Copy must not delete a file that replaced our copy.
#[test]
fn undo_copy_skips_replaced_file() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src.wav");
    touch(&src, b"PCM-DATA");
    let to = d.path().join("out").join("copy.wav");
    let p = Plan { root: d.path().join("out"), moves: vec![Move { id: 1, op: Op::Copy, from: src.clone(), to: to.clone() }], ..Default::default() };
    let r = execute(&p, None);
    assert!(r.failed.is_empty());
    let e = &r.journal.entries[0];
    assert_eq!(e.size, Some(8));
    assert!(e.mtime_ns.is_some());
    // Someone replaces the copy with a different file of another size.
    fs::write(&to, b"precious user data").unwrap();
    let u = undo(&r.journal);
    assert_eq!(u.failed.len(), 1);
    assert_eq!(fs::read(&to).unwrap(), b"precious user data");

    // Untouched copy: deleted.
    fs::remove_file(&to).unwrap();
    let r = execute(&p, None);
    let u = undo(&r.journal);
    assert!(u.failed.is_empty());
    assert!(!to.exists());
    assert!(src.exists());
}

/// Audit F9: journals from before fingerprints load, and undo deletes a
/// legacy copy only when it is still byte-identical to its source.
#[test]
fn undo_copy_legacy_journal_compat() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src.wav");
    let to = d.path().join("copy.wav");
    touch(&src, b"ABC");
    touch(&to, b"XYZ");
    let json = serde_json::json!({
        "version": 1, "created": 0, "root": d.path(),
        "entries": [{ "id": 1, "op": "copy", "from": src, "to": to }],
        "created_dirs": [], "removed_dirs": []
    });
    let jp = d.path().join("j.json");
    fs::write(&jp, serde_json::to_vec(&json).unwrap()).unwrap();
    let j = load_journal(&jp).unwrap();
    assert_eq!(j.entries[0].size, None);
    let u = undo(&j);
    assert_eq!(u.failed.len(), 1, "different content: kept");
    assert!(to.exists());
    fs::write(&to, b"ABC").unwrap();
    let u = undo(&j);
    assert!(u.failed.is_empty());
    assert!(!to.exists(), "identical legacy copy removed");
    // A legacy self-entry (from == to) is never deleted.
    let mut j2 = j.clone();
    j2.entries[0].to = src.clone();
    let u = undo(&j2);
    assert_eq!(u.failed.len(), 1);
    assert!(src.exists());
}

/// Audit F9: when Lime itself edits its copy (tags) and then moves it, a
/// refreshed journal still lets undo remove the copy.
#[test]
fn undo_copy_after_lime_edit_and_move() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("src.wav");
    touch(&src, b"PCM");
    let a = d.path().join("out").join("a.wav");
    let b = d.path().join("out").join("b.wav");
    let p = Plan { root: d.path().join("out"), moves: vec![Move { id: 1, op: Op::Copy, from: src.clone(), to: a.clone() }], ..Default::default() };
    let mut j = execute(&p, None).journal;
    fs::write(&a, b"PCM+tags").unwrap();
    j.refresh(&a);
    let p2 = Plan { root: d.path().join("out"), moves: vec![Move { id: 1, op: Op::Move, from: a.clone(), to: b.clone() }], ..Default::default() };
    let r2 = execute(&p2, None);
    j.entries.extend(r2.journal.entries);
    fs::write(&b, b"PCM+more tags").unwrap();
    j.refresh(&b);
    let u = undo(&j);
    assert!(u.failed.is_empty(), "{:?}", u.failed);
    assert!(!a.exists() && !b.exists() && src.exists());
}
