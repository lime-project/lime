use super::*;

fn toks(s: &str) -> Vec<String> {
    index_text([s]).split(' ').filter(|t| !t.is_empty()).map(str::to_string).collect()
}

#[track_caller]
fn finds(text: &str, query: &str) {
    assert!(matches(text, query), "{query:?} should find {text:?} (index: {:?}, fts: {})", index_text([text]), fts_query(query));
}

#[track_caller]
fn misses(text: &str, query: &str) {
    assert!(!matches(text, query), "{query:?} should not find {text:?} (index: {:?})", index_text([text]));
}

#[test]
fn case_and_diacritics() {
    assert_eq!(fold("Beyoncé"), "beyonce");
    assert_eq!(fold("Sigur Rós"), "sigur ros");
    assert_eq!(fold("Mötley Crüe"), "motley crue");
    assert_eq!(fold("Straße"), "strasse");
    assert_eq!(fold("Æther Øresund"), "aether oresund");
    assert_eq!(fold("Œuvre Þór Łódź"), "oeuvre thor lodz");
    assert_eq!(fold("Beyonce\u{301}"), "beyonce"); // decomposed
    assert_eq!(fold("ＡＢＣ\u{3000}１２３！"), "abc 123!");
    assert_eq!(fold("Mixed CASE ascii"), "mixed case ascii");
    finds("Beyoncé", "beyonce");
    finds("Beyonce", "Beyoncé");
    finds("Sigur Rós", "sigur ros");
    finds("Mötley Crüe", "motley crue");
    finds("Die Ärzte", "die arzte");
    finds("Røyksopp", "royksopp");
    finds("Ásgeir", "asgeir");
    finds("ＢＡＢＹＭＥＴＡＬ", "babymetal");
    finds("Babymetal", "ＢＡＢＹ");
}

#[test]
fn symbols_as_letters() {
    assert_eq!(toks("A$AP Rocky"), vec!["asap", "rocky"]);
    finds("A$AP Rocky", "asap rocky");
    finds("A$AP Rocky", "a$ap rocky");
    finds("A$AP Rocky", "A$AP");
    finds("ASAP Rocky", "a$ap");
    finds("A$AP Rocky", "rocky asap");
    finds("A$AP Rocky", "asa");
    finds("Ke$ha", "kesha");
    finds("Kesha", "ke$ha");
    finds("Ty Dolla $ign", "ty dolla sign");
    finds("Cash Money Million$", "millions");
    finds("P!nk", "pink");
    finds("Pink", "p!nk");
    finds("R@ndom", "random");
    // "!" and "@" at a word edge are punctuation, not letters.
    assert_eq!(toks("Wham!"), vec!["wham"]);
    assert_eq!(toks("Panic! at the Disco"), vec!["panic", "at", "the", "disco"]);
    finds("Panic! at the Disco", "panic at the disco");
    assert_eq!(toks("@home"), vec!["home"]);
    // "$" next to digits is not a letter.
    assert_eq!(toks("$100"), vec!["100"]);
}

#[test]
fn punctuation_inside_words() {
    assert_eq!(toks("AC/DC"), vec!["acdc", "ac", "dc"]);
    for q in ["acdc", "ac dc", "ac/dc", "AC-DC", "ac/d", "dc ac"] {
        finds("AC/DC", q);
    }
    for q in ["jayz", "jay z", "jay-z", "Jay-Z", "z jay"] {
        finds("Jay-Z", q);
    }
    finds("Jay Z", "jay-z");
    for q in ["tatu", "t.a.t.u.", "t a t u", "TATU"] {
        finds("t.A.T.u.", q);
    }
    for q in ["william", "will i am", "will.i.am", "will"] {
        finds("will.i.am", q);
    }
    for q in ["nwa", "n.w.a", "N.W.A."] {
        finds("N.W.A", q);
    }
    finds("Don't Stop Me Now", "dont stop");
    finds("Don’t Stop Me Now", "don't stop");
    finds("Dont Stop", "don’t");
    finds("Guns N' Roses", "guns n roses");
    finds("Guns N' Roses", "guns n' roses");
    finds("Guns N' Roses", "guns and roses");
    finds("Guns N’ Roses", "roses guns");
    finds("Rock 'n' Roll", "rock and roll");
    finds("Rock and Roll", "rock n roll");
    finds("Sgt. Pepper's Lonely Hearts Club Band", "sgt peppers");
    finds("Sgt. Pepper's Lonely Hearts Club Band", "pepper");
    finds("(What's the Story) Morning Glory?", "whats the story morning glory");
}

#[test]
fn and_equivalence() {
    finds("Simon & Garfunkel", "simon and garfunkel");
    finds("Simon and Garfunkel", "simon & garfunkel");
    finds("Simon & Garfunkel", "simon & garfunkel");
    finds("Florence + the Machine", "florence and the machine");
    finds("Florence + the Machine", "florence plus the machine");
    finds("Florence and the Machine", "florence + the machine");
    finds("R&B", "r&b");
    finds("R&B", "r and b");
    finds("AT&T", "att");
    assert_eq!(words("rock&")[0].parts, Vec::<String>::new());
    misses("Simon & Garfunkel", "simon or garfunkel");
}

#[test]
fn the_prefix_and_order() {
    finds("The Beatles", "beatles");
    finds("The Beatles", "the beatles");
    finds("A$AP Rocky Testing", "asap testing");
    finds("A$AP Rocky Testing", "testing rocky");
    finds("A$AP Rocky", "a");
    misses("A$AP Rocky", "asap testing");
    misses("Beatles", "the beatles");
}

#[test]
fn numbers_untouched() {
    assert_eq!(toks("Symphony No. 3"), vec!["symphony", "no", "3"]);
    finds("Symphony No. 3", "symphony 3");
    misses("Symphony No. 3", "symphony e");
    finds("Led Zeppelin IV", "led zeppelin iv");
    misses("Led Zeppelin IV", "led zeppelin 4");
    finds("1979", "1979");
    finds("Blink-182", "blink 182");
    finds("Blink-182", "blink182");
    finds("Sum 41", "sum 41");
    finds("Vol.2", "vol 2");
}

#[test]
fn non_latin_scripts_kept() {
    assert_eq!(fold("Кино"), "кино");
    finds("Кино", "кино");
    finds("Кино", "КИНО");
    finds("Группа крови", "крови группа");
    finds("東京事変", "東京事変");
    finds("東京事変", "東京");
    finds("宇多田ヒカル", "宇多田");
    finds("فيروز", "فيروز");
    finds("Ελληνικά", "ελληνικα".chars().take(3).collect::<String>().as_str());
    finds("BTS (방탄소년단)", "방탄");
    assert_eq!(toks("Кино"), vec!["кино"]);
}

#[test]
fn query_rendering() {
    assert_eq!(fts_query(""), "");
    assert_eq!(fts_query("  - ! "), "");
    assert_eq!(fts_query("asap rocky"), "\"asap\"* AND \"rocky\"*");
    assert_eq!(fts_query("A$AP"), "\"asap\"*");
    assert_eq!(fts_query("ac/dc"), "(\"acdc\"* OR (\"ac\"* AND \"dc\"*))");
    assert_eq!(fts_query("&"), "\"and\"*");
    assert_eq!(fts_query("+"), "(\"and\"* OR \"plus\")");
    assert_eq!(fts_query("n"), "(\"n\"* OR \"and\")");
    assert_eq!(fts_query("\"quoted\""), "\"quoted\"*");
}

#[test]
fn index_text_dedupes_fields() {
    assert_eq!(index_text(["Testing", "A$AP Rocky", "A$AP Rocky", "Hip-Hop"]), "testing asap rocky hiphop hip hop");
    assert_eq!(index_text(["", " ", "-"]), "");
}

#[test]
fn soulseek_variants() {
    let names = ["A$AP Rocky", "Ke$ha", "P!nk", "Wham!", "The Beatles", "AC/DC"];
    assert_eq!(symbol_variant("asap rocky", names).as_deref(), Some("A$AP rocky"));
    assert_eq!(symbol_variant("kesha animal", names).as_deref(), Some("Ke$ha animal"));
    assert_eq!(symbol_variant("pink", names).as_deref(), Some("P!nk"));
    assert_eq!(symbol_variant("a$ap rocky", names), None);
    assert_eq!(symbol_variant("wham", names), None);
    assert_eq!(symbol_variant("beatles", names), None);
    assert_eq!(symbol_variant("acdc", names), None);
    assert_eq!(symbol_variant("asap", ["Beatles"]), None);
}
