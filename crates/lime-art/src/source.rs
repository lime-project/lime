//! Locating a track's artwork: embedded picture first, then folder images.

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use lofty::probe::Probe;
use std::path::{Path, PathBuf};

/// Image extensions we can decode (lowercase).
pub const IMAGE_EXTS: [&str; 7] = ["jpg", "jpeg", "png", "webp", "gif", "bmp", "jfif"];

/// Largest image file read from disk as artwork (folder images / direct
/// image paths). Bigger files are ignored.
pub const MAX_IMAGE_FILE_BYTES: u64 = 32 << 20;

/// Read an image file, refusing anything over [`MAX_IMAGE_FILE_BYTES`].
pub fn read_image_capped(p: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(p).ok()?;
    if f.metadata().ok()?.len() > MAX_IMAGE_FILE_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    f.take(MAX_IMAGE_FILE_BYTES + 1).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= MAX_IMAGE_FILE_BYTES).then_some(buf)
}

/// Folder images above this size rank below smaller candidates of the same
/// name class (a 2 MB scan is plenty for display; prefer it over 30 MB).
const REASONABLE_IMAGE_BYTES: u64 = 4 << 20;

/// Where a [`SourceArt`] came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtOrigin {
    /// Picture embedded in the audio file's tags.
    Embedded,
    /// An image file next to the track.
    Folder(PathBuf),
    /// The requested path itself was an image file.
    File,
}

/// Original (encoded) artwork bytes and their origin.
#[derive(Debug, Clone)]
pub struct SourceArt {
    pub bytes: Vec<u8>,
    pub origin: ArtOrigin,
}

/// True if `p` has a decodable image extension (case-insensitive).
pub fn is_image_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Original artwork bytes for `track` (or for an image path given directly).
/// Order: embedded picture (front cover preferred) → folder image.
pub fn find_cover_source(track: &Path) -> Option<SourceArt> {
    if is_image_path(track) {
        return read_image_capped(track).map(|bytes| SourceArt { bytes, origin: ArtOrigin::File });
    }
    if let Some(bytes) = find_embedded(track) {
        return Some(SourceArt { bytes, origin: ArtOrigin::Embedded });
    }
    if !track.is_file() {
        return None;
    }
    let img = find_folder_image(track.parent()?)?;
    let bytes = read_image_capped(&img)?;
    Some(SourceArt { bytes, origin: ArtOrigin::Folder(img) })
}

/// Original artwork bytes for `track` (embedded, then folder).
pub fn find_cover(track: &Path) -> Option<Vec<u8>> {
    find_cover_source(track).map(|s| s.bytes)
}

/// The best embedded picture: front cover, then "other"/unspecified, then
/// anything but the back cover, then anything. Pictures whose bytes are not a
/// recognisable image format are skipped.
pub fn find_embedded(track: &Path) -> Option<Vec<u8>> {
    let opts = ParseOptions::new().read_properties(false).parsing_mode(ParsingMode::Relaxed);
    let tagged = Probe::open(track).ok()?.options(opts).guess_file_type().ok()?.read().ok()?;
    let mut best: Option<(u8, &[u8])> = None;
    for tag in tagged.tags() {
        for pic in tag.pictures() {
            let data = pic.data();
            if data.is_empty() || image::guess_format(data).is_err() {
                continue;
            }
            let rank = match pic.pic_type() {
                PictureType::CoverFront => 0,
                PictureType::Other => 1,
                PictureType::CoverBack => 3,
                _ => 2,
            };
            if best.is_none_or(|(r, _)| rank < r) {
                best = Some((rank, data));
            }
        }
    }
    best.map(|(_, d)| d.to_vec())
}

/// Stems that strongly suggest the front cover, in priority order.
const PREFERRED_STEMS: [&str; 10] = [
    "cover", "front", "folder", "album", "albumart", "album art", "album_art", "albumartlarge",
    "cover art", "artwork",
];
/// Words that mark an image as *not* the front cover.
const NON_FRONT: [&str; 8] = ["back", "inlay", "inside", "tray", "disc", "cd", "booklet", "small"];

/// The best cover image in `dir` (case-insensitive):
/// 1. well-known names (`cover`, `front`, `folder`, `album`, `albumart`…),
/// 2. names containing "cover"/"front" (e.g. `Artist - Album - Front.jpg`),
///    and WMP's `AlbumArt_{GUID}_Large`,
/// 3. the largest remaining image not named like a back/disc/booklet scan,
/// 4. the largest image of all.
///
/// Within a class, images up to 4 MiB are preferred (largest first) over
/// bigger ones (smallest first); files over [`MAX_IMAGE_FILE_BYTES`] are
/// never chosen.
pub fn find_folder_image(dir: &Path) -> Option<PathBuf> {
    let rd = std::fs::read_dir(dir).ok()?;
    // (rank, oversized, size key) — lower is better.
    let mut best: Option<((u32, bool, i64), PathBuf)> = None;
    for e in rd.flatten() {
        let p = e.path();
        if !is_image_path(&p) {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        if !md.is_file() || md.len() == 0 || md.len() > MAX_IMAGE_FILE_BYTES {
            continue;
        }
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        let words: Vec<&str> = stem.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
        let non_front = NON_FRONT.iter().any(|w| words.contains(w)) || stem.ends_with("small");
        let rank = if let Some(i) = PREFERRED_STEMS.iter().position(|n| *n == stem) {
            i as u32
        } else if !non_front && (stem.contains("cover") || stem.contains("front")) {
            100
        } else if stem.starts_with("albumart_") && stem.ends_with("_large") {
            101
        } else if !non_front {
            200
        } else {
            300
        };
        let len = md.len() as i64;
        let oversized = md.len() > REASONABLE_IMAGE_BYTES;
        let key = (rank, oversized, if oversized { len } else { -len });
        if best.as_ref().is_none_or(|(k, bp)| key < *k || (key == *k && p < *bp)) {
            best = Some((key, p));
        }
    }
    best.map(|(_, p)| p)
}
