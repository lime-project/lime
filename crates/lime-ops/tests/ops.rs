use lime_db::{Db, DupOptions, PlaylistKind};
use lime_libxml::model::{Library, LibraryHeader, Playlist, PlaylistItem, Track, TrackType};
use lime_libxml::smart as it;
use lime_libxml::{PersistentId, PlistDate};
use lime_ops::library_xml::{export_library_xml_file, import_library_xml_file, LibraryXmlImportOptions};
use lime_tags::{fixtures, TagEdit};
use std::path::{Path, PathBuf};

fn tag(path: &Path, title: &str, artist: &str, album: &str, n: u16) {
    lime_tags::write(
        path,
        &TagEdit {
            title: Some(Some(title.into())),
            artist: Some(Some(artist.into())),
            album: Some(Some(album.into())),
            track_no: Some(Some(n)),
            ..Default::default()
        },
    )
    .unwrap();
}

fn url(p: &Path) -> String {
    lime_libxml::path_to_url(&p.to_string_lossy())
}

fn rule(field: it::Field, op: it::Operator, value: it::RuleValue) -> it::RuleNode {
    it::RuleNode::Condition(it::Rule { field, op, negate: false, value, enabled: true })
}

fn smart_pl(name: &str, pid: u64, parent: Option<u64>, sp: &it::SmartPlaylist) -> Playlist {
    let (info, crit) = lime_libxml::encode_smart(sp);
    Playlist {
        name: Some(name.into()),
        persistent_id: Some(PersistentId(pid)),
        parent_persistent_id: parent.map(PersistentId),
        smart_info: Some(info),
        smart_criteria: crit,
        ..Default::default()
    }
}

/// Fixture library: two real files (one under a moved Music Folder), one
/// missing file, one stream; folder + static + 3 smart lists.
fn write_library_xml(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let media = dir.join("Media");
    std::fs::create_dir_all(media.join("Music").join("A")).unwrap();
    let f1 = fixtures::flac().write_to(&media.join("Music").join("A"), "one");
    tag(&f1, "One", "Alpha", "First", 1);
    let f2 = fixtures::mp3().write_to(&media.join("Music").join("A"), "two");
    tag(&f2, "Two", "Alpha", "First", 2);
    let old_root = "X:/Old/Old Media/";

    let mut t1 = Track::new(101);
    t1.name = Some("One (from XML)".into());
    t1.location = Some(url(&f1));
    t1.track_type = Some(TrackType::File);
    t1.persistent_id = Some(PersistentId(0xAAAA_0000_0000_0001));
    t1.play_count = Some(7);
    t1.skip_count = Some(2);
    t1.play_date_utc = Some(PlistDate(1_600_000_000));
    t1.date_added = Some(PlistDate(1_500_000_000));
    t1.rating = Some(80);
    t1.album_rating = Some(60);
    t1.album_rating_computed = true;

    let mut t2 = Track::new(102);
    t2.name = Some("Two".into());
    t2.location = Some(format!("file://localhost/{}Music/A/two.mp3", old_root.replace(' ', "%20")));
    t2.track_type = Some(TrackType::File);
    t2.persistent_id = Some(PersistentId(0xAAAA_0000_0000_0002));
    t2.rating = Some(60);
    t2.rating_computed = true;
    t2.disabled = true;
    t2.play_count = Some(1);

    let mut t3 = Track::new(103);
    t3.name = Some("Ghost".into());
    t3.artist = Some("Nobody".into());
    t3.kind = Some("MPEG audio file".into());
    t3.total_time = Some(123_000);
    t3.location = Some("file://localhost/X:/Gone/ghost.mp3".into());
    t3.track_type = Some(TrackType::File);
    t3.persistent_id = Some(PersistentId(0xAAAA_0000_0000_0003));
    t3.rating = Some(100);

    let mut t4 = Track::new(104);
    t4.name = Some("Radio".into());
    t4.location = Some("http://example.invalid/stream".into());
    t4.track_type = Some(TrackType::Url);

    let master = Playlist {
        name: Some("Library".into()),
        master: true,
        visible: Some(false),
        items: vec![PlaylistItem::TrackId(101), PlaylistItem::TrackId(102), PlaylistItem::TrackId(103)],
        ..Default::default()
    };
    let folder = Playlist {
        name: Some("Mixes".into()),
        folder: true,
        persistent_id: Some(PersistentId(0xF0)),
        ..Default::default()
    };
    let road = Playlist {
        name: Some("Road".into()),
        persistent_id: Some(PersistentId(0xF1)),
        parent_persistent_id: Some(PersistentId(0xF0)),
        items: vec![PlaylistItem::TrackId(102), PlaylistItem::TrackId(101), PlaylistItem::TrackId(103), PlaylistItem::TrackId(999)],
        ..Default::default()
    };
    let top = it::SmartPlaylist {
        criteria: Some(it::RuleGroup::new(
            it::Conjunction::All,
            vec![
                rule(it::Field::Rating, it::Operator::GreaterThan, it::RuleValue::Number(60)),
                rule(it::Field::Plays, it::Operator::GreaterThan, it::RuleValue::Number(2)),
            ],
        )),
        ..Default::default()
    };
    let in_road = it::SmartPlaylist {
        criteria: Some(it::RuleGroup::new(
            it::Conjunction::All,
            vec![rule(it::Field::Playlist, it::Operator::Is, it::RuleValue::Playlist(PersistentId(0xF1)))],
        )),
        limit: Some(it::Limit {
            enabled: true,
            unit: it::LimitUnit::Items,
            value: 1,
            selected_by: it::SelectedBy::PlayCount,
            reverse: false,
        }),
        ..Default::default()
    };
    let media_kind = it::SmartPlaylist {
        criteria: Some(it::RuleGroup::new(
            it::Conjunction::All,
            vec![
                rule(it::Field::MediaKind, it::Operator::MaskAny, it::RuleValue::Mask { value: 1, mask: 1 }),
                rule(it::Field::Artist, it::Operator::Contains, it::RuleValue::Text("alp".into())),
            ],
        )),
        live_update: false,
        ..Default::default()
    };
    let lib = Library {
        header: LibraryHeader {
            music_folder: Some(format!("file://localhost/{}", old_root.replace(' ', "%20"))),
            ..Default::default()
        },
        tracks: vec![t1, t2, t3, t4],
        playlists: vec![
            master,
            // child listed before its folder on purpose
            road,
            folder,
            smart_pl("Top Picks", 0xF2, None, &top),
            smart_pl("Best of Road", 0xF3, Some(0xF0), &in_road),
            smart_pl("Alpha Music", 0xF4, None, &media_kind),
        ],
    };
    let xml = dir.join("Library.xml");
    lime_libxml::write_library_file(&lib, &xml).unwrap();
    (xml, f1, f2)
}

fn by_name(db: &Db, name: &str) -> lime_db::Playlist {
    db.playlists().unwrap().into_iter().map(|(_, p)| p).find(|p| p.name == name && p.builtin.is_none()).unwrap()
}

#[test]
fn library_xml_import_full_mapping_and_reimport() {
    let tmp = tempfile::tempdir().unwrap();
    let (xml, f1, f2) = write_library_xml(tmp.path());
    let mut db = Db::open_in_memory().unwrap();
    let opts = LibraryXmlImportOptions {
        music_folder: Some(tmp.path().join("Media").to_string_lossy().into_owned() + "\\"),
        ..Default::default()
    };

    // dry run touches nothing
    let dry = import_library_xml_file(&mut db, &xml, &LibraryXmlImportOptions { dry_run: true, ..opts.clone() }).unwrap();
    assert_eq!(dry.report.tracks_total, 4);
    assert_eq!(db.track_count().unwrap(), 0);

    let s = import_library_xml_file(&mut db, &xml, &opts).unwrap();
    assert_eq!(s.report.tracks_found, 1, "{:?}", s.report);
    assert_eq!(s.report.tracks_remapped, 1);
    assert_eq!(s.report.tracks_missing, 1, "{:?}", s.report);
    assert_eq!(s.report.tracks_not_file, 1);
    assert_eq!((s.tracks_added, s.tracks_from_tags, s.tracks_from_xml), (3, 2, 1));
    assert_eq!(db.track_count().unwrap(), 3);
    assert_eq!(s.smart_converted, 3, "{:?}", s.notes);
    assert_eq!(s.smart_rules_unsupported, 1, "media kind rule kept unevaluated");

    let id1 = db.id_for_path(&f1.to_string_lossy()).unwrap().unwrap();
    let t1 = db.track(id1).unwrap().unwrap();
    assert_eq!(t1.title, "One", "tags win over the XML");
    assert_eq!((t1.play_count, t1.skip_count, t1.last_played), (7, 2, Some(1_600_000_000)));
    assert_eq!(t1.date_added, 1_500_000_000);
    assert_eq!(t1.rating, 80);
    assert_eq!(t1.album_rating, 0, "computed album rating not stored");

    // remapped through the Music Folder
    let id2 = db.id_for_path(&f2.to_string_lossy()).unwrap().expect("remapped path");
    let t2 = db.track(id2).unwrap().unwrap();
    assert_eq!(t2.rating, 0, "computed rating not stored");
    assert!(!t2.checked);

    // missing file kept under its old path with XML metadata
    let id3 = db.id_for_path("X:\\Gone\\ghost.mp3").unwrap().expect("missing track recorded");
    let t3 = db.track(id3).unwrap().unwrap();
    assert_eq!((t3.title.as_str(), t3.artist.as_deref(), t3.codec.as_str()), ("Ghost", Some("Nobody"), "MP3"));
    assert_eq!(t3.duration_ms, 123_000);
    assert_eq!(db.dead_tracks().unwrap(), vec![id3]);

    // playlists: folder tree, static order, smart rules
    let mixes = by_name(&db, "Mixes");
    assert_eq!(mixes.kind, PlaylistKind::Folder);
    let road = by_name(&db, "Road");
    assert_eq!(road.parent_id, Some(mixes.id));
    assert_eq!(db.playlist_items(road.id).unwrap(), vec![id2, id1, id3]);
    let top = by_name(&db, "Top Picks");
    assert_eq!(db.playlist_ids(top.id, None, None, false).unwrap(), vec![id1], "{}", top.smart.as_ref().unwrap().to_json());
    let best = by_name(&db, "Best of Road");
    assert_eq!(best.parent_id, Some(mixes.id));
    let rules = best.smart.clone().unwrap();
    assert!(rules.to_json().contains(&format!("\"playlist\":{}", road.id)), "{}", rules.to_json());
    assert_eq!(rules.limit.unwrap().selected_by, lime_smart::SelectBy::MostPlayed);
    assert_eq!(db.playlist_ids(best.id, None, None, false).unwrap(), vec![id1], "most played of Road");
    let alpha = by_name(&db, "Alpha Music");
    assert!(alpha.smart.as_ref().unwrap().has_unsupported());
    assert!(!alpha.smart.as_ref().unwrap().live);
    let mut got = db.playlist_ids(alpha.id, None, None, false).unwrap();
    got.sort();
    let mut want = vec![id1, id2];
    want.sort();
    assert_eq!(got, want);

    // re-import: updates in place, no duplicates
    let n_pl = db.playlists().unwrap().len();
    db.set_rating(id1, 20).unwrap();
    let s2 = import_library_xml_file(&mut db, &xml, &opts).unwrap();
    assert_eq!((s2.tracks_added, s2.tracks_updated), (0, 3));
    assert_eq!(s2.playlists_created, 0);
    assert_eq!(s2.playlists_updated, 5);
    assert_eq!(db.playlists().unwrap().len(), n_pl);
    assert_eq!(db.track(id1).unwrap().unwrap().rating, 80);

    // export round trip
    let out = tmp.path().join("export.xml");
    let (nt, np) = export_library_xml_file(&db, &out).unwrap();
    assert_eq!(nt, 3);
    let back = lime_libxml::parse_library_file(&out).unwrap().library;
    assert_eq!(back.tracks.len(), 3);
    let one = back.tracks.iter().find(|t| t.name.as_deref() == Some("One")).unwrap();
    assert_eq!(one.persistent_id, Some(PersistentId(0xAAAA_0000_0000_0001)), "persistent id preserved");
    assert_eq!(one.play_count, Some(7));
    assert_eq!(one.path().as_deref(), Some(f1.to_string_lossy().as_ref()));
    let road_x = back.playlists.iter().find(|p| p.name.as_deref() == Some("Road")).unwrap();
    assert_eq!(road_x.parent_persistent_id, Some(PersistentId(0xF0)));
    assert_eq!(road_x.items.len(), 3);
    assert_eq!(np, back.playlists.len());
}

/// Library of tagged files in `root/Lib`, scanned into a fresh DB.
fn scanned_library(root: &Path) -> (Db, Vec<PathBuf>) {
    let lib = root.join("Lib").join("in");
    std::fs::create_dir_all(&lib).unwrap();
    let files = vec![
        {
            let p = fixtures::mp3().write_to(&lib, "a");
            tag(&p, "Song A", "Band", "Album X", 1);
            p
        },
        {
            let p = fixtures::mp3().write_to(&lib, "b");
            tag(&p, "Song B", "Band", "Album X", 2);
            p
        },
        {
            let p = fixtures::flac().write_to(&lib, "c");
            tag(&p, "Song C", "Other", "Album Y", 1);
            p
        },
    ];
    let mut db = Db::open_in_memory().unwrap();
    lime_scan::scan(&mut db, &[root.join("Lib")], |_| {}).unwrap();
    assert_eq!(db.track_count().unwrap(), 3);
    (db, files)
}

#[test]
fn folder_sync_writes_files_and_m3u8() {
    let tmp = tempfile::tempdir().unwrap();
    let (db, files) = scanned_library(tmp.path());
    let pl = db.create_playlist("Trip", None).unwrap();
    let ids: Vec<i64> = files.iter().map(|f| db.id_for_path(&f.to_string_lossy()).unwrap().unwrap()).collect();
    db.playlist_set_items(pl, &[ids[2], ids[0]]).unwrap();
    let dest = tmp.path().join("USB");

    let (_, plan, rep) = lime_ops::folder_sync::sync_folder(&db, &dest, &[pl], false, true, &mut |_| {}, None).unwrap();
    assert_eq!(plan.copies(), 2);
    assert!(rep.is_none() && !dest.exists(), "dry run writes nothing");

    let (sel, _, rep) = lime_ops::folder_sync::sync_folder(&db, &dest, &[pl], true, false, &mut |_| {}, None).unwrap();
    let rep = rep.unwrap();
    assert_eq!(sel.tracks.len(), 2);
    assert_eq!(rep.copied, 2);
    assert_eq!(rep.playlists_written, 1);
    let m3u = std::fs::read_to_string(dest.join("Trip.m3u8")).unwrap();
    let lines: Vec<&str> = m3u.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("Song C") && lines[1].contains("Song A"), "{m3u}");
    for l in lines {
        assert!(dest.join(l).is_file(), "{l}");
    }
    // whole library, delete removed: playlist file is gone, 3 tracks
    let (_, _, rep) = lime_ops::folder_sync::sync_folder(&db, &dest, &[], true, false, &mut |_| {}, None).unwrap();
    assert_eq!(rep.unwrap().copied, 1);
}

fn fake_ipod(root: &Path, sysinfo: &str) -> lime_ipod::DeviceInfo {
    std::fs::create_dir_all(root.join("iPod_Control/Device")).unwrap();
    std::fs::write(root.join("iPod_Control/Device/SysInfo"), sysinfo).unwrap();
    lime_ipod::probe(root).unwrap()
}

#[test]
fn ipod_sync_and_play_count_merge() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut db, files) = scanned_library(tmp.path());
    let ids: Vec<i64> = files.iter().map(|f| db.id_for_path(&f.to_string_lossy()).unwrap().unwrap()).collect();
    let pl = db.create_playlist("Gym", None).unwrap();
    db.playlist_set_items(pl, &[ids[1], ids[0]]).unwrap();
    let dev = fake_ipod(&tmp.path().join("IPOD"), "iPodFamily: 6\n");

    let dry = lime_ops::ipod::sync_ipod(&mut db, &dev, &[], true, None, &tmp.path().join("backups"), &mut |_| {}).unwrap();
    assert_eq!(dry.plan.adds(), 2, "flac is skipped");
    assert_eq!(dry.plan.skipped.len(), 1);
    assert!(!dev.db_path().exists());

    let out = lime_ops::ipod::sync_ipod(&mut db, &dev, &[], false, None, &tmp.path().join("backups"), &mut |_| {}).unwrap();
    assert_eq!(out.report.as_ref().unwrap().added, 2);
    let back = lime_ipod::DeviceDb::read_file(&dev.db_path()).unwrap();
    assert_eq!(back.tracks.len(), 2);
    let key0 = lime_ops::ext_ids::track_key(&db, ids[0]).unwrap();
    assert!(back.track_by_dbid(key0).is_some());

    // The device played track A three times and rated it.
    use lime_ipod::playcounts::{build_play_counts, PlayCountEntry};
    let entries: Vec<PlayCountEntry> = back
        .tracks
        .iter()
        .map(|t| if t.dbid == key0 { PlayCountEntry { plays: 3, rating: Some(80), ..Default::default() } } else { PlayCountEntry::default() })
        .collect();
    std::fs::write(dev.db_dir().join("Play Counts"), build_play_counts(&entries)).unwrap();
    let out2 = lime_ops::ipod::sync_ipod(&mut db, &dev, &[pl], false, None, &tmp.path().join("backups"), &mut |_| {}).unwrap();
    assert_eq!(out2.play_counts_merged, 1);
    let t = db.track(ids[0]).unwrap().unwrap();
    assert_eq!((t.play_count, t.rating), (3, 80));
    assert!(!dev.db_dir().join("Play Counts").exists(), "merged stats deleted");
    let back2 = lime_ipod::DeviceDb::read_file(&dev.db_path()).unwrap();
    assert_eq!(back2.tracks.len(), 2);
    assert!(back2.playlists.iter().any(|p| p.name == "Gym"));
    assert_eq!(back2.track_by_dbid(key0).unwrap().play_count, 3);
    // The second sync backed up the database (2 songs, Play Counts) first.
    let backups = lime_ops::ipod_backup::list_backups(&tmp.path().join("backups"), &dev);
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].song_count, Some(2));
    assert!(backups[0].files.iter().any(|f| f.rel == "iTunes/Play Counts"));
}

#[test]
fn ipod_hash58_is_reported_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut db, _) = scanned_library(tmp.path());
    // No FireWire GUID: the hash58 key cannot be derived, writing is refused.
    let dev = fake_ipod(&tmp.path().join("IPOD"), "iPodFamily: 11\n");
    // dry run still works
    assert!(lime_ops::ipod::sync_ipod(&mut db, &dev, &[], true, None, &tmp.path().join("backups"), &mut |_| {}).is_ok());
    let err = lime_ops::ipod::sync_ipod(&mut db, &dev, &[], false, None, &tmp.path().join("backups"), &mut |_| {}).unwrap_err();
    assert!(matches!(err, lime_ops::Error::NeedsHash58Key(_)), "{err}");
    assert!(!dev.music_dir().exists());
}

#[test]
fn organize_moves_files_db_follows_and_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut db, files) = scanned_library(tmp.path());
    let root = tmp.path().join("Lib");
    let opts = lime_organize::Options::new(&root);
    let plan = lime_ops::organize::plan(&db, &[], &opts).unwrap();
    assert_eq!(plan.moves.len(), 3, "{:?}", plan.skipped);
    let journal = tmp.path().join("journal.json");
    let (rep, n) = lime_ops::organize::execute(&mut db, &plan, Some(&journal)).unwrap();
    assert_eq!((rep.done.len(), n), (3, 3));
    let id_a = db.id_for_path(&root.join("Band").join("Album X").join("01 Song A.mp3").to_string_lossy()).unwrap();
    assert!(id_a.is_some(), "db follows the file");
    assert!(!files[0].exists());
    assert!(db.dead_tracks().unwrap().is_empty());

    let j = lime_organize::load_journal(&journal).unwrap();
    let (u, n) = lime_ops::organize::undo(&mut db, &j).unwrap();
    assert_eq!((u.restored.len(), n), (3, 3));
    assert!(files.iter().all(|f| f.exists()));
    assert!(db.id_for_path(&files[0].to_string_lossy()).unwrap().is_some());
}

#[test]
fn tag_write_refreshes_library_row() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut db, files) = scanned_library(tmp.path());
    let edit = TagEdit {
        title: Some(Some("Renamed".into())),
        grouping: Some(Some("Live".into())),
        rating: Some(Some(100)),
        ..Default::default()
    };
    let out = lime_ops::tags::write_and_refresh(&mut db, &files[2], &edit).unwrap();
    let t = db.track(out.track.unwrap()).unwrap().unwrap();
    assert_eq!((t.title.as_str(), t.grouping.as_deref(), t.rating), ("Renamed", Some("Live"), 100));
    // next scan has nothing to do
    let p = lime_scan::scan(&mut db, &[tmp.path().join("Lib")], |_| {}).unwrap();
    assert_eq!(p.to_read, 0);
    // dupes helper still fine
    assert!(db.find_duplicates(DupOptions::default()).unwrap().is_empty());
}

#[test]
fn analyze_stores_replaygain() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("Lib");
    std::fs::create_dir_all(&dir).unwrap();
    let a = fixtures::wav().write_to(&dir, "a");
    let b = fixtures::wav().write_to(&dir, "b");
    tag(&a, "A", "X", "Alb", 1);
    tag(&b, "B", "X", "Alb", 2);
    let mut db = Db::open_in_memory().unwrap();
    lime_scan::scan(&mut db, &[dir], |_| {}).unwrap();
    let ids = lime_ops::analyze::missing_ids(&db).unwrap();
    assert_eq!(ids.len(), 2);
    let res = lime_ops::analyze::analyze_and_store(&mut db, &ids, &|_, _| {}).unwrap();
    for r in &res {
        let rg = r.result.clone().unwrap();
        assert!(rg[0].is_some() && rg[2].is_some(), "album gain too: {rg:?}");
        assert_eq!(db.track(r.id).unwrap().unwrap().rg, rg);
    }
    assert!(lime_ops::analyze::missing_ids(&db).unwrap().is_empty());
}

#[test]
fn rip_simulated_disc_into_library() {
    use lime_ops::rip;
    let tmp = tempfile::tempdir().unwrap();
    let mut session = rip::inspect(rip::demo_drive()).unwrap();
    let report = rip::disc_report(session.info());
    assert!(report.contains("MusicBrainz disc id") && report.contains("Simulated Sessions"), "{report}");
    let mut req = rip::RipRequest::new(tmp.path());
    req.tracks = rip::parse_tracks("1,3-4").unwrap();
    req.mode = lime_rip::ReadMode::Burst;
    req.test_and_copy = false;
    let mut events = Vec::new();
    let out = rip::rip(&mut session, &req, None, &mut |e| events.push(e), &lime_rip::CancelToken::new()).unwrap();
    let audio: Vec<_> = out.files.iter().filter(|f| f.track > 0).collect();
    assert_eq!(audio.len(), 3);
    assert!(out.log_path.as_ref().unwrap().is_file());
    assert!(out.cue_path.as_ref().unwrap().is_file());
    let mut db = Db::open_in_memory().unwrap();
    let n = rip::add_to_library(&mut db, &out).unwrap();
    assert!(n >= 3);
    let ids = db.query_ids(Some("Finale"), lime_db::SortBy::Album, false).unwrap();
    assert_eq!(ids.len(), 1);
}
