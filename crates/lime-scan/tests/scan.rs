use lime_db::Db;
use lime_tags::{fixtures, Artwork, TagEdit};

#[test]
fn scan_stores_v3_fields_and_artwork() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("A");
    let b = tmp.path().join("B");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    // A: embedded art + extra fields
    let fa = fixtures::flac().write_to(&a, "one");
    lime_tags::write(
        &fa,
        &TagEdit {
            title: Some(Some("One".into())),
            grouping: Some(Some("Grp".into())),
            comment: Some(Some("Nice".into())),
            bpm: Some(Some(128)),
            rating: Some(Some(80)),
            front_cover: Some(Some(Artwork::front_cover(fixtures::png()))),
            ..Default::default()
        },
    )
    .unwrap();
    // B: two files sharing a folder cover, one without any art source in A? no: both in B
    let fb1 = fixtures::mp3().write_to(&b, "x");
    let fb2 = fixtures::mp3().write_to(&b, "y");
    std::fs::write(b.join("cover.jpg"), fixtures::jpeg()).unwrap();

    let mut db = Db::open_in_memory().unwrap();
    let p = lime_scan::scan(&mut db, &[tmp.path().to_path_buf()], |_| {}).unwrap();
    assert_eq!(p.added_or_updated, 3);
    assert_eq!(p.with_artwork, 3);

    let ida = db.id_for_path(&fa.to_string_lossy()).unwrap().unwrap();
    let t = db.track(ida).unwrap().unwrap();
    assert_eq!(t.grouping.as_deref(), Some("Grp"));
    assert_eq!(t.comments.as_deref(), Some("Nice"));
    assert_eq!(t.bpm, Some(128));
    assert_eq!(t.rating, 80, "initial rating from tag");
    let art_a = db.track_artwork(ida).unwrap().unwrap();
    assert_eq!(art_a.mime, "image/png");
    assert!(art_a.width > 0);

    let id1 = db.id_for_path(&fb1.to_string_lossy()).unwrap().unwrap();
    let id2 = db.id_for_path(&fb2.to_string_lossy()).unwrap().unwrap();
    let (x, y) = (db.track_artwork(id1).unwrap().unwrap(), db.track_artwork(id2).unwrap().unwrap());
    assert_eq!(x.id, y.id, "shared folder cover");
    assert_eq!(x.mime, "image/jpeg");
    assert!(db.track(id1).unwrap().unwrap().has_artwork);

    // Rescan: nothing re-read; user rating change survives.
    db.set_rating(ida, 20).unwrap();
    let p2 = lime_scan::scan(&mut db, &[tmp.path().to_path_buf()], |_| {}).unwrap();
    assert_eq!(p2.to_read, 0);
    assert_eq!(db.track(ida).unwrap().unwrap().rating, 20);

    // Explicit refresh after removing the cover: folder art gone.
    std::fs::remove_file(b.join("cover.jpg")).unwrap();
    lime_scan::refresh_files(&mut db, std::slice::from_ref(&fb1), &Default::default()).unwrap();
    assert!(db.track_artwork(id1).unwrap().is_none());
    assert!(!db.track(id1).unwrap().unwrap().has_artwork);
}
