//! Writes a library XML (Apple XML property list) from the model.

use crate::model::{Library, Playlist, PlaylistItem, Track};
use crate::value::{base64_encode, Value};
use std::io::{self, BufWriter, Write};
use std::path::Path;

const HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple Computer//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n";

/// Writes `lib` as an Apple XML plist. Missing header values get the format's defaults
/// (Major/Minor Version 1).
pub fn write_library<W: Write>(lib: &Library, w: W) -> io::Result<()> {
    let mut w = BufWriter::with_capacity(1 << 16, w);
    w.write_all(HEADER.as_bytes())?;
    w.write_all(b"<dict>\n")?;
    let h = &lib.header;
    let ind = 1;
    kv(&mut w, ind, "Major Version", &Value::Integer(h.major_version.unwrap_or(1)))?;
    kv(&mut w, ind, "Minor Version", &Value::Integer(h.minor_version.unwrap_or(1)))?;
    if let Some(d) = h.date {
        kv(&mut w, ind, "Date", &Value::Date(d))?;
    }
    if let Some(v) = &h.application_version {
        kv(&mut w, ind, "Application Version", &Value::String(v.clone()))?;
    }
    if let Some(v) = h.features {
        kv(&mut w, ind, "Features", &Value::Integer(v))?;
    }
    if let Some(v) = h.show_content_ratings {
        kv(&mut w, ind, "Show Content Ratings", &Value::Bool(v))?;
    }
    if let Some(v) = &h.music_folder {
        kv(&mut w, ind, "Music Folder", &Value::String(v.clone()))?;
    }
    if let Some(v) = h.library_persistent_id {
        kv(&mut w, ind, "Library Persistent ID", &Value::String(v.to_string()))?;
    }
    for (k, v) in &h.extra {
        kv(&mut w, ind, k, v)?;
    }

    key(&mut w, ind, "Tracks")?;
    w.write_all(b"<dict>\n")?;
    for t in &lib.tracks {
        write_track(&mut w, t)?;
    }
    indent(&mut w, ind)?;
    w.write_all(b"</dict>\n")?;

    key(&mut w, ind, "Playlists")?;
    w.write_all(b"<array>\n")?;
    for p in &lib.playlists {
        write_playlist(&mut w, p)?;
    }
    indent(&mut w, ind)?;
    w.write_all(b"</array>\n")?;
    w.write_all(b"</dict>\n</plist>\n")?;
    w.flush()
}

/// Writes the library to `path` (via a temporary file renamed into place).
pub fn write_library_file(lib: &Library, path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    {
        let f = std::fs::File::create(&tmp)?;
        write_library(lib, &f)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

fn write_track<W: Write>(w: &mut W, t: &Track) -> io::Result<()> {
    key(w, 2, &t.track_id.to_string())?;
    w.write_all(b"<dict>\n")?;
    kv(w, 3, "Track ID", &Value::Integer(t.track_id as i64))?;
    let mut res = Ok(());
    t.for_each_key(|k, v| {
        if res.is_ok() {
            res = kv(w, 3, k, &v);
        }
    });
    res?;
    for (k, v) in &t.extra {
        kv(w, 3, k, v)?;
    }
    indent(w, 2)?;
    w.write_all(b"</dict>\n")
}

fn write_playlist<W: Write>(w: &mut W, p: &Playlist) -> io::Result<()> {
    indent(w, 2)?;
    w.write_all(b"<dict>\n")?;
    let mut res = Ok(());
    p.for_each_key(|k, v| {
        if res.is_ok() {
            res = kv(w, 3, k, &v);
        }
    });
    res?;
    for m in &p.builtin_marks {
        kv(w, 3, m, &Value::Bool(true))?;
    }
    for (k, v) in &p.extra {
        kv(w, 3, k, v)?;
    }
    if let Some(b) = &p.smart_info {
        kv(w, 3, "Smart Info", &Value::Data(b.clone()))?;
    }
    if let Some(b) = &p.smart_criteria {
        kv(w, 3, "Smart Criteria", &Value::Data(b.clone()))?;
    }
    if !p.items.is_empty() {
        key(w, 3, "Playlist Items")?;
        w.write_all(b"<array>\n")?;
        for it in &p.items {
            indent(w, 4)?;
            w.write_all(b"<dict>\n")?;
            match it {
                PlaylistItem::TrackId(id) => kv(w, 5, "Track ID", &Value::Integer(*id as i64)),
                PlaylistItem::PersistentId(pid) => kv(w, 5, "Persistent ID", &Value::String(pid.to_string())),
            }?;
            indent(w, 4)?;
            w.write_all(b"</dict>\n")?;
        }
        indent(w, 3)?;
        w.write_all(b"</array>\n")?;
    }
    indent(w, 2)?;
    w.write_all(b"</dict>\n")
}

fn indent<W: Write>(w: &mut W, n: usize) -> io::Result<()> {
    const TABS: &[u8] = b"\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t";
    w.write_all(&TABS[..n.min(TABS.len())])
}

fn key<W: Write>(w: &mut W, ind: usize, k: &str) -> io::Result<()> {
    indent(w, ind)?;
    w.write_all(b"<key>")?;
    escape(w, k)?;
    w.write_all(b"</key>")
}

fn kv<W: Write>(w: &mut W, ind: usize, k: &str, v: &Value) -> io::Result<()> {
    key(w, ind, k)?;
    value(w, ind, v)?;
    w.write_all(b"\n")
}

fn value<W: Write>(w: &mut W, ind: usize, v: &Value) -> io::Result<()> {
    match v {
        Value::String(s) => {
            w.write_all(b"<string>")?;
            escape(w, s)?;
            w.write_all(b"</string>")
        }
        Value::Integer(i) => write!(w, "<integer>{i}</integer>"),
        Value::Real(r) => write!(w, "<real>{r}</real>"),
        Value::Bool(true) => w.write_all(b"<true/>"),
        Value::Bool(false) => w.write_all(b"<false/>"),
        Value::Date(d) => write!(w, "<date>{}</date>", d.format()),
        Value::Data(d) => {
            w.write_all(b"\n")?;
            indent(w, ind)?;
            w.write_all(b"<data>\n")?;
            let enc = base64_encode(d);
            for chunk in enc.as_bytes().chunks(60) {
                indent(w, ind)?;
                w.write_all(chunk)?;
                w.write_all(b"\n")?;
            }
            indent(w, ind)?;
            w.write_all(b"</data>")
        }
        Value::Array(items) => {
            w.write_all(b"\n")?;
            indent(w, ind)?;
            w.write_all(b"<array>\n")?;
            for it in items {
                indent(w, ind + 1)?;
                value(w, ind + 1, it)?;
                w.write_all(b"\n")?;
            }
            indent(w, ind)?;
            w.write_all(b"</array>")
        }
        Value::Dict(entries) => {
            w.write_all(b"\n")?;
            indent(w, ind)?;
            w.write_all(b"<dict>\n")?;
            for (k, v) in entries {
                kv(w, ind + 1, k, v)?;
            }
            indent(w, ind)?;
            w.write_all(b"</dict>")
        }
    }
}

/// XML-escapes text; characters not allowed in XML 1.0 are dropped.
fn escape<W: Write>(w: &mut W, s: &str) -> io::Result<()> {
    let mut last = 0;
    let b = s.as_bytes();
    for (i, c) in s.char_indices() {
        let rep: Option<&[u8]> = match c {
            '&' => Some(b"&amp;"),
            '<' => Some(b"&lt;"),
            '>' => Some(b"&gt;"),
            '\r' => Some(b"&#13;"),
            '\t' | '\n' => None,
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => Some(b""),
            _ => None,
        };
        if let Some(r) = rep {
            w.write_all(&b[last..i])?;
            w.write_all(r)?;
            last = i + c.len_utf8();
        }
    }
    w.write_all(&b[last..])
}
