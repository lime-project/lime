//! Library search: forgiving matching (lime-search) through the FTS index,
//! the v4 → v5 migration and the search-text backfill.

use super::*;

fn rec(path: &str, artist: &str, album: &str, title: &str) -> FileRecord {
    FileRecord {
        path: path.into(),
        size: 1000,
        mtime: 1,
        title: Some(title.into()),
        artist: Some(artist.into()),
        album: Some(album.into()),
        track_no: Some(1),
        duration_ms: 180_000,
        codec: "FLAC".into(),
        ..Default::default()
    }
}

fn library() -> Vec<FileRecord> {
    let mut v = vec![
        rec("m/asap.flac", "A$AP Rocky", "Testing", "Praise the Lord"),
        rec("m/kesha.flac", "Ke$ha", "Animal", "Tik Tok"),
        rec("m/pink.flac", "P!nk", "Funhouse", "So What"),
        rec("m/acdc.flac", "AC/DC", "Back in Black", "Hells Bells"),
        rec("m/jay.flac", "Jay-Z", "The Blueprint", "Izzo"),
        rec("m/sg.flac", "Simon & Garfunkel", "Bookends", "America"),
        rec("m/bey.flac", "Beyoncé", "Lemonade", "Formation"),
        rec("m/sigur.flac", "Sigur Rós", "Takk...", "Hoppípolla"),
        rec("m/beatles.flac", "The Beatles", "Abbey Road", "Something"),
        rec("m/gnr.flac", "Guns N' Roses", "Appetite for Destruction", "Paradise City"),
        rec("m/tatu.flac", "t.A.T.u.", "200 km/h in the Wrong Lane", "All the Things She Said"),
        rec("m/kino.flac", "Кино", "Группа крови", "Кукушка"),
        rec("m/jp.flac", "宇多田ヒカル", "First Love", "Automatic"),
        rec("m/ty.flac", "Ty Dolla $ign", "Free TC", "Blase"),
    ];
    let mut comp = rec("m/comp.flac", "Various", "Mix", "Track");
    comp.composer = Some("Mötley Crüe".into());
    comp.genre = Some("Hip-Hop".into());
    v.push(comp);
    v
}

fn artists(db: &Db, q: &str) -> Vec<String> {
    let ids = db.query_ids(Some(q), SortBy::Album, false).unwrap();
    db.rows(&ids).unwrap().into_iter().map(|r| r.artist).collect()
}

#[track_caller]
fn finds_only(db: &Db, q: &str, artist: &str) {
    assert_eq!(artists(db, q), vec![artist.to_string()], "query {q:?}");
}

fn check_library(db: &Db) {
    for q in ["asap rocky", "a$ap rocky", "A$AP", "asa", "rocky asap", "asap testing", "praise"] {
        finds_only(db, q, "A$AP Rocky");
    }
    for q in ["kesha", "ke$ha", "tik tok"] {
        finds_only(db, q, "Ke$ha");
    }
    for q in ["pink", "p!nk"] {
        finds_only(db, q, "P!nk");
    }
    for q in ["acdc", "ac dc", "ac/dc", "AC-DC", "back in black"] {
        finds_only(db, q, "AC/DC");
    }
    for q in ["jay z", "jayz", "jay-z", "blueprint"] {
        finds_only(db, q, "Jay-Z");
    }
    for q in ["simon and garfunkel", "simon & garfunkel", "garfunkel simon"] {
        finds_only(db, q, "Simon & Garfunkel");
    }
    for q in ["beyonce", "Beyoncé", "BEYONCE lemonade"] {
        finds_only(db, q, "Beyoncé");
    }
    for q in ["sigur ros", "hoppipolla", "takk"] {
        finds_only(db, q, "Sigur Rós");
    }
    finds_only(db, "beatles", "The Beatles");
    finds_only(db, "guns and roses", "Guns N' Roses");
    finds_only(db, "guns n roses", "Guns N' Roses");
    finds_only(db, "tatu", "t.A.T.u.");
    finds_only(db, "кино", "Кино");
    finds_only(db, "КРОВИ", "Кино");
    finds_only(db, "宇多田", "宇多田ヒカル");
    finds_only(db, "ty dolla sign", "Ty Dolla $ign");
    finds_only(db, "motley crue", "Various");
    finds_only(db, "hip hop", "Various");
    finds_only(db, "hiphop", "Various");
    assert!(artists(db, "asap kesha").is_empty());
    assert!(artists(db, "zzz").is_empty());
    // Nothing searchable: no filter.
    assert_eq!(artists(db, " - ").len(), library().len());
}

#[test]
fn forgiving_search() {
    let mut db = Db::open_in_memory().unwrap();
    db.upsert_files(&library()).unwrap();
    check_library(&db);

    // Edits re-index; deletes leave the index.
    let id = db.id_for_path("m/pink.flac").unwrap().unwrap();
    db.conn()
        .execute("UPDATE tracks SET artist = 'Alecia Moore' WHERE id = ?1", [id])
        .unwrap();
    assert!(artists(&db, "pink").is_empty());
    finds_only(&db, "alecia", "Alecia Moore");
    // Re-scan of the same file (upsert on conflict) re-indexes too.
    db.upsert_files(&[rec("m/pink.flac", "P!nk", "Funhouse", "So What")]).unwrap();
    finds_only(&db, "pink", "P!nk");
    assert!(artists(&db, "alecia").is_empty());
    db.conn().execute("DELETE FROM tracks WHERE id = ?1", [id]).unwrap();
    assert!(artists(&db, "pink").is_empty());

    // Other search paths share the index: browser filter and playlists.
    let f = BrowseFilter { search: Some("asap".into()), ..BrowseFilter::default() };
    assert_eq!(db.browse_ids(&f, SortBy::Album, false).unwrap().len(), 1);
    let albums = db.browse_albums(&f, AlbumSort::default()).unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].album, "Testing");
}

#[test]
fn symbol_names_for_soulseek() {
    let mut db = Db::open_in_memory().unwrap();
    db.upsert_files(&library()).unwrap();
    let mut n = db.symbol_names().unwrap();
    n.sort();
    assert_eq!(n, ["A$AP Rocky", "Ke$ha", "P!nk", "Ty Dolla $ign"]);
    assert_eq!(
        lime_search::symbol_variant("asap rocky", n.iter().map(String::as_str)).as_deref(),
        Some("A$AP rocky")
    );
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lime-db-{tag}-{}-{}", std::process::id(), now_unix()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A schema v4 database (FTS over the raw columns) holding `recs`,
/// written with plain SQL as Lime v4 did.
fn make_v4(path: &std::path::Path, recs: &[FileRecord]) {
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    c.execute_batch(SCHEMA_V1).unwrap();
    c.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);").unwrap();
    c.execute_batch(SCHEMA_V3).unwrap();
    c.execute_batch(lookups::SCHEMA_V4).unwrap();
    c.execute_batch("PRAGMA user_version=4; BEGIN;").unwrap();
    {
        let mut st = c
            .prepare(
                "INSERT INTO tracks (path,size,mtime,title,artist,album_artist,album,composer,genre,date_added,date_modified,rating)
                 VALUES (?1,1,1,?2,?3,?4,?5,?6,?7,5,5,40)",
            )
            .unwrap();
        for r in recs {
            st.execute(rusqlite::params![r.path, r.title, r.artist, r.album_artist, r.album, r.composer, r.genre])
                .unwrap();
        }
    }
    c.execute_batch("COMMIT;").unwrap();
    // v4 search: "asap" finds nothing (the bug).
    if recs.iter().any(|r| r.artist.as_deref() == Some("A$AP Rocky")) {
        let n: i64 = c
            .query_row("SELECT count(*) FROM tracks_fts WHERE tracks_fts MATCH '\"asap\"*'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
}

#[test]
fn migrates_v4_database() {
    let dir = temp_dir("v4");
    let path = dir.join("library.db");
    make_v4(&path, &library());
    let db = Db::open(&path).unwrap();
    let v: i32 = db.conn().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    check_library(&db);
    // User data survived.
    let id = db.id_for_path("m/asap.flac").unwrap().unwrap();
    assert_eq!(db.track(id).unwrap().unwrap().rating, 40);
    // A backup of the v4 file was made before migrating.
    let bak = dir.join("library.db.bak-v4");
    {
        let b = rusqlite::Connection::open(&bak).unwrap();
        let (bv, n): (i32, i64) = (
            b.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap(),
            b.query_row("SELECT count(*) FROM tracks", [], |r| r.get(0)).unwrap(),
        );
        assert_eq!((bv, n as usize), (4, library().len()));
    }
    drop(db);

    // An older Lime writing the file (no TEMP triggers, no search function):
    // its writes succeed and are indexed on the next open.
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute(
            "INSERT INTO tracks (path,size,mtime,title,artist,date_added,date_modified) VALUES ('m/new.flac',1,1,'Yeah','Usher',5,5)",
            [],
        )
        .unwrap();
        // An interrupted rebuild leaves rows NULL as well.
        c.execute("UPDATE tracks SET search_text = NULL WHERE path = 'm/kesha.flac'", []).unwrap();
        let pending: i64 = c
            .query_row("SELECT count(*) FROM tracks WHERE search_text IS NULL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pending, 2);
    }
    let db = Db::open(&path).unwrap();
    finds_only(&db, "usher", "Usher");
    finds_only(&db, "kesha", "Ke$ha");
    check_library_plus_usher(&db);
    drop(db);
    // Re-open: no second backup, nothing to do.
    let db = Db::open(&path).unwrap();
    finds_only(&db, "asap", "A$AP Rocky");
    drop(db);
    assert!(!dir.join("library.db.bak-v5").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

fn check_library_plus_usher(db: &Db) {
    assert_eq!(artists(db, " ").len(), library().len() + 1);
}

#[test]
fn normalizer_version_change_rebuilds() {
    let dir = temp_dir("norm");
    let path = dir.join("library.db");
    {
        let mut db = Db::open(&path).unwrap();
        db.upsert_files(&library()).unwrap();
        // Pretend the text was built by an older normalizer.
        db.conn()
            .execute_batch("UPDATE tracks SET search_text = 'stale'; UPDATE meta SET value = 0 WHERE key = 'search_norm';")
            .unwrap();
        assert_eq!(artists(&db, "stale").len(), library().len());
    }
    let db = Db::open(&path).unwrap();
    assert!(artists(&db, "stale").is_empty());
    check_library(&db);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `cargo test -p lime-db --release -- --ignored bench_search_150k --nocapture`
#[test]
#[ignore]
fn bench_search_150k() {
    use std::time::Instant;
    let n = 150_000usize;
    let names = [
        "A$AP Rocky", "Ke$ha", "P!nk", "AC/DC", "Jay-Z", "Simon & Garfunkel", "Beyoncé", "Sigur Rós",
        "The Beatles", "Guns N' Roses", "Mötley Crüe", "will.i.am", "Кино", "宇多田ヒカル",
    ];
    let words = ["night", "river", "golden", "echo", "summer", "glass", "silver", "electric", "midnight", "ocean"];
    let w = |i: usize| words[i % words.len()];
    let recs: Vec<FileRecord> = (0..n)
        .map(|i| {
            let a = i / 120;
            let mut r = rec(
                &format!("D:/Music/{a}/{}/{i}.flac", i / 12),
                &format!("{} {a}", names[a % names.len()]),
                &format!("{} {}", w(i / 12 * 5 + 2), i / 12),
                &format!("{} {} {}", w(i * 7), w(i * 3 + 1), i % 5000),
            );
            r.genre = Some(["Rock", "Hip-Hop", "Jazz", "Electronic", "Classical"][a % 5].into());
            r
        })
        .collect();
    let dir = temp_dir("bench");
    let path = dir.join("library.db");
    let t = Instant::now();
    make_v4(&path, &recs);
    println!("build v4 db ({n} rows): {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    let t = Instant::now();
    let mut db = Db::open(&path).unwrap();
    println!("migrate v4 -> v5 (backup + rebuild): {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    let t = Instant::now();
    db.conn().execute("UPDATE tracks SET search_text = NULL", []).unwrap();
    search::backfill(db.conn()).unwrap();
    println!("rebuild search text only: {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    for q in ["asap rocky", "a$ap", "asa", "acdc", "ac dc", "jay z", "simon and garfunkel", "beyonce", "sigur ros", "pink", "e", "night river 12", "кино"] {
        let t = Instant::now();
        let c = db.query_ids(Some(q), SortBy::Album, false).unwrap().len();
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        println!("  query {q:<24} {ms:>7.1} ms ({c})");
    }
    let t = Instant::now();
    let fresh: Vec<FileRecord> = recs.iter().take(20_000).map(|r| FileRecord { path: format!("{}.new", r.path), ..r.clone() }).collect();
    db.batch(|db| db.upsert_files(&fresh)).unwrap();
    println!("insert 20k new rows: {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

