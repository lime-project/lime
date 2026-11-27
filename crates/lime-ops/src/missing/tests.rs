use super::*;
use crate::mb::{HttpResponse, Release};
use lime_db::FileRecord;
use std::cell::RefCell;

/// Release JSON in the web service's shape: media of (format, [(title, ms)]).
fn release_json(id: &str, rg: &str, title: &str, artist: &str, media: &[(&str, &[(&str, u64)])], status: &str) -> String {
    let media: Vec<String> = media
        .iter()
        .enumerate()
        .map(|(mi, (fmt, tracks))| {
            let ts: Vec<String> = tracks
                .iter()
                .enumerate()
                .map(|(i, (t, ms))| format!(r#"{{"position":{},"number":"{}","title":"{t}","length":{ms},"recording":{{"id":"rec-{mi}-{i}","title":"{t}"}}}}"#, i + 1, i + 1))
                .collect();
            format!(r#"{{"position":{},"format":"{fmt}","track-count":{},"tracks":[{}]}}"#, mi + 1, tracks.len(), ts.join(","))
        })
        .collect();
    format!(
        r#"{{"id":"{id}","title":"{title}","status":"{status}","date":"1997-05-21","country":"GB",
            "artist-credit":[{{"name":"{artist}","joinphrase":"","artist":{{"id":"a0000000-0000-0000-0000-000000000001","name":"{artist}"}}}}],
            "release-group":{{"id":"{rg}","primary-type":"Album","secondary-types":[],"first-release-date":"1997-05-21"}},
            "cover-art-archive":{{"front":true}},
            "media":[{}]}}"#,
        media.join(",")
    )
}

const STD: &str = "11111111-1111-1111-1111-111111111111";
const DLX: &str = "22222222-2222-2222-2222-222222222222";
const RG: &str = "33333333-3333-3333-3333-333333333333";

fn std_tracks() -> Vec<(&'static str, u64)> {
    vec![("Airbag", 284_000), ("Paranoid Android", 383_000), ("Subterranean Homesick Alien", 267_000), ("Exit Music (For a Film)", 264_000), ("Let Down", 299_000), ("Karma Police", 264_000)]
}

fn deluxe_json() -> String {
    let d1 = std_tracks();
    let d2: Vec<(&str, u64)> = vec![("Lull", 145_000), ("Meeting in the Aisle", 188_000), ("Climbing Up the Walls (Zero 7 mix)", 330_000)];
    release_json(DLX, RG, "OK Computer", "Radiohead", &[("CD", &d1), ("CD", &d2), ("DVD-Video", &[("Video", 300_000)])], "Official")
}

fn std_json() -> String {
    release_json(STD, RG, "OK Computer", "Radiohead", &[("CD", &std_tracks())], "Official")
}

fn search_json() -> String {
    format!(
        r#"{{"releases":[
        {{"id":"{DLX}","score":100,"title":"OK Computer","status":"Official","date":"2009","artist-credit":[{{"name":"Radiohead"}}],
          "release-group":{{"id":"{RG}","primary-type":"Album"}},"media":[{{"format":"CD","track-count":6}},{{"format":"CD","track-count":3}},{{"format":"DVD-Video","track-count":1}}]}},
        {{"id":"{STD}","score":100,"title":"OK Computer","status":"Official","date":"1997","artist-credit":[{{"name":"Radiohead"}}],
          "release-group":{{"id":"{RG}","primary-type":"Album"}},"media":[{{"format":"CD","track-count":6}}]}},
        {{"id":"44444444-4444-4444-4444-444444444444","score":40,"title":"OK Computer OKNOTOK","status":"Official","artist-credit":[{{"name":"Radiohead"}}],"media":[]}}
        ]}}"#
    )
}

/// Mock network: URL → body; records the calls.
struct Net {
    map: Vec<(String, String)>,
    calls: RefCell<Vec<String>>,
}

impl Net {
    fn new() -> Net {
        let s = |a: &str, b: Option<&str>| mb::search_url(a, b, true);
        Net {
            map: vec![
                (s("OK Computer", Some("Radiohead")), search_json()),
                (mb::release_url(STD), std_json()),
                (mb::release_url(DLX), deluxe_json()),
                (mb::group_releases_url(RG), search_json()),
                (
                    mb::artist_groups_url("a0000000-0000-0000-0000-000000000001", 0),
                    format!(
                        r#"{{"release-group-count":4,"release-groups":[
                        {{"id":"{RG}","title":"OK Computer","primary-type":"Album","secondary-types":[],"first-release-date":"1997"}},
                        {{"id":"55555555-5555-5555-5555-555555555555","title":"Kid A","primary-type":"Album","secondary-types":[],"first-release-date":"2000"}},
                        {{"id":"66666666-6666-6666-6666-666666666666","title":"I Might Be Wrong","primary-type":"Album","secondary-types":["Live"],"first-release-date":"2001"}},
                        {{"id":"77777777-7777-7777-7777-777777777777","title":"My Iron Lung","primary-type":"EP","secondary-types":[],"first-release-date":"1994"}}]}}"#
                    ),
                ),
            ],
            calls: RefCell::new(Vec::new()),
        }
    }
    fn get(&self, url: &str) -> std::result::Result<HttpResponse, String> {
        self.calls.borrow_mut().push(url.to_string());
        match self.map.iter().find(|(u, _)| u == url) {
            Some((_, b)) => Ok(HttpResponse { status: 200, body: b.clone().into_bytes() }),
            None => Ok(HttpResponse { status: 404, body: Vec::new() }),
        }
    }
}

fn rec(path: &str, title: &str, n: u16, disc: Option<u16>, ms: u64) -> FileRecord {
    FileRecord {
        path: path.into(),
        size: 1,
        mtime: 1,
        title: Some(title.into()),
        artist: Some("Radiohead".into()),
        album: Some("OK Computer".into()),
        track_no: Some(n),
        disc_no: disc,
        duration_ms: ms,
        codec: "FLAC".into(),
        ..Default::default()
    }
}

fn db_with(tracks: &[(&str, u16, u64)]) -> Db {
    let mut db = Db::open_in_memory().unwrap();
    let recs: Vec<FileRecord> = tracks.iter().enumerate().map(|(i, (t, n, ms))| rec(&format!(r"Z:\none\{i}.flac"), t, *n, None, *ms)).collect();
    db.upsert_files(&recs).unwrap();
    db
}

#[test]
fn normalization_and_similarity() {
    assert_eq!(norm("Exit Music (For a Film)"), "exit music");
    assert_eq!(norm("Café del Mar [Remastered]"), "cafe del mar");
    assert_eq!(norm("Song feat. Somebody"), "song");
    assert!(similarity("Paranoid Android", "paranoid android (remastered)") > 0.99);
    assert!(similarity("Karma Police", "Karma Polize") > 0.85);
    assert!(similarity("Airbag", "Lucky") < 0.4);
    assert_eq!(disc_hint("Mellon Collie (Disc 2)"), Some(2));
    assert_eq!(disc_hint("Album [CD1]"), Some(1));
    assert_eq!(disc_hint("OK Computer"), None);
}

#[test]
fn picks_the_standard_edition_and_reports_missing() {
    // Four of the six standard tracks.
    let db = db_with(&[("Airbag", 1, 284_500), ("Paranoid Android", 2, 383_000), ("Let Down", 5, 299_200), ("Karma Police", 6, 263_000)]);
    let net = Net::new();
    let get = |u: &str| net.get(u);
    let f = Fetcher::online(&get, false);
    let cancel = AtomicBool::new(false);
    let sum = scan(&db, &f, &ScanOptions { min_tracks: 3, ..Default::default() }, &cancel, |_| {}).unwrap();
    assert_eq!(sum.incomplete.len(), 1, "{sum:?}");
    let r = &sum.incomplete[0];
    assert_eq!(r.release.id, STD, "the edition with no unexplained extras and fewest missing");
    assert_eq!((r.have, r.total), (4, 6));
    let titles: Vec<&str> = r.missing.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles, ["Subterranean Homesick Alien", "Exit Music (For a Film)"]);
    assert_eq!(r.missing[1].length_ms, Some(264_000));
    assert!(r.extras.is_empty());
    assert_eq!(db.album_completeness(&r.album_key).unwrap(), Some((4, 6)));
    assert!(r.to_text().contains("04  Exit Music (For a Film)  4:24"));
    let items = r.missing_items();
    assert_eq!(items[0].recording_id.as_deref(), Some("rec-0-2"));
    assert_eq!(items[0].release_group_id.as_deref(), Some(RG));

    // Second run: stored result, no network.
    let n = net.calls.borrow().len();
    let again = scan(&db, &f, &ScanOptions::default(), &cancel, |_| {}).unwrap();
    assert_eq!(again.incomplete.len(), 1);
    assert_eq!(net.calls.borrow().len(), n, "unchanged album reused");

    // Offline, nothing stored for a new album: counted, nothing fetched.
    let off = Fetcher::offline();
    assert_eq!(stored_incomplete(&db).unwrap().len(), 1);
    let s3 = scan(&db, &off, &ScanOptions { refresh: true, ..Default::default() }, &cancel, |_| {}).unwrap();
    assert_eq!(s3.incomplete.len(), 1, "refresh offline uses the response cache");

    // Change Release → deluxe: 4 of 9 (the DVD does not count), pinned and remembered.
    let rep = change_release(&db, &f, &r.album_key, DLX).unwrap().unwrap();
    assert_eq!((rep.have, rep.total, rep.source), (4, 9, Source::Pinned));
    assert!(rep.multi_disc);
    assert!(rep.to_text().contains("2-01  Lull"));
    let s4 = scan(&db, &f, &ScanOptions { refresh: true, ..Default::default() }, &cancel, |_| {}).unwrap();
    assert_eq!(s4.incomplete[0].release.id, DLX, "pinned release survives a refresh");
    let alts = alternatives(&db, &f, &rep).unwrap();
    assert_eq!(alts.len(), 3);
    assert!(alts.iter().any(|a| a.id == STD && a.track_count == 6));
    assert_eq!(alts.iter().find(|a| a.id == DLX).unwrap().formats, "2\u{d7}CD + DVD-Video");

    // Dismiss: gone from the list.
    db.album_mb_dismiss(&r.album_key, true).unwrap();
    let s5 = scan(&db, &f, &ScanOptions::default(), &cancel, |_| {}).unwrap();
    assert!(s5.incomplete.is_empty());
    assert_eq!(s5.dismissed, 1);
    assert!(stored_incomplete(&db).unwrap().is_empty());

    // Discography gaps: studio albums/EPs only, minus what we have.
    let gaps = discography_gaps(&db, &f, None, &cancel, |_, _, _| {}).unwrap();
    assert_eq!(gaps.len(), 1);
    let names: Vec<&str> = gaps[0].missing.iter().map(|g| g.title.as_str()).collect();
    assert_eq!(names, ["My Iron Lung", "Kid A"]);
    assert!(gaps[0].items()[1].is_album());
}

#[test]
fn bonus_tracks_prefer_the_edition_that_has_them() {
    // The six standard tracks plus a deluxe bonus track.
    let mut t: Vec<(&str, u16, u64)> = std_tracks().iter().enumerate().map(|(i, (n, ms))| (*n, i as u16 + 1, *ms)).collect();
    t.push(("Lull", 7, 145_000));
    let db = db_with(&t);
    let net = Net::new();
    let get = |u: &str| net.get(u);
    let f = Fetcher::online(&get, false);
    let al = local_albums(&db, Some("radiohead")).unwrap().remove(0);
    let Match::Found(r) = match_album(&db, &f, &al, None).unwrap() else { panic!("no match") };
    assert_eq!(r.release.id, DLX);
    assert_eq!((r.have, r.total), (7, 9));
    assert!(r.extras.is_empty());
}

#[test]
fn per_disc_albums_only_owe_their_own_disc() {
    let mut db = Db::open_in_memory().unwrap();
    let recs = vec![
        FileRecord { album: Some("OK Computer (Disc 2)".into()), ..rec(r"Z:\d2\1.flac", "Lull", 1, None, 145_000) },
        FileRecord { album: Some("OK Computer (Disc 2)".into()), ..rec(r"Z:\d2\2.flac", "Meeting in the Aisle", 2, None, 188_000) },
    ];
    db.upsert_files(&recs).unwrap();
    let al = local_albums(&db, None).unwrap().remove(0);
    let rel: Release = mb::parse_release(&serde_json::from_str(&deluxe_json()).unwrap()).unwrap();
    let r = report(&al, &rel, Source::Pinned);
    assert_eq!((r.have, r.total), (2, 3));
    assert_eq!(r.missing[0].title, "Climbing Up the Walls (Zero 7 mix)");
    assert!(!r.multi_disc);
}

#[test]
fn multi_disc_numbers_map_to_media() {
    let mut db = Db::open_in_memory().unwrap();
    // Same track numbers on both discs; disc tags decide.
    let recs = vec![rec(r"Z:\m\1.flac", "Airbag", 1, Some(1), 284_000), rec(r"Z:\m\2.flac", "Lull", 1, Some(2), 145_000), rec(r"Z:\m\3.flac", "Track 2", 2, Some(2), 188_500)];
    db.upsert_files(&recs).unwrap();
    let al = local_albums(&db, None).unwrap().remove(0);
    let rel: Release = mb::parse_release(&serde_json::from_str(&deluxe_json()).unwrap()).unwrap();
    let r = report(&al, &rel, Source::Pinned);
    assert_eq!((r.have, r.total), (3, 9), "{:?}", r.missing);
    assert!(r.missing.iter().all(|m| m.title != "Meeting in the Aisle"), "position + length matched the badly titled track");
}

#[test]
fn no_network_no_cache_is_offline() {
    let db = db_with(&[("a", 1, 1000), ("b", 2, 1000), ("c", 3, 1000)]);
    let cancel = AtomicBool::new(false);
    let sum = scan(&db, &Fetcher::offline(), &ScanOptions::default(), &cancel, |_| {}).unwrap();
    assert_eq!(sum.offline, 1);
    assert!(db.album_mb_all().unwrap().is_empty(), "nothing stored without a lookup");
    cancel.store(true, Ordering::SeqCst);
    assert!(scan(&db, &Fetcher::offline(), &ScanOptions::default(), &cancel, |_| {}).unwrap().cancelled);
}

/// Responses recorded from musicbrainz.org (2026-11) for a well-known album.
#[test]
fn recorded_ok_computer() {
    let fx: Vec<(String, String)> = serde_json::from_str(include_str!("../../tests/fixtures/mb_ok_computer.json")).unwrap();
    let get = |u: &str| -> std::result::Result<HttpResponse, String> {
        match fx.iter().find(|(k, _)| k == u) {
            Some((_, b)) => Ok(HttpResponse { status: 200, body: b.clone().into_bytes() }),
            None => Err(format!("not recorded: {u}")),
        }
    };
    let f = Fetcher::online(&get, false);
    let titles = ["Airbag", "Paranoid Android", "Subterranean Homesick Alien", "Exit Music (For a Film)", "Let Down", "Karma Police", "Fitter Happier", "Electioneering", "Climbing Up the Walls", "No Surprises"];
    let lens = [284_000, 383_000, 267_000, 264_000, 299_000, 261_000, 117_000, 230_000, 285_000, 228_000];
    let t: Vec<(&str, u16, u64)> = titles.iter().zip(lens).enumerate().map(|(i, (t, l))| (*t, i as u16 + 1, l)).collect();
    let db = db_with(&t);
    let al = local_albums(&db, None).unwrap().remove(0);
    let Match::Found(r) = match_album(&db, &f, &al, None).unwrap() else { panic!("no match") };
    assert_eq!(r.total, 12, "{:?}", r.release);
    assert_eq!(r.have, 10);
    let missing: Vec<&str> = r.missing.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(missing, ["Lucky", "The Tourist"]);
    assert_eq!(r.release.artist, "Radiohead");
}
