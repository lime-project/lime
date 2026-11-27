//! Tests for schema v3 features: playlists, smart playlists, edits,
//! artwork, browser, maintenance.

use super::*;
use lime_smart::{
    DateUnit, Field, Limit, LimitUnit, Op, Rule, RuleSet, SelectBy, SmartPlaylist, Value,
};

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

/// Library: 2 Beatles tracks, 1 ABBA, 2 compilation tracks, 1 dup of Beatles #1.
fn lib() -> (Db, Vec<i64>) {
    let mut db = Db::open_in_memory().unwrap();
    let mut comp1 = rec("c/1.mp3", "Daft Punk", "Hits 2001", 1, "One More Time");
    comp1.compilation = true;
    comp1.genre = Some("Electronic".into());
    comp1.year = Some(2001);
    let mut comp2 = rec("c/2.mp3", "Moby", "Hits 2001", 2, "Porcelain");
    comp2.compilation = true;
    comp2.genre = Some("Electronic".into());
    let mut b1 = rec("b/1.flac", "The Beatles", "Abbey Road", 1, "Come Together");
    b1.genre = Some("Rock".into());
    b1.year = Some(1969);
    let mut b2 = rec("b/2.flac", "The Beatles", "Abbey Road", 2, "Something");
    b2.genre = Some("Rock".into());
    let mut a1 = rec("a/1.flac", "ABBA", "Arrival", 1, "Dancing Queen");
    a1.genre = Some("Pop".into());
    let mut dup = rec("x/ct.mp3", "the beatles ", "1", 1, "COME TOGETHER");
    dup.duration_ms = 181_500;
    dup.genre = Some("Rock".into());
    db.upsert_files(&[comp1, comp2, b1, b2, a1, dup]).unwrap();
    let ids = [
        "c/1.mp3", "c/2.mp3", "b/1.flac", "b/2.flac", "a/1.flac", "x/ct.mp3",
    ]
    .iter()
    .map(|p| db.id_for_path(p).unwrap().unwrap())
    .collect();
    (db, ids)
}

#[test]
fn migrates_v2_database_in_place() {
    let dir = std::env::temp_dir().join(format!(
        "lime-db-mig-{}-{}",
        std::process::id(),
        now_unix()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("lib.db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(SCHEMA_V1).unwrap();
        c.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL); PRAGMA user_version=2;").unwrap();
        c.execute(
            "INSERT INTO tracks (path,size,mtime,title,k_title,date_added,date_modified,rating) VALUES ('p.flac',1,1,'Old','old',5,5,60)",
            [],
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    let v: i32 = db
        .conn()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    let id = db.id_for_path("p.flac").unwrap().unwrap();
    let t = db.track(id).unwrap().unwrap();
    assert_eq!(
        (t.title.as_str(), t.rating, t.grouping, t.artwork_id),
        ("Old", 60, None, None)
    );
    assert!(db.builtin_playlist("recently_added").unwrap().is_some());
    drop(db);
    // Re-open: no re-seeding, no migration errors.
    let db = Db::open(&path).unwrap();
    assert_eq!(db.playlists().unwrap().len(), 4);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builtin_playlists_match_views() {
    let (db, ids) = lib();
    db.set_rating(ids[0], 100).unwrap();
    db.set_rating(ids[2], 80).unwrap();
    db.set_rating(ids[3], 60).unwrap();
    db.set_stats(
        ids[1],
        &TrackStats {
            play_count: 3,
            last_played: Some(now_unix() - 100),
            ..Default::default()
        },
    )
    .unwrap();
    db.set_stats(
        ids[4],
        &TrackStats {
            play_count: 9,
            last_played: Some(now_unix() - 50),
            ..Default::default()
        },
    )
    .unwrap();
    db.set_stats(
        ids[5],
        &TrackStats {
            date_added: Some(now_unix() - 90 * 86_400),
            ..Default::default()
        },
    )
    .unwrap();
    for view in [
        View::RecentlyAdded,
        View::RecentlyPlayed,
        View::TopRated,
        View::MostPlayed,
    ] {
        let pl = db
            .builtin_playlist(view.builtin_key().unwrap())
            .unwrap()
            .unwrap();
        let want = db.view_ids(view, None, SortBy::Album, false).unwrap();
        let got = db.playlist_ids(pl, None, None, false).unwrap();
        if matches!(view, View::TopRated) {
            // View has no fixed order; compare as sets.
            let (mut a, mut b) = (want.clone(), got.clone());
            a.sort();
            b.sort();
            assert_eq!(a, b, "{view:?}");
        } else {
            assert_eq!(got, want, "{view:?}");
        }
    }
    assert_eq!(View::Music.builtin_key(), None);
    // deleting a builtin is permanent
    let ra = db.builtin_playlist("recently_added").unwrap().unwrap();
    db.delete_playlist(ra).unwrap();
    db.seed_builtin_playlists().unwrap();
    assert!(db.builtin_playlist("recently_added").unwrap().is_none());
}

#[test]
fn manual_playlists_items_and_tree() {
    let (db, ids) = lib();
    let folder = db.create_folder("Mixes", None).unwrap();
    let sub = db.create_folder("Old", Some(folder)).unwrap();
    let p = db.create_playlist("Road trip", Some(folder)).unwrap();
    let q = db.create_playlist("Party", Some(sub)).unwrap();
    assert!(
        matches!(db.create_playlist("x", Some(p)), Err(Error::Invalid(_))),
        "parent must be a folder"
    );

    db.playlist_add(p, &[ids[2], ids[3], ids[2]], None).unwrap(); // duplicates allowed
    db.playlist_add(p, &[ids[4]], Some(1)).unwrap();
    assert_eq!(
        db.playlist_items(p).unwrap(),
        [ids[2], ids[4], ids[3], ids[2]]
    );
    // natural order = playlist order
    assert_eq!(
        db.playlist_ids(p, None, None, false).unwrap(),
        [ids[2], ids[4], ids[3], ids[2]]
    );
    // sorted, search
    assert_eq!(
        db.playlist_ids(p, None, Some(SortBy::Title), false)
            .unwrap(),
        [ids[2], ids[2], ids[4], ids[3]]
    );
    assert_eq!(
        db.playlist_ids(p, Some("queen"), None, false).unwrap(),
        [ids[4]]
    );
    // reorder: move item 0 to the end, then items 1..3 to the front
    db.playlist_move(p, &[0], 4).unwrap();
    assert_eq!(
        db.playlist_items(p).unwrap(),
        [ids[4], ids[3], ids[2], ids[2]]
    );
    db.playlist_move(p, &[2, 3], 0).unwrap();
    assert_eq!(
        db.playlist_items(p).unwrap(),
        [ids[2], ids[2], ids[4], ids[3]]
    );
    db.playlist_move(p, &[0], 2).unwrap();
    assert_eq!(
        db.playlist_items(p).unwrap(),
        [ids[2], ids[2], ids[4], ids[3]]
    );
    db.playlist_move(p, &[0], 3).unwrap();
    assert_eq!(
        db.playlist_items(p).unwrap(),
        [ids[2], ids[4], ids[2], ids[3]]
    );
    db.playlist_remove_at(p, &[0]).unwrap();
    assert_eq!(db.playlist_items(p).unwrap(), [ids[4], ids[2], ids[3]]);
    db.playlist_add(q, &[ids[0], ids[2]], None).unwrap();
    db.playlist_remove_tracks(q, &[ids[2]]).unwrap();
    assert_eq!(db.playlist_items(q).unwrap(), [ids[0]]);
    assert_eq!(db.playlists_containing(ids[2]).unwrap(), [p]);

    // folder shows the union of its contents
    let mut f = db.playlist_ids(folder, None, None, false).unwrap();
    f.sort();
    let mut want = vec![ids[0], ids[2], ids[3], ids[4]];
    want.sort();
    assert_eq!(f, want);

    // tree & ordering
    let tree = db.playlist_tree().unwrap();
    let top: Vec<_> = tree.iter().map(|n| n.playlist.name.as_str()).collect();
    assert_eq!(
        top,
        [
            "Recently Added",
            "Recently Played",
            "Top Rated",
            "Most Played",
            "Mixes"
        ]
    );
    let mixes = &tree[4];
    assert_eq!(
        mixes
            .children
            .iter()
            .map(|n| n.playlist.id)
            .collect::<Vec<_>>(),
        [sub, p]
    );
    assert_eq!(mixes.children[0].children[0].playlist.id, q);
    db.move_playlist(p, Some(folder), 0).unwrap();
    assert_eq!(
        db.playlist_children(Some(folder))
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>(),
        [p, sub]
    );
    db.move_playlist(q, None, 0).unwrap();
    assert_eq!(
        db.playlists().unwrap()[0],
        (0, db.playlist(q).unwrap().unwrap())
    );
    assert!(
        db.move_playlist(folder, Some(sub), 0).is_err(),
        "no folder cycles"
    );
    db.rename_playlist(p, "Trip").unwrap();
    assert_eq!(db.playlist(p).unwrap().unwrap().name, "Trip");

    // remembered sort
    db.set_playlist_sort(p, Some((SortBy::Title, true)))
        .unwrap();
    assert_eq!(
        db.playlist(p).unwrap().unwrap().view_sort,
        Some((SortBy::Title, true))
    );
    assert_eq!(
        db.playlist_ids(p, None, None, false).unwrap(),
        [ids[3], ids[4], ids[2]]
    );

    // deleting a folder removes its contents
    db.delete_playlist(folder).unwrap();
    assert!(db.playlist(p).unwrap().is_none() && db.playlist(sub).unwrap().is_none());
    assert!(db.playlist_items(p).unwrap().is_empty());
    assert!(db.playlist(q).unwrap().is_some());
}

#[test]
fn smart_playlists() {
    let (db, ids) = lib();
    let manual = db.create_playlist("Fav", None).unwrap();
    db.playlist_add(manual, &[ids[4], ids[0]], None).unwrap();
    // Electronic OR in "Fav"
    let rules = SmartPlaylist::new(RuleSet::any([
        Rule::new(Field::Genre, Op::Is, Value::Text("electronic".into())).into(),
        Rule::new(Field::Playlist, Op::Is, Value::Playlist(manual)).into(),
    ]));
    let s = db.create_smart_playlist("Mix", None, &rules).unwrap();
    assert_eq!(db.smart_rules(s).unwrap().unwrap(), rules);
    let mut got = db.playlist_ids(s, None, None, false).unwrap();
    got.sort();
    assert_eq!(got, [ids[0], ids[1], ids[4]]);
    assert_eq!(
        db.playlist_ids(s, Some("moby"), None, false).unwrap(),
        [ids[1]]
    );
    // live: membership follows edits
    db.playlist_add(manual, &[ids[3]], None).unwrap();
    assert_eq!(db.playlist_ids(s, None, None, false).unwrap().len(), 4);
    // cannot add items to a smart playlist
    assert!(db.playlist_add(s, &[ids[0]], None).is_err());

    // self reference / cycle through another smart playlist
    let other = db
        .create_smart_playlist(
            "Other",
            None,
            &SmartPlaylist::new(RuleSet::all([Rule::new(
                Field::Playlist,
                Op::Is,
                Value::Playlist(s),
            )
            .into()])),
        )
        .unwrap();
    let cyc = SmartPlaylist::new(RuleSet::all([Rule::new(
        Field::Playlist,
        Op::Is,
        Value::Playlist(other),
    )
    .into()]));
    assert!(matches!(
        db.set_smart_rules(s, &cyc),
        Err(Error::Smart(lime_smart::Error::Cycle(_)))
    ));
    assert_eq!(
        db.smart_rules(s).unwrap().unwrap(),
        rules,
        "failed update leaves rules alone"
    );

    // limit + selection order; not live → snapshot
    db.set_stats(
        ids[2],
        &TrackStats {
            play_count: 5,
            ..Default::default()
        },
    )
    .unwrap();
    db.set_stats(
        ids[3],
        &TrackStats {
            play_count: 7,
            ..Default::default()
        },
    )
    .unwrap();
    let mut top = SmartPlaylist::new(RuleSet::all([Rule::new(
        Field::Artist,
        Op::Contains,
        Value::Text("beatles".into()),
    )
    .into()]))
    .with_limit(Limit::new(2, LimitUnit::Items, SelectBy::MostPlayed));
    top.live = false;
    let t = db.create_smart_playlist("Top", None, &top).unwrap();
    assert_eq!(
        db.playlist_ids(t, None, None, false).unwrap(),
        [ids[3], ids[2]]
    );
    db.set_stats(
        ids[5],
        &TrackStats {
            play_count: 50,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        db.playlist_ids(t, None, None, false).unwrap(),
        [ids[3], ids[2]],
        "snapshot"
    );
    db.refresh_smart(t, false).unwrap();
    assert_eq!(
        db.playlist_ids(t, None, None, false).unwrap(),
        [ids[5], ids[3]]
    );
    assert_eq!(
        db.playlist_ids(t, None, Some(SortBy::Title), false)
            .unwrap(),
        [ids[5], ids[3]]
    );
    // turning live on drops the snapshot rows and evaluates live
    top.live = true;
    db.set_smart_rules(t, &top).unwrap();
    db.set_stats(
        ids[2],
        &TrackStats {
            play_count: 99,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        db.playlist_ids(t, None, None, false).unwrap(),
        [ids[2], ids[5]]
    );
    assert_eq!(
        db.playlist_ids(t, Some("something"), None, false).unwrap(),
        Vec::<i64>::new()
    );
    assert_eq!(
        db.playlist_ids(t, Some("come"), None, false).unwrap(),
        [ids[2], ids[5]]
    );

    // relative dates + only checked
    let mut recent = SmartPlaylist::new(RuleSet::all([Rule::new(
        Field::DateAdded,
        Op::InLast,
        Value::Relative {
            n: 1,
            unit: DateUnit::Days,
        },
    )
    .into()]));
    recent.only_checked = true;
    let r = db.create_smart_playlist("Recent", None, &recent).unwrap();
    db.set_checked(&[ids[0], ids[1]], false).unwrap();
    assert_eq!(db.playlist_ids(r, None, None, false).unwrap().len(), 4);

    // invalid rules are rejected
    let bad = SmartPlaylist::new(RuleSet::all([Rule::new(
        Field::Year,
        Op::Contains,
        Value::Int(1),
    )
    .into()]));
    assert!(db.create_smart_playlist("Bad", None, &bad).is_err());

    // deleted referenced playlist: rule matches nothing
    db.delete_playlist(manual).unwrap();
    let mut got = db.playlist_ids(s, None, None, false).unwrap();
    got.sort();
    assert_eq!(got, [ids[0], ids[1]]);

    // folder containing a smart playlist
    let f = db.create_folder("F", None).unwrap();
    db.move_playlist(t, Some(f), 0).unwrap();
    assert_eq!(
        db.playlist_ids(f, None, Some(SortBy::Title), false)
            .unwrap(),
        [ids[2], ids[5]]
    );
}

#[test]
fn random_limit_is_stable_until_reshuffled() {
    let mut db = Db::open_in_memory().unwrap();
    let recs: Vec<_> = (0..50)
        .map(|i| rec(&format!("{i}.flac"), "A", "B", i as u16, &format!("T{i}")))
        .collect();
    db.upsert_files(&recs).unwrap();
    let sp =
        SmartPlaylist::default().with_limit(Limit::new(10, LimitUnit::Items, SelectBy::Random));
    let s = db.create_smart_playlist("Rnd", None, &sp).unwrap();
    let a = db.playlist_ids(s, None, None, false).unwrap();
    assert_eq!(a.len(), 10);
    assert_eq!(a, db.playlist_ids(s, None, None, false).unwrap());
    db.refresh_smart(s, true).unwrap();
    assert_ne!(a, db.playlist_ids(s, None, None, false).unwrap());
}

#[test]
fn tag_edits_update_keys_and_search() {
    let (db, ids) = lib();
    let id = ids[4]; // ABBA - Dancing Queen
    db.update_tags(
        id,
        &TagEdit {
            title: Some("The 10th Song".into()),
            artist: Some("The Zombies".into()),
            genre: Some("".into()), // clear
            grouping: Some("Sixties".into()),
            year: Some(Some(1968)),
            track_no: Some(None),
            bpm: Some(Some(120)),
            sort_album: Some("Odessey".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let t = db.track(id).unwrap().unwrap();
    assert_eq!(t.title, "The 10th Song");
    assert_eq!(t.artist.as_deref(), Some("The Zombies"));
    assert_eq!(
        (t.genre, t.grouping.as_deref(), t.year, t.track_no, t.bpm),
        (None, Some("Sixties"), Some(1968), None, Some(120))
    );
    assert_eq!(t.album.as_deref(), Some("Arrival"), "untouched");
    let (kt, ka, kaa, kal, kg): (String, String, String, String, String) = db
        .conn()
        .query_row(
            "SELECT k_title,k_artist,k_album_artist,k_album,k_genre FROM tracks WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        (
            kt.as_str(),
            ka.as_str(),
            kaa.as_str(),
            kal.as_str(),
            kg.as_str()
        ),
        ("0000000010th song", "zombies", "zombies", "odessey", "")
    );
    // FTS follows
    assert_eq!(
        db.query_ids(Some("zombies"), SortBy::Album, false).unwrap(),
        [id]
    );
    assert!(db
        .query_ids(Some("abba"), SortBy::Album, false)
        .unwrap()
        .is_empty());
    // clearing the title falls back to the file name
    db.update_tags(
        id,
        &TagEdit {
            title: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(db.track(id).unwrap().unwrap().title, "1");
    // compilation flag changes album artist key; multi-edit
    db.update_tags_many(
        &[ids[2], ids[3]],
        &TagEdit {
            compilation: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    let k: String = db
        .conn()
        .query_row(
            "SELECT k_album_artist FROM tracks WHERE id=?",
            [ids[2]],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(k, "compilations");
    assert!(TagEdit::default().is_empty());
    db.update_tags(id, &TagEdit::default()).unwrap(); // no-op
}

#[test]
fn stats_checked_delete_batch() {
    let (mut db, ids) = lib();
    let p = db.create_playlist("P", None).unwrap();
    db.playlist_add(p, &[ids[0], ids[1], ids[0]], None).unwrap();
    db.set_stats(
        ids[0],
        &TrackStats {
            play_count: 4,
            skip_count: 2,
            last_played: Some(10),
            last_skipped: Some(20),
            date_added: Some(30),
        },
    )
    .unwrap();
    let t = db.track(ids[0]).unwrap().unwrap();
    assert_eq!(
        (
            t.play_count,
            t.skip_count,
            t.last_played,
            t.last_skipped,
            t.date_added
        ),
        (4, 2, Some(10), Some(20), 30)
    );
    db.reset_stats(&[ids[0]], true, false).unwrap();
    let t = db.track(ids[0]).unwrap().unwrap();
    assert_eq!((t.play_count, t.last_played, t.skip_count), (0, None, 2));
    db.set_checked(&[ids[1]], false).unwrap();
    assert!(!db.track(ids[1]).unwrap().unwrap().checked);
    db.set_album_rating(&[ids[1]], 250).unwrap();
    assert_eq!(db.track(ids[1]).unwrap().unwrap().album_rating, 100);

    db.delete_tracks(&[ids[0]]).unwrap();
    assert_eq!(db.playlist_items(p).unwrap(), [ids[1]]);
    assert!(db.track(ids[0]).unwrap().is_none());
    assert!(db
        .query_ids(Some("one more"), SortBy::Album, false)
        .unwrap()
        .is_empty());

    // batch commits together…
    db.batch(|db| {
        db.upsert_files(&[rec("n/1.flac", "N", "N", 1, "New")])?;
        let id = db.id_for_path("n/1.flac")?.unwrap();
        db.set_stats(
            id,
            &TrackStats {
                play_count: 3,
                ..Default::default()
            },
        )?;
        db.playlist_add(p, &[id], None)
    })
    .unwrap();
    assert_eq!(db.playlist_items(p).unwrap().len(), 2);
    // …or rolls back together
    let r: Result<()> = db.batch(|db| {
        db.upsert_files(&[rec("n/2.flac", "N", "N", 2, "Newer")])?;
        db.rename_playlist(p, "renamed")?;
        Err(Error::Invalid("abort".into()))
    });
    assert!(r.is_err());
    assert!(db.id_for_path("n/2.flac").unwrap().is_none());
    assert_eq!(db.playlist(p).unwrap().unwrap().name, "P");
    // remove_ids keeps working and also cleans playlists
    db.remove_ids(&[ids[1]]).unwrap();
    assert_eq!(db.playlist_items(p).unwrap().len(), 1);
}

#[test]
fn artwork_records() {
    let (db, ids) = lib();
    let a = db
        .set_track_artwork(ids[0], "abc123", "image/jpeg", 600, 600)
        .unwrap();
    assert_eq!(
        db.upsert_artwork("abc123", "image/jpeg", 600, 600).unwrap(),
        a,
        "dedup by hash"
    );
    db.set_artwork(&[ids[1]], Some(a)).unwrap();
    let t = db.track(ids[1]).unwrap().unwrap();
    assert!(t.has_artwork && t.artwork_id == Some(a));
    assert_eq!(
        db.track_artwork(ids[0]).unwrap().unwrap(),
        Artwork {
            id: a,
            hash: "abc123".into(),
            mime: "image/jpeg".into(),
            width: 600,
            height: 600
        }
    );
    let b = db.upsert_artwork("zzz", "image/png", 1, 1).unwrap();
    assert_eq!(db.prune_artwork().unwrap(), 1);
    assert!(db.artwork(b).unwrap().is_none());
    db.set_artwork(&[ids[0], ids[1]], None).unwrap();
    assert!(db.track_artwork(ids[0]).unwrap().is_none());
    assert!(!db.track(ids[0]).unwrap().unwrap().has_artwork);
    assert_eq!(db.prune_artwork().unwrap(), 1);
    // rescans keep the artwork reference
    db.set_artwork(&[ids[2]], Some(db.upsert_artwork("q", "", 0, 0).unwrap()))
        .unwrap();
    let mut db = db;
    let mut b1 = rec("b/1.flac", "The Beatles", "Abbey Road", 1, "Come Together");
    b1.has_artwork = true;
    db.upsert_files(&[b1]).unwrap();
    assert!(db.track(ids[2]).unwrap().unwrap().artwork_id.is_some());
}

#[test]
fn column_browser() {
    let (db, ids) = lib();
    let f = BrowseFilter::default();
    let g = db.browse_genres(&f).unwrap();
    assert_eq!(
        g.iter()
            .map(|e| (e.name.as_str(), e.tracks))
            .collect::<Vec<_>>(),
        [("Electronic", 2), ("Pop", 1), ("Rock", 3)]
    );
    let a = db.browse_artists(&f).unwrap();
    assert_eq!(
        a.iter()
            .map(|e| (e.key.as_str(), e.name.as_str(), e.tracks))
            .collect::<Vec<_>>(),
        // "the beatles " shares the natural key with "The Beatles"
        [
            (COMPILATIONS_KEY, "Compilations", 2),
            ("abba", "ABBA", 1),
            ("beatles", "The Beatles", 3)
        ]
    );
    // filter by genre
    let f2 = BrowseFilter {
        genres: vec!["rock".into()],
        ..Default::default()
    };
    assert_eq!(db.browse_artists(&f2).unwrap().len(), 1);
    let al = db.browse_albums(&f2, AlbumSort::Artist).unwrap();
    assert_eq!(
        al.iter().map(|e| e.album.as_str()).collect::<Vec<_>>(),
        ["1", "Abbey Road"]
    );
    let abbey = &al[1];
    assert_eq!(
        (
            abbey.artist.as_str(),
            abbey.tracks,
            abbey.year,
            abbey.first_track
        ),
        ("The Beatles", 2, Some(1969), ids[2])
    );
    // compilations: one album, artist "Compilations", first track by number
    let fc = BrowseFilter {
        artists: vec![COMPILATIONS_KEY.into()],
        ..Default::default()
    };
    let al = db.browse_albums(&fc, AlbumSort::Title).unwrap();
    assert_eq!(al.len(), 1);
    assert_eq!(
        (
            al[0].album.as_str(),
            al[0].artist.as_str(),
            al[0].compilation,
            al[0].tracks,
            al[0].first_track
        ),
        ("Hits 2001", "Compilations", true, 2, ids[0])
    );
    assert_eq!(db.album_tracks(&al[0].key).unwrap(), [ids[0], ids[1]]);
    let fa = BrowseFilter {
        albums: vec![al[0].key.clone()],
        ..Default::default()
    };
    assert_eq!(
        db.browse_ids(&fa, SortBy::Album, false).unwrap(),
        [ids[0], ids[1]]
    );
    // search narrows every pane
    let fs = BrowseFilter {
        search: Some("queen".into()),
        ..Default::default()
    };
    assert_eq!(db.browse_genres(&fs).unwrap().len(), 1);
    assert_eq!(db.browse_artists(&fs).unwrap()[0].name, "ABBA");
    assert_eq!(db.browse_ids(&fs, SortBy::Title, false).unwrap(), [ids[4]]);
    // ungrouped compilations list their (album) artists
    let fu = BrowseFilter {
        group_compilations: false,
        use_album_artists: false,
        ..Default::default()
    };
    let names: Vec<_> = db
        .browse_artists(&fu)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"Moby".to_string()) && !names.contains(&"Compilations".to_string()));
    let fu = BrowseFilter {
        group_compilations: false,
        ..Default::default()
    };
    let names: Vec<_> = db
        .browse_artists(&fu)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"Compilations".to_string()) && !names.contains(&"Moby".to_string()));
    // album sorts
    let by_year = db
        .browse_albums(&BrowseFilter::default(), AlbumSort::Year)
        .unwrap();
    assert_eq!(
        by_year.iter().map(|a| a.year).collect::<Vec<_>>(),
        [Some(1969), Some(2001), None, None]
    );
    assert_eq!(
        db.browse_albums(&BrowseFilter::default(), AlbumSort::ArtistYear)
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn duplicates_and_dead_tracks() {
    let (mut db, ids) = lib();
    // title+artist (case/space-insensitive)
    assert_eq!(
        db.find_duplicates(DupOptions::default()).unwrap(),
        [vec![ids[2], ids[5]]]
    );
    // same album required → none
    assert!(db
        .find_duplicates(DupOptions {
            same_album: true,
            ..Default::default()
        })
        .unwrap()
        .is_empty());
    // durations 180.0 s vs 181.5 s
    assert_eq!(
        db.find_duplicates(DupOptions {
            duration_tolerance_ms: Some(2000),
            ..Default::default()
        })
        .unwrap()
        .len(),
        1
    );
    assert!(db
        .find_duplicates(DupOptions {
            duration_tolerance_ms: Some(1000),
            ..Default::default()
        })
        .unwrap()
        .is_empty());
    let mut d = rec("y/ct.flac", "The Beatles", "Abbey Road", 1, "Come Together");
    d.duration_ms = 180_500;
    db.upsert_files(&[d]).unwrap();
    let d = db.id_for_path("y/ct.flac").unwrap().unwrap();
    assert_eq!(
        db.find_duplicates(DupOptions {
            same_album: true,
            duration_tolerance_ms: Some(2000)
        })
        .unwrap(),
        [vec![ids[2], d]]
    );

    // dead tracks: injected checker, and the real one on a temp file
    assert_eq!(
        db.dead_tracks_by(|p| !p.starts_with("c/")).unwrap(),
        [ids[0], ids[1]]
    );
    let dir =
        std::env::temp_dir().join(format!("lime-dead-{}-{}", std::process::id(), now_unix()));
    std::fs::create_dir_all(&dir).unwrap();
    let real = dir.join("x.flac");
    std::fs::write(&real, b"x").unwrap();
    let mut db2 = Db::open_in_memory().unwrap();
    db2.upsert_files(&[
        rec(&real.to_string_lossy(), "A", "B", 1, "Here"),
        rec(
            &dir.join("gone.flac").to_string_lossy(),
            "A",
            "B",
            2,
            "Gone",
        ),
    ])
    .unwrap();
    let dead = db2.dead_tracks().unwrap();
    assert_eq!(db2.rows(&dead).unwrap()[0].title, "Gone");
    assert_eq!(dead.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `cargo test -p lime-db --release -- --ignored --nocapture bench_150k`
#[test]
#[ignore]
fn bench_150k() {
    use std::time::Instant;
    let n = 150_000usize;
    let mut db = Db::open_in_memory().unwrap();
    let words = [
        "night", "river", "golden", "echo", "summer", "glass", "silver", "electric", "midnight",
        "ocean",
    ];
    let w = |i: usize| words[i % words.len()];
    let mut recs = Vec::with_capacity(n);
    for i in 0..n {
        let artist_i = i / 120;
        let album_i = i / 12;
        recs.push(FileRecord {
            path: format!("D:/Music/{artist_i}/{album_i}/{i}.flac"),
            size: 30_000_000 + (i % 1000) as i64,
            mtime: 1,
            title: Some(format!("{} {} {}", w(i * 7), w(i * 3 + 1), i % 5000)),
            artist: Some(format!("The {} {}", w(artist_i), artist_i)),
            album: Some(format!("{} {}", w(album_i * 5 + 2), album_i)),
            genre: Some(
                ["Rock", "Hip-Hop", "Jazz", "Electronic", "Classical"][artist_i % 5].into(),
            ),
            year: Some(1960 + (album_i % 60) as u32),
            track_no: Some((i % 12) as u16 + 1),
            compilation: album_i % 50 == 0,
            duration_ms: 150_000 + (i % 200) as u64 * 1000,
            codec: "FLAC".into(),
            ..Default::default()
        });
    }
    let t = Instant::now();
    db.batch(|db| {
        for c in recs.chunks(5000) {
            db.upsert_files(c)?;
        }
        Ok(())
    })
    .unwrap();
    println!("insert {n}: {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    db.conn().execute_batch("UPDATE tracks SET play_count = id % 37, rating = (id % 6) * 20, last_played = CASE WHEN id % 3 = 0 THEN 1700000000 + id END;").unwrap();
    let time = |name: &str, f: &mut dyn FnMut() -> usize| {
        let t = Instant::now();
        let c = f();
        println!(
            "  {name:<40} {:>8.1} ms  ({c})",
            t.elapsed().as_secs_f64() * 1000.0
        );
    };
    let all = BrowseFilter::default();
    time("browse genres", &mut || {
        db.browse_genres(&all).unwrap().len()
    });
    time("browse artists", &mut || {
        db.browse_artists(&all).unwrap().len()
    });
    time("browse albums (grid, all)", &mut || {
        db.browse_albums(&all, AlbumSort::Artist).unwrap().len()
    });
    let rock = BrowseFilter {
        genres: vec!["rock".into()],
        ..Default::default()
    };
    time("browse artists | genre", &mut || {
        db.browse_artists(&rock).unwrap().len()
    });
    time("browse albums | genre", &mut || {
        db.browse_albums(&rock, AlbumSort::Artist).unwrap().len()
    });
    let art = db.browse_artists(&rock).unwrap()[3].key.clone();
    let ra = BrowseFilter {
        artists: vec![art],
        ..rock.clone()
    };
    time("browse albums | genre+artist", &mut || {
        db.browse_albums(&ra, AlbumSort::Artist).unwrap().len()
    });
    time("browse ids | genre+artist", &mut || {
        db.browse_ids(&ra, SortBy::Album, false).unwrap().len()
    });
    let s = BrowseFilter {
        search: Some("golden".into()),
        ..Default::default()
    };
    time("browse artists | search", &mut || {
        db.browse_artists(&s).unwrap().len()
    });
    let cases: Vec<(&str, SmartPlaylist)> = vec![
        (
            "smart: genre is rock",
            SmartPlaylist::new(RuleSet::all([Rule::new(
                Field::Genre,
                Op::Is,
                Value::Text("rock".into()),
            )
            .into()])),
        ),
        (
            "smart: title contains 'gold'",
            SmartPlaylist::new(RuleSet::all([Rule::new(
                Field::Title,
                Op::Contains,
                Value::Text("gold".into()),
            )
            .into()])),
        ),
        (
            "smart: rating>=80 & plays>10",
            SmartPlaylist::new(RuleSet::all([
                Rule::new(Field::Rating, Op::Greater, Value::Int(79)).into(),
                Rule::new(Field::Plays, Op::Greater, Value::Int(10)).into(),
            ])),
        ),
        (
            "smart: 25 most played",
            SmartPlaylist::default().with_limit(Limit::new(
                25,
                LimitUnit::Items,
                SelectBy::MostPlayed,
            )),
        ),
        (
            "smart: 600 min random",
            SmartPlaylist::default().with_limit(Limit::new(
                600,
                LimitUnit::Minutes,
                SelectBy::Random,
            )),
        ),
    ];
    for (name, sp) in cases {
        let id = db.create_smart_playlist(name, None, &sp).unwrap();
        time(name, &mut || {
            db.playlist_ids(id, None, None, false).unwrap().len()
        });
    }
    for key in ["recently_added", "most_played", "top_rated"] {
        let id = db.builtin_playlist(key).unwrap().unwrap();
        time(&format!("builtin {key}"), &mut || {
            db.playlist_ids(id, None, None, false).unwrap().len()
        });
    }
    let p = db.create_playlist("big", None).unwrap();
    let ids: Vec<i64> = (1..=10_000).collect();
    time("manual: add 10k items", &mut || {
        db.playlist_add(p, &ids, None).unwrap();
        10_000
    });
    time("manual: playlist_ids 10k", &mut || {
        db.playlist_ids(p, None, None, false).unwrap().len()
    });
    time("duplicates", &mut || {
        db.find_duplicates(DupOptions::default()).unwrap().len()
    });
    time("update_tags x100", &mut || {
        for id in 1..=100 {
            db.update_tags(
                id,
                &TagEdit {
                    genre: Some("Jazz".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        100
    });
}

#[test]
fn upsert_v3_fields_path_and_replaygain() {
    let mut db = Db::open_in_memory().unwrap();
    let mut r = rec("x/1.flac", "A", "B", 1, "T");
    r.grouping = Some("G".into());
    r.comments = Some("C".into());
    r.bpm = Some(120);
    r.sort_composer = Some("SC".into());
    db.upsert_files(&[r]).unwrap();
    let id = db.id_for_path("x/1.flac").unwrap().unwrap();
    let t = db.track(id).unwrap().unwrap();
    assert_eq!((t.grouping.as_deref(), t.comments.as_deref(), t.bpm), (Some("G"), Some("C"), Some(120)));
    assert_eq!(t.sort_composer.as_deref(), Some("SC"));
    db.set_track_path(id, "y/1.flac").unwrap();
    assert_eq!(db.path_of(id).unwrap().as_deref(), Some("y/1.flac"));
    db.set_replaygain(id, [Some(-3.5), Some(0.9), None, None]).unwrap();
    assert_eq!(db.track(id).unwrap().unwrap().rg, [Some(-3.5), Some(0.9), None, None]);
}

#[test]
fn loudness_measurements_are_separate_from_tags_and_follow_mtime() {
    let mut db = Db::open_in_memory().unwrap();
    let mut tagged = rec("x/1.flac", "A", "Alb", 1, "One");
    tagged.rg = [Some(-13.54), Some(1.0), None, None];
    db.upsert_files(&[tagged, rec("x/2.flac", "A", "Alb", 2, "Two"), rec("y/3.flac", "B", "", 1, "Single")]).unwrap();
    let id = |p: &str| db.id_for_path(p).unwrap().unwrap();
    let (a, b, c) = (id("x/1.flac"), id("x/2.flac"), id("y/3.flac"));
    // Untagged songs are measured first; the album is measured as a group.
    let first = db.loudness_next().unwrap().unwrap();
    assert_ne!(first, a);
    let mut g: Vec<i64> = db.loudness_group(b).unwrap().into_iter().map(|x| x.0).collect();
    g.sort();
    assert_eq!(g, vec![a.min(b), a.max(b)]);
    assert_eq!(db.loudness_group(c).unwrap(), vec![(c, "y/3.flac".to_string())]);
    for t in [a, b, c] {
        db.set_loudness(t, [Some(-9.1), Some(1.1), Some(-9.0), Some(1.2)]).unwrap();
    }
    assert_eq!(db.loudness_next().unwrap(), None);
    assert_eq!(db.loudness_progress().unwrap(), (3, 3));
    let m = db.loudness(&[a, b]).unwrap();
    assert_eq!(m[&a], [Some(-9.1), Some(1.1), Some(-9.0), Some(1.2)]);
    // Tags untouched.
    assert_eq!(db.track(a).unwrap().unwrap().rg[0], Some(-13.54));
    // A changed file is measured again.
    let mut changed = rec("x/1.flac", "A", "Alb", 1, "One");
    changed.mtime = 999;
    db.upsert_files(&[changed]).unwrap();
    assert!(db.loudness(&[a]).unwrap().is_empty());
    assert_eq!(db.loudness_next().unwrap(), Some(a));
}
