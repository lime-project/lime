//! Tag writing.
//!
//! Every write goes to a temporary copy next to the file; the copy is
//! re-read and checked (audio properties unchanged, edited fields read back)
//! and only then renamed over the original. A failed write never leaves the
//! original half-modified.

use crate::art::{self, Artwork};
use crate::native::{self, Native};
use crate::{Error, TrackMeta};
use lofty::config::WriteOptions as LoftyWriteOptions;
use lofty::id3::v2::Id3v2Version;
use lofty::prelude::{Accessor, ItemKey, MergeTag, SplitTag};
use lofty::tag::{Tag, TagType};
use std::path::{Path, PathBuf};

/// A set of field changes. Every field is `Option<Option<T>>`:
/// `None` = leave as is, `Some(None)` = remove, `Some(Some(v))` = set.
/// Setting an empty/whitespace string is the same as removing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagEdit {
    pub title: Option<Option<String>>,
    pub artist: Option<Option<String>>,
    pub album_artist: Option<Option<String>>,
    pub album: Option<Option<String>>,
    pub composer: Option<Option<String>>,
    pub genre: Option<Option<String>>,
    pub year: Option<Option<u32>>,
    pub track_no: Option<Option<u16>>,
    pub track_total: Option<Option<u16>>,
    pub disc_no: Option<Option<u16>>,
    pub disc_total: Option<Option<u16>>,
    /// `Some(false)` removes the flag.
    pub compilation: Option<bool>,
    pub sort_title: Option<Option<String>>,
    pub sort_artist: Option<Option<String>>,
    pub sort_album_artist: Option<Option<String>>,
    pub sort_album: Option<Option<String>>,
    pub sort_composer: Option<Option<String>>,
    pub comment: Option<Option<String>>,
    pub lyrics: Option<Option<String>>,
    pub grouping: Option<Option<String>>,
    pub bpm: Option<Option<u16>>,
    /// 0–100. ID3v2: POPM (Windows Media Player scale, whole stars);
    /// Vorbis `RATING`, MP4 `rate`, APE `RATING`: the 0–100 value as text.
    /// `Some(Some(0))` is the same as removing.
    pub rating: Option<Option<u8>>,
    /// dB, written as `"-6.52 dB"`.
    pub rg_track_gain: Option<Option<f32>>,
    pub rg_track_peak: Option<Option<f32>>,
    pub rg_album_gain: Option<Option<f32>>,
    pub rg_album_peak: Option<Option<f32>>,
    /// Front cover: set/replace (`Some(Some)`) or remove (`Some(None)`).
    /// MP4 has no picture types: setting replaces all `covr` images and
    /// removing removes them all.
    pub front_cover: Option<Option<Artwork>>,
}

impl TagEdit {
    pub fn is_empty(&self) -> bool {
        *self == TagEdit::default()
    }
}

/// ID3v2 version for MP3/WAV/AIFF/AAC.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Id3Version {
    /// v2.3 if the existing tag is v2.3 (or older), else v2.4.
    #[default]
    Preserve,
    V23,
    V24,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOptions {
    pub id3_version: Id3Version,
    /// Re-read the temporary copy and compare before replacing the original.
    pub verify: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        WriteOptions { id3_version: Id3Version::Preserve, verify: true }
    }
}

/// Apply `edit` to the file at `path` with default options.
pub fn write(path: &Path, edit: &TagEdit) -> Result<(), Error> {
    write_with(path, edit, &WriteOptions::default())
}

/// Result of one file of [`write_batch`].
#[derive(Debug)]
pub struct BatchResult {
    pub path: PathBuf,
    pub result: Result<(), Error>,
}

/// Write many files; one failure doesn't stop the rest.
pub fn write_batch<'a, I>(jobs: I, opts: &WriteOptions) -> Vec<BatchResult>
where
    I: IntoIterator<Item = (&'a Path, &'a TagEdit)>,
{
    jobs.into_iter()
        .map(|(p, e)| BatchResult { path: p.to_path_buf(), result: write_with(p, e, opts) })
        .collect()
}

pub fn write_with(path: &Path, edit: &TagEdit, opts: &WriteOptions) -> Result<(), Error> {
    if edit.is_empty() {
        return Ok(());
    }
    if let Some(Some(a)) = &edit.front_cover {
        if a.data.is_empty() {
            return Err(Error::Image("empty image".into()));
        }
    }
    if std::fs::metadata(path)?.permissions().readonly() {
        return Err(Error::Io(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "file is read-only")));
    }
    let before = if opts.verify { Some(audio_props(path)?) } else { None };
    let tmp = temp_path(path);
    let res = (|| {
        std::fs::copy(path, &tmp)?;
        let mut native = native::load(&tmp)?;
        let v3 = matches!(native, Native::Id3(_))
            && match opts.id3_version {
                Id3Version::V23 => true,
                Id3Version::V24 => false,
                Id3Version::Preserve => {
                    matches!(native::original_id3_version(&native), Some(Id3v2Version::V2 | Id3v2Version::V3))
                }
            };
        native = apply(native, edit)?;
        let mut lo = LoftyWriteOptions::default();
        let lo = lo.use_id3v23(v3).respect_read_only(false);
        native.save(&tmp, lo)?;
        if let Some(before) = &before {
            verify(&tmp, before, edit, v3)?;
        }
        replace_file(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// `dir\.name.ext.lime-tmp` — same directory, so the final rename is a
/// same-volume replace; the extension is not an audio one, so a scanner
/// never picks up a leftover temp file (formats are detected by content).
fn temp_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.lime-tmp"))
}

/// `std::fs::rename` replaces an existing file (MoveFileEx with
/// REPLACE_EXISTING on Windows).
fn replace_file(tmp: &Path, dest: &Path) -> Result<(), Error> {
    std::fs::rename(tmp, dest)?;
    Ok(())
}

#[derive(Debug, PartialEq)]
struct AudioProps {
    duration_ms: u64,
    sample_rate: Option<u32>,
    channels: Option<u8>,
    bit_depth: Option<u8>,
}

fn audio_props(path: &Path) -> Result<AudioProps, Error> {
    use lofty::config::ParseOptions;
    use lofty::file::AudioFile;
    let f = lofty::probe::Probe::open(path)?.options(ParseOptions::new().read_tags(false)).guess_file_type()?.read()?;
    let p = f.properties();
    Ok(AudioProps {
        duration_ms: p.duration().as_millis() as u64,
        sample_rate: p.sample_rate(),
        channels: p.channels(),
        bit_depth: p.bit_depth(),
    })
}

fn verify(tmp: &Path, before: &AudioProps, e: &TagEdit, id3v23: bool) -> Result<(), Error> {
    let after = audio_props(tmp)?;
    if after != *before {
        return Err(Error::Verify(format!("audio properties changed: {before:?} → {after:?}")));
    }
    let m = crate::read(tmp)?;
    let fail = |what: &str| Err(Error::Verify(format!("{what} did not read back")));
    let text = |want: &Option<Option<String>>, got: &Option<String>| match want {
        Some(Some(v)) if !v.trim().is_empty() => got.as_deref() == Some(v.trim()),
        _ => true,
    };
    let checks: [(&str, bool); 17] = [
        ("title", text(&e.title, &m.title)),
        ("artist", text(&e.artist, &m.artist)),
        ("album artist", text(&e.album_artist, &m.album_artist)),
        ("album", text(&e.album, &m.album)),
        ("composer", text(&e.composer, &m.composer)),
        ("genre", text(&e.genre, &m.genre)),
        // ID3v2.3 has no TSOT/TSOP/TSOA; lofty drops them when writing 2.3.
        ("sort title", id3v23 || text(&e.sort_title, &m.sort_title)),
        ("sort artist", id3v23 || text(&e.sort_artist, &m.sort_artist)),
        ("sort album artist", text(&e.sort_album_artist, &m.sort_album_artist)),
        ("sort album", id3v23 || text(&e.sort_album, &m.sort_album)),
        ("sort composer", text(&e.sort_composer, &m.sort_composer)),
        ("comment", text(&e.comment, &m.comment)),
        ("grouping", text(&e.grouping, &m.grouping)),
        ("lyrics", text(&e.lyrics.clone().map(|l| l.map(|s| s.trim().to_string())), &m.lyrics)),
        ("compilation", e.compilation.is_none_or(|c| c == m.compilation)),
        ("rating", match e.rating {
            Some(Some(r)) if r > 0 => m.rating.is_some_and(|got| got.abs_diff(r) <= 10),
            Some(_) => m.rating.is_none(),
            None => true,
        }),
        ("artwork", match &e.front_cover {
            Some(Some(_)) => m.has_artwork,
            _ => true,
        }),
    ];
    for (what, ok) in checks {
        if !ok {
            return fail(what);
        }
    }
    let num = |want: Option<Option<u16>>, got: Option<u16>| match want {
        Some(Some(v)) if v > 0 => got == Some(v),
        _ => true,
    };
    let nums = [
        ("track", num(e.track_no, m.track_no)),
        ("track total", num(e.track_total, m.track_total)),
        ("disc", num(e.disc_no, m.disc_no)),
        ("disc total", num(e.disc_total, m.disc_total)),
        ("bpm", num(e.bpm, m.bpm)),
        ("year", match e.year {
            Some(Some(y)) if y > 0 => m.year == Some(y),
            _ => true,
        }),
    ];
    for (what, ok) in nums {
        if !ok {
            return fail(what);
        }
    }
    let float = |want: Option<Option<f32>>, got: Option<f32>| match want {
        Some(Some(v)) => got.is_some_and(|g| (g - v).abs() < 0.006),
        Some(None) => got.is_none(),
        None => true,
    };
    let fl = [
        ("replaygain track gain", float(e.rg_track_gain, m.rg_track_gain)),
        ("replaygain track peak", float(e.rg_track_peak, m.rg_track_peak)),
        ("replaygain album gain", float(e.rg_album_gain, m.rg_album_gain)),
        ("replaygain album peak", float(e.rg_album_peak, m.rg_album_peak)),
    ];
    for (what, ok) in fl {
        if !ok {
            return fail(what);
        }
    }
    Ok(())
}

/// Apply an edit to a native tag.
pub(crate) fn apply(native: Native, e: &TagEdit) -> Result<Native, Error> {
    let tt = native.tag_type();
    Ok(match native {
        Native::Id3(t) => {
            let (rem, mut g) = t.split_tag();
            apply_generic(&mut g, e, tt);
            art::apply_generic_front(&mut g, &e.front_cover, false);
            let mut t = rem.merge_tag(g);
            if let Some(r) = e.rating {
                native::set_popm(&mut t, r);
            }
            Native::Id3(t)
        }
        Native::Ilst(t) => {
            let (rem, mut g) = t.split_tag();
            apply_generic(&mut g, e, tt);
            set_rating_text(&mut g, e.rating, tt);
            art::apply_generic_front(&mut g, &e.front_cover, true);
            Native::Ilst(rem.merge_tag(g))
        }
        Native::Vorbis(mut vc) => {
            use lofty::ogg::OggPictureStorage;
            // Pictures bypass split/merge (merge drops images lofty can't
            // measure); keep them with their stored info.
            let mut pics: Vec<_> = vc.pictures().to_vec();
            while !vc.pictures().is_empty() {
                vc.remove_picture(0);
            }
            let (rem, mut g) = vc.split_tag();
            apply_generic(&mut g, e, tt);
            set_rating_text(&mut g, e.rating, tt);
            let mut vc = rem.merge_tag(g);
            art::apply_vorbis_front(&mut pics, &e.front_cover);
            for (p, i) in pics {
                vc.insert_picture(p, Some(i))?;
            }
            Native::Vorbis(vc)
        }
        Native::Ape(t) => {
            let (rem, mut g) = t.split_tag();
            apply_generic(&mut g, e, tt);
            set_rating_text(&mut g, e.rating, tt);
            if e.front_cover.is_some() {
                art::remove_ape_front_generic(&mut g);
            }
            // lofty's APE merge drops free-form items; carry them (existing
            // ones and ours) across natively.
            let mut free = Vec::new();
            g.retain(|i| {
                if let ItemKey::Unknown(k) = i.key() {
                    free.push((k.clone(), i.value().clone()));
                    false
                } else {
                    true
                }
            });
            let mut t = rem.merge_tag(g);
            for (k, v) in free {
                if let Ok(item) = lofty::ape::ApeItem::new(k, v) {
                    t.insert(item);
                }
            }
            if let Some(Some(a)) = &e.front_cover {
                art::insert_ape_front(&mut t, a)?;
            }
            Native::Ape(t)
        }
    })
}

/// `k` if the format has a mapping for it, else a free-form key.
fn key_or(tt: TagType, k: ItemKey, free: &str) -> ItemKey {
    if k.map_key(tt, false).is_some() {
        k
    } else {
        ItemKey::Unknown(free.to_string())
    }
}

/// Insert text; free-form keys bypass lofty's mapping check (they are
/// written verbatim by the formats that allow arbitrary keys).
fn put(g: &mut Tag, key: ItemKey, text: String) {
    if matches!(key, ItemKey::Unknown(_)) {
        g.insert_unchecked(lofty::tag::TagItem::new(key, lofty::tag::ItemValue::Text(text)));
    } else {
        g.insert_text(key, text);
    }
}

fn remove_free(g: &mut Tag, free: &str) {
    g.retain(|i| !matches!(i.key(), ItemKey::Unknown(k) if k.eq_ignore_ascii_case(free)));
}

fn set_text(g: &mut Tag, key: ItemKey, v: &Option<Option<String>>) {
    let Some(v) = v else { return };
    g.remove_key(&key);
    if let ItemKey::Unknown(free) = &key {
        remove_free(g, free);
    }
    if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        put(g, key, v.to_string());
    }
}

fn set_num<T: ToString + Copy + PartialEq + Default>(g: &mut Tag, key: ItemKey, v: Option<Option<T>>, fmt: impl Fn(T) -> String) {
    let Some(v) = v else { return };
    g.remove_key(&key);
    if let ItemKey::Unknown(free) = &key {
        remove_free(g, free);
    }
    if let Some(v) = v.filter(|v| *v != T::default()) {
        put(g, key, fmt(v));
    }
}

fn set_rating_text(g: &mut Tag, r: Option<Option<u8>>, tt: TagType) {
    let key = key_or(tt, ItemKey::Popularimeter, "RATING");
    set_num(g, key, r.map(|r| r.map(|r| r.min(100))), |r| r.to_string());
}

fn apply_generic(g: &mut Tag, e: &TagEdit, tt: TagType) {
    set_text(g, ItemKey::TrackTitle, &e.title);
    set_text(g, ItemKey::TrackArtist, &e.artist);
    set_text(g, ItemKey::AlbumArtist, &e.album_artist);
    set_text(g, ItemKey::AlbumTitle, &e.album);
    set_text(g, ItemKey::Composer, &e.composer);
    set_text(g, ItemKey::Genre, &e.genre);
    set_text(g, key_or(tt, ItemKey::TrackTitleSortOrder, "TITLESORT"), &e.sort_title);
    set_text(g, key_or(tt, ItemKey::TrackArtistSortOrder, "ARTISTSORT"), &e.sort_artist);
    set_text(g, key_or(tt, ItemKey::AlbumArtistSortOrder, "ALBUMARTISTSORT"), &e.sort_album_artist);
    set_text(g, key_or(tt, ItemKey::AlbumTitleSortOrder, "ALBUMSORT"), &e.sort_album);
    set_text(g, key_or(tt, ItemKey::ComposerSortOrder, "COMPOSERSORT"), &e.sort_composer);
    set_text(g, key_or(tt, ItemKey::Comment, "COMMENT"), &e.comment);
    set_text(g, key_or(tt, ItemKey::Lyrics, "LYRICS"), &e.lyrics);
    set_text(g, key_or(tt, ItemKey::ContentGroup, "GROUPING"), &e.grouping);

    if let Some(y) = e.year {
        set_year(g, y.filter(|y| *y > 0), tt);
    }
    if let Some(v) = e.track_no {
        g.remove_track();
        if let Some(v) = v.filter(|v| *v > 0) {
            g.set_track(v.into());
        }
    }
    if let Some(v) = e.track_total {
        g.remove_track_total();
        if let Some(v) = v.filter(|v| *v > 0) {
            g.set_track_total(v.into());
        }
    }
    if let Some(v) = e.disc_no {
        g.remove_disk();
        if let Some(v) = v.filter(|v| *v > 0) {
            g.set_disk(v.into());
        }
    }
    if let Some(v) = e.disc_total {
        g.remove_disk_total();
        if let Some(v) = v.filter(|v| *v > 0) {
            g.set_disk_total(v.into());
        }
    }
    if let Some(c) = e.compilation {
        g.remove_key(&ItemKey::FlagCompilation);
        if c {
            g.insert_text(ItemKey::FlagCompilation, "1".into());
        }
    }
    if e.bpm.is_some() {
        // Integer BPM where the format has a dedicated field (TBPM, tmpo).
        let key = if ItemKey::IntegerBpm.map_key(tt, false).is_some() {
            g.remove_key(&ItemKey::Bpm);
            ItemKey::IntegerBpm
        } else {
            key_or(tt, ItemKey::Bpm, "BPM")
        };
        set_num(g, key, e.bpm, |b| b.to_string());
    }
    let gain = |v: f32| format!("{v:+.2} dB");
    let peak = |v: f32| format!("{v:.6}");
    set_num(g, ItemKey::ReplayGainTrackGain, e.rg_track_gain, gain);
    set_num(g, ItemKey::ReplayGainTrackPeak, e.rg_track_peak, peak);
    set_num(g, ItemKey::ReplayGainAlbumGain, e.rg_album_gain, gain);
    set_num(g, ItemKey::ReplayGainAlbumPeak, e.rg_album_peak, peak);
    // A gain of exactly 0.00 dB is a valid value; set_num treats default as
    // "remove", so put it back explicitly.
    for (v, k) in [
        (e.rg_track_gain, ItemKey::ReplayGainTrackGain),
        (e.rg_album_gain, ItemKey::ReplayGainAlbumGain),
    ] {
        if v == Some(Some(0.0)) {
            g.insert_text(k, gain(0.0));
        }
    }
}

/// Year: keep an existing full date's month/day when only the year changes.
fn set_year(g: &mut Tag, y: Option<u32>, tt: TagType) {
    let existing = g.get_string(&ItemKey::RecordingDate).map(str::to_string);
    g.remove_key(&ItemKey::Year);
    g.remove_key(&ItemKey::RecordingDate);
    let Some(y) = y else { return };
    let date = match existing {
        Some(d) if d.len() > 4 && d.as_bytes()[..4].iter().all(u8::is_ascii_digit) => format!("{y:04}{}", &d[4..]),
        _ => format!("{y:04}"),
    };
    if ItemKey::RecordingDate.map_key(tt, false).is_some() {
        g.insert_text(ItemKey::RecordingDate, date);
    } else {
        g.insert_text(ItemKey::Year, y.to_string());
    }
}

impl From<&TrackMeta> for TagEdit {
    /// An edit that sets every editable field to the given values
    /// (absent values are removed). Artwork is left alone.
    fn from(m: &TrackMeta) -> Self {
        TagEdit {
            title: Some(m.title.clone()),
            artist: Some(m.artist.clone()),
            album_artist: Some(m.album_artist.clone()),
            album: Some(m.album.clone()),
            composer: Some(m.composer.clone()),
            genre: Some(m.genre.clone()),
            year: Some(m.year),
            track_no: Some(m.track_no),
            track_total: Some(m.track_total),
            disc_no: Some(m.disc_no),
            disc_total: Some(m.disc_total),
            compilation: Some(m.compilation),
            sort_title: Some(m.sort_title.clone()),
            sort_artist: Some(m.sort_artist.clone()),
            sort_album_artist: Some(m.sort_album_artist.clone()),
            sort_album: Some(m.sort_album.clone()),
            sort_composer: Some(m.sort_composer.clone()),
            comment: Some(m.comment.clone()),
            lyrics: Some(m.lyrics.clone()),
            grouping: Some(m.grouping.clone()),
            bpm: Some(m.bpm),
            rating: Some(m.rating),
            rg_track_gain: Some(m.rg_track_gain),
            rg_track_peak: Some(m.rg_track_peak),
            rg_album_gain: Some(m.rg_album_gain),
            rg_album_peak: Some(m.rg_album_peak),
            front_cover: None,
        }
    }
}
