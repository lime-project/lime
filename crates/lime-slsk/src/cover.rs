//! Which files of a remote folder Lime is willing to fetch, and which image
//! is the album cover.
//!
//! Everything here judges *names and sizes only*: a peer controls both, so
//! the rules are strict (one final image extension, no executable-looking
//! inner extensions, no path tricks, no device names, no hidden or
//! bidi-spoofed names, bounded sizes). The bytes of a chosen image are
//! still untrusted: the UI downloads it into a private quarantine folder
//! and re-encodes it from pixels (see `lime_art::sanitize`) before anything
//! is written next to the music.

use crate::model::{base_name, FileEntry};
use crate::search::is_audio_ext;

/// Largest image offered as a cover candidate (picker / name rules).
pub const MAX_COVER_BYTES: u64 = 20 * 1024 * 1024;
/// Largest picture a folder download fetches (high-resolution booklet and
/// disc scans). Decoding stays bounded by `lime_art::sanitize`'s limits.
pub const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
/// Largest text sidecar (`.cue`, `.log`, …) we download.
pub const MAX_SIDECAR_BYTES: u64 = 2 * 1024 * 1024;
/// Longest file name accepted for images and sidecars.
const MAX_NAME_CHARS: usize = 200;

/// Final extensions accepted for cover images.
pub const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp"];
/// Final extensions of the pictures a folder download fetches (each one
/// checked by its content and re-encoded from pixels before it is kept).
/// TIFF, SVG, HEIC, ICO… are not fetched.
pub const FOLDER_IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];
/// Text sidecars that travel with an album (never opened or executed).
pub const SIDECAR_EXTS: &[&str] = &["cue", "log", "txt", "nfo", "sfv", "md5", "m3u", "m3u8"];
/// Inner extensions that make a name look like a disguised program.
const EXEC_EXTS: &[&str] = &[
    "exe", "scr", "bat", "cmd", "com", "lnk", "url", "ps1", "psm1", "vbs", "vbe", "js", "jse",
    "wsf", "wsh", "hta", "msi", "msp", "dll", "cpl", "pif", "reg", "jar", "sys", "inf", "scf",
    "application", "gadget", "msc", "appx", "msix",
];

/// What Lime does with a file of a remote folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileClass {
    /// Downloaded as is.
    Audio,
    /// A safe-looking picture ([`FOLDER_IMAGE_EXTS`], 0 < size ≤
    /// [`MAX_IMAGE_BYTES`]): only ever fetched into quarantine, checked by
    /// content and re-encoded from pixels.
    Image,
    /// Small text sidecar (`.cue`/`.log`/`.txt`/`.nfo`/`.sfv`/`.md5`).
    Sidecar,
    /// Not downloaded.
    Skip,
}

fn ext_of(name: &str) -> Option<String> {
    let i = name.rfind('.')?;
    (i + 1 < name.len()).then(|| name[i + 1..].to_ascii_lowercase())
}

/// Characters that may hide the real extension (bidi overrides and marks,
/// zero-width characters, the BOM).
pub fn is_spoofing_char(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}' | '\u{061C}' | '\u{180E}')
}

/// True if Windows would treat `name` as a device: `CON`, `PRN`, `AUX`,
/// `NUL`, `CONIN$`, `CONOUT$`, `CLOCK$`, `COM0`-`COM9`, `LPT0`-`LPT9`
/// (including the superscript digits `¹²³`), case-insensitive, with any
/// extension, and with trailing spaces/dots ignored (`"CON .flac"`,
/// `"nul..txt"`).
pub fn is_reserved_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("");
    let stem = stem.trim_end_matches([' ', '.']).to_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$") {
        return true;
    }
    let mut chars = stem.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let rest: Vec<char> = chars.collect();
    (prefix == "COM" || prefix == "LPT")
        && rest.len() == 1
        && (rest[0].is_ascii_digit() || matches!(rest[0], '\u{00B9}' | '\u{00B2}' | '\u{00B3}'))
}

/// Make a peer-supplied string safe as a single Windows path component
/// (file or folder name): path separators, `:` (alternate data streams),
/// wildcards and other reserved characters become `_`; control, bidi and
/// zero-width characters are removed; leading spaces and trailing
/// dots/spaces are trimmed; `.`/`..`/empty become `_`; device names
/// (see [`is_reserved_device`]) get a `_` prefix. Never fails.
pub fn sanitize_component(name: &str) -> String {
    let mut s: String = name
        .chars()
        .filter(|&c| !is_spoofing_char(c))
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    while s.ends_with('.') || s.ends_with(' ') {
        s.pop();
    }
    let s = s.trim_start().to_string();
    if s.is_empty() || s == "." || s == ".." {
        return "_".into();
    }
    if is_reserved_device(&s) {
        format!("_{s}")
    } else {
        s
    }
}

/// A plain, single-component file name with nothing tricky in it: no path
/// separators or `..`, no control/bidi/zero-width characters, no `:`
/// (alternate data streams) or wildcard characters, not hidden (leading
/// `.`), no trailing dot/space, not a reserved device name, not too long.
pub fn is_safe_name(name: &str) -> bool {
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return false;
    }
    if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || name.contains("..") {
        return false;
    }
    if name.chars().any(|c| c.is_control() || is_spoofing_char(c)) {
        return false;
    }
    if name.starts_with('.') || name.starts_with(' ') || name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    !is_reserved_device(name)
}

/// True if any inner extension (between the first and the final dot) looks
/// executable: `cover.exe.jpg`, `front.scr.png`.
fn has_exec_inner_ext(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() > 2 && parts[1..parts.len() - 1].iter().any(|p| EXEC_EXTS.contains(&p.trim().to_ascii_lowercase().as_str()))
}

/// A safe image name: [`is_safe_name`], final extension in [`IMAGE_EXTS`]
/// and no executable-looking inner extension. `cover.jpg.exe` fails on its
/// final extension, `cover.exe.jpg` on the inner one.
pub fn is_safe_image_name(name: &str) -> bool {
    is_safe_name(name) && ext_of(name).is_some_and(|e| IMAGE_EXTS.contains(&e.as_str())) && !has_exec_inner_ext(name)
}

/// A safe picture name for a folder download: like [`is_safe_image_name`]
/// with the final extension in [`FOLDER_IMAGE_EXTS`] (GIF and BMP too).
pub fn is_safe_folder_image_name(name: &str) -> bool {
    is_safe_name(name) && ext_of(name).is_some_and(|e| FOLDER_IMAGE_EXTS.contains(&e.as_str())) && !has_exec_inner_ext(name)
}

/// Classify one file of a remote folder by name and size. `path` may be a
/// full remote path or a bare name.
pub fn classify(path: &str, size: u64) -> FileClass {
    let name = base_name(path);
    let Some(ext) = ext_of(name) else { return FileClass::Skip };
    if is_audio_ext(&ext) {
        return FileClass::Audio;
    }
    if !is_safe_name(name) || has_exec_inner_ext(name) {
        return FileClass::Skip;
    }
    if FOLDER_IMAGE_EXTS.contains(&ext.as_str()) {
        return if size > 0 && size <= MAX_IMAGE_BYTES { FileClass::Image } else { FileClass::Skip };
    }
    if SIDECAR_EXTS.contains(&ext.as_str()) && size <= MAX_SIDECAR_BYTES {
        return FileClass::Sidecar;
    }
    FileClass::Skip
}

/// Lower-case, alphanumerics only ("Album (2019) [FLAC]" → "album2019flac").
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Rank of a cover candidate's name (lower is better), `None` if the name is
/// not cover-like. front > cover > folder > albumart* > album/folder name.
pub fn cover_rank(name: &str, album_hints: &[&str]) -> Option<u32> {
    if !is_safe_image_name(name) {
        return None;
    }
    let stem = &name[..name.rfind('.')?];
    let s = squash(stem);
    match s.as_str() {
        "front" => return Some(0),
        "cover" => return Some(1),
        "folder" => return Some(2),
        _ => {}
    }
    if s.starts_with("albumart") {
        // WMP's AlbumArtSmall / AlbumArt_{GUID}_Small are thumbnails.
        return Some(if s.ends_with("small") { 5 } else { 3 });
    }
    if album_hints.iter().map(|h| squash(h)).any(|h| !h.is_empty() && h == s) {
        return Some(4);
    }
    None
}

/// The image of remote folder `dir` to use as the album cover, if any: only
/// files directly in `dir` (a listing entry like `..\x.jpg` or `sub\x.jpg`
/// ends up elsewhere and is ignored), safe names, 0 < size ≤
/// [`MAX_COVER_BYTES`]; best rank first, then the larger file. `files`
/// carry full remote paths (`dir\name`). `album_hints`: the album title
/// and/or folder name.
pub fn pick_cover<'a>(files: &'a [FileEntry], dir: &str, album_hints: &[&str]) -> Option<&'a FileEntry> {
    files
        .iter()
        .filter(|f| f.dir() == dir && f.size > 0 && f.size <= MAX_COVER_BYTES)
        .filter_map(|f| cover_rank(f.file_name(), album_hints).map(|r| (r, f)))
        .min_by(|(ra, a), (rb, b)| ra.cmp(rb).then(b.size.cmp(&a.size)).then(a.path.cmp(&b.path)))
        .map(|(_, f)| f)
}

/// Any image file (by final extension) directly in the list.
pub fn has_image(files: &[FileEntry]) -> bool {
    files.iter().any(|f| ext_of(f.file_name()).is_some_and(|e| IMAGE_EXTS.contains(&e.as_str())))
}

/// Extensions a person would take for a picture (final or inner), safe or
/// not: used only to count the pictures hidden for safety.
const PICTURE_LIKE_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff", "svg", "ico", "heic", "heif", "avif", "jxl",
];

/// True if `name` looks like a picture by any of its extensions
/// (`cover.gif`, `cover.jpg.exe`, `front.exe.jpg`).
pub fn looks_like_picture(name: &str) -> bool {
    name.split('.').skip(1).any(|p| PICTURE_LIKE_EXTS.contains(&p.trim().to_ascii_lowercase().as_str()))
}

/// A file Lime may offer as a cover: a [`FileClass::Image`] with a cover
/// type ([`is_safe_image_name`]: JPEG/PNG/WebP names) and 0 < size ≤
/// [`MAX_COVER_BYTES`].
pub fn is_cover_candidate(path: &str, size: u64) -> bool {
    classify(path, size) == FileClass::Image && is_safe_image_name(base_name(path)) && size <= MAX_COVER_BYTES
}

/// A remote path's folder (`""` for a bare name).
fn dir_of(path: &str) -> &str {
    let name = base_name(path);
    path[..path.len() - name.len()].trim_end_matches(['\\', '/'])
}

/// Lower-case, `\`-separated, no trailing separator (as
/// `client::folder_key`).
fn key(p: &str) -> String {
    p.trim_end_matches(['\\', '/']).chars().map(|c| if c == '/' { '\\' } else { c }).flat_map(char::to_lowercase).collect()
}

/// The folder components of `sub` below `dir` (`None` unless strictly
/// inside it, every component a plain safe name, at most 3 deep).
pub fn sub_path(dir: &str, sub: &str) -> Option<Vec<String>> {
    let (d, s) = (key(dir), key(sub));
    let rest = s.strip_prefix(&d)?.strip_prefix('\\')?;
    // Take the components from the original spelling.
    let orig = sub.trim_end_matches(['\\', '/']);
    let orig_rest = &orig[orig.len() - rest.len()..];
    let parts: Vec<String> = orig_rest.split(['\\', '/']).map(str::to_string).collect();
    (!parts.is_empty() && parts.len() <= 3 && parts.iter().all(|p| is_safe_name(p))).then_some(parts)
}

/// Pictures of an album's artwork subfolders ("Scans", "Artwork\Booklet",
/// …) in a folder listing: folders below `dir` (at most 3 levels) that hold
/// no music themselves and are not inside a subfolder that does (a "CD2"
/// with songs is its own part of the album, as before, and so are its
/// scans). Only [`FileClass::Image`] files; full remote paths.
pub fn artwork_images(dir: &str, folders: &[crate::model::Folder]) -> Vec<FileEntry> {
    let has_audio = |p: &str| folders.iter().filter(|f| key(&f.path) == key(p)).any(|f| f.files.iter().any(|x| classify(&f.file_path(x), x.size) == FileClass::Audio));
    let mut out = Vec::new();
    for f in folders {
        let Some(parts) = sub_path(dir, &f.path) else { continue };
        // The folder itself and every folder between it and `dir`.
        let mut p = dir.trim_end_matches(['\\', '/']).to_string();
        let mut music = false;
        for c in &parts {
            p = format!("{p}\\{c}");
            music |= has_audio(&p);
        }
        if music {
            continue;
        }
        for x in &f.files {
            let path = f.file_path(x);
            if classify(&path, x.size) == FileClass::Image && key(dir_of(&path)) == key(&f.path) {
                out.push(FileEntry { path, ..x.clone() });
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.dedup_by(|a, b| a.path == b.path);
    out
}

/// One file a download fetches.
#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub file: FileEntry,
    pub class: FileClass,
    /// Subfolder below the album folder (`[]` for the folder itself,
    /// `["Scans"]` for an artwork subfolder).
    pub sub: Vec<String>,
}

/// What a download of `files` (of remote folder `dir`) fetches, in request
/// order: songs first, then sidecars, then pictures (so pictures never
/// hold the music back in the user's request window). `artwork`: the
/// pictures of the folder's artwork subfolders ([`artwork_images`]; whole
/// folder downloads only). Programs, documents, unsafe names… are left out.
pub fn plan_download(files: &[FileEntry], dir: &str, artwork: &[FileEntry]) -> Vec<Planned> {
    let mut v: Vec<Planned> = files.iter().filter_map(|f| {
        let class = classify(&f.path, f.size);
        (class != FileClass::Skip).then(|| Planned { file: f.clone(), class, sub: Vec::new() })
    }).collect();
    for f in artwork {
        if classify(&f.path, f.size) != FileClass::Image || v.iter().any(|p| key(&p.file.path) == key(&f.path)) {
            continue;
        }
        if let Some(sub) = sub_path(dir, dir_of(&f.path)) {
            v.push(Planned { file: f.clone(), class: FileClass::Image, sub });
        }
    }
    let rank = |c: FileClass| match c {
        FileClass::Audio => 0,
        FileClass::Sidecar => 1,
        _ => 2,
    };
    // Stable: the listing's order within each kind.
    v.sort_by_key(|p| rank(p.class));
    v
}

/// Cover candidates of one remote folder, for display.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CoverChoices {
    /// Safe images directly in the folder, cover-like names first (see
    /// [`cover_rank`]), then larger files.
    pub candidates: Vec<FileEntry>,
    /// Picture-like files of the folder that are never shown or fetched
    /// (unsafe names or types, empty or oversized).
    pub hidden: usize,
}

/// Everything Lime would show the user as a cover for remote folder `dir`
/// (`files` carry full remote paths). Unsafe files never appear in
/// `candidates`; they are only counted in `hidden`.
pub fn cover_choices(files: &[FileEntry], dir: &str, album_hints: &[&str]) -> CoverChoices {
    let mut out = CoverChoices::default();
    for f in files.iter().filter(|f| f.dir() == dir) {
        if is_cover_candidate(&f.path, f.size) {
            out.candidates.push(f.clone());
        } else if looks_like_picture(f.file_name()) || f.file_name().chars().any(is_spoofing_char) {
            out.hidden += 1;
        }
    }
    let rank = |f: &FileEntry| cover_rank(f.file_name(), album_hints).unwrap_or(u32::MAX);
    out.candidates.sort_by(|a, b| rank(a).cmp(&rank(b)).then(b.size.cmp(&a.size)).then(a.path.cmp(&b.path)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, size: u64) -> FileEntry {
        FileEntry { path: path.into(), size, ..Default::default() }
    }

    #[test]
    fn safe_image_names() {
        for good in ["cover.jpg", "Cover.JPG", "front.jpeg", "folder.png", "AlbumArt_{1234}_Large.jpg", "cover.webp", "My Album.png", "cover.final.jpg"] {
            assert!(is_safe_image_name(good), "{good}");
        }
        for bad in [
            "cover.jpg.exe",
            "cover.exe",
            "cover.exe.jpg",
            "cover.scr.png",
            "front.lnk.jpg",
            "folder.JS.png",
            "cover.gif",
            "cover.bmp",
            "cover.svg",
            "cover",
            "cover.",
            "cover.jpg ",
            ".cover.jpg",
            "..\\cover.jpg",
            "../cover.jpg",
            "sub\\cover.jpg",
            "sub/cover.jpg",
            "a..jpg",
            "cover.jpg:evil.exe",
            "cov\u{0007}er.jpg",
            "cover\u{202E}gpj.exe",
            "cover\u{202E}exe.jpg",
            "con.jpg",
            "NUL.png",
            "com1.jpg",
            "Lpt9.webp",
            "CONOUT$.jpg",
            "",
        ] {
            assert!(!is_safe_image_name(bad), "{bad:?}");
        }
        assert!(!is_safe_image_name(&format!("{}.jpg", "x".repeat(300))));
        // "console.jpg" / "com10.jpg" are ordinary names.
        assert!(is_safe_image_name("console.jpg") && is_safe_image_name("com10.jpg"));
    }

    /// N-7: one sanitizer for download file and folder names.
    #[test]
    fn sanitize_component_device_and_spoofing_names() {
        for (inp, want) in [
            ("CONIN$", "_CONIN$"),
            ("CONOUT$", "_CONOUT$"),
            ("COM\u{b9}.flac", "_COM\u{b9}.flac"),
            ("LPT\u{b2}", "_LPT\u{b2}"),
            ("lpt\u{b3}.txt", "_lpt\u{b3}.txt"),
            ("COM0", "_COM0"),
            ("LPT0.log", "_LPT0.log"),
            ("CON .flac", "_CON .flac"),
            ("nul..txt", "_nul..txt"),
            ("NUL", "_NUL"),
            ("aux. ", "_aux"),
            ("a:b", "a_b"),
            ("x.flac::$DATA", "x.flac__$DATA"),
            ("..", "_"),
            ("", "_"),
            ("   ", "_"),
            ("\u{202e}cfl.exe", "cfl.exe"),
            ("so\u{200b}ng.fl\u{feff}ac", "song.flac"),
            ("a\u{7}b", "a_b"),
            ("a/b\\c", "a_b_c"),
            ("dots...", "dots"),
            ("console.flac", "console.flac"),
            ("COM10", "COM10"),
            ("Album (2019) [FLAC]", "Album (2019) [FLAC]"),
        ] {
            assert_eq!(sanitize_component(inp), want, "{inp:?}");
        }
        assert!(is_reserved_device("Com\u{b9}"));
        assert!(!is_reserved_device("COM\u{b4}"));
    }

    #[test]
    fn classify_files() {
        assert_eq!(classify("M\\A\\01 Song.flac", 30_000_000), FileClass::Audio);
        assert_eq!(classify("M\\A\\cover.jpg", 100_000), FileClass::Image);
        assert_eq!(classify("M\\A\\cover.jpg", 0), FileClass::Skip);
        // Folder pictures: scans up to 50 MiB, GIF/BMP too; never TIFF/SVG.
        assert_eq!(classify("M\\A\\cover.jpg", MAX_COVER_BYTES + 1), FileClass::Image);
        assert_eq!(classify("M\\A\\cover.jpg", MAX_IMAGE_BYTES), FileClass::Image);
        assert_eq!(classify("M\\A\\cover.jpg", MAX_IMAGE_BYTES + 1), FileClass::Skip);
        assert_eq!(classify("M\\A\\anim.GIF", 10), FileClass::Image);
        assert_eq!(classify("M\\A\\scan.bmp", 10), FileClass::Image);
        assert_eq!(classify("M\\A\\scan.tiff", 10), FileClass::Skip);
        assert_eq!(classify("M\\A\\logo.svg", 10), FileClass::Skip);
        assert_eq!(classify("M\\A\\back.exe.png", 10), FileClass::Skip);
        assert_eq!(classify("M\\A\\con.gif", 10), FileClass::Skip);
        assert_eq!(classify("M\\A\\b\u{202E}gpj.exe", 10), FileClass::Skip);
        // Cover candidates stay JPEG/PNG/WebP up to 20 MiB.
        assert!(is_cover_candidate("M\\A\\cover.jpg", MAX_COVER_BYTES));
        assert!(!is_cover_candidate("M\\A\\cover.jpg", MAX_COVER_BYTES + 1));
        assert!(!is_cover_candidate("M\\A\\cover.gif", 10));
        assert_eq!(classify("M\\A\\cover.jpg.exe", 100), FileClass::Skip);
        assert_eq!(classify("M\\A\\setup.exe", 100), FileClass::Skip);
        assert_eq!(classify("M\\A\\readme.url", 100), FileClass::Skip);
        assert_eq!(classify("M\\A\\album.cue", 2_000), FileClass::Sidecar);
        assert_eq!(classify("M\\A\\rip.LOG", 20_000), FileClass::Sidecar);
        assert_eq!(classify("M\\A\\info.nfo", MAX_SIDECAR_BYTES + 1), FileClass::Skip);
        assert_eq!(classify("M\\A\\notes.exe.txt", 10), FileClass::Skip);
        assert_eq!(classify("M\\A\\aux.txt", 10), FileClass::Skip);
        assert_eq!(classify("M\\A\\desktop.ini", 10), FileClass::Skip);
        assert_eq!(classify("M\\A\\scan.pdf", 10), FileClass::Skip);
    }

    #[test]
    fn cover_choice() {
        let d = "Music\\Artist\\Album (2019)";
        let files = vec![
            f(&format!("{d}\\01 a.flac"), 20_000_000),
            f(&format!("{d}\\cover.jpg.exe"), 50_000),
            f(&format!("{d}\\folder.png"), 30_000_000),
            f(&format!("{d}\\back.jpg"), 900_000),
            f(&format!("{d}\\cover.jpg"), 400_000),
            f(&format!("{d}\\Album (2019).jpg"), 800_000),
        ];
        // The huge folder.png and the disguised program never win.
        assert_eq!(pick_cover(&files, d, &["Album"]).unwrap().file_name(), "cover.jpg");
        // front beats cover, regardless of size.
        let mut v = files.clone();
        v.push(f(&format!("{d}\\Front.png"), 10_000));
        assert_eq!(pick_cover(&v, d, &[]).unwrap().file_name(), "Front.png");
        // Larger file breaks a tie of rank.
        let v = vec![f(&format!("{d}\\cover.png"), 10), f(&format!("{d}\\cover.jpg"), 20)];
        assert_eq!(pick_cover(&v, d, &[]).unwrap().file_name(), "cover.jpg");
        // Album / folder name.
        let v = vec![f(&format!("{d}\\back.jpg"), 10), f(&format!("{d}\\album (2019).png"), 20)];
        assert_eq!(pick_cover(&v, d, &["Album (2019)"]).unwrap().file_name(), "album (2019).png");
        assert!(pick_cover(&v, d, &["Other"]).is_none());
        // AlbumArt* (small ones last).
        let v = vec![f(&format!("{d}\\AlbumArtSmall.jpg"), 10), f(&format!("{d}\\AlbumArt_{{X}}_Large.jpg"), 20)];
        assert_eq!(pick_cover(&v, d, &[]).unwrap().file_name(), "AlbumArt_{X}_Large.jpg");
        // Entries escaping the folder (traversal / sub folders) are ignored.
        let v = vec![f(&format!("{d}\\..\\cover.jpg"), 10), f(&format!("{d}\\sub\\cover.jpg"), 10), f(&format!("{d}/x/front.jpg"), 10)];
        assert!(pick_cover(&v, d, &[]).is_none());
        // Device names, hidden names, empty files.
        let v = vec![f(&format!("{d}\\con.jpg"), 10), f(&format!("{d}\\.cover.jpg"), 10), f(&format!("{d}\\cover.png"), 0)];
        assert!(pick_cover(&v, d, &[]).is_none());
        assert!(has_image(&files) && !has_image(&files[..1]));
    }

    fn folder(path: &str, names: &[(&str, u64)]) -> crate::model::Folder {
        crate::model::Folder { path: path.into(), files: names.iter().map(|(n, s)| f(n, *s)).collect() }
    }

    /// Artwork subfolders: picture-only folders below the album, not those
    /// inside a part with songs; traversal / unsafe names never count.
    #[test]
    fn artwork_subfolders_and_plan() {
        let d = "M\\Artist\\Album";
        let folders = vec![
            folder(d, &[("01 a.flac", 100), ("front.jpg", 10), ("cover.jpg.exe", 10), ("album.cue", 10), ("setup.exe", 10), ("back.png", 10)]),
            folder(&format!("{d}\\Scans"), &[("inlay.jpg", 10), ("disc.PNG", 10), ("readme.exe", 10), ("thumbs.db", 10), ("huge.jpg", MAX_IMAGE_BYTES + 1)]),
            folder(&format!("{d}\\Scans\\Booklet"), &[("p1.bmp", 10)]),
            folder(&format!("{d}\\CD2"), &[("01 b.flac", 100)]),
            folder(&format!("{d}\\CD2\\Scans"), &[("cd2.jpg", 10)]),
            folder(&format!("{d}\\Mixed"), &[("01 c.flac", 100), ("m.jpg", 10)]),
            folder(&format!("{d}\\a\\b\\c\\d"), &[("deep.jpg", 10)]),
            folder(&format!("{d}\\..\\Other"), &[("x.jpg", 10)]),
            folder(&format!("{d}\\con"), &[("x.jpg", 10)]),
            folder("M\\Artist\\Album2\\Scans", &[("y.jpg", 10)]),
        ];
        let art = artwork_images(d, &folders);
        let names: Vec<&str> = art.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(names, [format!("{d}\\Scans\\Booklet\\p1.bmp"), format!("{d}\\Scans\\disc.PNG"), format!("{d}\\Scans\\inlay.jpg")]);
        assert!(artwork_images("M\\Artist\\album\\", &folders).len() == 3, "any case / trailing separator");
        assert_eq!(sub_path(d, &format!("{d}\\Scans\\Booklet")), Some(vec!["Scans".to_string(), "Booklet".into()]));
        assert_eq!(sub_path(d, d), None);
        assert_eq!(sub_path(d, &format!("{d}\\..")), None);
        assert_eq!(sub_path(d, &format!("{d}x\\Scans")), None);

        let main: Vec<FileEntry> = folders[0].files.iter().map(|x| FileEntry { path: folders[0].file_path(x), ..x.clone() }).collect();
        let p = plan_download(&main, d, &art);
        let got: Vec<(&str, FileClass, String)> = p.iter().map(|x| (base_name(&x.file.path), x.class, x.sub.join("\\"))).collect();
        assert_eq!(
            got,
            [
                ("01 a.flac", FileClass::Audio, String::new()),
                ("album.cue", FileClass::Sidecar, String::new()),
                ("front.jpg", FileClass::Image, String::new()),
                ("back.png", FileClass::Image, String::new()),
                ("p1.bmp", FileClass::Image, "Scans\\Booklet".into()),
                ("disc.PNG", FileClass::Image, "Scans".into()),
                ("inlay.jpg", FileClass::Image, "Scans".into()),
            ]
        );
        // Without artwork (selected files): only what was given.
        assert_eq!(plan_download(&main[..1], d, &[]).len(), 1);
    }

    /// Display filter: unsafe names never become candidates; they are only
    /// counted as hidden.
    #[test]
    fn cover_choices_never_show_unsafe_names() {
        let d = "Music\\Artist\\Album (2019)";
        let unsafe_names = [
            "cover.jpg.exe",
            "front.exe.jpg",
            "folder.scr.png",
            "con.jpg",
            ".cover.jpg",
            "cover\u{202E}gpj.exe",
            "cover\u{200B}.jpg",
            "cover.gif",
            "cover.svg",
            "cover.jpg ",
            "empty.jpg",
            "huge.png",
        ];
        let mut files = vec![f(&format!("{d}\\01 a.flac"), 20_000_000), f(&format!("{d}\\back.jpg"), 90_000), f(&format!("{d}\\cover.jpg"), 400_000), f(&format!("{d}\\Album (2019).png"), 800_000)];
        for n in unsafe_names {
            let size = match n {
                "empty.jpg" => 0,
                "huge.png" => MAX_COVER_BYTES + 1,
                _ => 5_000,
            };
            files.push(f(&format!("{d}\\{n}"), size));
        }
        // Elsewhere: never offered for this folder.
        files.push(f(&format!("{d}\\Scans\\front.jpg"), 10));
        files.push(f(&format!("{d}\\..\\front.jpg"), 10));
        let c = cover_choices(&files, d, &["Album (2019)"]);
        let names: Vec<&str> = c.candidates.iter().map(|x| x.file_name()).collect();
        assert_eq!(names, ["cover.jpg", "Album (2019).png", "back.jpg"]);
        assert_eq!(c.hidden, unsafe_names.len());
        for n in unsafe_names {
            assert!(!names.contains(&n), "{n:?} shown");
            assert!(!is_cover_candidate(&format!("{d}\\{n}"), 5_000) || n == "empty.jpg" || n == "huge.png");
        }
        assert!(looks_like_picture("a.JPG.exe") && looks_like_picture("x.tiff") && !looks_like_picture("01.flac") && !looks_like_picture("jpg"));
        assert_eq!(cover_choices(&files, "Other", &[]), CoverChoices::default());
    }
}
