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

/// A minimal MP4 with a video track then an audio track (a music video).
fn music_video(path: &std::path::Path) {
    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }
    let trak = |h: &[u8; 4]| {
        let mut hd = vec![0u8; 8];
        hd.extend_from_slice(h);
        hd.extend_from_slice(&[0u8; 12]);
        bx(b"trak", &bx(b"mdia", &bx(b"hdlr", &hd)))
    };
    let moov = bx(b"moov", &[trak(b"vide"), trak(b"soun")].concat());
    std::fs::write(path, [bx(b"ftyp", b"isom\0\0\0\0isom"), bx(b"mdat", &[0u8; 32]), moov].concat()).unwrap();
}

/// Music videos are never listed; ones already in a library (added by an
/// older build) are removed by the next scan.
#[test]
fn music_videos_are_left_out_and_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let videos = tmp.path().join("Music Videos");
    std::fs::create_dir_all(&videos).unwrap();
    let song = fixtures::flac().write_to(tmp.path(), "song");
    let clip = videos.join("Clip.mp4");
    music_video(&clip);
    let mut db = Db::open_in_memory().unwrap();
    // As an older build would have stored it.
    let md = std::fs::metadata(&clip).unwrap();
    db.upsert_files(&[lime_scan::record_from_meta(&clip, md.len() as i64, 0, Default::default())]).unwrap();
    assert!(db.id_for_path(&clip.to_string_lossy()).unwrap().is_some());

    let p = lime_scan::scan(&mut db, &[tmp.path().to_path_buf()], |_| {}).unwrap();
    assert_eq!(p.removed, 1);
    assert!(db.id_for_path(&clip.to_string_lossy()).unwrap().is_none(), "video removed");
    assert!(db.id_for_path(&song.to_string_lossy()).unwrap().is_some(), "music kept");
    // A tag refresh / import of the video adds nothing either.
    lime_scan::refresh_files(&mut db, &[clip.clone()], &Default::default()).unwrap();
    assert!(db.id_for_path(&clip.to_string_lossy()).unwrap().is_none());
}
