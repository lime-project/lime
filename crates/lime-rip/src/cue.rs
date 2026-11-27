//! Cue sheet generation (CDRWIN syntax) for all four layouts (spec 02 §5)
//! from one in-memory model, plus the matching file extents and a small
//! cue checker.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::gaps::DiscLayout;
use crate::toc::{format_msf, Toc};

/// Gap handling for per-track files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GapHandling {
    /// File n holds track n plus the pre-gap of track n+1 (TOC extents,
    /// AccurateRip-compatible; "noncompliant" cue).
    AppendedToPrevious,
    /// File n starts with its own pre-gap ("corrected" gaps).
    AppendedToNext,
    /// Gaps not extracted; `PREGAP` lines in the cue.
    LeftOut,
}

/// Cue/file layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CueStyle {
    /// One image file for the whole disc (includes HTOA if present).
    SingleFile,
    MultiFile(GapHandling),
}

/// Disc-level and per-track text for the cue.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueText {
    pub title: Option<String>,
    pub performer: Option<String>,
    pub genre: Option<String>,
    pub date: Option<String>,
    pub disc_id: Option<String>,
    pub comment: Option<String>,
    pub tracks: BTreeMap<u8, CueTrackText>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueTrackText {
    pub title: Option<String>,
    pub performer: Option<String>,
    pub songwriter: Option<String>,
}

/// File names referenced by the cue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CueFiles {
    Single(String),
    PerTrack {
        names: BTreeMap<u8, String>,
        /// Separate file holding hidden track one audio, if ripped.
        htoa: Option<String>,
    },
}

/// Sector extent `[start, end)` of the file that holds `track` under `style`.
pub fn file_extent(toc: &Toc, layout: &DiscLayout, style: CueStyle, track: u8) -> Option<(i32, i32)> {
    let k = layout.tracks.iter().position(|t| t.track == track)?;
    let t = &layout.tracks[k];
    let next_region = layout.tracks.get(k + 1).map(|n| n.region_start()).unwrap_or_else(|| toc.audio_leadout());
    Some(match style {
        CueStyle::SingleFile => (layout.tracks[0].region_start(), toc.audio_leadout()),
        CueStyle::MultiFile(GapHandling::AppendedToPrevious) => (t.index1, toc.track_end(track)?),
        CueStyle::MultiFile(GapHandling::AppendedToNext) => (t.region_start(), next_region),
        CueStyle::MultiFile(GapHandling::LeftOut) => (t.index1, next_region),
    })
}

/// Extent of the hidden-track-one-audio region, if any.
pub fn htoa_extent(layout: &DiscLayout) -> Option<(i32, i32)> {
    let t = layout.tracks.first()?;
    t.pregap_start.map(|s| (s, t.index1))
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "'"))
}

fn track_header(out: &mut Vec<String>, toc: &Toc, layout: &DiscLayout, text: &CueText, n: u8) {
    out.push(format!("  TRACK {n:02} AUDIO"));
    if let Some(tt) = text.tracks.get(&n) {
        if let Some(v) = &tt.title {
            out.push(format!("    TITLE {}", quote(v)));
        }
        if let Some(v) = &tt.performer {
            out.push(format!("    PERFORMER {}", quote(v)));
        }
        if let Some(v) = &tt.songwriter {
            out.push(format!("    SONGWRITER {}", quote(v)));
        }
    }
    if let Some(t) = toc.track(n) {
        let mut flags = Vec::new();
        if t.copy_permitted {
            flags.push("DCP");
        }
        if t.four_channel {
            flags.push("4CH");
        }
        if t.pre_emphasis || layout.track(n).is_some_and(|x| x.pre_emphasis) {
            flags.push("PRE");
        }
        if !flags.is_empty() {
            out.push(format!("    FLAGS {}", flags.join(" ")));
        }
    }
    if let Some(isrc) = layout.track(n).and_then(|t| t.isrc.as_ref()) {
        out.push(format!("    ISRC {isrc}"));
    }
}

fn index(out: &mut Vec<String>, i: u8, frames: i32) {
    out.push(format!("    INDEX {i:02} {}", format_msf(frames as i64)));
}

/// Render a cue sheet (CRLF line endings).
pub fn render(toc: &Toc, layout: &DiscLayout, text: &CueText, style: CueStyle, files: &CueFiles) -> String {
    let mut out: Vec<String> = Vec::new();
    if let Some(v) = &text.genre {
        out.push(format!("REM GENRE {}", quote(v)));
    }
    if let Some(v) = &text.date {
        out.push(format!("REM DATE {v}"));
    }
    if let Some(v) = &text.disc_id {
        out.push(format!("REM DISCID {v}"));
    }
    if let Some(v) = &text.comment {
        out.push(format!("REM COMMENT {}", quote(v)));
    }
    if let Some(v) = &layout.mcn {
        out.push(format!("CATALOG {v}"));
    }
    if let Some(v) = &text.performer {
        out.push(format!("PERFORMER {}", quote(v)));
    }
    if let Some(v) = &text.title {
        out.push(format!("TITLE {}", quote(v)));
    }
    let file_line = |name: &str| format!("FILE {} WAVE", quote(name));

    match (style, files) {
        (CueStyle::SingleFile, CueFiles::Single(name)) => {
            let base = layout.tracks[0].region_start();
            out.push(file_line(name));
            for t in &layout.tracks {
                track_header(&mut out, toc, layout, text, t.track);
                if let Some(g) = t.pregap_start {
                    index(&mut out, 0, g - base);
                }
                index(&mut out, 1, t.index1 - base);
                for &(i, l) in &t.extra {
                    index(&mut out, i, l - base);
                }
            }
        }
        (CueStyle::MultiFile(gh), files) => {
            let (names, htoa_file) = match files {
                CueFiles::PerTrack { names, htoa } => (names.clone(), htoa.clone()),
                CueFiles::Single(n) => (layout.tracks.iter().map(|t| (t.track, n.clone())).collect(), None),
            };
            let name_of = |n: u8| names.get(&n).cloned().unwrap_or_else(|| format!("Track{n:02}.wav"));
            for (k, t) in layout.tracks.iter().enumerate() {
                let n = t.track;
                let first = k == 0;
                let file_start;
                match gh {
                    GapHandling::AppendedToNext => {
                        file_start = t.region_start();
                        out.push(file_line(&name_of(n)));
                        track_header(&mut out, toc, layout, text, n);
                        if let Some(g) = t.pregap_start {
                            index(&mut out, 0, g - file_start);
                        }
                        index(&mut out, 1, t.index1 - file_start);
                    }
                    GapHandling::AppendedToPrevious | GapHandling::LeftOut => {
                        file_start = t.index1;
                        match (t.pregap_start, first) {
                            (Some(_), true) => {
                                // Hidden track one audio.
                                if let Some(h) = &htoa_file {
                                    out.push(file_line(h));
                                    track_header(&mut out, toc, layout, text, n);
                                    index(&mut out, 0, 0);
                                    out.push(file_line(&name_of(n)));
                                } else {
                                    out.push(file_line(&name_of(n)));
                                    track_header(&mut out, toc, layout, text, n);
                                    out.push(format!("    PREGAP {}", format_msf(t.pregap_len() as i64)));
                                }
                            }
                            (Some(g), false) if gh == GapHandling::AppendedToPrevious => {
                                let prev_start = layout.tracks[k - 1].index1;
                                track_header(&mut out, toc, layout, text, n);
                                index(&mut out, 0, g - prev_start);
                                out.push(file_line(&name_of(n)));
                            }
                            (Some(_), false) => {
                                out.push(file_line(&name_of(n)));
                                track_header(&mut out, toc, layout, text, n);
                                out.push(format!("    PREGAP {}", format_msf(t.pregap_len() as i64)));
                            }
                            (None, _) => {
                                out.push(file_line(&name_of(n)));
                                track_header(&mut out, toc, layout, text, n);
                            }
                        }
                        index(&mut out, 1, 0);
                    }
                }
                for &(i, l) in &t.extra {
                    index(&mut out, i, l - file_start);
                }
            }
        }
        (CueStyle::SingleFile, CueFiles::PerTrack { .. }) => {
            out.push("REM single-file cue requires CueFiles::Single".into());
        }
    }
    let mut s = out.join("\r\n");
    s.push_str("\r\n");
    s
}

/// Check a cue sheet against the structural rules of spec 02 §5.1. Returns
/// a list of problems (empty = OK).
pub fn check(cue: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut in_track = false;
    let mut last_index: Option<u8> = None;
    let mut file_has_index = false;
    let mut postgap = false;
    for (ln, line) in cue.lines().enumerate() {
        let mut parts = line.split_whitespace();
        let Some(kw) = parts.next() else { continue };
        let ln = ln + 1;
        match kw {
            "FILE" => file_has_index = false,
            "TRACK" => {
                in_track = true;
                last_index = None;
                postgap = false;
            }
            "ISRC" if !in_track => problems.push(format!("line {ln}: ISRC outside TRACK")),
            "PREGAP" if last_index.is_some() => problems.push(format!("line {ln}: PREGAP after INDEX")),
            "POSTGAP" => postgap = true,
            "INDEX" => {
                if postgap {
                    problems.push(format!("line {ln}: INDEX after POSTGAP"));
                }
                let num: Option<u8> = parts.next().and_then(|v| v.parse().ok());
                let time = parts.next().unwrap_or("");
                match (num, last_index) {
                    (Some(i), None) if i > 1 => problems.push(format!("line {ln}: first index {i}")),
                    (Some(i), Some(p)) if i != p + 1 => problems.push(format!("line {ln}: index {i} after {p}")),
                    (None, _) => problems.push(format!("line {ln}: bad INDEX")),
                    _ => {}
                }
                if !file_has_index && time != "00:00:00" {
                    problems.push(format!("line {ln}: first INDEX of FILE not at 00:00:00"));
                }
                file_has_index = true;
                last_index = num;
            }
            _ => {}
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gaps::TrackIndices;
    use crate::toc::TocTrack;

    fn model() -> (Toc, DiscLayout) {
        let toc = Toc::new(
            vec![TocTrack::audio(1, 33), TocTrack::audio(2, 300), TocTrack::audio(3, 520)],
            1000,
        )
        .unwrap();
        let tr = |track, pregap_start, index1, extra: Vec<(u8, i32)>, isrc: Option<&str>| TrackIndices {
            track,
            pregap_start,
            index1,
            extra,
            isrc: isrc.map(String::from),
            pre_emphasis: false,
        };
        let layout = DiscLayout {
            tracks: vec![
                tr(1, Some(0), 33, vec![], None),
                tr(2, Some(150), 300, vec![], Some("USRC17607839")),
                tr(3, None, 520, vec![(2, 600)], None),
            ],
            mcn: Some("0724384260927".into()),
            gaps_detected: true,
        };
        (toc, layout)
    }

    fn names() -> BTreeMap<u8, String> {
        (1..=3).map(|n| (n, format!("{n:02}.flac"))).collect()
    }

    fn lines(s: &str) -> Vec<&str> {
        s.lines().map(|l| l.trim()).collect()
    }

    #[test]
    fn single_file() {
        let (toc, layout) = model();
        let cue = render(&toc, &layout, &CueText::default(), CueStyle::SingleFile, &CueFiles::Single("img.flac".into()));
        assert_eq!(
            lines(&cue),
            vec![
                "CATALOG 0724384260927",
                "FILE \"img.flac\" WAVE",
                "TRACK 01 AUDIO",
                "INDEX 00 00:00:00",
                "INDEX 01 00:00:33",
                "TRACK 02 AUDIO",
                "ISRC USRC17607839",
                "INDEX 00 00:02:00",
                "INDEX 01 00:04:00",
                "TRACK 03 AUDIO",
                "INDEX 01 00:06:70",
                "INDEX 02 00:08:00",
            ]
        );
        assert!(check(&cue).is_empty(), "{:?}", check(&cue));
        assert_eq!(file_extent(&toc, &layout, CueStyle::SingleFile, 2), Some((0, 1000)));
    }

    #[test]
    fn appended_to_previous() {
        let (toc, layout) = model();
        let style = CueStyle::MultiFile(GapHandling::AppendedToPrevious);
        let cue = render(&toc, &layout, &CueText::default(), style, &CueFiles::PerTrack { names: names(), htoa: None });
        assert_eq!(
            lines(&cue),
            vec![
                "CATALOG 0724384260927",
                "FILE \"01.flac\" WAVE",
                "TRACK 01 AUDIO",
                "PREGAP 00:00:33",
                "INDEX 01 00:00:00",
                "TRACK 02 AUDIO",
                "ISRC USRC17607839",
                "INDEX 00 00:01:42",
                "FILE \"02.flac\" WAVE",
                "INDEX 01 00:00:00",
                "FILE \"03.flac\" WAVE",
                "TRACK 03 AUDIO",
                "INDEX 01 00:00:00",
                "INDEX 02 00:01:05",
            ]
        );
        assert!(check(&cue).is_empty(), "{:?}", check(&cue));
        assert_eq!(file_extent(&toc, &layout, style, 1), Some((33, 300)));
        // With a separate HTOA file.
        let cue = render(
            &toc,
            &layout,
            &CueText::default(),
            style,
            &CueFiles::PerTrack { names: names(), htoa: Some("00.flac".into()) },
        );
        assert!(cue.contains("FILE \"00.flac\" WAVE\r\n  TRACK 01 AUDIO\r\n    INDEX 00 00:00:00\r\nFILE \"01.flac\" WAVE\r\n    INDEX 01 00:00:00"));
        assert!(check(&cue).is_empty());
    }

    #[test]
    fn appended_to_next_and_left_out() {
        let (toc, layout) = model();
        let style = CueStyle::MultiFile(GapHandling::AppendedToNext);
        let cue = render(&toc, &layout, &CueText::default(), style, &CueFiles::PerTrack { names: names(), htoa: None });
        assert!(cue.contains("FILE \"02.flac\" WAVE\r\n  TRACK 02 AUDIO\r\n    ISRC USRC17607839\r\n    INDEX 00 00:00:00\r\n    INDEX 01 00:02:00"));
        assert!(cue.contains("TRACK 01 AUDIO\r\n    INDEX 00 00:00:00\r\n    INDEX 01 00:00:33"));
        assert!(check(&cue).is_empty());
        assert_eq!(file_extent(&toc, &layout, style, 1), Some((0, 150)));
        assert_eq!(file_extent(&toc, &layout, style, 2), Some((150, 520)));

        let style = CueStyle::MultiFile(GapHandling::LeftOut);
        let cue = render(&toc, &layout, &CueText::default(), style, &CueFiles::PerTrack { names: names(), htoa: None });
        assert!(cue.contains("TRACK 02 AUDIO\r\n    ISRC USRC17607839\r\n    PREGAP 00:02:00\r\n    INDEX 01 00:00:00"));
        assert!(check(&cue).is_empty());
        assert_eq!(file_extent(&toc, &layout, style, 1), Some((33, 150)));
    }

    #[test]
    fn header_text_and_checker() {
        let (toc, layout) = model();
        let mut text = CueText {
            title: Some("Al \"bum\"".into()),
            performer: Some("Art".into()),
            genre: Some("Rock".into()),
            date: Some("1999".into()),
            disc_id: Some("1a2b3c4d".into()),
            ..Default::default()
        };
        text.tracks.insert(1, CueTrackText { title: Some("One".into()), ..Default::default() });
        let cue = render(&toc, &layout, &text, CueStyle::SingleFile, &CueFiles::Single("x.wav".into()));
        assert!(cue.starts_with("REM GENRE \"Rock\"\r\nREM DATE 1999\r\nREM DISCID 1a2b3c4d\r\nCATALOG"));
        assert!(cue.contains("TITLE \"Al 'bum'\""));
        assert!(cue.contains("    TITLE \"One\""));

        let bad = "FILE \"a\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:10\n    INDEX 03 00:01:00\n    PREGAP 00:02:00\nISRC X";
        assert_eq!(check(bad).len(), 3);
    }
}
