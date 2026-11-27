mod common;

use lime_libxml::import::{PlannedKind, Resolution};
use lime_libxml::smart::*;
use lime_libxml::*;
use common::*;

fn parsed() -> ParsedLibrary {
    parse_library(sample_xml().as_bytes()).expect("parse")
}

#[test]
fn parses_header() {
    let p = parsed();
    let h = &p.library.header;
    assert_eq!(h.major_version, Some(1));
    assert_eq!(h.minor_version, Some(1));
    assert_eq!(h.application_version.as_deref(), Some("10.6.3"));
    assert_eq!(h.features, Some(5));
    assert_eq!(h.show_content_ratings, Some(true));
    assert_eq!(h.date.unwrap().format(), "2012-05-06T07:08:09Z");
    assert_eq!(h.library_persistent_id, Some(PersistentId(0x0123456789ABCDEF)));
    assert_eq!(h.music_folder_path().as_deref(), Some(r"C:\Users\old\Music\Archive\Old Media\"));
    assert_eq!(h.extra.len(), 1);
    assert_eq!(h.extra[0].0, "Some Future Key");
    assert!(matches!(&h.extra[0].1, Value::Dict(d) if matches!(&d[0].1, Value::Array(a) if a.len() == 2)));
}

#[test]
fn parses_tracks() {
    let p = parsed();
    let lib = &p.library;
    assert_eq!(lib.tracks.len(), 3);
    let t = &lib.tracks[0];
    assert_eq!(t.track_id, 101);
    assert_eq!(t.name.as_deref(), Some("Tom & Jerry <Live> é\u{1F3B5}"));
    assert_eq!(t.artist.as_deref(), Some("The Beatles"));
    assert_eq!(t.album_artist.as_deref(), Some("Beatles"));
    assert_eq!(t.composer.as_deref(), Some("Lennon/McCartney"));
    assert_eq!(t.album.as_deref(), Some("Abbey Road"));
    assert_eq!(t.genre.as_deref(), Some("Rock"));
    assert_eq!(t.kind.as_deref(), Some("MPEG audio file"));
    assert_eq!(t.size, Some(5_242_880));
    assert_eq!(t.total_time, Some(259_000));
    assert_eq!((t.disc_number, t.disc_count, t.track_number, t.track_count), (Some(1), Some(1), Some(5), Some(17)));
    assert_eq!(t.year, Some(1969));
    assert_eq!(t.date_modified.unwrap().format(), "2010-01-02T03:04:05Z");
    assert_eq!(t.date_added.unwrap().format(), "2009-12-31T23:59:59Z");
    assert_eq!((t.bit_rate, t.sample_rate), (Some(320), Some(44100)));
    assert_eq!(t.play_count, Some(42));
    assert_eq!(t.play_date_mac, Some(3_376_000_000));
    assert_eq!(t.play_date_utc.unwrap().format(), "2010-12-24T10:00:00Z");
    assert_eq!(t.last_played_unix(), Some(t.play_date_utc.unwrap().unix()));
    assert_eq!(t.skip_count, Some(3));
    assert!(t.skip_date.is_some());
    assert_eq!(t.rating, Some(80));
    assert!(!t.rating_computed);
    assert_eq!(t.user_rating(), Some(80));
    assert_eq!(t.album_rating, Some(60));
    assert!(t.album_rating_computed);
    assert!(t.loved && !t.disliked);
    assert!(!t.compilation);
    assert_eq!(t.sort_artist.as_deref(), Some("Beatles"));
    assert_eq!(t.persistent_id, Some(PersistentId(0xA1B2C3D4E5F60718)));
    assert!(t.disabled && !t.checked());
    assert_eq!(t.track_type, Some(TrackType::File));
    assert_eq!(
        t.path().as_deref(),
        Some(r"C:\Users\old\Music\Archive\Old Media\Music\The Beatles\Abbey Road\05 Something.mp3")
    );
    assert_eq!((t.file_folder_count, t.library_folder_count), (Some(5), Some(1)));
    assert_eq!(t.extra, vec![("Store URL".to_string(), Value::String("itms://example".into()))]);

    let t2 = &lib.tracks[1];
    assert_eq!(t2.name.as_deref(), Some("  spaced  "));
    assert_eq!(t2.artist.as_deref(), Some(""));
    assert!(t2.compilation && t2.podcast);
    assert_eq!(t2.path().as_deref(), Some(r"\\nas\share\pod cast.m4a"));
    assert!(t2.rating.is_none() && t2.play_count.is_none());

    let t3 = &lib.tracks[2];
    assert_eq!(t3.track_type, Some(TrackType::Url));
    assert!(!t3.is_file());
    assert_eq!(t3.path(), None);
    assert_eq!(p.warnings.count, 0, "{:?}", p.warnings);
}

#[test]
fn parses_playlists() {
    let lib = parsed().library;
    assert_eq!(lib.playlists.len(), 7);
    let master = &lib.playlists[0];
    assert!(master.master);
    assert_eq!(master.visible, Some(false));
    assert_eq!(master.items.len(), 3);
    assert!(master.builtin_reason().is_some());
    let music = &lib.playlists[1];
    assert_eq!(music.distinguished_kind, Some(4));
    assert_eq!(music.builtin_marks, vec!["Music".to_string()]);
    let child = &lib.playlists[2];
    assert_eq!(child.parent_persistent_id, Some(PersistentId(0x1000000000000003)));
    assert_eq!(
        child.items,
        vec![
            PlaylistItem::TrackId(102),
            PlaylistItem::TrackId(999),
            PlaylistItem::PersistentId(PersistentId(0xA1B2C3D4E5F60718))
        ]
    );
    let folder = &lib.playlists[3];
    assert!(folder.folder);
    let smart = &lib.playlists[4];
    assert!(smart.is_smart());
    assert_eq!(smart.smart_info.as_ref().unwrap().len(), 112);
    assert_eq!(smart.smart_criteria.as_deref(), Some(&sample_criteria()[..]));
    assert!(lib.playlists[6].items.is_empty());
}

#[test]
fn decodes_smart_from_xml() {
    let lib = parsed().library;
    let p = &lib.playlists[4];
    let (sp, warnings) = decode_smart(p.smart_info.as_deref(), p.smart_criteria.as_deref()).unwrap();
    assert!(sp.live_update && sp.rules_enabled && sp.only_checked);
    assert_eq!(
        sp.limit,
        Some(Limit {
            enabled: true,
            unit: LimitUnit::Items,
            value: 25,
            selected_by: SelectedBy::PlayCount,
            reverse: false
        })
    );
    let g = sp.criteria.as_ref().unwrap();
    assert_eq!(g.conjunction, Conjunction::All);
    assert_eq!(g.rules.len(), 6);
    let cond = |i: usize| match &g.rules[i] {
        RuleNode::Condition(r) => r.clone(),
        o => panic!("rule {i} is {o:?}"),
    };
    let r0 = cond(0);
    assert_eq!((r0.field, r0.op, r0.negate), (Field::Artist, Operator::Contains, false));
    assert_eq!(r0.value, RuleValue::Text("Beatles".into()));
    assert!(r0.enabled);
    let r1 = cond(1);
    assert_eq!((r1.field, r1.op, r1.negate), (Field::Genre, Operator::Is, true));
    let r2 = cond(2);
    assert_eq!((r2.field, r2.op), (Field::LastPlayed, Operator::InTheLast));
    assert_eq!(r2.value, RuleValue::Relative { count: 2, unit: DateUnit::Weeks });
    let r3 = cond(3);
    assert_eq!((r3.field, r3.op, r3.value.clone()), (Field::Rating, Operator::GreaterThan, RuleValue::Number(60)));
    match &g.rules[4] {
        RuleNode::Unsupported(raw) => {
            assert_eq!(raw.field_id, 0x99);
            assert_eq!(raw.value.len(), 68);
        }
        o => panic!("{o:?}"),
    }
    match &g.rules[5] {
        RuleNode::Group { group, enabled, .. } => {
            assert!(enabled);
            assert_eq!(group.conjunction, Conjunction::Any);
            assert!(matches!(&group.rules[0], RuleNode::Condition(Rule { field: Field::Year, op: Operator::InRange, value: RuleValue::NumberRange { from: 1990, to: 1999 }, .. })));
            assert!(matches!(&group.rules[1], RuleNode::Condition(Rule { field: Field::Compilation, negate: true, value: RuleValue::Bool(true), .. })));
        }
        o => panic!("{o:?}"),
    }
    assert!(sp.has_unsupported());
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("0x99"));

    // Re-encoding reproduces the hand-built criteria byte-for-byte (canonical slots used).
    let (info, crit) = encode_smart(&sp);
    assert_eq!(crit.as_deref(), p.smart_criteria.as_deref());
    assert_eq!(info, *p.smart_info.as_ref().unwrap());

    // JSON shape for the lime-smart engine.
    let json = serde_json::to_value(&sp).unwrap();
    assert_eq!(json["criteria"]["match"], "all");
    assert_eq!(json["criteria"]["rules"][0]["kind"], "condition");
    assert_eq!(json["criteria"]["rules"][0]["field"], "artist");
    assert_eq!(json["criteria"]["rules"][0]["op"], "contains");
    assert_eq!(json["criteria"]["rules"][2]["value"]["type"], "relative");
    assert_eq!(json["criteria"]["rules"][5]["kind"], "group");
    assert_eq!(json["limit"]["selected_by"], "play_count");
    let back: SmartPlaylist = serde_json::from_value(json).unwrap();
    assert_eq!(back, sp);
}

#[test]
fn smart_encode_decode_roundtrip_all_value_types() {
    let rule = |field, op, negate, value| RuleNode::Condition(Rule { field, op, negate, value, enabled: true });
    let sp = SmartPlaylist {
        live_update: false,
        rules_enabled: true,
        only_checked: false,
        limit: Some(Limit { enabled: true, unit: LimitUnit::Gigabytes, value: 2, selected_by: SelectedBy::Random, reverse: true }),
        info_flag14: 0,
        criteria: Some(RuleGroup::new(
            Conjunction::Any,
            vec![
                rule(Field::Name, Operator::EndsWith, false, RuleValue::Text("Mix (Ö) ".into())),
                rule(Field::Size, Operator::LessThan, false, RuleValue::Number(10 * 1_048_576)),
                rule(Field::DateAdded, Operator::GreaterThan, false, RuleValue::Date(1_300_000_000)),
                rule(Field::DateModified, Operator::InRange, false, RuleValue::DateRange { from: 1_000_000_000, to: 1_100_000_000 }),
                rule(Field::LastSkipped, Operator::InTheLast, true, RuleValue::Relative { count: 3, unit: DateUnit::Months }),
                rule(Field::Checked, Operator::Is, false, RuleValue::Bool(true)),
                rule(Field::Playlist, Operator::Is, true, RuleValue::Playlist(PersistentId(0xFEDCBA9876543210))),
                rule(Field::MediaKind, Operator::MaskAny, false, RuleValue::Mask { value: 1, mask: 1 }),
                RuleNode::Group {
                    group: RuleGroup::new(Conjunction::All, vec![rule(Field::Plays, Operator::Is, false, RuleValue::Number(0))]),
                    enabled: true,
                    raw_field: 0,
                    raw_op: 0,
                },
            ],
        )),
    };
    let (info, crit) = encode_smart(&sp);
    assert_eq!(info.len(), 112);
    let crit = crit.unwrap();
    assert_eq!(&crit[0..4], b"SLst");
    let (back, w) = decode_smart(Some(&info), Some(&crit)).unwrap();
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(back, sp);
    assert_eq!(back.referenced_playlists(), vec![PersistentId(0xFEDCBA9876543210)]);
    // Absolute dates are stored as Mac-epoch seconds in slot 0.
    let rec3 = 136 + (56 + 16) + (56 + 68) * 2;
    let slot0 = i64::from_be_bytes(crit[rec3 + 56..rec3 + 64].try_into().unwrap());
    assert_eq!(slot0, 1_000_000_000 + MAC_OFFSET);
}

#[test]
fn smart_errors() {
    assert_eq!(decode_smart(Some(&[0u8; 3]), None).unwrap_err(), SmartError::InfoTooShort(3));
    assert_eq!(decode_smart(None, Some(&[0u8; 200])).unwrap_err(), SmartError::BadMagic);
    let mut c = criteria_header(2, false);
    c.extend(rule_record(0x02, 0x0100_0002, false, &text("abc")));
    assert!(matches!(decode_smart(None, Some(&c)), Err(SmartError::Truncated(_))));
    // Odd-length value with pad byte is skipped correctly; odd UTF-16 is unsupported.
    let mut c = criteria_header(2, false);
    c.extend(rule_record(0x02, 0x0100_0002, false, &[0, 0x41, 0]));
    c.extend(rule_record(0x03, 0x0100_0001, false, &text("ok")));
    let (sp, w) = decode_smart(None, Some(&c)).unwrap();
    let g = sp.criteria.unwrap();
    assert!(matches!(g.rules[0], RuleNode::Unsupported(_)));
    assert!(matches!(&g.rules[1], RuleNode::Condition(Rule { value: RuleValue::Text(s), .. }) if s == "ok"));
    assert_eq!(w.len(), 1);
    // Invalid limit unit decodes as no limit, with a warning.
    let mut info = smart_info(true, Some((9, 2, 5, false)), false);
    info[3] = 9;
    let (sp, w) = decode_smart(Some(&info), None).unwrap();
    assert!(sp.limit.is_none() && sp.criteria.is_none());
    assert_eq!(w.len(), 1);
}

#[test]
fn export_roundtrip() {
    let lib = parsed().library;
    let mut out = Vec::new();
    write_library(&lib, &mut out).unwrap();
    let text = String::from_utf8(out.clone()).unwrap();
    assert!(text.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(text.contains("<key>Name</key><string>Tom &amp; Jerry &lt;Live&gt; é\u{1F3B5}</string>"));
    assert!(text.contains("<key>Library Persistent ID</key><string>0123456789ABCDEF</string>"));
    let again = parse_library(&out[..]).unwrap();
    assert_eq!(again.warnings.count, 0, "{:?}", again.warnings);
    assert_eq!(again.library, lib);
    // Second export is byte-identical.
    let mut out2 = Vec::new();
    write_library(&again.library, &mut out2).unwrap();
    assert_eq!(out, out2);
}

#[test]
fn export_from_built_model() {
    let mut lib = Library::default();
    lib.header.music_folder = Some(path_to_url(r"D:\Music\"));
    let mut t = Track::new(1);
    t.name = Some("Ctrl\u{1}char\r\nline".into());
    t.location = Some(path_to_url(r"D:\Music\a b.flac"));
    t.track_type = Some(TrackType::File);
    t.rating = Some(100);
    t.rating_computed = true;
    lib.tracks.push(t);
    let mut p = Playlist::new("Smart");
    let sp = SmartPlaylist {
        criteria: Some(RuleGroup::new(Conjunction::All, vec![])),
        ..Default::default()
    };
    let (i, c) = encode_smart(&sp);
    p.smart_info = Some(i);
    p.smart_criteria = c;
    p.items.push(PlaylistItem::TrackId(1));
    lib.playlists.push(p);
    let mut out = Vec::new();
    write_library(&lib, &mut out).unwrap();
    let back = parse_library(&out[..]).unwrap().library;
    assert_eq!(back.header.major_version, Some(1));
    assert_eq!(back.tracks[0].name.as_deref(), Some("Ctrlchar\r\nline"));
    assert_eq!(back.tracks[0].path().as_deref(), Some(r"D:\Music\a b.flac"));
    assert_eq!(back.tracks[0].user_rating(), None);
    let (sp2, _) = decode_smart(back.playlists[0].smart_info.as_deref(), back.playlists[0].smart_criteria.as_deref()).unwrap();
    assert_eq!(sp2, sp);
}

#[test]
fn import_plan_and_report() {
    let parsed = parsed();
    let lib = &parsed.library;
    let matcher = FileMatcher::new([FileCandidate {
        path: r"F:\moved\pod cast.m4a".into(),
        size: Some(1000),
        duration_ms: Some(60_500),
    }]);
    let opts = ImportOptions {
        new_music_folder: Some(r"E:\Media".into()),
        matcher: Some(&matcher),
        exists: Box::new(|p: &str| p == r"E:\Media\Music\The Beatles\Abbey Road\05 Something.mp3"),
        ..Default::default()
    };
    let plan = plan_import(lib, &opts, &parsed.warnings.messages);
    let r = &plan.report;
    assert_eq!(r.tracks_total, 3);
    assert_eq!(r.tracks_remapped, 1);
    assert_eq!(r.tracks_matched, 1);
    assert_eq!(r.tracks_not_file, 1);
    assert_eq!(r.tracks_missing, 0);
    assert_eq!(plan.tracks[0].resolution, Resolution::Remapped);
    assert_eq!(plan.tracks[0].path.as_deref(), Some(r"E:\Media\Music\The Beatles\Abbey Road\05 Something.mp3"));
    assert_eq!(plan.tracks[1].resolution, Resolution::Matched);
    assert_eq!(plan.tracks[1].path.as_deref(), Some(r"F:\moved\pod cast.m4a"));

    assert_eq!(r.playlists_total, 7);
    assert_eq!(r.skipped_playlists.len(), 2);
    assert_eq!(r.playlists_imported, 5);
    assert_eq!(r.folders, 1);
    assert_eq!(r.smart_playlists, 2);
    assert_eq!(r.smart_fallback_static, 1);
    assert_eq!(r.smart_with_unsupported, 1);
    assert_eq!(r.playlist_items_dangling, 1);

    let names: Vec<&str> = plan.playlists.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["My Folder", "Child list", "Smart one", "Broken smart", "Empty"]);
    let child = &plan.playlists[1];
    assert_eq!(child.parent, Some(PersistentId(0x1000000000000003)));
    assert_eq!(child.track_ids, vec![102, 101]);
    assert!(matches!(plan.playlists[2].kind, PlannedKind::Smart { .. }));
    assert!(matches!(plan.playlists[3].kind, PlannedKind::Static));
    assert_eq!(plan.playlists[3].track_ids, vec![103]);
    assert!(r.warnings.iter().any(|w| w.contains("Broken smart")));
    // Report serialises for the UI.
    serde_json::to_string(&plan).unwrap();

    // Without remap/matcher everything local is missing.
    let plan = plan_import(lib, &ImportOptions { exists: Box::new(|_: &str| false), include_builtin: true, ..Default::default() }, &[]);
    assert_eq!(plan.report.tracks_missing, 2);
    assert_eq!(plan.report.unmatched.len(), 2);
    assert_eq!(plan.report.playlists_imported, 7);
}

#[test]
fn robust_to_odd_input() {
    let xml = r#"<?xml version="1.0"?><plist version="1.0"><dict>
        <key>Tracks</key><dict>
          <key>7</key><dict><key>Name</key><string>no id key</string><key>Rating</key><integer>500</integer>
             <key>Year</key><string>1999</string><key>Weird</key><real>1.5</real><key>Unknown Bool</key><true/></dict>
          <key>bad</key><dict><key>Name</key><string>skip me</string></dict>
          <key>8</key><string>not a dict</string>
        </dict>
        <key>Playlists</key><array><string>junk</string><dict/><dict><key>Name</key><string>P</string><key>Playlist Items</key><array><dict><key>Track ID</key><integer>7</integer></dict></array></dict></array>
        <key>Trailing</key><integer>12345678901234567890</integer>
    </dict></plist>"#;
    let p = parse_library(xml.as_bytes()).unwrap();
    let lib = &p.library;
    assert_eq!(lib.tracks.len(), 1);
    let t = &lib.tracks[0];
    assert_eq!(t.track_id, 7);
    assert_eq!(t.year, Some(1999));
    assert_eq!(t.rating, None);
    assert!(t.extra.iter().any(|(k, v)| k == "Rating" && *v == Value::Integer(500)));
    assert!(t.extra.iter().any(|(k, v)| k == "Weird" && *v == Value::Real(1.5)));
    assert_eq!(lib.playlists.len(), 2);
    assert_eq!(lib.playlists[1].items, vec![PlaylistItem::TrackId(7)]);
    assert!(p.warnings.count >= 3, "{:?}", p.warnings);
    assert!(parse_library(&b"<plist><array/></plist>"[..]).is_err());
    assert!(parse_library(&b""[..]).is_err());
    assert!(parse_library(&b"<plist><dict><key>Tracks</key><dict>"[..]).is_err());
}

#[test]
fn streaming_visitor_and_file_io() {
    struct Count(usize, usize);
    impl LibraryVisitor for Count {
        fn track(&mut self, _: Track) {
            self.0 += 1;
        }
        fn playlist(&mut self, _: Playlist) {
            self.1 += 1;
        }
    }
    let mut c = Count(0, 0);
    let (h, _) = parse_streaming(sample_xml().as_bytes(), &mut c).unwrap();
    assert_eq!((c.0, c.1), (3, 7));
    assert_eq!(h.features, Some(5));

    let dir = std::env::temp_dir().join(format!("lime-libxml-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Library.xml");
    let lib = parsed().library;
    write_library_file(&lib, &path).unwrap();
    let back = parse_library_file(&path).unwrap();
    assert_eq!(back.library, lib);
    std::fs::remove_dir_all(&dir).unwrap();
}
