//! Read and write tags, technical info and embedded artwork (via `lofty`).
//!
//! * [`read`] — everything Lime stores about a file ([`TrackMeta`]).
//! * [`write`] / [`write_batch`] — field edits ([`TagEdit`]), written through
//!   a temporary copy that is verified before it replaces the original.
//! * [`read_front_cover`], [`set_front_cover`], [`remove_front_cover`],
//!   [`extract_front_cover`] — embedded artwork.
#![forbid(unsafe_code)]

use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::prelude::{Accessor, ItemKey};
use lofty::tag::{ItemValue, Tag};
use std::path::Path;

mod art;
mod native;
mod write;

#[cfg(feature = "fixtures")]
pub mod fixtures;
#[cfg(all(test, not(feature = "fixtures")))]
mod fixtures;

pub use art::{extract_front_cover, read_front_cover, read_pictures, remove_front_cover, set_front_cover, sniff_mime, Artwork};
pub use write::{write, write_batch, write_with, BatchResult, Id3Version, TagEdit, WriteOptions};

/// Bump when the way tags are interpreted changes, so libraries get one
/// full re-read on the next scan.
///
/// 3: added comment, lyrics, grouping, bpm, rating, sort composer and
///    MusicBrainz ids; APE cover art counts towards `has_artwork`.
pub const READER_VERSION: i64 = 3;

/// Extensions the scanner considers audio.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "m4a", "m4b", "mp4", "aac", "flac", "ogg", "oga", "opus", "wav", "aif", "aiff", "ape", "wv", "mpc", "spx",
];

pub fn is_audio_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Read(#[from] lofty::error::LoftyError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported file type: {0}")]
    Unsupported(String),
    /// The rewritten file did not read back as expected; the original was
    /// left untouched.
    #[error("verification failed after writing: {0}")]
    Verify(String),
    #[error("image: {0}")]
    Image(String),
}

/// Everything Lime stores about a file's content.
///
/// New fields are always added with a neutral `Default`, so struct-update
/// syntax (`..Default::default()`) in dependants keeps compiling.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackMeta {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub composer: Option<String>,
    pub genre: Option<String>,
    pub year: Option<u32>,
    pub track_no: Option<u16>,
    pub track_total: Option<u16>,
    pub disc_no: Option<u16>,
    pub disc_total: Option<u16>,
    pub compilation: bool,
    pub sort_title: Option<String>,
    pub sort_artist: Option<String>,
    pub sort_album_artist: Option<String>,
    pub sort_album: Option<String>,
    pub duration_ms: u64,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub bit_depth: Option<u8>,
    pub codec: String,
    pub rg_track_gain: Option<f32>,
    pub rg_track_peak: Option<f32>,
    pub rg_album_gain: Option<f32>,
    pub rg_album_peak: Option<f32>,
    pub has_artwork: bool,
    // ---- since READER_VERSION 3 ----
    pub sort_composer: Option<String>,
    pub comment: Option<String>,
    pub lyrics: Option<String>,
    pub grouping: Option<String>,
    pub bpm: Option<u16>,
    /// User rating 0–100 (20 per star) as stored in the file; `None` when
    /// absent or zero. ID3 POPM is mapped from the Windows Media Player
    /// byte scale, so it reads back in whole stars.
    pub rating: Option<u8>,
    pub musicbrainz: MusicBrainzIds,
}

/// MusicBrainz identifiers (UUID strings) found in the tags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicBrainzIds {
    pub recording: Option<String>,
    pub release_track: Option<String>,
    pub release: Option<String>,
    pub release_group: Option<String>,
    pub artist: Option<String>,
    pub release_artist: Option<String>,
    pub work: Option<String>,
}

pub fn read(path: &Path) -> Result<TrackMeta, Error> {
    use lofty::config::{ParseOptions, ParsingMode};
    // Default parsing first; if a malformed tag makes that fail, retry in
    // relaxed mode, which drops the invalid fields instead of the whole file.
    let (file, popm) = match open_tagged(path, ParseOptions::new()) {
        Ok(f) => f,
        Err(_) => match open_tagged(path, ParseOptions::new().parsing_mode(ParsingMode::Relaxed)) {
            Ok(f) => f,
            // Tags unusable: read only the audio properties and take
            // track/title/artist from the file name.
            Err(_) => {
                let f = lofty::probe::Probe::open(path)?
                    .options(ParseOptions::new().read_tags(false))
                    .guess_file_type()?
                    .read()?;
                let mut m = props_meta(&f);
                fill_from_filename(&mut m, path);
                return Ok(m);
            }
        },
    };
    let mut m = props_meta(&file);
    if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
        fill_from_tag(&mut m, tag);
    }
    if popm.is_some() {
        m.rating = popm.filter(|r| *r > 0);
    }
    m.has_artwork = file.tags().iter().any(|t| !t.pictures().is_empty() || art::ape_cover_items(t).next().is_some());
    if m.title.is_none() || m.artist.is_none() || m.track_no.is_none() {
        let mut guess = TrackMeta::default();
        fill_from_filename(&mut guess, path);
        m.title = m.title.or(guess.title);
        m.artist = m.artist.or(guess.artist);
        m.track_no = m.track_no.or(guess.track_no);
    }
    Ok(m)
}

/// Parse the file once. For ID3v2-tagged formats the POPM rating is taken
/// from the native tag before the generic conversion (which drops POPM).
fn open_tagged(path: &Path, opts: lofty::config::ParseOptions) -> Result<(TaggedFile, Option<u8>), Error> {
    let probe = lofty::probe::Probe::open(path)?.options(opts).guess_file_type()?;
    let ft = probe.file_type();
    let has_id3 = matches!(ft, Some(FileType::Mpeg | FileType::Wav | FileType::Aiff | FileType::Aac));
    if !has_id3 {
        return Ok((probe.read()?, None));
    }
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    macro_rules! via {
        ($t:ty) => {{
            let file = <$t>::read_from(&mut f, opts)?;
            let r = file.id3v2().and_then(native::popm_rating);
            (TaggedFile::from(file), r)
        }};
    }
    Ok(match ft {
        Some(FileType::Mpeg) => via!(lofty::mpeg::MpegFile),
        Some(FileType::Wav) => via!(lofty::iff::wav::WavFile),
        Some(FileType::Aiff) => via!(lofty::iff::aiff::AiffFile),
        _ => via!(lofty::aac::AacFile),
    })
}

fn props_meta(f: &TaggedFile) -> TrackMeta {
    let props = f.properties();
    TrackMeta {
        duration_ms: props.duration().as_millis() as u64,
        bitrate_kbps: props.audio_bitrate().or(props.overall_bitrate()),
        sample_rate: props.sample_rate(),
        channels: props.channels(),
        bit_depth: props.bit_depth(),
        codec: codec_name(f.file_type()),
        ..Default::default()
    }
}

fn s(tag: &Tag, key: &ItemKey) -> Option<String> {
    tag.get_string(key).map(str::trim).filter(|v| !v.is_empty()).map(String::from)
}

/// Text value by item key, falling back to a free-form key (matched
/// case-insensitively) for formats where lofty has no mapping.
pub(crate) fn s_or(tag: &Tag, key: &ItemKey, free: &str) -> Option<String> {
    s(tag, key).or_else(|| {
        tag.items()
            .find(|i| matches!(i.key(), ItemKey::Unknown(k) if k.eq_ignore_ascii_case(free)))
            .and_then(|i| match i.value() {
                ItemValue::Text(t) => Some(t.trim().to_string()).filter(|v| !v.is_empty()),
                _ => None,
            })
    })
}

fn fill_from_tag(m: &mut TrackMeta, tag: &Tag) {
    let clean = |v: Option<std::borrow::Cow<'_, str>>| v.map(|c| c.trim().to_string()).filter(|v| !v.is_empty());
    m.title = clean(tag.title());
    m.artist = clean(tag.artist());
    m.album = clean(tag.album());
    m.genre = clean(tag.genre());
    m.album_artist = s(tag, &ItemKey::AlbumArtist);
    m.composer = s(tag, &ItemKey::Composer);
    m.year = tag.year().filter(|y| *y > 0).or_else(|| {
        s(tag, &ItemKey::RecordingDate).and_then(|d| d.get(..4).and_then(|y| y.parse().ok()))
    });
    let u16c = |v: Option<u32>| v.filter(|n| *n > 0).map(|n| n.min(u16::MAX as u32) as u16);
    m.track_no = u16c(tag.track());
    m.track_total = u16c(tag.track_total());
    m.disc_no = u16c(tag.disk());
    m.disc_total = u16c(tag.disk_total());
    m.compilation = s(tag, &ItemKey::FlagCompilation).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    m.sort_title = s_or(tag, &ItemKey::TrackTitleSortOrder, "TITLESORT");
    m.sort_artist = s_or(tag, &ItemKey::TrackArtistSortOrder, "ARTISTSORT");
    m.sort_album_artist = s_or(tag, &ItemKey::AlbumArtistSortOrder, "ALBUMARTISTSORT");
    m.sort_album = s_or(tag, &ItemKey::AlbumTitleSortOrder, "ALBUMSORT");
    m.sort_composer = s_or(tag, &ItemKey::ComposerSortOrder, "COMPOSERSORT");
    m.rg_track_gain = s(tag, &ItemKey::ReplayGainTrackGain).and_then(|v| parse_db(&v));
    m.rg_track_peak = s(tag, &ItemKey::ReplayGainTrackPeak).and_then(|v| v.trim().parse().ok());
    m.rg_album_gain = s(tag, &ItemKey::ReplayGainAlbumGain).and_then(|v| parse_db(&v));
    m.rg_album_peak = s(tag, &ItemKey::ReplayGainAlbumPeak).and_then(|v| v.trim().parse().ok());
    m.comment = s_or(tag, &ItemKey::Comment, "COMMENT");
    m.lyrics = s_or(tag, &ItemKey::Lyrics, "LYRICS");
    m.grouping = s_or(tag, &ItemKey::ContentGroup, "GROUPING");
    m.bpm = s(tag, &ItemKey::IntegerBpm)
        .or_else(|| s_or(tag, &ItemKey::Bpm, "BPM"))
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|b| *b > 0.0 && *b < 65535.0)
        .map(|b| b.round() as u16);
    m.rating = s_or(tag, &ItemKey::Popularimeter, "RATING")
        .and_then(|v| parse_rating_text(&v))
        .or_else(|| s_or(tag, &ItemKey::Unknown("FMPS_RATING".into()), "FMPS_RATING").and_then(|v| {
            v.trim().parse::<f32>().ok().filter(|f| (0.0..=1.0).contains(f)).map(|f| (f * 100.0).round() as u8)
        }))
        .filter(|r| *r > 0);
    m.musicbrainz = MusicBrainzIds {
        recording: s(tag, &ItemKey::MusicBrainzRecordingId),
        release_track: s(tag, &ItemKey::MusicBrainzTrackId),
        release: s(tag, &ItemKey::MusicBrainzReleaseId),
        release_group: s(tag, &ItemKey::MusicBrainzReleaseGroupId),
        artist: s(tag, &ItemKey::MusicBrainzArtistId),
        release_artist: s(tag, &ItemKey::MusicBrainzReleaseArtistId),
        work: s(tag, &ItemKey::MusicBrainzWorkId),
    };
}

/// Text rating → 0–100. Lime writes 0–100; a bare 1–5 is taken as stars.
fn parse_rating_text(v: &str) -> Option<u8> {
    let n: f32 = v.trim().parse().ok()?;
    if !(0.0..=100.0).contains(&n) {
        return None;
    }
    let n = if n <= 5.0 && n.fract() == 0.0 { n * 20.0 } else { n };
    Some(n.round() as u8)
}

/// Guess track number, title and artist from names like
/// "03 - Title - Artist" or "03 Title".
pub fn fill_from_filename(m: &mut TrackMeta, path: &Path) {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { return };
    let digits: String = stem.chars().take_while(|c| c.is_ascii_digit()).collect();
    let mut rest = stem[digits.len()..].trim_start_matches([' ', '.', '-', '_']).trim();
    if !digits.is_empty() && digits.len() <= 3 {
        m.track_no = digits.parse().ok().filter(|n: &u16| *n > 0);
    } else {
        rest = stem.trim();
    }
    let mut parts = rest.split(" - ").map(str::trim).filter(|p| !p.is_empty());
    m.title = parts.next().map(String::from);
    m.artist = parts.next().map(String::from);
}

/// "-6.52 dB" → -6.52
fn parse_db(v: &str) -> Option<f32> {
    v.trim().trim_end_matches(|c: char| c.is_alphabetic() || c.is_whitespace()).parse().ok()
}

fn codec_name(t: FileType) -> String {
    use lofty::file::FileType as F;
    match t {
        F::Aac => "AAC",
        F::Aiff => "AIFF",
        F::Ape => "APE",
        F::Flac => "FLAC",
        F::Mpeg => "MP3",
        F::Mp4 => "AAC/ALAC",
        F::Mpc => "Musepack",
        F::Opus => "Opus",
        F::Vorbis => "Vorbis",
        F::Speex => "Speex",
        F::Wav => "WAV",
        F::WavPack => "WavPack",
        _ => "Unknown",
    }
    .to_string()
}

#[cfg(test)]
mod tests;
