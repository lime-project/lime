use super::*;
use rusqlite::{functions::FunctionFlags, params, params_from_iter, Connection};

const DAY: i64 = 86_400;
const NOW: i64 = 1_700_000_000; // 2023-11-14 22:13:20 UTC

fn db() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    c.create_scalar_function(
        FOLD_FN,
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(fold(&ctx.get::<String>(0)?)),
    )
    .unwrap();
    c.execute_batch(
        "CREATE TABLE tracks (id INTEGER PRIMARY KEY, path TEXT, title TEXT, artist TEXT, album_artist TEXT,
            album TEXT, composer TEXT, genre TEXT, grouping TEXT, comments TEXT, codec TEXT,
            sort_title_tag TEXT, sort_album_tag TEXT, sort_artist_tag TEXT, sort_album_artist_tag TEXT, sort_composer_tag TEXT,
            year INTEGER, track_no INTEGER, disc_no INTEGER, bpm INTEGER, bitrate INTEGER, sample_rate INTEGER,
            size INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER NOT NULL DEFAULT 0,
            play_count INTEGER NOT NULL DEFAULT 0, skip_count INTEGER NOT NULL DEFAULT 0,
            rating INTEGER NOT NULL DEFAULT 0, album_rating INTEGER NOT NULL DEFAULT 0,
            date_added INTEGER NOT NULL DEFAULT 0, date_modified INTEGER NOT NULL DEFAULT 0,
            last_played INTEGER, last_skipped INTEGER,
            compilation INTEGER NOT NULL DEFAULT 0, checked INTEGER NOT NULL DEFAULT 1, has_artwork INTEGER NOT NULL DEFAULT 0,
            k_title TEXT NOT NULL DEFAULT '', k_artist TEXT NOT NULL DEFAULT '', k_album_artist TEXT NOT NULL DEFAULT '',
            k_album TEXT NOT NULL DEFAULT '', k_genre TEXT NOT NULL DEFAULT '');
         CREATE TABLE playlist_items (playlist_id INTEGER, pos INTEGER, track_id INTEGER);",
    )
    .unwrap();
    // id, title, artist, genre, year, rating, plays, minutes, MB, added (days ago), last played (days ago), codec, comp, checked
    #[allow(clippy::type_complexity)]
    let rows: &[(
        i64,
        &str,
        &str,
        &str,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        Option<i64>,
        &str,
        i64,
        i64,
    )] = &[
        (
            1,
            "Come Together",
            "The Beatles",
            "Rock",
            1969,
            100,
            10,
            4,
            10,
            1,
            Some(1),
            "FLAC",
            0,
            1,
        ),
        (
            2,
            "Something",
            "The Beatles",
            "Rock",
            1969,
            80,
            5,
            3,
            8,
            5,
            Some(3),
            "FLAC",
            0,
            1,
        ),
        (
            3,
            "Déjà Vu",
            "Beyoncé",
            "R&B",
            2006,
            60,
            0,
            4,
            9,
            20,
            None,
            "MP3",
            0,
            1,
        ),
        (
            4,
            "Teardrop",
            "Massive Attack",
            "Electronic",
            1998,
            0,
            2,
            5,
            12,
            40,
            Some(30),
            "AAC",
            1,
            1,
        ),
        (
            5,
            "Windowlicker",
            "Aphex Twin",
            "Electronic",
            1999,
            40,
            7,
            6,
            14,
            100,
            Some(60),
            "MP3",
            1,
            0,
        ),
        (
            6,
            "Straße",
            "Rammstein",
            "Metal",
            0,
            20,
            1,
            2,
            5,
            400,
            Some(200),
            "FLAC",
            0,
            1,
        ),
    ];
    for r in rows {
        c.execute(
            "INSERT INTO tracks (id,title,artist,genre,year,rating,play_count,duration_ms,size,date_added,last_played,
                codec,compilation,checked,k_title,k_artist,k_album,path,k_genre)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,lower(?2),lower(?3),'',?15,lower(?4))",
            params![
                r.0,
                r.1,
                r.2,
                r.3,
                r.4,
                r.5,
                r.6,
                r.7 * 60_000,
                r.8 * 1_048_576,
                NOW - r.9 * DAY,
                r.10.map(|d| NOW - d * DAY),
                r.11,
                r.12,
                r.13,
                format!("D:/Music/{}.flac", r.0)
            ],
        )
        .unwrap();
    }
    c.execute_batch("UPDATE tracks SET year = NULL WHERE id = 6; INSERT INTO playlist_items VALUES (100,0,3),(100,1,5);")
        .unwrap();
    c
}

fn ctx() -> Ctx<'static> {
    Ctx::new(NOW, 0)
}

fn run(c: &Connection, sp: &SmartPlaylist, ctx: &Ctx<'_>) -> Vec<i64> {
    let q = compile_filter(sp, ctx).unwrap();
    let sql = format!("SELECT t.id FROM tracks t WHERE {} ORDER BY t.id", q.sql);
    let params = q.params.iter().map(to_sql);
    let mut st = c.prepare(&sql).unwrap_or_else(|e| panic!("{e}: {sql}"));
    let ids = st
        .query_map(params_from_iter(params), |r| r.get(0))
        .unwrap();
    ids.map(|r| r.unwrap()).collect()
}

fn run_ordered(c: &Connection, sp: &SmartPlaylist, ctx: &Ctx<'_>) -> Vec<i64> {
    let q = compile_select(sp, ctx).unwrap();
    let mut st = c
        .prepare(&q.sql)
        .unwrap_or_else(|e| panic!("{e}: {}", q.sql));
    let ids = st
        .query_map(params_from_iter(q.params.iter().map(to_sql)), |r| r.get(0))
        .unwrap();
    ids.map(|r| r.unwrap()).collect()
}

fn to_sql(v: &SqlValue) -> rusqlite::types::Value {
    match v {
        SqlValue::Int(i) => (*i).into(),
        SqlValue::Text(s) => s.clone().into(),
    }
}

fn one(rule: Rule) -> SmartPlaylist {
    SmartPlaylist::new(RuleSet::all([rule.into()]))
}

fn text(f: Field, op: Op, v: &str) -> Rule {
    Rule::new(f, op, Value::Text(v.into()))
}

#[test]
fn text_ops_fold_case_and_diacritics() {
    let c = db();
    let x = ctx();
    assert_eq!(
        run(&c, &one(text(Field::Artist, Op::Contains, "beat")), &x),
        [1, 2]
    );
    assert_eq!(
        run(&c, &one(text(Field::Artist, Op::Contains, "BEYONCE")), &x),
        [3]
    );
    assert_eq!(
        run(&c, &one(text(Field::Title, Op::Is, "deja vu")), &x),
        [3]
    );
    assert_eq!(
        run(&c, &one(text(Field::Title, Op::Contains, "strasse")), &x),
        [6]
    );
    assert_eq!(
        run(&c, &one(text(Field::Title, Op::StartsWith, "some")), &x),
        [2]
    );
    assert_eq!(
        run(&c, &one(text(Field::Title, Op::EndsWith, "drop")), &x),
        [4]
    );
    assert_eq!(
        run(&c, &one(text(Field::Title, Op::EndsWith, "VU")), &x),
        [3]
    );
    // starts-with must not match a later occurrence
    assert!(run(&c, &one(text(Field::Title, Op::StartsWith, "thing")), &x).is_empty());
    assert_eq!(
        run(
            &c,
            &one(Rule::not(
                Field::Artist,
                Op::Contains,
                Value::Text("the".into())
            )),
            &x
        ),
        [3, 4, 5, 6]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::not(
                Field::Genre,
                Op::Is,
                Value::Text("electronic".into())
            )),
            &x
        ),
        [1, 2, 3, 6]
    );
    // NULL text behaves as empty
    assert_eq!(
        run(&c, &one(text(Field::Composer, Op::Is, "")), &x).len(),
        6
    );
    assert_eq!(
        run(&c, &one(text(Field::Composer, Op::Contains, "")), &x).len(),
        6
    );
    // kind = codec; location
    assert_eq!(run(&c, &one(text(Field::Kind, Op::Is, "mp3")), &x), [3, 5]);
    assert_eq!(
        run(&c, &one(text(Field::Path, Op::EndsWith, "4.flac")), &x),
        [4]
    );
    // a quote in the value is a bound parameter, not SQL
    assert!(run(
        &c,
        &one(text(Field::Title, Op::Contains, "x' OR 1=1 --")),
        &x
    )
    .is_empty());
}

#[test]
fn numeric_ops() {
    let c = db();
    let x = ctx();
    let n = |f, op, v| one(Rule::new(f, op, Value::Int(v)));
    assert_eq!(run(&c, &n(Field::Year, Op::Is, 1969), &x), [1, 2]);
    assert_eq!(run(&c, &n(Field::Year, Op::Greater, 1990), &x), [3, 4, 5]);
    assert_eq!(run(&c, &n(Field::Year, Op::Less, 1970), &x), [1, 2, 6]); // NULL year = 0
    assert_eq!(
        run(
            &c,
            &one(Rule::new(
                Field::Year,
                Op::InRange,
                Value::Range(1999, 1990)
            )),
            &x
        ),
        [4, 5]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::not(Field::Rating, Op::Is, Value::Int(0))),
            &x
        ),
        [1, 2, 3, 5, 6]
    );
    assert_eq!(run(&c, &n(Field::Plays, Op::Greater, 4), &x), [1, 2, 5]);
    assert_eq!(
        run(&c, &n(Field::Time, Op::Greater, 4 * 60_000), &x),
        [4, 5]
    );
    assert_eq!(
        run(&c, &n(Field::Size, Op::Less, 9 * 1_048_576), &x),
        [2, 6]
    );
}

#[test]
fn date_ops() {
    let c = db();
    let x = ctx();
    let last = |n, unit| Value::Relative { n, unit };
    assert_eq!(
        run(
            &c,
            &one(Rule::new(
                Field::DateAdded,
                Op::InLast,
                last(2, DateUnit::Weeks)
            )),
            &x
        ),
        [1, 2]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::new(
                Field::DateAdded,
                Op::InLast,
                last(2, DateUnit::Months)
            )),
            &x
        ),
        [1, 2, 3, 4]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::new(
                Field::LastPlayed,
                Op::InLast,
                last(7, DateUnit::Days)
            )),
            &x
        ),
        [1, 2]
    );
    // "not in the last" includes never-played tracks
    assert_eq!(
        run(
            &c,
            &one(Rule::not(
                Field::LastPlayed,
                Op::InLast,
                last(7, DateUnit::Days)
            )),
            &x
        ),
        [3, 4, 5, 6]
    );

    let today = Day::from_unix(NOW, 0);
    let ago = |d: i64| Day::from_days(today.to_days() - d);
    assert_eq!(
        run(
            &c,
            &one(Rule::new(Field::DateAdded, Op::Is, Value::Date(ago(5)))),
            &x
        ),
        [2]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::not(Field::DateAdded, Op::Is, Value::Date(ago(5)))),
            &x
        ),
        [1, 3, 4, 5, 6]
    );
    // after / before exclude the day itself
    assert_eq!(
        run(
            &c,
            &one(Rule::new(
                Field::DateAdded,
                Op::Greater,
                Value::Date(ago(5))
            )),
            &x
        ),
        [1]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::new(Field::DateAdded, Op::Less, Value::Date(ago(40)))),
            &x
        ),
        [5, 6]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::new(
                Field::DateAdded,
                Op::InRange,
                Value::DateRange(ago(40), ago(5))
            )),
            &x
        ),
        [2, 3, 4]
    );
    // never-played tracks never match an absolute date
    assert!(!run(
        &c,
        &one(Rule::new(Field::LastPlayed, Op::Less, Value::Date(today))),
        &x
    )
    .contains(&3));

    // Local time zones shift calendar days: +10h makes "now" the next day.
    let east = Ctx::new(NOW, 10 * 3600);
    assert_eq!(
        Day::from_unix(NOW, 10 * 3600),
        Day::from_days(today.to_days() + 1)
    );
    let tomorrow = Day::from_days(today.to_days() + 1);
    assert_eq!(
        run(
            &c,
            &one(Rule::new(
                Field::DateAdded,
                Op::Is,
                Value::Date(Day::from_days(tomorrow.to_days() - 1))
            )),
            &east
        ),
        [1]
    );
}

#[test]
fn bool_ops_and_checked() {
    let c = db();
    let x = ctx();
    assert_eq!(
        run(
            &c,
            &one(Rule::new(Field::Compilation, Op::Is, Value::Bool(true))),
            &x
        ),
        [4, 5]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::new(Field::Compilation, Op::Is, Value::Bool(false))),
            &x
        ),
        [1, 2, 3, 6]
    );
    assert_eq!(
        run(
            &c,
            &one(Rule::new(Field::Checked, Op::Is, Value::Bool(false))),
            &x
        ),
        [5]
    );
    let mut sp = one(Rule::new(
        Field::Genre,
        Op::Is,
        Value::Text("electronic".into()),
    ));
    sp.only_checked = true;
    assert_eq!(run(&c, &sp, &x), [4]);
}

#[test]
fn all_any_and_nested_groups() {
    let c = db();
    let x = ctx();
    // Rock AND (rating >= 100 OR plays < 6)  →  1, 2
    let sp = SmartPlaylist::new(RuleSet::all([
        text(Field::Genre, Op::Is, "rock").into(),
        RuleSet::any([
            Rule::new(Field::Rating, Op::Is, Value::Int(100)).into(),
            Rule::new(Field::Plays, Op::Less, Value::Int(6)).into(),
        ])
        .into(),
    ]));
    assert_eq!(run(&c, &sp, &x), [1, 2]);
    let sp = SmartPlaylist::new(RuleSet::any([
        text(Field::Genre, Op::Is, "metal").into(),
        RuleSet::all([
            text(Field::Genre, Op::Is, "electronic").into(),
            Rule::new(Field::Year, Op::Is, Value::Int(1998)).into(),
        ])
        .into(),
    ]));
    assert_eq!(run(&c, &sp, &x), [4, 6]);
    // empty rule set = everything; empty nested group is neutral
    assert_eq!(run(&c, &SmartPlaylist::default(), &x).len(), 6);
    let sp = SmartPlaylist::new(RuleSet::all([
        RuleSet::any([]).into(),
        text(Field::Genre, Op::Is, "metal").into(),
    ]));
    assert_eq!(run(&c, &sp, &x), [6]);
    // unsupported rules are ignored but flagged
    let sp = SmartPlaylist::new(RuleSet::all([
        Node::Unsupported(serde_json::json!({"xml_field": 0x99, "raw": "AAAA"})),
        text(Field::Genre, Op::Is, "metal").into(),
    ]));
    assert!(sp.has_unsupported());
    assert_eq!(run(&c, &sp, &x), [6]);
}

#[test]
fn limits_items_and_selection_order() {
    let c = db();
    let x = ctx();
    let lim = |v, unit, by| SmartPlaylist::default().with_limit(Limit::new(v, unit, by));
    assert_eq!(
        run_ordered(&c, &lim(3, LimitUnit::Items, SelectBy::MostPlayed), &x),
        [1, 5, 2]
    );
    assert_eq!(
        run_ordered(&c, &lim(2, LimitUnit::Items, SelectBy::LeastPlayed), &x),
        [3, 6]
    );
    assert_eq!(
        run_ordered(&c, &lim(2, LimitUnit::Items, SelectBy::HighestRating), &x),
        [1, 2]
    );
    assert_eq!(
        run_ordered(&c, &lim(1, LimitUnit::Items, SelectBy::LowestRating), &x),
        [4]
    );
    assert_eq!(
        run_ordered(
            &c,
            &lim(2, LimitUnit::Items, SelectBy::MostRecentlyAdded),
            &x
        ),
        [1, 2]
    );
    assert_eq!(
        run_ordered(
            &c,
            &lim(2, LimitUnit::Items, SelectBy::LeastRecentlyAdded),
            &x
        ),
        [6, 5]
    );
    assert_eq!(
        run_ordered(
            &c,
            &lim(3, LimitUnit::Items, SelectBy::MostRecentlyPlayed),
            &x
        ),
        [1, 2, 4]
    );
    assert_eq!(
        run_ordered(
            &c,
            &lim(2, LimitUnit::Items, SelectBy::LeastRecentlyPlayed),
            &x
        ),
        [3, 6]
    );
    assert_eq!(
        run_ordered(&c, &lim(2, LimitUnit::Items, SelectBy::Title), &x),
        [1, 3]
    );
    assert_eq!(
        run_ordered(&c, &lim(1, LimitUnit::Items, SelectBy::Artist), &x),
        [5]
    );
    assert_eq!(
        run_ordered(&c, &lim(1, LimitUnit::Items, SelectBy::Genre), &x),
        [4]
    );
    // limit applies after rules
    let mut sp = lim(1, LimitUnit::Items, SelectBy::MostPlayed);
    sp.rules = RuleSet::all([text(Field::Genre, Op::Is, "electronic").into()]);
    assert_eq!(run(&c, &sp, &x), [5]);
    // limit applies after "only checked"
    sp.only_checked = true;
    assert_eq!(run(&c, &sp, &x), [4]);
}

#[test]
fn limits_minutes_and_size_take_longest_prefix() {
    let c = db();
    let x = ctx();
    // most played order: 1 (4 min), 5 (6), 2 (3), 4 (5), 6 (2), 3 (4)
    let sp = SmartPlaylist::default().with_limit(Limit::new(
        13,
        LimitUnit::Minutes,
        SelectBy::MostPlayed,
    ));
    assert_eq!(run_ordered(&c, &sp, &x), [1, 5, 2]); // 4+6+3 = 13 fits exactly
    let sp = SmartPlaylist::default().with_limit(Limit::new(
        12,
        LimitUnit::Minutes,
        SelectBy::MostPlayed,
    ));
    assert_eq!(run_ordered(&c, &sp, &x), [1, 5]);
    let sp =
        SmartPlaylist::default().with_limit(Limit::new(1, LimitUnit::Hours, SelectBy::MostPlayed));
    assert_eq!(run_ordered(&c, &sp, &x).len(), 6); // 24 minutes
    let sp =
        SmartPlaylist::default().with_limit(Limit::new(20, LimitUnit::MB, SelectBy::HighestRating));
    // rating order: 1 (10 MB), 2 (8), 3 (9) …
    assert_eq!(run_ordered(&c, &sp, &x), [1, 2]);
    let sp = SmartPlaylist::default().with_limit(Limit::new(1, LimitUnit::GB, SelectBy::Random));
    assert_eq!(run(&c, &sp, &x).len(), 6);
    // also usable as a filter (unordered)
    let sp = SmartPlaylist::default().with_limit(Limit::new(
        12,
        LimitUnit::Minutes,
        SelectBy::MostPlayed,
    ));
    assert_eq!(run(&c, &sp, &x), [1, 5]);
}

#[test]
fn random_is_seeded() {
    let c = db();
    let x = ctx();
    let mut sp =
        SmartPlaylist::default().with_limit(Limit::new(6, LimitUnit::Items, SelectBy::Random));
    let a = run_ordered(&c, &sp, &x);
    assert_eq!(a, run_ordered(&c, &sp, &x), "same seed → same order");
    let mut sorted = a.clone();
    sorted.sort();
    assert_eq!(sorted, [1, 2, 3, 4, 5, 6]);
    let orders: std::collections::HashSet<Vec<i64>> = (0..20)
        .map(|s| {
            sp.random_seed = s * 7919;
            run_ordered(&c, &sp, &x)
        })
        .collect();
    assert!(orders.len() > 3, "seeds shuffle differently");
}

#[test]
fn playlist_membership_and_cycles() {
    let c = db();
    let electronic = SmartPlaylist::new(RuleSet::all([
        text(Field::Genre, Op::Is, "electronic").into()
    ]));
    let resolve = move |id: i64| match id {
        100 => PlaylistRef::Manual,
        200 => PlaylistRef::Smart(Box::new(electronic.clone())),
        300 => PlaylistRef::Folder(vec![100, 200]),
        400 => PlaylistRef::Smart(Box::new(one(Rule::new(
            Field::Playlist,
            Op::Is,
            Value::Playlist(500),
        )))),
        500 => PlaylistRef::Smart(Box::new(one(Rule::new(
            Field::Playlist,
            Op::Is,
            Value::Playlist(400),
        )))),
        _ => PlaylistRef::Missing,
    };
    let x = ctx().with_resolver(&resolve);
    let is = |id| one(Rule::new(Field::Playlist, Op::Is, Value::Playlist(id)));
    assert_eq!(run(&c, &is(100), &x), [3, 5]);
    assert_eq!(run(&c, &is(200), &x), [4, 5]);
    assert_eq!(run(&c, &is(300), &x), [3, 4, 5]);
    assert!(run(&c, &is(999), &x).is_empty());
    assert_eq!(
        run(
            &c,
            &one(Rule::not(Field::Playlist, Op::Is, Value::Playlist(100))),
            &x
        ),
        [1, 2, 4, 6]
    );
    // params of nested playlists stay in placeholder order
    let sp = SmartPlaylist::new(RuleSet::all([
        text(Field::Artist, Op::Contains, "a").into(),
        Rule::new(Field::Playlist, Op::Is, Value::Playlist(300)).into(),
        text(Field::Title, Op::Contains, "w").into(),
    ]));
    assert_eq!(run(&c, &sp, &x), [5]);
    // cycles are errors, including self-reference
    assert!(matches!(compile_filter(&is(400), &x), Err(Error::Cycle(_))));
    let me = ctx().with_resolver(&resolve).for_playlist(200);
    assert!(matches!(
        compile_filter(&is(200), &me),
        Err(Error::Cycle(200))
    ));
    assert!(matches!(
        compile_filter(&is(300), &me),
        Err(Error::Cycle(200))
    ));
    assert_eq!(is(300).referenced_playlists(), [300]);
}

#[test]
fn validation() {
    assert!(
        Rule::new(Field::Title, Op::Greater, Value::Text("a".into()))
            .validate()
            .is_err()
    );
    assert!(Rule::new(Field::Title, Op::Is, Value::Int(1))
        .validate()
        .is_err());
    assert!(Rule::new(Field::Year, Op::InRange, Value::Int(1))
        .validate()
        .is_err());
    assert!(
        Rule::new(Field::Year, Op::Contains, Value::Text("1".into()))
            .validate()
            .is_err()
    );
    assert!(Rule::new(Field::DateAdded, Op::InLast, Value::Int(1))
        .validate()
        .is_err());
    assert!(Rule::new(Field::Compilation, Op::Is, Value::Int(1))
        .validate()
        .is_err());
    assert!(Rule::new(Field::Playlist, Op::Is, Value::Int(1))
        .validate()
        .is_err());
    for f in Field::ALL {
        assert!(!f.label().is_empty());
        assert_eq!(f.column().is_empty(), *f == Field::Playlist);
        assert!(!f.ops().is_empty());
    }
    let bad = SmartPlaylist::new(RuleSet::all([RuleSet::any([Rule::new(
        Field::Rating,
        Op::Contains,
        Value::Int(1),
    )
    .into()])
    .into()]));
    assert!(compile_filter(&bad, &ctx()).is_err());
}

#[test]
fn json_round_trip() {
    let sp = SmartPlaylist {
        rules: RuleSet::any([
            Rule::not(Field::Artist, Op::Contains, Value::Text("x".into())).into(),
            Rule::new(
                Field::DateAdded,
                Op::InLast,
                Value::Relative {
                    n: 2,
                    unit: DateUnit::Weeks,
                },
            )
            .into(),
            Rule::new(
                Field::LastPlayed,
                Op::InRange,
                Value::DateRange(
                    Day::new(2020, 1, 1).unwrap(),
                    Day::new(2020, 12, 31).unwrap(),
                ),
            )
            .into(),
            RuleSet::all([Rule::new(Field::Year, Op::InRange, Value::Range(1990, 1999)).into()])
                .into(),
            Rule::new(Field::Compilation, Op::Is, Value::Bool(true)).into(),
            Rule::new(Field::Playlist, Op::Is, Value::Playlist(7)).into(),
            Node::Unsupported(serde_json::json!({"id": 153})),
        ]),
        limit: Some(Limit::new(25, LimitUnit::MB, SelectBy::LeastRecentlyPlayed)),
        only_checked: true,
        live: false,
        random_seed: 42,
    };
    let js = sp.to_json();
    assert!(js.contains("\"2020-01-01\""), "{js}");
    assert!(js.contains("\"match\":\"any\""), "{js}");
    assert!(js.contains("\"unit\":\"mb\""), "{js}");
    assert_eq!(SmartPlaylist::from_json(&js).unwrap(), sp);
    // minimal JSON: defaults (live on, match all)
    let sp = SmartPlaylist::from_json(
        r#"{"rules":{"rules":[{"rule":{"field":"rating","op":"greater","value":{"int":60}}}]}}"#,
    )
    .unwrap();
    assert!(sp.live && !sp.only_checked && sp.limit.is_none());
    assert_eq!(sp.rules.match_, Match::All);
    assert_eq!(
        SmartPlaylist::from_json("{}").unwrap(),
        SmartPlaylist::default()
    );
    assert!(SmartPlaylist::from_json(r#"{"rules":{"rules":[{"rule":{"field":"date_added","op":"is","value":{"date":"2020-02-30"}}}]}}"#).is_err());
}

#[test]
fn helpers() {
    assert_eq!(
        fold("Beyoncé ÅNGSTRÖM Straße Œuvre"),
        "beyonce angstrom strasse oeuvre"
    );
    assert_eq!(fold("ABC"), "abc");
    for (y, m, d) in [
        (1970, 1, 1),
        (2000, 2, 29),
        (1969, 12, 31),
        (2024, 12, 31),
        (1904, 1, 1),
    ] {
        let day = Day::new(y, m, d).unwrap();
        assert_eq!(Day::from_days(day.to_days()), day);
        assert_eq!(day.to_string().parse::<Day>().unwrap(), day);
    }
    assert_eq!(Day::new(1970, 1, 2).unwrap().to_days(), 1);
    assert_eq!(Day::from_unix(-1, 0), Day::new(1969, 12, 31).unwrap());
    assert!(Day::new(2023, 2, 29).is_none());
    let sp = SmartPlaylist {
        rules: RuleSet::all([Rule::new(
            Field::DateAdded,
            Op::InLast,
            Value::Relative {
                n: 1,
                unit: DateUnit::Days,
            },
        )
        .into()]),
        limit: Some(Limit::new(1, LimitUnit::Minutes, SelectBy::HighestRating)),
        only_checked: true,
        ..Default::default()
    };
    assert_eq!(
        sp.fields_used(),
        [Field::DateAdded, Field::Checked, Field::Time, Field::Rating]
    );
    assert!(sp.is_time_dependent());
}
