//! Streaming parser for library XML files (Apple XML plist), built on quick-xml events.
//!
//! Memory use is bounded by one track/playlist at a time when used through
//! [`parse_streaming`]; [`parse_library`] collects everything into a [`Library`].

use crate::model::{KeyResult, Library, LibraryHeader, Playlist, PlaylistItem, Track, BUILTIN_MARK_KEYS};
use crate::value::{base64_decode, PersistentId, PlistDate, Value};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::io::BufRead;
use std::path::Path;

/// Maximum number of warning strings retained; further warnings are only counted.
pub const MAX_WARNINGS: usize = 1000;

/// Deepest dict/array nesting accepted inside a value.
pub const MAX_DEPTH: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("XML error at byte {pos}: {source}")]
    Xml { pos: u64, source: quick_xml::Error },
    #[error("not a library XML property list: {0}")]
    Structure(String),
}

/// Receives tracks and playlists as they are parsed.
pub trait LibraryVisitor {
    fn track(&mut self, track: Track);
    fn playlist(&mut self, playlist: Playlist);
}

/// Result of [`parse_library`].
#[derive(Debug, Clone, Default)]
pub struct ParsedLibrary {
    pub library: Library,
    pub warnings: Warnings,
}

/// Non-fatal problems found while parsing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Warnings {
    pub messages: Vec<String>,
    /// Total number of warnings (may exceed `messages.len()`).
    pub count: usize,
}

impl Warnings {
    pub fn push(&mut self, msg: impl Into<String>) {
        self.count += 1;
        if self.messages.len() < MAX_WARNINGS {
            self.messages.push(msg.into());
        }
    }
}

/// Parses a whole library into memory.
pub fn parse_library<R: BufRead>(reader: R) -> Result<ParsedLibrary, ParseError> {
    struct Collect {
        tracks: Vec<Track>,
        playlists: Vec<Playlist>,
    }
    impl LibraryVisitor for Collect {
        fn track(&mut self, t: Track) {
            self.tracks.push(t);
        }
        fn playlist(&mut self, p: Playlist) {
            self.playlists.push(p);
        }
    }
    let mut c = Collect { tracks: Vec::new(), playlists: Vec::new() };
    let (header, warnings) = parse_streaming(reader, &mut c)?;
    Ok(ParsedLibrary { library: Library { header, tracks: c.tracks, playlists: c.playlists }, warnings })
}

/// Opens and parses a library file (buffered).
pub fn parse_library_file(path: impl AsRef<Path>) -> Result<ParsedLibrary, ParseError> {
    let f = std::fs::File::open(path)?;
    parse_library(std::io::BufReader::with_capacity(1 << 16, f))
}

/// Parses a library, handing each track/playlist to `visitor`. Returns the header
/// (all top-level keys other than Tracks/Playlists) and warnings.
pub fn parse_streaming<R: BufRead, V: LibraryVisitor>(
    reader: R,
    visitor: &mut V,
) -> Result<(LibraryHeader, Warnings), ParseError> {
    let mut p = Parser::new(reader);
    let mut header = LibraryHeader::default();
    match p.next()? {
        Tok::DictStart => {}
        Tok::Eof => return Err(ParseError::Structure("empty document".into())),
        t => return Err(ParseError::Structure(format!("top-level value is {t:?}, expected dict"))),
    }
    loop {
        let key = match p.next()? {
            Tok::DictEnd | Tok::Eof => break,
            Tok::Key(k) => k,
            t => {
                p.warn(format!("unexpected {t:?} in top-level dict"));
                p.skip_value(t)?;
                continue;
            }
        };
        let tok = p.next()?;
        match key.as_str() {
            "Tracks" => {
                if tok == Tok::DictStart {
                    p.read_tracks(visitor)?;
                } else {
                    p.warn("Tracks is not a dict; ignored");
                    p.skip_value(tok)?;
                }
            }
            "Playlists" => {
                if tok == Tok::ArrayStart {
                    p.read_playlists(visitor)?;
                } else {
                    p.warn("Playlists is not an array; ignored");
                    p.skip_value(tok)?;
                }
            }
            _ => {
                let v = p.read_value(tok)?;
                let res = match key.as_str() {
                    "Major Version" => set(&mut header.major_version, v),
                    "Minor Version" => set(&mut header.minor_version, v),
                    "Date" => set(&mut header.date, v),
                    "Application Version" => set(&mut header.application_version, v),
                    "Features" => set(&mut header.features, v),
                    "Show Content Ratings" => set(&mut header.show_content_ratings, v),
                    "Music Folder" => set(&mut header.music_folder, v),
                    "Library Persistent ID" => set(&mut header.library_persistent_id, v),
                    _ => Err(v),
                };
                if let Err(v) = res {
                    header.extra.push((key, v));
                }
            }
        }
    }
    Ok((header, p.warnings))
}

fn set<T>(field: &mut T, v: Value) -> Result<(), Value>
where
    T: crate::model::PlistField,
{
    field.set(v)
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    DictStart,
    DictEnd,
    ArrayStart,
    ArrayEnd,
    Key(String),
    Scalar(Value),
    Eof,
}

#[derive(Clone, Copy, PartialEq)]
enum Leaf {
    Key,
    String,
    Integer,
    Real,
    Date,
    Data,
    Unknown,
}

struct Parser<R: BufRead> {
    xml: Reader<R>,
    buf: Vec<u8>,
    text: Vec<u8>,
    /// Closing token synthesized for `<dict/>` / `<array/>`.
    pending_empty: Option<Tok>,
    warnings: Warnings,
}

impl<R: BufRead> Parser<R> {
    fn new(r: R) -> Self {
        let mut xml = Reader::from_reader(r);
        let cfg = xml.config_mut();
        cfg.trim_text(false);
        cfg.expand_empty_elements = false;
        cfg.check_end_names = false;
        Parser {
            xml,
            buf: Vec::with_capacity(4096),
            text: Vec::with_capacity(256),
            pending_empty: None,
            warnings: Warnings::default(),
        }
    }

    fn warn(&mut self, msg: impl Into<String>) {
        self.warnings.push(msg);
    }

    fn xml_err(&self, e: quick_xml::Error) -> ParseError {
        ParseError::Xml { pos: self.xml.buffer_position(), source: e }
    }

    /// Next plist token. Whitespace and the `<plist>` wrapper are skipped.
    fn next(&mut self) -> Result<Tok, ParseError> {
        if let Some(t) = self.pending_empty.take() {
            return Ok(t);
        }
        loop {
            self.buf.clear();
            let ev = match self.xml.read_event_into(&mut self.buf) {
                Ok(e) => e,
                Err(e) => return Err(self.xml_err(e)),
            };
            let leaf = match ev {
                Event::Start(ref s) => match s.local_name().as_ref() {
                    b"dict" => return Ok(Tok::DictStart),
                    b"array" => return Ok(Tok::ArrayStart),
                    b"plist" => continue,
                    b"key" => Leaf::Key,
                    b"string" => Leaf::String,
                    b"integer" => Leaf::Integer,
                    b"real" => Leaf::Real,
                    b"date" => Leaf::Date,
                    b"data" => Leaf::Data,
                    b"true" => {
                        self.read_text_until_end()?;
                        return Ok(Tok::Scalar(Value::Bool(true)));
                    }
                    b"false" => {
                        self.read_text_until_end()?;
                        return Ok(Tok::Scalar(Value::Bool(false)));
                    }
                    other => {
                        let n = String::from_utf8_lossy(other).into_owned();
                        self.warn(format!("unknown element <{n}> treated as string"));
                        Leaf::Unknown
                    }
                },
                Event::Empty(ref s) => {
                    return Ok(match s.local_name().as_ref() {
                        b"true" => Tok::Scalar(Value::Bool(true)),
                        b"false" => Tok::Scalar(Value::Bool(false)),
                        b"dict" => {
                            // `<dict/>`: synthesize an empty dict by returning start; caller
                            // reads the matching end below.
                            self.pending_empty = Some(Tok::DictEnd);
                            Tok::DictStart
                        }
                        b"array" => {
                            self.pending_empty = Some(Tok::ArrayEnd);
                            Tok::ArrayStart
                        }
                        b"key" => Tok::Key(String::new()),
                        b"string" => Tok::Scalar(Value::String(String::new())),
                        b"data" => Tok::Scalar(Value::Data(Vec::new())),
                        b"plist" => continue,
                        _ => {
                            self.warn("unknown empty element ignored");
                            continue;
                        }
                    });
                }
                Event::End(ref e) => match e.local_name().as_ref() {
                    b"dict" => return Ok(Tok::DictEnd),
                    b"array" => return Ok(Tok::ArrayEnd),
                    _ => continue,
                },
                Event::Eof => return Ok(Tok::Eof),
                _ => continue,
            };
            let raw = self.read_text_until_end()?;
            return Ok(self.leaf_token(leaf, raw));
        }
    }

    fn leaf_token(&mut self, leaf: Leaf, raw: String) -> Tok {
        match leaf {
            Leaf::Key => Tok::Key(raw),
            Leaf::String | Leaf::Unknown => Tok::Scalar(Value::String(raw)),
            Leaf::Integer => match raw.trim().parse::<i64>() {
                Ok(i) => Tok::Scalar(Value::Integer(i)),
                Err(_) => match raw.trim().parse::<u64>() {
                    // Values above i64::MAX keep their bit pattern.
                    Ok(u) => Tok::Scalar(Value::Integer(u as i64)),
                    Err(_) => {
                        self.warn(format!("bad integer {raw:?}"));
                        Tok::Scalar(Value::String(raw))
                    }
                },
            },
            Leaf::Real => match raw.trim().parse::<f64>() {
                Ok(f) => Tok::Scalar(Value::Real(f)),
                Err(_) => {
                    self.warn(format!("bad real {raw:?}"));
                    Tok::Scalar(Value::String(raw))
                }
            },
            Leaf::Date => match PlistDate::parse(&raw) {
                Some(d) => Tok::Scalar(Value::Date(d)),
                None => {
                    self.warn(format!("bad date {raw:?}"));
                    Tok::Scalar(Value::String(raw))
                }
            },
            Leaf::Data => match base64_decode(&raw) {
                Some(d) => Tok::Scalar(Value::Data(d)),
                None => {
                    self.warn("bad base64 data");
                    Tok::Scalar(Value::String(raw))
                }
            },
        }
    }

    /// Accumulates text (resolving entity/char references) until the element closes.
    /// Nested elements inside a leaf are ignored.
    fn read_text_until_end(&mut self) -> Result<String, ParseError> {
        self.text.clear();
        let mut depth = 0usize;
        loop {
            self.buf.clear();
            let ev = match self.xml.read_event_into(&mut self.buf) {
                Ok(e) => e,
                Err(e) => return Err(self.xml_err(e)),
            };
            match ev {
                Event::Text(t) => self.text.extend_from_slice(&t),
                Event::CData(t) => self.text.extend_from_slice(&t),
                Event::GeneralRef(r) => {
                    let resolved: Option<char> = if r.is_char_ref() {
                        r.resolve_char_ref().ok().flatten()
                    } else {
                        match r.as_ref() {
                            b"amp" => Some('&'),
                            b"lt" => Some('<'),
                            b"gt" => Some('>'),
                            b"quot" => Some('"'),
                            b"apos" => Some('\''),
                            _ => None,
                        }
                    };
                    match resolved {
                        Some(c) => {
                            let mut tmp = [0u8; 4];
                            self.text.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
                        }
                        None => {
                            let name = String::from_utf8_lossy(&r).into_owned();
                            self.text.push(b'&');
                            self.text.extend_from_slice(name.as_bytes());
                            self.text.push(b';');
                            self.warnings.push(format!("unknown entity &{name};"));
                        }
                    }
                }
                Event::Start(_) => depth += 1,
                Event::End(_) => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                Event::Eof => return Err(ParseError::Structure("unexpected end of file inside element".into())),
                _ => {}
            }
        }
        let bytes = std::mem::take(&mut self.text);
        let s = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                self.warn("invalid UTF-8 replaced");
                String::from_utf8_lossy(e.as_bytes()).into_owned()
            }
        };
        Ok(s)
    }

    /// Reads one complete value starting at `first`.
    fn read_value(&mut self, first: Tok) -> Result<Value, ParseError> {
        self.read_value_at(first, 0)
    }

    /// [`Self::read_value`] at nesting `depth`; deeper than [`MAX_DEPTH`] is an
    /// error (untrusted XML must not be able to exhaust the stack).
    fn read_value_at(&mut self, first: Tok, depth: usize) -> Result<Value, ParseError> {
        if depth >= MAX_DEPTH && matches!(first, Tok::DictStart | Tok::ArrayStart) {
            return Err(ParseError::Structure(format!("values nested deeper than {MAX_DEPTH} levels")));
        }
        match first {
            Tok::Scalar(v) => Ok(v),
            Tok::DictStart => {
                let mut entries = Vec::new();
                loop {
                    match self.next()? {
                        Tok::DictEnd => break,
                        Tok::Key(k) => {
                            let t = self.next()?;
                            let v = self.read_value_at(t, depth + 1)?;
                            entries.push((k, v));
                        }
                        Tok::Eof => return Err(ParseError::Structure("unexpected end of file in dict".into())),
                        t => {
                            self.warn(format!("value without key in dict: {t:?}"));
                            self.skip_value(t)?;
                        }
                    }
                }
                Ok(Value::Dict(entries))
            }
            Tok::ArrayStart => {
                let mut items = Vec::new();
                loop {
                    match self.next()? {
                        Tok::ArrayEnd => break,
                        Tok::Eof => return Err(ParseError::Structure("unexpected end of file in array".into())),
                        t => items.push(self.read_value_at(t, depth + 1)?),
                    }
                }
                Ok(Value::Array(items))
            }
            Tok::Eof => Err(ParseError::Structure("unexpected end of file".into())),
            t => {
                self.warn(format!("unexpected token {t:?}"));
                Ok(Value::String(String::new()))
            }
        }
    }

    fn skip_value(&mut self, first: Tok) -> Result<(), ParseError> {
        let mut depth: usize = match first {
            Tok::DictStart | Tok::ArrayStart => 1,
            Tok::Eof => return Err(ParseError::Structure("unexpected end of file".into())),
            _ => return Ok(()),
        };
        while depth > 0 {
            match self.next()? {
                Tok::DictStart | Tok::ArrayStart => depth += 1,
                Tok::DictEnd | Tok::ArrayEnd => depth -= 1,
                Tok::Eof => return Err(ParseError::Structure("unexpected end of file".into())),
                _ => {}
            }
        }
        Ok(())
    }

    fn read_tracks<V: LibraryVisitor>(&mut self, visitor: &mut V) -> Result<(), ParseError> {
        loop {
            let key = match self.next()? {
                Tok::DictEnd => return Ok(()),
                Tok::Key(k) => k,
                Tok::Eof => return Err(ParseError::Structure("unexpected end of file in Tracks".into())),
                t => {
                    self.warn("value without key in Tracks");
                    self.skip_value(t)?;
                    continue;
                }
            };
            let t = self.next()?;
            if t != Tok::DictStart {
                self.warn(format!("track {key}: not a dict"));
                self.skip_value(t)?;
                continue;
            }
            let mut track = Track::default();
            let mut has_id = false;
            loop {
                let k = match self.next()? {
                    Tok::DictEnd => break,
                    Tok::Key(k) => k,
                    Tok::Eof => return Err(ParseError::Structure("unexpected end of file in track".into())),
                    t => {
                        self.skip_value(t)?;
                        continue;
                    }
                };
                let t = self.next()?;
                let v = self.read_value(t)?;
                if k == "Track ID" {
                    match v {
                        Value::Integer(i) if (0..=u32::MAX as i64).contains(&i) => {
                            track.track_id = i as u32;
                            has_id = true;
                        }
                        other => self.warn(format!("track {key}: bad Track ID {other:?}")),
                    }
                    continue;
                }
                match track.apply_key(&k, v) {
                    KeyResult::Applied => {}
                    KeyResult::Unknown(v) => track.extra.push((k, v)),
                    KeyResult::Mismatch(v) => {
                        self.warn(format!("track {key}: key {k:?} has unexpected {} value", v.type_name()));
                        track.extra.push((k, v));
                    }
                }
            }
            if !has_id {
                match key.trim().parse::<u32>() {
                    Ok(id) => track.track_id = id,
                    Err(_) => {
                        self.warn(format!("track {key}: no usable Track ID; skipped"));
                        continue;
                    }
                }
            }
            visitor.track(track);
        }
    }

    fn read_playlists<V: LibraryVisitor>(&mut self, visitor: &mut V) -> Result<(), ParseError> {
        let mut index = 0usize;
        loop {
            match self.next()? {
                Tok::ArrayEnd => return Ok(()),
                Tok::DictStart => {}
                Tok::Eof => return Err(ParseError::Structure("unexpected end of file in Playlists".into())),
                t => {
                    self.warn("non-dict entry in Playlists");
                    self.skip_value(t)?;
                    continue;
                }
            }
            index += 1;
            let mut pl = Playlist::default();
            loop {
                let k = match self.next()? {
                    Tok::DictEnd => break,
                    Tok::Key(k) => k,
                    Tok::Eof => return Err(ParseError::Structure("unexpected end of file in playlist".into())),
                    t => {
                        self.skip_value(t)?;
                        continue;
                    }
                };
                let t = self.next()?;
                if k == "Playlist Items" {
                    if t == Tok::ArrayStart {
                        self.read_playlist_items(&mut pl.items)?;
                    } else {
                        self.warn(format!("playlist #{index}: Playlist Items is not an array"));
                        self.skip_value(t)?;
                    }
                    continue;
                }
                let v = self.read_value(t)?;
                match k.as_str() {
                    "Smart Info" | "Smart Criteria" => match v {
                        Value::Data(d) => {
                            if k == "Smart Info" {
                                pl.smart_info = Some(d);
                            } else {
                                pl.smart_criteria = Some(d);
                            }
                        }
                        other => {
                            self.warn(format!("playlist #{index}: {k} is not data"));
                            pl.extra.push((k, other));
                        }
                    },
                    mark if BUILTIN_MARK_KEYS.contains(&mark) => match v {
                        Value::Bool(true) => pl.builtin_marks.push(k),
                        Value::Bool(false) => {}
                        other => pl.extra.push((k, other)),
                    },
                    _ => match pl.apply_key(&k, v) {
                        KeyResult::Applied => {}
                        KeyResult::Unknown(v) => pl.extra.push((k, v)),
                        KeyResult::Mismatch(v) => {
                            self.warn(format!("playlist #{index}: key {k:?} has unexpected {} value", v.type_name()));
                            pl.extra.push((k, v));
                        }
                    },
                }
            }
            visitor.playlist(pl);
        }
    }

    fn read_playlist_items(&mut self, out: &mut Vec<PlaylistItem>) -> Result<(), ParseError> {
        loop {
            match self.next()? {
                Tok::ArrayEnd => return Ok(()),
                Tok::DictStart => {
                    let mut item = None;
                    loop {
                        match self.next()? {
                            Tok::DictEnd => break,
                            Tok::Key(k) => {
                                let t = self.next()?;
                                let v = self.read_value(t)?;
                                match (k.as_str(), v) {
                                    ("Track ID", Value::Integer(i)) if (0..=u32::MAX as i64).contains(&i) => {
                                        item = Some(PlaylistItem::TrackId(i as u32))
                                    }
                                    ("Persistent ID", Value::String(s)) if item.is_none() => {
                                        item = PersistentId::parse(&s).map(PlaylistItem::PersistentId)
                                    }
                                    _ => {}
                                }
                            }
                            Tok::Eof => return Err(ParseError::Structure("unexpected end of file".into())),
                            t => self.skip_value(t)?,
                        }
                    }
                    match item {
                        Some(i) => out.push(i),
                        None => self.warn("playlist item without Track ID"),
                    }
                }
                Tok::Eof => return Err(ParseError::Structure("unexpected end of file in Playlist Items".into())),
                t => self.skip_value(t)?,
            }
        }
    }
}

#[cfg(test)]
mod depth_tests {
    use super::*;

    fn doc(junk: &str) -> String {
        format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Junk</key>{junk}<key>Tracks</key><dict/></dict></plist>")
    }

    /// Audit F5: 100k nested arrays under an unknown key are an error, not a
    /// stack overflow.
    #[test]
    fn deep_nesting_is_an_error() {
        let n = 100_000;
        let xml = doc(&format!("{}{}", "<array>".repeat(n), "</array>".repeat(n)));
        let r = parse_library(xml.as_bytes());
        assert!(matches!(r, Err(ParseError::Structure(_))), "{:?}", r.err());
        // Same inside a track dict.
        let xml = format!("<plist><dict><key>Tracks</key><dict><key>1</key><dict><key>Track ID</key><integer>1</integer><key>X</key>{}{}</dict></dict></dict></plist>", "<array>".repeat(n), "</array>".repeat(n));
        assert!(parse_library(xml.as_bytes()).is_err());
    }

    #[test]
    fn moderate_nesting_still_parses() {
        let n = MAX_DEPTH - 1;
        let xml = doc(&format!("{}{}", "<array>".repeat(n), "</array>".repeat(n)));
        let lib = parse_library(xml.as_bytes()).unwrap();
        assert!(lib.library.header.extra.iter().any(|(k, _)| k == "Junk"));
    }
}
