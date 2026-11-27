//! Destination naming: `Artist/Album/NN Title.ext`, sanitized for FAT/NTFS.

use crate::SyncTrack;

/// Make one path component safe on FAT32/exFAT/NTFS: replaces `<>:"/\|?*`
/// and control characters with `_`, trims spaces and trailing dots, avoids
/// reserved device names and caps the length (in characters).
pub fn sanitize_component(s: &str, max_len: usize) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    out = out.trim().trim_end_matches(['.', ' ']).to_string();
    if out.chars().count() > max_len {
        out = out.chars().take(max_len).collect::<String>().trim_end_matches(['.', ' ']).to_string();
    }
    if lime_safefs::is_reserved_name(&out) {
        out.insert(0, '_');
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

/// Relative destination path (with `/`) for a track.
pub fn track_rel_path(t: &SyncTrack, ext: &str, max_len: usize) -> String {
    let nonempty = |o: &Option<String>| o.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let artist = nonempty(&t.album_artist)
        .or_else(|| if t.compilation { Some("Compilations".to_string()) } else { None })
        .or_else(|| nonempty(&t.artist))
        .unwrap_or_else(|| "Unknown Artist".into());
    let album = nonempty(&t.album).unwrap_or_else(|| "Unknown Album".into());
    let title = nonempty(&t.title)
        .or_else(|| t.src.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Unknown".into());
    let multi_disc = t.disc_count.unwrap_or(0) > 1 || t.disc_no.unwrap_or(0) > 1;
    let prefix = match (t.track_no.filter(|n| *n > 0), multi_disc) {
        (Some(n), true) => format!("{}-{n:02} ", t.disc_no.unwrap_or(1)),
        (Some(n), false) => format!("{n:02} "),
        (None, _) => String::new(),
    };
    let ext_part = if ext.is_empty() { String::new() } else { format!(".{ext}") };
    let file_budget = max_len.saturating_sub(ext_part.chars().count()).max(1);
    let file = sanitize_component(&format!("{prefix}{title}"), file_budget);
    format!("{}/{}/{}{}", sanitize_component(&artist, max_len), sanitize_component(&album, max_len), file, ext_part)
}

/// `Artist/Album/01 X.mp3` + 2 → `Artist/Album/01 X (2).mp3`.
pub(crate) fn with_suffix(rel: &str, n: usize) -> String {
    let (dir, file) = rel.rsplit_once('/').map(|(d, f)| (format!("{d}/"), f)).unwrap_or((String::new(), rel));
    match file.rsplit_once('.') {
        Some((stem, ext)) => format!("{dir}{stem} ({n}).{ext}"),
        None => format!("{dir}{file} ({n})"),
    }
}

/// Path of `target` relative to directory `from_dir` (both relative to the
/// destination root, `/`-separated).
pub fn relative_path(from_dir: &str, target: &str) -> String {
    let from: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to: Vec<&str> = target.split('/').filter(|s| !s.is_empty()).collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count();
    let mut parts: Vec<&str> = vec![".."; from.len() - common];
    parts.extend(&to[common..]);
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn sanitizes() {
        assert_eq!(sanitize_component("AC/DC: Live?", 100), "AC_DC_ Live_");
        assert_eq!(sanitize_component("  trailing... ", 100), "trailing");
        assert_eq!(sanitize_component("con", 100), "_con");
        assert_eq!(sanitize_component("Nul.txt", 100), "_Nul.txt");
        assert_eq!(sanitize_component("", 100), "_");
        assert_eq!(sanitize_component("abcdef", 3), "abc");
        assert_eq!(sanitize_component("ü日本", 2), "ü日");
    }

    #[test]
    fn template() {
        let mut t = SyncTrack {
            id: 1,
            src: PathBuf::from("x/song.flac"),
            title: Some("Hello".into()),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            track_no: Some(3),
            ..Default::default()
        };
        assert_eq!(track_rel_path(&t, "mp3", 100), "Artist/Album/03 Hello.mp3");
        t.disc_no = Some(2);
        t.disc_count = Some(2);
        assert_eq!(track_rel_path(&t, "mp3", 100), "Artist/Album/2-03 Hello.mp3");
        t.album_artist = Some("Various".into());
        t.track_no = None;
        t.title = None;
        t.album = None;
        assert_eq!(track_rel_path(&t, "flac", 100), "Various/Unknown Album/song.flac");
    }

    #[test]
    fn rel_paths() {
        assert_eq!(relative_path("", "A/B/c.mp3"), "A/B/c.mp3");
        assert_eq!(relative_path("Playlists", "A/B/c.mp3"), "../A/B/c.mp3");
        assert_eq!(relative_path("A", "A/B/c.mp3"), "B/c.mp3");
        assert_eq!(with_suffix("A/B/01 X.mp3", 2), "A/B/01 X (2).mp3");
    }
}
