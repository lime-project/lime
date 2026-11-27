//! Forgiving text normalization for search, used identically for indexing
//! and querying so that what people type finds what the tags say:
//!
//! * case, diacritics and full-width folding: "Beyoncé" = "beyonce",
//!   "Sigur Rós" = "sigur ros", "Straße" = "strasse", "ＡＢＣ" = "abc";
//! * symbols used as letters inside a word: "A$AP" = "asap", "Ke$ha" =
//!   "kesha", "$ign" = "sign", "P!nk" = "pink", "R@ndom" = "random";
//! * punctuation inside a word keeps it one token *and* indexes its pieces:
//!   "AC/DC" matches "acdc" and "ac dc", "Jay-Z" matches "jayz" and "jay z",
//!   "t.A.T.u." matches "tatu", "will.i.am" matches "william" and "will i am";
//!   apostrophes are dropped ("Don't" = "dont", "Guns N' Roses" = "guns n roses");
//! * "&", "+" and a lone "n" are also "and" ("+" also "plus").
//!
//! Digits are kept as they are (no "3" → "e" guessing), and scripts other
//! than Latin pass through lower-cased (Cyrillic, Greek, Japanese, Arabic…).
//!
//! [`index_text`] builds the searchable token string for a record,
//! [`fts_query`] turns user input into an SQLite FTS5 prefix query over it.
#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

/// Bump when [`index_text`] changes, so stored search text is rebuilt.
pub const VERSION: i64 = 1;

/// Lower-case, strip diacritics and fold full-width forms. Punctuation is
/// kept (see [`words`] for the word-level rules).
pub fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        push_folded(c, &mut out);
    }
    out
}

fn push_folded(c: char, out: &mut String) {
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
        return;
    }
    let c = match c as u32 {
        // Full-width ASCII variants and the ideographic space.
        0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        0x3000 => ' ',
        // Combining diacritical marks (decomposed input).
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F => {
            return
        }
        _ => c,
    };
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
        return;
    }
    for l in c.to_lowercase() {
        match base(l) {
            Some(b) => out.push_str(b),
            None => out.push(l),
        }
    }
}

fn base(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ǻ' | 'ạ' | 'ả' | 'ấ' | 'ầ' | 'ẩ'
        | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' => "a",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ẹ' | 'ẻ' | 'ẽ' | 'ế' | 'ề' | 'ể' | 'ễ'
        | 'ệ' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' | 'ỉ' | 'ị' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' | 'ǿ' | 'ơ' | 'ọ' | 'ỏ' | 'ố' | 'ồ'
        | 'ổ' | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => "o",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' | 'ư' | 'ụ' | 'ủ' | 'ứ' | 'ừ'
        | 'ử' | 'ữ' | 'ự' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'ß' | 'ẞ' => "ss",
        'æ' | 'ǽ' => "ae",
        'œ' => "oe",
        'þ' => "th",
        _ => return None,
    })
}

/// One whitespace-separated word of folded text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Word {
    /// The word with inner punctuation removed ("ac/dc" → "acdc").
    pub joined: String,
    /// The pieces between inner punctuation, when there are several
    /// ("ac/dc" → ["ac", "dc"]); empty otherwise.
    pub parts: Vec<String>,
    /// Equivalent spellings ("n" → "and", "+" → "plus").
    pub alts: Vec<&'static str>,
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '`' | '\u{00B4}' | '\u{2018}' | '\u{2019}' | '\u{02BC}' | '\u{2032}')
}

/// Split already folded text into words (see [`Word`]).
fn folded_words(f: &str) -> Vec<Word> {
    f.split_whitespace().filter_map(word).collect()
}

/// Words of `text` (folded first).
pub fn words(text: &str) -> Vec<Word> {
    folded_words(&fold(text))
}

fn word(chunk: &str) -> Option<Word> {
    match chunk {
        "&" => return Some(Word { joined: "and".into(), ..Word::default() }),
        "+" => return Some(Word { joined: "and".into(), parts: Vec::new(), alts: vec!["plus"] }),
        _ => {}
    }
    let cs: Vec<char> = chunk.chars().collect();
    let alpha = |x: Option<&char>| x.is_some_and(|c| c.is_alphabetic());
    let mut joined = String::new();
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    // The last part is an "and" inserted for "&" / "+" (dropped at the end).
    let mut and_last = false;
    for (i, &c) in cs.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|j| cs.get(j));
        let next = cs.get(i + 1);
        let letter = if c.is_alphanumeric() {
            Some(c)
        } else {
            match c {
                '$' if alpha(prev) || alpha(next) => Some('s'),
                '@' if alpha(prev) && alpha(next) => Some('a'),
                '!' if alpha(prev) && alpha(next) => Some('i'),
                _ => None,
            }
        };
        if let Some(l) = letter {
            joined.push(l);
            cur.push(l);
            and_last = false;
            continue;
        }
        if is_apostrophe(c) {
            continue;
        }
        if !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        // "R&B" → also "r and b".
        if (c == '&' || c == '+') && !parts.is_empty() && !and_last {
            parts.push("and".into());
            and_last = true;
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    } else if and_last {
        parts.pop();
    }
    if joined.is_empty() {
        return None;
    }
    if parts.len() <= 1 {
        parts.clear();
    }
    let alts = if joined == "n" { vec!["and"] } else { Vec::new() };
    Some(Word { joined, parts, alts })
}

/// The searchable text of a record: every token of every field, with the
/// joined and split forms and alternative spellings, space-separated and
/// without duplicates. Index this with an FTS5 `unicode61` tokenizer.
pub fn index_text<'a>(fields: impl IntoIterator<Item = &'a str>) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = String::new();
    for f in fields {
        for w in words(f) {
            let alts = w.alts.iter().map(|a| a.to_string());
            for t in std::iter::once(w.joined).chain(w.parts).chain(alts) {
                if !seen.contains(&t) {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(&t);
                    seen.insert(t);
                }
            }
        }
    }
    out
}

/// One term to look up: `prefix` = match tokens starting with `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub text: String,
    pub prefix: bool,
}

/// A parsed query: every group must match; a group matches if any of its
/// alternatives does; an alternative matches if all its terms do.
pub type Query = Vec<Vec<Vec<Term>>>;

/// Parse user input into a [`Query`]. Every word is a prefix (search as you
/// type) and words may come in any order and from any field.
pub fn parse_query(input: &str) -> Query {
    let pre = |t: &str| Term { text: t.to_string(), prefix: true };
    let exact = |t: &str| Term { text: t.to_string(), prefix: false };
    words(input)
        .into_iter()
        .map(|w| {
            let mut alts = vec![vec![pre(&w.joined)]];
            if w.parts.len() > 1 {
                alts.push(w.parts.iter().map(|p| pre(p)).collect());
            }
            alts.extend(w.alts.iter().map(|a| vec![exact(a)]));
            alts
        })
        .collect()
}

/// FTS5 MATCH expression for user input ("" if there is nothing to search).
pub fn fts_query(input: &str) -> String {
    let term = |t: &Term| {
        let q = t.text.replace('"', "\"\"");
        if t.prefix {
            format!("\"{q}\"*")
        } else {
            format!("\"{q}\"")
        }
    };
    parse_query(input)
        .iter()
        .map(|alts| {
            let a: Vec<String> = alts
                .iter()
                .map(|terms| {
                    let t: Vec<String> = terms.iter().map(term).collect();
                    if t.len() == 1 {
                        t.into_iter().next().unwrap_or_default()
                    } else {
                        format!("({})", t.join(" AND "))
                    }
                })
                .collect();
            if a.len() == 1 {
                a.into_iter().next().unwrap_or_default()
            } else {
                format!("({})", a.join(" OR "))
            }
        })
        .collect::<Vec<_>>()
        // Explicit AND: FTS5 has no implicit AND before a parenthesis.
        .join(" AND ")
}

/// Does `query` match `text` (same rules as the FTS index, in memory)?
pub fn matches(text: &str, query: &str) -> bool {
    let idx = index_text([text]);
    let tokens: Vec<&str> = idx.split(' ').collect();
    let q = parse_query(query);
    !q.is_empty()
        && q.iter().all(|alts| {
            alts.iter().any(|terms| {
                terms.iter().all(|t| {
                    tokens
                        .iter()
                        .any(|k| if t.prefix { k.starts_with(&t.text) } else { *k == t.text })
                })
            })
        })
}

/// When `query` names, without its symbols, a word that one of `names`
/// spells with a symbol letter ("asap rocky" vs. "A$AP Rocky"), the query
/// with those words spelled as in `names` ("A$AP rocky"). Soulseek peers
/// match words literally, so this variant can be searched as well.
pub fn symbol_variant<'a>(query: &str, names: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut map: HashMap<String, &str> = HashMap::new();
    for n in names {
        for chunk in n.split_whitespace() {
            if !chunk.contains(['$', '@', '!']) {
                continue;
            }
            let f = fold(chunk);
            let plain: String = f.chars().filter(|c| c.is_alphanumeric()).collect();
            if let Some(w) = word(&f) {
                if w.joined != plain {
                    map.entry(w.joined).or_insert(chunk);
                }
            }
        }
    }
    if map.is_empty() {
        return None;
    }
    let mut changed = false;
    let out: Vec<String> = query
        .split_whitespace()
        .map(|q| {
            let f = fold(q);
            match word(&f).and_then(|w| map.get(&w.joined)) {
                Some(lit) if fold(lit) != f => {
                    changed = true;
                    lit.to_string()
                }
                _ => q.to_string(),
            }
        })
        .collect();
    changed.then(|| out.join(" "))
}

#[cfg(test)]
mod tests;
