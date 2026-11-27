use super::*;

fn rec(path: &str, artist: &str, album: &str, track: u16, title: &str) -> FileRecord {
    FileRecord {
        path: path.into(),
        size: 1000,
        mtime: 1,
        title: Some(title.into()),
        artist: Some(artist.into()),
        album: Some(album.into()),
        track_no: Some(track),
        duration_ms: 180_000,
        codec: "FLAC".into(),
        ..Default::default()
    }
}

#[test]
fn insert_query_search_update() {
    let mut db = Db::open_in_memory().unwrap();
    db.upsert_files(&[
        rec("C:/m/b/2.flac", "The Beatles", "Abbey Road", 2, "Something"),
        rec(
            "C:/m/b/1.flac",
            "The Beatles",
            "Abbey Road",
            1,
            "Come Together",
        ),
        rec(
            "C:/m/a/1.flac",
            "ABBA",
            "Arrival",
            1,
            "When I Kissed the Teacher",
        ),
    ])
    .unwrap();
    assert_eq!(db.track_count().unwrap(), 3);

    // Album order: ABBA before Beatles ("The" ignored), track numbers in order.
    let ids = db.query_ids(None, SortBy::Album, false).unwrap();
    let titles: Vec<_> = db
        .rows(&ids)
        .unwrap()
        .into_iter()
        .map(|r| r.title)
        .collect();
    assert_eq!(
        titles,
        ["When I Kissed the Teacher", "Come Together", "Something"]
    );

    // Prefix search across fields.
    let hits = db
        .query_ids(Some("beat som"), SortBy::Album, false)
        .unwrap();
    assert_eq!(db.rows(&hits).unwrap()[0].title, "Something");
    assert!(db
        .query_ids(Some("zzz"), SortBy::Album, false)
        .unwrap()
        .is_empty());

    // Re-scan updates tags but keeps user data and the id.
    let id = hits[0];
    db.set_rating(id, 80).unwrap();
    db.upsert_files(&[rec(
        "C:/m/b/2.flac",
        "The Beatles",
        "Abbey Road",
        2,
        "Something (Remaster)",
    )])
    .unwrap();
    let row = &db.rows(&[id]).unwrap()[0];
    assert_eq!(
        (row.title.as_str(), row.rating),
        ("Something (Remaster)", 80)
    );
    // FTS follows the update.
    assert_eq!(
        db.query_ids(Some("remaster"), SortBy::Album, false)
            .unwrap(),
        vec![id]
    );

    let t = db.totals(None).unwrap();
    assert_eq!((t.count, t.duration_ms, t.size), (3, 540_000, 3000));
}

#[test]
fn playback_stats() {
    let mut db = Db::open_in_memory().unwrap();
    db.upsert_files(&[rec("x.flac", "A", "B", 1, "T")]).unwrap();
    let id = db.query_ids(None, SortBy::Title, false).unwrap()[0];
    let e = |pos, user| stats::PlaybackEnd {
        start_ms: 0,
        stop_ms: 180_000,
        pos_ms: pos,
        is_video: false,
        user_initiated: user,
    };
    assert_eq!(
        db.record_playback_end(id, e(175_000, false)).unwrap(),
        stats::Outcome::Play
    );
    assert_eq!(
        db.record_playback_end(id, e(5_000, true)).unwrap(),
        stats::Outcome::Skip
    );
    let row = &db.rows(&[id]).unwrap()[0];
    assert_eq!(row.play_count, 1);
    assert!(row.last_played.is_some());
}

#[test]
fn views_and_sources() {
    let mut db = Db::open_in_memory().unwrap();
    db.upsert_files(&[
        rec("a.flac", "A", "X", 1, "One"),
        rec("b.flac", "B", "Y", 1, "Two"),
    ])
    .unwrap();
    let all = db
        .view_ids(View::Music, None, SortBy::Title, false)
        .unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(
        db.view_ids(View::RecentlyAdded, Some("two"), SortBy::Title, false)
            .unwrap()
            .len(),
        1
    );
    assert!(db
        .view_ids(View::TopRated, None, SortBy::Title, false)
        .unwrap()
        .is_empty());
    db.set_rating(all[0], 100).unwrap();
    assert_eq!(
        db.view_ids(View::TopRated, None, SortBy::Title, false)
            .unwrap(),
        vec![all[0]]
    );
    let src = db.sources(&all).unwrap();
    assert_eq!(src.iter().map(|s| s.0).collect::<Vec<_>>(), all);
}
