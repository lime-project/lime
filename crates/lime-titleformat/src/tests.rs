//! Behaviour tests: documented examples of the language plus extras.

use crate::{compile, track::Track, Empty};

fn track() -> Track {
    Track {
        path: "file://C:\\Music\\Artist\\Album\\03 Song.flac".into(),
        length: Some(215.4),
        meta: vec![
            ("artist".into(), vec!["A".into()]),
            ("album".into(), vec!["B".into()]),
            ("title".into(), vec!["T".into()]),
            ("genre".into(), vec!["Rock".into(), "Pop".into()]),
        ],
        tech: vec![("codec".into(), "FLAC".into()), ("channels".into(), "2".into())],
        ..Default::default()
    }
}

#[track_caller]
fn check(script: &str, text: &str, truth: bool) {
    let (o, t) = compile(script).eval(&track());
    assert_eq!((o.as_str(), t), (text, truth), "script: {script:?}");
}

#[test]
fn spec_vectors() {
    let cases: &[(&str, &str, bool)] = &[
        ("%artist% - %title%", "A - T", true),
        ("[%date% ]%title%", "T", true),
        ("[%album% / ]%title%", "B / T", true),
        ("%genre%", "Rock, Pop", true),
        ("$if(%date%,yes,no)", "no", false),
        ("$if(%date%,yes)", "", false),
        ("$if(a,b,c,d)", "[INVALID $IF SYNTAX]", false),
        ("$if2(%date%,none)", "none", false),
        ("$add(1,2,3)", "6", false),
        ("$add()", "0", false),
        ("$add(5x, 7)", "12", false),
        ("$sub(10,3,2)", "5", false),
        ("$div(10,0)", "10", false),
        ("$div(-7,2)", "-3", false),
        ("$mod(-7,2)", "-1", false),
        ("$muldiv(10,3,4)", "7", true),
        ("$muldiv(1,2,0)", "-1", true),
        ("$muldiv(1,2)", "", false),
        ("$num(5,3)", "005", false),
        ("$num(-5,3)", "-05", false),
        ("$num(%tracknumber%,2)", "00", false),
        ("$dec(7,2)", "07", false),
        ("$abbr(Final Fantasy VII)", "FFVII", false),
        ("$abbr(The Dark Side of the Moon)", "TDSotM", false),
        ("$abbr(abc,3)", "a", false),
        ("$abbr(abc,4)", "abc", false),
        ("$abbr(Best of the 80s)", "Bot8", false),
        ("$cut(abcdef,3)", "abc", false),
        ("$left(abcdef,3)", "abc", false),
        ("$right(abcdef,2)", "ef", false),
        ("$pad(ab,4,x)", "abxx", false),
        ("$pad_right(ab,4,x)", "xxab", false),
        ("$roman(1994)", "MCMXCIV", false),
        ("$hex(255,4)", "00FF", false),
        ("$strcmp(a,a)", "1", true),
        ("$stricmp(A,a)", "1", true),
        ("$swapprefix(The Prodigy)", "Prodigy, The", false),
        ("$stripprefix(A Tribe)", "Tribe", false),
        ("$foo(1)", "[UNKNOWN FUNCTION]", false),
        ("'%artist%'", "%artist%", false),
        ("it''s", "it's", false),
        ("$puts(x,1)$get(x)$get(x)", "11", true),
        ("a//b", "a//b", false),
        ("x\n// note\ny", "xy", false),
    ];
    for (s, o, t) in cases {
        check(s, o, *t);
    }
}

#[test]
fn computed_fields() {
    check("%length%", "3:35", true);
    check("%filename%", "03 Song", true);
    check("%directory%", "Album", true);
    check("%channels%", "stereo", true);
    check("%codec%", "FLAC", true);
    check("$meta_sep(genre,' / ')", "Rock / Pop", true);
    check("$meta(genre,1)", "Pop", true);
    check("$meta_num(genre)", "2", true);
    check("$upper($left(%title%,1))%missing%", "T", true);
    check("$ext(%path%)", "flac", true);
}

#[test]
fn misc_functions() {
    let e = |s: &str| compile(s).eval(&Empty).0;
    assert_eq!(e("$substr(blah,1,2)"), "bl");
    assert_eq!(e("$insert(abcd,X,2)"), "abXcd");
    assert_eq!(e("$replace(a-b-c,-,+)"), "a+b+c");
    assert_eq!(e("$caps(hELLO wORLD)"), "Hello World");
    assert_eq!(e("$caps2(hELLO wORLD)"), "HELLO WORLD");
    assert_eq!(e("$strchr(abcabc,c)"), "3");
    assert_eq!(e("$strrchr(abcabc,c)"), "6");
    assert_eq!(e("$strstr(abcabc,ca)"), "3");
    assert_eq!(e("$year(2024-05-06 10:11:12)"), "2024");
    assert_eq!(e("$time(2024-05-06 10:11:12)"), "10:11:12");
    assert_eq!(e("$date(2024-05-06)"), "2024-05-06");
    assert_eq!(e("$crc32(abc)"), "891568578");
    assert_eq!(e("$fix_eol(a$crlf()b)"), "a (...)");
    assert_eq!(e("$select(2,a,b,c)"), "b");
    assert_eq!(e("$ifgreater(3,2,yes,no)"), "yes");
    assert_eq!(e("$iflonger(abc,2,yes,no)"), "yes");
    assert_eq!(e("$longest(a,abc,ab)"), "abc");
    assert_eq!(e("$if($and(1,%x%),y,n)"), "n");
    assert_eq!(e("$f(a(b,c)"), "[UNKNOWN FUNCTION]");
    assert_eq!(e("$left(a(b)c,3)"), "a(b");
    assert_eq!(e("100% sure"), "100% sure");
    assert_eq!(e("cost: $5"), "cost: $5");
}
