//! What the search box text means: the words sent to the network, the
//! words every result must contain, the words results must not contain,
//! and filters applied only on our side (bitrate, size, length, format,
//! free slot, queue, user). See `SEARCH.md` for the syntax and the reasons.
//!
//! * plain words are sent with punctuation turned into spaces (peers split
//!   file names the same way; some clients answer nothing at all when the
//!   query carries symbols), one-letter scraps of a split word dropped
//!   ("don't" goes out as "don");
//! * `-word` excludes: sent as is (peers drop those files) and checked here;
//! * `*word` matches part of a word: sent as is, checked here;
//! * `"two words"` must appear together (the words are sent separately);
//! * `bitrate>=320`, `size<50mb`, `length>3:00`, `bits>=24`, `khz>=96`,
//!   `ext:flac`, `ext:lossless`, `slot:free`, `queue<10`, `user:name` are
//!   filters: never sent, applied to the results.

use std::collections::HashSet;

use crate::model::FileEntry;
use crate::search::{is_audio_ext, is_lossless_ext, AlbumCandidate};

/// A comparison in a numeric filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

impl Cmp {
    fn symbol(self) -> &'static str {
        match self {
            Cmp::Lt => "<",
            Cmp::Le => "\u{2264}",
            Cmp::Eq => "=",
            Cmp::Ne => "\u{2260}",
            Cmp::Ge => "\u{2265}",
            Cmp::Gt => ">",
        }
    }
}

/// `value <cmp> limit`; `slack` widens `=` / `!=` (sizes, lengths).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bound {
    pub cmp: Cmp,
    pub limit: u64,
    pub slack: u64,
}

impl Bound {
    pub fn holds(&self, v: u64) -> bool {
        let near = v.abs_diff(self.limit) <= self.slack;
        match self.cmp {
            Cmp::Lt => v < self.limit,
            Cmp::Le => v <= self.limit,
            Cmp::Eq => near,
            Cmp::Ne => !near,
            Cmp::Ge => v >= self.limit,
            Cmp::Gt => v > self.limit,
        }
    }
}

/// Filters typed into the search box. All given conditions must hold;
/// a file that doesn't report a value (no bitrate, no length) passes that
/// condition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResultFilter {
    /// kbps.
    pub bitrate: Vec<Bound>,
    /// Bytes.
    pub size: Vec<Bound>,
    /// Seconds.
    pub length: Vec<Bound>,
    pub bit_depth: Vec<Bound>,
    /// Hz.
    pub sample_rate: Vec<Bound>,
    pub queue: Vec<Bound>,
    /// Lower-case extensions without the dot; empty = any.
    pub exts: Vec<String>,
    /// `Some(true)` lossless only, `Some(false)` lossy only.
    pub lossless: Option<bool>,
    pub free_slot: bool,
    /// Lower-case user names; empty = anyone.
    pub users: Vec<String>,
}

impl ResultFilter {
    pub fn is_empty(&self) -> bool {
        *self == ResultFilter::default()
    }

    /// File-level conditions (format and numbers).
    pub fn accepts_file(&self, f: &FileEntry) -> bool {
        let ext = f.ext();
        if !self.exts.is_empty() && !self.exts.contains(&ext) {
            return false;
        }
        if let Some(want) = self.lossless {
            if !is_audio_ext(&ext) || is_lossless_ext(&ext) != want {
                return false;
            }
        }
        let all = |bounds: &[Bound], v: Option<u64>| match v {
            Some(v) => bounds.iter().all(|b| b.holds(v)),
            None => true,
        };
        all(&self.bitrate, f.bitrate().map(u64::from))
            && all(&self.size, Some(f.size))
            && all(&self.length, f.duration().map(u64::from))
            && all(&self.bit_depth, f.bit_depth().map(u64::from))
            && all(&self.sample_rate, f.sample_rate().map(u64::from))
    }

    /// Conditions on who shares it.
    pub fn accepts_source(&self, user: &str, free_slot: bool, queue: u32) -> bool {
        (!self.free_slot || free_slot)
            && (self.users.is_empty() || self.users.iter().any(|u| u.eq_ignore_ascii_case(user)))
            && self.queue.iter().all(|b| b.holds(u64::from(queue)))
    }

    /// Keep the folders that pass. `whole_folders`: a folder stays only if
    /// every audio file passes (the album view); otherwise failing audio
    /// files are dropped and the rest of the folder stays (the files view).
    /// Folders without audio left are dropped.
    pub fn apply(&self, cands: Vec<AlbumCandidate>, whole_folders: bool) -> Vec<AlbumCandidate> {
        if self.is_empty() {
            return cands;
        }
        cands
            .into_iter()
            .filter(|c| self.accepts_source(&c.user, c.free_slot, c.queue_length))
            .filter_map(|mut c| {
                let audio_ok = |f: &FileEntry| !is_audio_ext(&f.ext()) || self.accepts_file(f);
                if whole_folders {
                    if !c.files.iter().all(audio_ok) {
                        return None;
                    }
                } else {
                    c.files.retain(audio_ok);
                }
                (c.track_count() > 0).then_some(c)
            })
            .collect()
    }

    /// The active filters in words, for the UI ("bitrate ≥ 320", "FLAC").
    pub fn describe(&self) -> Vec<String> {
        let mut v = Vec::new();
        let nums = |v: &mut Vec<String>, name: &str, bounds: &[Bound], show: &dyn Fn(u64) -> String| {
            for b in bounds {
                v.push(format!("{name} {} {}", b.cmp.symbol(), show(b.limit)));
            }
        };
        nums(&mut v, "bitrate", &self.bitrate, &|x| x.to_string());
        nums(&mut v, "size", &self.size, &fmt_bytes);
        nums(&mut v, "length", &self.length, &|s| format!("{}:{:02}", s / 60, s % 60));
        nums(&mut v, "bit depth", &self.bit_depth, &|x| x.to_string());
        nums(&mut v, "sample rate", &self.sample_rate, &|x| {
            if x % 1000 == 0 {
                format!("{} kHz", x / 1000)
            } else {
                format!("{:.1} kHz", x as f64 / 1000.0)
            }
        });
        nums(&mut v, "queue", &self.queue, &|x| x.to_string());
        if !self.exts.is_empty() {
            v.push(self.exts.iter().map(|e| e.to_ascii_uppercase()).collect::<Vec<_>>().join("/"));
        }
        match self.lossless {
            Some(true) => v.push("lossless".into()),
            Some(false) => v.push("lossy".into()),
            None => {}
        }
        if self.free_slot {
            v.push("free slot".into());
        }
        for u in &self.users {
            v.push(format!("user {u}"));
        }
        v
    }
}

fn fmt_bytes(b: u64) -> String {
    const M: u64 = 1024 * 1024;
    if b >= 1024 * M && b % (1024 * M) == 0 {
        format!("{} GB", b / (1024 * M))
    } else if b >= M {
        format!("{} MB", (b as f64 / M as f64 * 10.0).round() / 10.0)
    } else {
        format!("{} KB", b / 1024)
    }
}

/// A parsed search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    /// The text as typed (trimmed).
    pub input: String,
    /// What goes to the server / peers.
    pub network: String,
    /// Words every result path must contain (as typed; matched folded).
    pub words: Vec<String>,
    /// Quoted phrases whose words must appear together.
    pub phrases: Vec<String>,
    /// `*part`: must appear inside some word.
    pub partial: Vec<String>,
    /// `-word`: results containing the word are dropped.
    pub exclude: Vec<String>,
    pub filter: ResultFilter,
}

/// Characters that end a piece of a word on the network side: anything
/// that is not a letter or digit.
fn is_sep(c: char) -> bool {
    !c.is_alphanumeric()
}

/// The pieces of a word as sent: split at symbols, one-letter scraps
/// dropped when a longer piece remains ("don't" → "don", "AC/DC" → "AC DC",
/// "T.N.T." → "T N T").
fn net_pieces(word: &str) -> Vec<String> {
    let pieces: Vec<&str> = word.split(is_sep).filter(|p| !p.is_empty()).collect();
    let has_long = pieces.iter().any(|p| p.chars().count() >= 2);
    pieces
        .into_iter()
        .filter(|p| !has_long || p.chars().count() >= 2)
        .map(str::to_string)
        .collect()
}

/// Split the input into tokens; `"..."` is one token (quotes kept so the
/// caller can tell phrases apart). An unclosed quote runs to the end.
fn tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in input.chars() {
        let c = if matches!(c, '\u{201C}' | '\u{201D}' | '\u{201E}') { '"' } else { c };
        if c == '"' {
            if quoted {
                cur.push('"');
                out.push(std::mem::take(&mut cur));
                quoted = false;
            } else {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                cur.push('"');
                quoted = true;
            }
        } else if c.is_whitespace() && !quoted {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        if quoted {
            cur.push('"');
        }
        out.push(cur);
    }
    out
}

impl SearchQuery {
    pub fn parse(input: &str) -> SearchQuery {
        let input = input.trim();
        let mut q = SearchQuery { input: input.to_string(), ..Default::default() };
        let mut net: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut push = |net: &mut Vec<String>, w: String| {
            if seen.insert(w.to_lowercase()) {
                net.push(w);
            }
        };
        let mut raw_words: Vec<String> = Vec::new();
        for t in tokens(input) {
            if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
                let inner = t[1..t.len() - 1].trim();
                if inner.is_empty() {
                    continue;
                }
                q.phrases.push(inner.to_string());
                for w in inner.split_whitespace() {
                    for p in net_pieces(w) {
                        push(&mut net, p);
                    }
                }
                raw_words.push(inner.to_string());
                continue;
            }
            if parse_filter(&t, &mut q.filter) {
                continue;
            }
            if let Some(rest) = t.strip_prefix('-').filter(|r| !r.is_empty()) {
                let pieces: Vec<String> = rest.split(is_sep).filter(|p| !p.is_empty()).map(str::to_string).collect();
                for p in pieces {
                    push(&mut net, format!("-{p}"));
                    q.exclude.push(p);
                }
                continue;
            }
            if let Some(rest) = t.strip_prefix('*').filter(|r| !r.is_empty()) {
                let mut pieces = rest.split(is_sep).filter(|p| !p.is_empty());
                if let Some(first) = pieces.next() {
                    push(&mut net, format!("*{first}"));
                    q.partial.push(first.to_string());
                }
                for p in pieces {
                    push(&mut net, p.to_string());
                    q.words.push(p.to_string());
                }
                continue;
            }
            if t == "-" || t == "*" || t.chars().all(|c| c == '-') {
                continue;
            }
            raw_words.push(t.clone());
            let pieces = net_pieces(&t);
            if !pieces.is_empty() {
                q.words.push(t);
            }
            for p in pieces {
                push(&mut net, p);
            }
        }
        let has_word = net.iter().any(|w| !w.starts_with('-') && !w.starts_with('*'));
        if !has_word && !raw_words.is_empty() {
            // Only symbols ("!!!"): send them as typed.
            for w in raw_words {
                push(&mut net, w);
            }
        }
        q.network = net.join(" ");
        q
    }

    /// There is at least one word to search for (peers answer nothing to a
    /// query of only exclusions / partial words / filters).
    pub fn is_searchable(&self) -> bool {
        self.network
            .split_whitespace()
            .any(|w| !w.starts_with('-') && !w.starts_with('*'))
    }

    /// Does a result's full remote path satisfy the words of the query?
    pub fn matches_path(&self, path: &str) -> bool {
        if self.words.is_empty() && self.phrases.is_empty() && self.partial.is_empty() && self.exclude.is_empty() {
            return true;
        }
        let p = PathText::new(path);
        self.words.iter().all(|w| p.has_word(w))
            && self.phrases.iter().all(|w| p.has_phrase(w))
            && self.partial.iter().all(|w| p.has_part(w))
            && !self.exclude.iter().any(|w| p.has_token(w))
    }
}

/// A remote path prepared for matching.
struct PathText {
    /// " tok tok … " (joined and split forms, alternatives).
    idx: String,
    tokens: HashSet<String>,
    /// " w w w " — folded words split at every symbol.
    plain: String,
}

fn plain_words(s: &str) -> String {
    let f = lime_search::fold(s);
    let words: Vec<&str> = f.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    words.join(" ")
}

impl PathText {
    fn new(path: &str) -> PathText {
        // File names often use "_" between words.
        let text = path.replace(['\\', '/', '_'], " ");
        let idx = lime_search::index_text([text.as_str()]);
        let plain = plain_words(&text);
        let tokens: HashSet<String> = idx.split(' ').chain(plain.split(' ')).map(str::to_string).collect();
        PathText { idx: format!(" {idx} "), tokens, plain: format!(" {plain} ") }
    }

    fn contains(&self, s: &str) -> bool {
        self.idx.contains(s) || self.plain.contains(s)
    }

    /// Every word of `w` occurs, inside a word or as one (like peers'
    /// substring checks), in its joined or split form.
    fn has_word(&self, w: &str) -> bool {
        lime_search::words(w).iter().all(|x| {
            self.contains(&x.joined)
                || (!x.parts.is_empty() && x.parts.iter().all(|p| self.contains(p)))
                || x.alts.iter().any(|a| self.tokens.contains(*a))
        })
    }

    fn has_phrase(&self, phrase: &str) -> bool {
        let p = plain_words(phrase);
        p.is_empty() || self.plain.contains(&p)
    }

    fn has_part(&self, part: &str) -> bool {
        let p: String = lime_search::fold(part).chars().filter(|c| c.is_alphanumeric()).collect();
        p.is_empty() || self.contains(&p)
    }

    /// A whole word of the path (exclusions: "-live" drops "Live at …" but
    /// not "Oliver").
    fn has_token(&self, w: &str) -> bool {
        let ws = lime_search::words(w);
        !ws.is_empty() && ws.iter().all(|x| self.tokens.contains(&x.joined))
    }
}

// ------------------------------------------------------------- filters --

fn split_cmp(s: &str) -> Option<(Cmp, &str)> {
    for (op, c) in [(">=", Cmp::Ge), ("<=", Cmp::Le), ("!=", Cmp::Ne), ("==", Cmp::Eq), ("=>", Cmp::Ge), ("=<", Cmp::Le)] {
        if let Some(r) = s.strip_prefix(op) {
            return Some((c, r));
        }
    }
    for (op, c) in [(">", Cmp::Gt), ("<", Cmp::Lt), ("=", Cmp::Eq), ("\u{2265}", Cmp::Ge), ("\u{2264}", Cmp::Le)] {
        if let Some(r) = s.strip_prefix(op) {
            return Some((c, r));
        }
    }
    None
}

/// "20mb", "1.5gb", "700k", "20" (MB).
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let i = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (num, unit) = s.split_at(i);
    let n: f64 = num.parse().ok()?;
    let mul: f64 = match unit {
        "" | "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    (n >= 0.0).then(|| (n * mul).round() as u64)
}

/// "3:30", "1:02:03", "210" (seconds), "4m".
fn parse_length(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    if let Some(m) = s.strip_suffix('m') {
        return m.parse::<u64>().ok().map(|m| m * 60);
    }
    if let Some(x) = s.strip_suffix('s') {
        return x.parse().ok();
    }
    let mut total = 0u64;
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    for p in parts {
        total = total * 60 + p.parse::<u64>().ok()?;
    }
    Some(total)
}

/// "96", "44.1", "96khz", "96000".
fn parse_rate(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let s = s.trim_end_matches("khz").trim_end_matches("hz");
    let n: f64 = s.parse().ok()?;
    Some(if n < 1000.0 { (n * 1000.0).round() as u64 } else { n.round() as u64 })
}

fn num_u64(s: &str) -> Option<u64> {
    s.trim().trim_end_matches("kbps").parse().ok()
}

/// Try `t` as a filter; true if it was one (and was recorded).
fn parse_filter(t: &str, f: &mut ResultFilter) -> bool {
    let l = t.to_lowercase();
    match l.as_str() {
        "slot:free" | "freeslot" | "free:slot" => {
            f.free_slot = true;
            return true;
        }
        _ => {}
    }
    if let Some(v) = l.strip_prefix("ext:").or_else(|| l.strip_prefix("format:")) {
        let mut any = false;
        for e in v.split(',').map(|e| e.trim().trim_start_matches('.')).filter(|e| !e.is_empty()) {
            any = true;
            match e {
                "lossless" => f.lossless = Some(true),
                "lossy" => f.lossless = Some(false),
                _ => {
                    if !f.exts.iter().any(|x| x == e) {
                        f.exts.push(e.to_string());
                    }
                }
            }
        }
        return any;
    }
    if l.starts_with("user:") {
        let u = &l["user:".len()..];
        if !u.is_empty() {
            f.users.push(u.to_string());
            return true;
        }
        return false;
    }
    // key <op> value, or key:value (= at least; for queue: at most).
    let key_end = l.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(l.len());
    let (key, rest) = l.split_at(key_end);
    let (cmp, val) = match split_cmp(rest) {
        Some(x) => x,
        None => match rest.strip_prefix(':') {
            Some(v) if key == "queue" => (Cmp::Le, v),
            Some(v) => (Cmp::Ge, v),
            None => return false,
        },
    };
    if val.is_empty() {
        return false;
    }
    let (list, limit, slack) = match key {
        "bitrate" | "br" | "kbps" => match num_u64(val) {
            Some(v) => (&mut f.bitrate, v, 0),
            None => return false,
        },
        "size" => match parse_size(val) {
            Some(v) => (&mut f.size, v, (v / 100).max(64 * 1024)),
            None => return false,
        },
        "length" | "len" | "duration" | "time" => match parse_length(val) {
            Some(v) => (&mut f.length, v, 1),
            None => return false,
        },
        "bits" | "depth" | "bitdepth" => match num_u64(val) {
            Some(v) => (&mut f.bit_depth, v, 0),
            None => return false,
        },
        "khz" | "rate" | "samplerate" => match parse_rate(val) {
            Some(v) => (&mut f.sample_rate, v, 50),
            None => return false,
        },
        "queue" => match num_u64(val) {
            Some(v) => (&mut f.queue, v, 0),
            None => return false,
        },
        _ => return false,
    };
    list.push(Bound { cmp, limit, slack });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, attrs: &[(u32, u32)]) -> FileEntry {
        FileEntry { path: path.into(), size, extension: String::new(), attrs: attrs.to_vec() }
    }

    #[test]
    fn network_text_drops_symbols() {
        let q = SearchQuery::parse("AC/DC - Back in Black (Remastered)");
        assert_eq!(q.network, "AC DC Back in Black Remastered");
        assert!(q.is_searchable());
        assert_eq!(SearchQuery::parse("Don't Stop Me Now").network, "Don Stop Me Now");
        // Repeated words go out once (peers need every word anyway).
        assert_eq!(SearchQuery::parse("T.N.T.").network, "T N");
        assert_eq!(SearchQuery::parse("Jay-Z  The Blueprint").network, "Jay The Blueprint");
        assert_eq!(SearchQuery::parse("A$AP Rocky").network, "AP Rocky");
        assert_eq!(SearchQuery::parse("Björk — Homogenic…").network, "Björk Homogenic");
        // Duplicates go out once.
        assert_eq!(SearchQuery::parse("love Love LOVE song").network, "love song");
        // Only symbols: sent as typed.
        assert_eq!(SearchQuery::parse("!!!").network, "!!!");
    }

    #[test]
    fn exclusions_partials_phrases() {
        let q = SearchQuery::parse("radiohead -live *ckhead \"ok computer\"");
        assert_eq!(q.network, "radiohead -live *ckhead ok computer");
        assert_eq!(q.exclude, vec!["live"]);
        assert_eq!(q.partial, vec!["ckhead"]);
        assert_eq!(q.phrases, vec!["ok computer"]);
        assert!(q.is_searchable());
        assert!(!SearchQuery::parse("-live").is_searchable());
        assert!(!SearchQuery::parse("bitrate>=320").is_searchable());
        // "- " between artist and album is not an exclusion.
        assert_eq!(SearchQuery::parse("Artist - Album").network, "Artist Album");
        assert_eq!(SearchQuery::parse("x -(live)").exclude, vec!["live"]);
        // Curly quotes count as quotes; an unclosed quote runs to the end.
        assert_eq!(SearchQuery::parse("\u{201C}ok computer\u{201D}").phrases, vec!["ok computer"]);
        assert_eq!(SearchQuery::parse("x \"ok comp").phrases, vec!["ok comp"]);
    }

    #[test]
    fn filters_are_not_sent() {
        let q = SearchQuery::parse("pink floyd bitrate>=320 size<50mb length>3:00 ext:flac,mp3 slot:free queue<10 user:Bob khz>=96 bits:24");
        assert_eq!(q.network, "pink floyd");
        let f = &q.filter;
        assert_eq!(f.bitrate, vec![Bound { cmp: Cmp::Ge, limit: 320, slack: 0 }]);
        assert_eq!(f.size[0].limit, 50 * 1024 * 1024);
        assert_eq!(f.length[0], Bound { cmp: Cmp::Gt, limit: 180, slack: 1 });
        assert_eq!(f.exts, vec!["flac", "mp3"]);
        assert!(f.free_slot);
        assert_eq!(f.queue[0], Bound { cmp: Cmp::Lt, limit: 10, slack: 0 });
        assert_eq!(f.users, vec!["bob"]);
        assert_eq!(f.sample_rate[0].limit, 96_000);
        assert_eq!(f.bit_depth[0], Bound { cmp: Cmp::Ge, limit: 24, slack: 0 });
        assert_eq!(f.describe()[0], "bitrate \u{2265} 320");
        // Not filters: plain words.
        let q = SearchQuery::parse("size matters bitrate");
        assert_eq!(q.network, "size matters bitrate");
        assert!(q.filter.is_empty());
        assert_eq!(SearchQuery::parse("ext:lossless").filter.lossless, Some(true));
    }

    #[test]
    fn result_paths_must_match() {
        let q = SearchQuery::parse("asap rocky -live");
        assert!(q.matches_path("Music\\A$AP Rocky\\Testing\\01 Distorted Records.flac"));
        assert!(q.matches_path("Music\\ASAP_Rocky\\x.mp3"));
        assert!(!q.matches_path("Music\\Rocky Balboa\\x.mp3"));
        assert!(!q.matches_path("Music\\A$AP Rocky\\Live at Rolling Loud\\x.mp3"));
        // Excluding a word doesn't drop words that merely contain it.
        assert!(q.matches_path("Music\\A$AP Rocky\\Alive\\x.mp3"));
        let q = SearchQuery::parse("AC/DC Powerage");
        assert!(q.matches_path("AC-DC - Powerage (1978)\\01.flac"));
        assert!(q.matches_path("ACDC\\Powerage\\01.flac"));
        assert!(q.matches_path("AC DC\\Powerage\\01.flac"));
        let q = SearchQuery::parse("beyonce lemonade");
        assert!(q.matches_path("Beyoncé\\Lemonade\\01.flac"));
        let q = SearchQuery::parse("\"ok computer\"");
        assert!(q.matches_path("Radiohead - OK Computer\\x.flac"));
        assert!(!q.matches_path("Radiohead - Computer OK\\x.flac"));
        let q = SearchQuery::parse("*ckhead");
        assert!(q.matches_path("Blockhead\\x.mp3"));
        assert!(!q.matches_path("Block\\x.mp3"));
        let q = SearchQuery::parse("Don't Stop Me Now");
        assert!(q.matches_path("Queen\\Jazz\\12 - Don't Stop Me Now.flac"));
        assert!(q.matches_path("Queen\\Jazz\\12 - Dont Stop Me Now.flac"));
    }

    #[test]
    fn filter_files_and_folders() {
        let flac = file("a\\01.flac", 30 << 20, &[(1, 200), (4, 44_100), (5, 16)]);
        let mp3 = file("a\\02.mp3", 8 << 20, &[(0, 320), (1, 200)]);
        let low = file("a\\03.mp3", 4 << 20, &[(0, 128), (1, 100)]);
        let f = SearchQuery::parse("x bitrate>=256").filter;
        assert!(f.accepts_file(&flac)); // no bitrate reported: passes
        assert!(f.accepts_file(&mp3));
        assert!(!f.accepts_file(&low));
        let f = SearchQuery::parse("x length>=3:00 size>10mb").filter;
        assert!(f.accepts_file(&flac));
        assert!(!f.accepts_file(&mp3));
        let f = SearchQuery::parse("x ext:flac").filter;
        assert!(f.accepts_file(&flac) && !f.accepts_file(&mp3));
        let f = SearchQuery::parse("x ext:lossy").filter;
        assert!(!f.accepts_file(&flac) && f.accepts_file(&mp3));
        let f = SearchQuery::parse("x size=30mb").filter;
        assert!(f.accepts_file(&flac));

        let cand = |user: &str, files: Vec<FileEntry>, slot: bool| AlbumCandidate {
            user: user.into(),
            dir: "a".into(),
            files,
            free_slot: slot,
            avg_speed: 1,
            queue_length: 3,
        };
        let cover = file("a\\cover.jpg", 1000, &[]);
        let cs = vec![
            cand("bob", vec![mp3.clone(), low.clone(), cover.clone()], true),
            cand("eve", vec![mp3.clone()], false),
        ];
        let f = SearchQuery::parse("x bitrate>=256").filter;
        // Album view: bob's folder has a 128 kbps song → gone.
        let whole = f.apply(cs.clone(), true);
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].user, "eve");
        // Files view: the failing song goes, the cover stays.
        let files = f.apply(cs.clone(), false);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].files.len(), 2);
        let f = SearchQuery::parse("x slot:free queue<=3").filter;
        let r = f.apply(cs.clone(), true);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].user, "bob");
        let f = SearchQuery::parse("x user:EVE").filter;
        assert_eq!(f.apply(cs, false)[0].user, "eve");
    }
}
