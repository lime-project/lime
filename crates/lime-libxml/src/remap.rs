//! Relocating track files: Music Folder prefix remapping and (size, duration, name) matching.

use crate::model::Track;
use std::collections::HashMap;

/// Rewrites paths under an old root to a new root (case-insensitive,
/// separator-agnostic). The result uses the new root's separator style: `\`
/// for drive-letter and UNC roots, `/` for POSIX roots (macOS, Linux), so a
/// Windows library moved to a Mac maps to real Mac paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathRemapper {
    old_root: String,
    old_key: String,
    new_root: String,
    /// The new root is a POSIX path (`/...`, not `//server`).
    posix: bool,
}

fn is_posix(p: &str) -> bool {
    p.starts_with('/') && !p.starts_with("//")
}

fn norm_sep(p: &str) -> String {
    p.replace('/', "\\")
}

fn with_trailing_sep(mut p: String) -> String {
    if !p.ends_with('\\') {
        p.push('\\');
    }
    p
}

impl PathRemapper {
    /// `old_root` and `new_root` are local paths (either separator); trailing separators optional.
    pub fn new(old_root: &str, new_root: &str) -> Self {
        let old_root = with_trailing_sep(norm_sep(old_root));
        let posix = is_posix(new_root);
        let mut new_root = with_trailing_sep(norm_sep(new_root));
        if posix {
            new_root = new_root.replace('\\', "/");
        }
        PathRemapper { old_key: old_root.to_lowercase(), old_root, new_root, posix }
    }

    /// Builds a remapper from a library's `Music Folder` URL.
    pub fn from_music_folder(music_folder_url: &str, new_root: &str) -> Option<Self> {
        crate::location::url_to_path(music_folder_url).map(|old| Self::new(&old, new_root))
    }

    pub fn old_root(&self) -> &str {
        &self.old_root
    }

    pub fn new_root(&self) -> &str {
        &self.new_root
    }

    /// Returns the remapped path if `path` lies under the old root.
    pub fn remap(&self, path: &str) -> Option<String> {
        let p = norm_sep(path);
        let n = self.old_key.len();
        if p.len() >= n && p.is_char_boundary(n) && p[..n].to_lowercase() == self.old_key {
            let rest = if self.posix { p[n..].replace('\\', "/") } else { p[n..].to_string() };
            Some(format!("{}{rest}", self.new_root))
        } else {
            None
        }
    }
}

/// A file on disk that a moved track could match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCandidate {
    pub path: String,
    pub size: Option<u64>,
    /// Milliseconds, if known (e.g. from a tag scan).
    pub duration_ms: Option<u64>,
}

/// How a track was matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchOutcome {
    /// Same file name and size (and duration when known on both sides).
    NameAndSize(String),
    /// Same file name, size unknown on one side; duration agrees or a unique name.
    NameOnly(String),
    /// Different name but unique (size, duration) pair.
    SizeAndDuration(String),
    /// Several candidates fit equally well.
    Ambiguous(Vec<String>),
    NotFound,
}

impl MatchOutcome {
    pub fn path(&self) -> Option<&str> {
        match self {
            MatchOutcome::NameAndSize(p) | MatchOutcome::NameOnly(p) | MatchOutcome::SizeAndDuration(p) => Some(p),
            _ => None,
        }
    }
}

/// Index of candidate files for matching tracks whose location moved.
#[derive(Debug, Default, Clone)]
pub struct FileMatcher {
    candidates: Vec<FileCandidate>,
    by_name: HashMap<String, Vec<usize>>,
    by_size: HashMap<u64, Vec<usize>>,
    /// Allowed duration difference in ms (default 2000).
    pub duration_tolerance_ms: u64,
}

fn file_name_key(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_lowercase()
}

impl FileMatcher {
    pub fn new(candidates: impl IntoIterator<Item = FileCandidate>) -> Self {
        let mut m = FileMatcher { duration_tolerance_ms: 2000, ..Default::default() };
        for c in candidates {
            m.add(c);
        }
        m
    }

    pub fn add(&mut self, c: FileCandidate) {
        let i = self.candidates.len();
        self.by_name.entry(file_name_key(&c.path)).or_default().push(i);
        if let Some(s) = c.size {
            self.by_size.entry(s).or_default().push(i);
        }
        self.candidates.push(c);
    }

    pub fn len(&self) -> usize {
        self.candidates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }

    fn duration_ok(&self, a: Option<u64>, b: Option<u64>) -> Option<bool> {
        match (a, b) {
            (Some(a), Some(b)) => Some(a.abs_diff(b) <= self.duration_tolerance_ms),
            _ => None,
        }
    }

    /// Finds the best candidate for a track (by its old location's file name, `Size`,
    /// and `Total Time`).
    pub fn find(&self, track: &Track) -> MatchOutcome {
        let name = track.path().or_else(|| track.location.clone()).map(|p| file_name_key(&p));
        self.find_by(name.as_deref(), track.size, track.total_time)
    }

    /// Matching on explicit keys. `name` is a file name (case-insensitive).
    pub fn find_by(&self, name: Option<&str>, size: Option<u64>, duration_ms: Option<u64>) -> MatchOutcome {
        if let Some(name) = name {
            let key = name.to_lowercase();
            if let Some(idx) = self.by_name.get(&key) {
                // Strong: name + size (+ duration if both known).
                let strong: Vec<usize> = idx
                    .iter()
                    .copied()
                    .filter(|&i| {
                        let c = &self.candidates[i];
                        size.is_some()
                            && c.size == size
                            && self.duration_ok(duration_ms, c.duration_ms) != Some(false)
                    })
                    .collect();
                match strong.len() {
                    1 => return MatchOutcome::NameAndSize(self.candidates[strong[0]].path.clone()),
                    n if n > 1 => return self.ambiguous(&strong),
                    _ => {}
                }
                // Weak: name match where size is unknown on either side.
                let weak: Vec<usize> = idx
                    .iter()
                    .copied()
                    .filter(|&i| {
                        let c = &self.candidates[i];
                        (size.is_none() || c.size.is_none())
                            && self.duration_ok(duration_ms, c.duration_ms) != Some(false)
                    })
                    .collect();
                match weak.len() {
                    1 => return MatchOutcome::NameOnly(self.candidates[weak[0]].path.clone()),
                    n if n > 1 => return self.ambiguous(&weak),
                    _ => {}
                }
            }
        }
        // Renamed file: unique size + duration.
        if let (Some(size), Some(dur)) = (size, duration_ms) {
            if let Some(idx) = self.by_size.get(&size) {
                let hits: Vec<usize> = idx
                    .iter()
                    .copied()
                    .filter(|&i| self.duration_ok(Some(dur), self.candidates[i].duration_ms) == Some(true))
                    .collect();
                match hits.len() {
                    1 => return MatchOutcome::SizeAndDuration(self.candidates[hits[0]].path.clone()),
                    n if n > 1 => return self.ambiguous(&hits),
                    _ => {}
                }
            }
        }
        MatchOutcome::NotFound
    }

    fn ambiguous(&self, idx: &[usize]) -> MatchOutcome {
        MatchOutcome::Ambiguous(idx.iter().map(|&i| self.candidates[i].path.clone()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remap_prefix() {
        let r = PathRemapper::new(r"C:\Users\old\Music\Archive\Old Media", "E:/Media/");
        assert_eq!(
            r.remap(r"c:\users\OLD\music\archive\old media\Music\A\B\01 x.mp3").as_deref(),
            Some(r"E:\Media\Music\A\B\01 x.mp3")
        );
        assert_eq!(r.remap(r"C:\Users\old\Music\Archive\Old Media2\x.mp3"), None);
        assert_eq!(r.remap(r"D:\other\x.mp3"), None);
        let r2 = PathRemapper::from_music_folder("file://localhost/C:/M%20F/", r"\\nas\m").unwrap();
        assert_eq!(r2.remap(r"C:\M F\a.mp3").as_deref(), Some(r"\\nas\m\a.mp3"));
        // A Windows library moved to a Mac or Linux folder: POSIX separators out.
        let r3 = PathRemapper::from_music_folder("file://localhost/C:/M%20F/", "/Users/me/Music/").unwrap();
        assert_eq!(r3.remap(r"C:\M F\Artist\a b.mp3").as_deref(), Some("/Users/me/Music/Artist/a b.mp3"));
        assert_eq!(r3.new_root(), "/Users/me/Music/");
        // A Mac library to another Mac folder.
        let r4 = PathRemapper::from_music_folder("file:///Users/old/Music/iTunes/iTunes%20Media/", "/Volumes/Big/Media").unwrap();
        assert_eq!(r4.remap("/Users/old/Music/iTunes/iTunes Media/Music/x.m4a").as_deref(), Some("/Volumes/Big/Media/Music/x.m4a"));
    }

    #[test]
    fn matcher() {
        let m = FileMatcher::new([
            FileCandidate { path: r"E:\a\01 Song.mp3".into(), size: Some(100), duration_ms: Some(60_000) },
            FileCandidate { path: r"E:\b\01 Song.mp3".into(), size: Some(200), duration_ms: Some(90_000) },
            FileCandidate { path: r"E:\c\renamed.mp3".into(), size: Some(300), duration_ms: Some(120_000) },
            FileCandidate { path: r"E:\d\dup.mp3".into(), size: Some(400), duration_ms: None },
            FileCandidate { path: r"E:\e\dup.mp3".into(), size: Some(400), duration_ms: None },
        ]);
        assert_eq!(m.find_by(Some("01 song.MP3"), Some(200), Some(90_500)), MatchOutcome::NameAndSize(r"E:\b\01 Song.mp3".into()));
        assert_eq!(m.find_by(Some("01 Song.mp3"), Some(200), Some(10_000)), MatchOutcome::NotFound);
        assert_eq!(m.find_by(Some("x.mp3"), Some(300), Some(121_000)), MatchOutcome::SizeAndDuration(r"E:\c\renamed.mp3".into()));
        assert!(matches!(m.find_by(Some("dup.mp3"), Some(400), None), MatchOutcome::Ambiguous(v) if v.len() == 2));
        assert!(matches!(m.find_by(Some("01 Song.mp3"), None, None), MatchOutcome::Ambiguous(_)));
        assert_eq!(m.find_by(Some("01 Song.mp3"), None, Some(60_000)), MatchOutcome::NameOnly(r"E:\a\01 Song.mp3".into()));
    }
}
