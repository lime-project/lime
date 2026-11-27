//! Target-path computation: templates, sanitising, length limits.

use crate::{Options, Template};
use lime_tags::TrackMeta;
use std::path::Path;

/// Characters Windows forbids in file names.
const ILLEGAL: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
    "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Make one path component safe for Windows: illegal and control characters
/// → `_`, leading/trailing spaces and trailing dots removed, a leading dot
/// → `_`, reserved device names get a `_` suffix, at most `max` characters.
/// Never returns an empty string.
pub fn sanitize_component(s: &str, max: usize) -> String {
    let mut out: String = s.chars().map(|c| if ILLEGAL.contains(&c) || c.is_control() { '_' } else { c }).collect();
    out = trim_edges(&out);
    if out.starts_with('.') {
        out.replace_range(..1, "_");
    }
    out = truncate_chars(&out, max.max(1));
    out = trim_edges(&out);
    if out.is_empty() {
        out.push('_');
    }
    let stem = out.split('.').next().unwrap_or("").trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        out.insert(stem.len(), '_');
        if out.chars().count() > max.max(2) {
            out = truncate_chars(&out, max.max(2));
        }
    }
    out
}

fn trim_edges(s: &str) -> String {
    s.trim_start_matches(' ').trim_end_matches([' ', '.']).to_string()
}

pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Length as Windows counts it (UTF-16 code units).
pub(crate) fn wlen(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The unsanitised pieces of a target path: folders, then file base name
/// (without extension).
pub(crate) struct Parts {
    pub dirs: Vec<String>,
    pub base: String,
}

fn first<'a>(v: &[&'a Option<String>]) -> Option<&'a str> {
    v.iter().filter_map(|o| o.as_deref()).map(str::trim).find(|s| !s.is_empty())
}

/// Track-number prefix per spec 03 §3.2: `D-TT ` when there is a disc
/// number and the disc count isn't 1, else `TT `; none without a track.
pub fn track_prefix(m: &TrackMeta) -> String {
    match m.track_no.filter(|t| *t > 0) {
        None => String::new(),
        Some(t) => match m.disc_no.filter(|d| *d > 0) {
            Some(d) if m.disc_total != Some(1) => format!("{d}-{t:02} "),
            _ => format!("{t:02} "),
        },
    }
}

fn source_stem(src: &Path) -> String {
    src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

pub(crate) fn default_parts(m: &TrackMeta, src: &Path, o: &Options) -> Parts {
    let sort = o.use_sort_fields;
    let artist = if m.compilation {
        o.compilations_folder.clone()
    } else {
        let cands: Vec<&Option<String>> = if sort {
            vec![&m.sort_album_artist, &m.album_artist, &m.sort_artist, &m.artist]
        } else {
            vec![&m.album_artist, &m.artist]
        };
        first(&cands).unwrap_or(&o.unknown_artist).to_string()
    };
    let album_c: Vec<&Option<String>> = if sort { vec![&m.sort_album, &m.album] } else { vec![&m.album] };
    let album = first(&album_c).unwrap_or(&o.unknown_album).to_string();
    let title_c: Vec<&Option<String>> = if sort { vec![&m.sort_title, &m.title] } else { vec![&m.title] };
    let title = first(&title_c).map(str::to_string).unwrap_or_else(|| source_stem(src));
    Parts { dirs: vec![artist, album], base: format!("{}{}", track_prefix(m), title) }
}

/// Field values for templates: `/` and `\` inside values are replaced so a
/// value can never create extra folders.
fn tf_track(m: &TrackMeta, src: &Path) -> lime_titleformat::track::Track {
    let mut meta: Vec<(String, Vec<String>)> = Vec::new();
    let mut put = |k: &str, v: Option<String>| {
        if let Some(v) = v.map(|v| v.replace(['/', '\\'], "_")).filter(|v| !v.trim().is_empty()) {
            meta.push((k.to_string(), vec![v]));
        }
    };
    put("title", m.title.clone());
    put("artist", m.artist.clone());
    put("album artist", m.album_artist.clone());
    put("album", m.album.clone());
    put("composer", m.composer.clone());
    put("genre", m.genre.clone());
    put("date", m.year.map(|y| y.to_string()));
    put("tracknumber", m.track_no.map(|v| v.to_string()));
    put("totaltracks", m.track_total.map(|v| v.to_string()));
    put("discnumber", m.disc_no.map(|v| v.to_string()));
    put("totaldiscs", m.disc_total.map(|v| v.to_string()));
    put("compilation", m.compilation.then(|| "1".to_string()));
    put("titlesort", m.sort_title.clone());
    put("artistsort", m.sort_artist.clone());
    put("albumartistsort", m.sort_album_artist.clone());
    put("albumsort", m.sort_album.clone());
    put("composersort", m.sort_composer.clone());
    put("grouping", m.grouping.clone());
    put("comment", m.comment.clone());
    put("bpm", m.bpm.map(|v| v.to_string()));
    put("rating", m.rating.map(|v| v.to_string()));
    put("tracknumberprefix", Some(track_prefix(m)).filter(|p| !p.is_empty()));
    lime_titleformat::track::Track {
        path: src.to_string_lossy().into_owned(),
        length: Some(m.duration_ms as f64 / 1000.0),
        meta,
        tech: vec![("codec".into(), m.codec.clone())],
        ..Default::default()
    }
}

pub(crate) fn template_parts(script: &lime_titleformat::Script, m: &TrackMeta, src: &Path) -> Parts {
    let text = script.format(&tf_track(m, src));
    let mut comps: Vec<String> = text.split(['/', '\\']).map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
    let base = comps.pop().unwrap_or_else(|| source_stem(src));
    Parts { dirs: comps, base }
}

/// Sanitised, length-limited relative components (dirs…, file name) for a
/// track, without collision handling. `suffix` is the uniqueness counter
/// (0 = none) appended to the base name as ` N`.
pub(crate) fn build(parts: &Parts, ext: &str, o: &Options, root_len: usize, suffix: u32) -> Option<Vec<String>> {
    let max = o.component_max.max(8);
    let ext_part = if ext.is_empty() { String::new() } else { format!(".{ext}") };
    let suffix_s = if suffix > 0 { format!(" {suffix}") } else { String::new() };
    let mut dirs: Vec<String> = parts.dirs.iter().map(|d| sanitize_component(d, max)).collect();
    let base_room = |limit: usize| limit.saturating_sub(ext_part.chars().count() + suffix_s.chars().count()).max(1);
    let mut base = sanitize_component(&parts.base, base_room(max));

    // Total path budget: shrink the longest component until it fits.
    let total = |dirs: &[String], base: &str| {
        root_len + dirs.iter().map(|d| wlen(d) + 1).sum::<usize>() + 1 + wlen(base) + wlen(&suffix_s) + wlen(&ext_part)
    };
    const MIN: usize = 8;
    while total(&dirs, &base) > o.path_max {
        let over = total(&dirs, &base) - o.path_max;
        let (i, len) = dirs
            .iter()
            .map(|d| d.chars().count())
            .chain(std::iter::once(base.chars().count()))
            .enumerate()
            .max_by_key(|(_, l)| *l)?;
        if len <= MIN {
            return None;
        }
        let new_len = len.saturating_sub(over).max(MIN);
        if i < dirs.len() {
            dirs[i] = sanitize_component(&truncate_chars(&dirs[i], new_len), max);
        } else {
            base = sanitize_component(&truncate_chars(&base, new_len), base_room(max));
        }
    }
    dirs.push(format!("{base}{suffix_s}{ext_part}"));
    Some(dirs)
}

pub(crate) fn parts_for(m: &TrackMeta, src: &Path, o: &Options, script: Option<&lime_titleformat::Script>) -> Parts {
    match (&o.template, script) {
        (Template::Custom(_), Some(s)) => template_parts(s, m, src),
        _ => default_parts(m, src, o),
    }
}
