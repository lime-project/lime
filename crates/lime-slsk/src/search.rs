//! Search-result helpers: group responses into "album" folders (user +
//! directory), filter by format/quality, match against a wanted tracklist,
//! and rank candidates.

use std::collections::BTreeMap;

use crate::model::{FileEntry, SearchResponse};

/// Extensions treated as audio.
pub const AUDIO_EXTS: &[&str] = &[
    "flac", "mp3", "m4a", "aac", "ogg", "opus", "wav", "aiff", "aif", "ape", "wv", "wma", "alac",
    "tta", "dsf", "dff", "mpc",
];

/// Extensions treated as lossless.
pub const LOSSLESS_EXTS: &[&str] = &[
    "flac", "wav", "aiff", "aif", "ape", "wv", "alac", "tta", "dsf", "dff",
];

pub fn is_audio_ext(ext: &str) -> bool {
    AUDIO_EXTS.contains(&ext)
}

pub fn is_lossless_ext(ext: &str) -> bool {
    LOSSLESS_EXTS.contains(&ext)
}

/// All files of one user in one remote directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumCandidate {
    pub user: String,
    /// Remote directory (with `\` separators).
    pub dir: String,
    /// Files with their full remote paths, sorted by path.
    pub files: Vec<FileEntry>,
    pub free_slot: bool,
    pub avg_speed: u32,
    pub queue_length: u32,
}

impl AlbumCandidate {
    pub fn audio_files(&self) -> impl Iterator<Item = &FileEntry> {
        self.files.iter().filter(|f| is_audio_ext(&f.ext()))
    }
    pub fn track_count(&self) -> usize {
        self.audio_files().count()
    }
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
    /// True if there is at least one audio file and all audio files are lossless.
    pub fn is_lossless(&self) -> bool {
        let mut any = false;
        for f in self.audio_files() {
            if !is_lossless_ext(&f.ext()) {
                return false;
            }
            any = true;
        }
        any
    }
    /// Most common audio extension.
    pub fn dominant_ext(&self) -> Option<String> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for f in self.audio_files() {
            *counts.entry(f.ext()).or_default() += 1;
        }
        counts.into_iter().max_by_key(|(_, n)| *n).map(|(e, _)| e)
    }
    /// Lowest reported bitrate among audio files.
    pub fn min_bitrate(&self) -> Option<u32> {
        self.audio_files().filter_map(|f| f.bitrate()).min()
    }
    /// Last path component of the directory (usually the album name).
    pub fn folder_name(&self) -> &str {
        crate::model::base_name(&self.dir)
    }
}

/// Group search responses by (user, directory).
pub fn group_by_folder(responses: &[SearchResponse]) -> Vec<AlbumCandidate> {
    let mut map: BTreeMap<(String, String), AlbumCandidate> = BTreeMap::new();
    for r in responses {
        for f in &r.files {
            let key = (r.username.clone(), f.dir().to_string());
            let c = map.entry(key).or_insert_with(|| AlbumCandidate {
                user: r.username.clone(),
                dir: f.dir().to_string(),
                files: Vec::new(),
                free_slot: r.free_slot,
                avg_speed: r.avg_speed,
                queue_length: r.queue_length,
            });
            // Later responses from the same user carry fresher stats.
            c.free_slot = r.free_slot;
            c.avg_speed = r.avg_speed;
            c.queue_length = r.queue_length;
            if !c.files.iter().any(|g| g.path == f.path) {
                c.files.push(f.clone());
            }
        }
    }
    let mut v: Vec<_> = map.into_values().collect();
    for c in &mut v {
        c.files.sort_by(|a, b| a.path.cmp(&b.path));
    }
    v
}

/// Quality / availability filter.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Keep only lossless audio files.
    pub lossless_only: bool,
    /// If non-empty, keep only these (lower-case) extensions.
    pub extensions: Vec<String>,
    /// Minimum bitrate (kbps) for lossy files that report one.
    pub min_bitrate: Option<u32>,
    pub min_bit_depth: Option<u32>,
    pub min_sample_rate: Option<u32>,
    pub free_slot_only: bool,
    pub max_queue: Option<u32>,
    /// Minimum number of audio tracks remaining in a folder.
    pub min_tracks: usize,
}

impl Filter {
    pub fn accepts_file(&self, f: &FileEntry) -> bool {
        let ext = f.ext();
        if !is_audio_ext(&ext) {
            return false;
        }
        if self.lossless_only && !is_lossless_ext(&ext) {
            return false;
        }
        if !self.extensions.is_empty() && !self.extensions.contains(&ext) {
            return false;
        }
        if let (Some(min), false) = (self.min_bitrate, is_lossless_ext(&ext)) {
            if f.bitrate().is_some_and(|b| b < min) {
                return false;
            }
        }
        if let (Some(min), Some(d)) = (self.min_bit_depth, f.bit_depth()) {
            if d < min {
                return false;
            }
        }
        if let (Some(min), Some(s)) = (self.min_sample_rate, f.sample_rate()) {
            if s < min {
                return false;
            }
        }
        true
    }

    /// Keep candidates passing the availability tests whose audio files all
    /// pass the file test (non-audio files such as cover art are kept).
    pub fn apply(&self, candidates: Vec<AlbumCandidate>) -> Vec<AlbumCandidate> {
        candidates
            .into_iter()
            .filter(|c| {
                if self.free_slot_only && !c.free_slot {
                    return false;
                }
                if self.max_queue.is_some_and(|m| c.queue_length > m) {
                    return false;
                }
                let n = c.track_count();
                n > 0 && n >= self.min_tracks && c.audio_files().all(|f| self.accepts_file(f))
            })
            .collect()
    }
}

/// A track we want, e.g. from a MusicBrainz release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantedTrack {
    pub title: String,
    pub duration_secs: Option<u32>,
}

/// Result of matching a folder against a tracklist.
#[derive(Debug, Clone, PartialEq)]
pub struct TracklistMatch {
    /// `(wanted index, index into candidate.files)`.
    pub matched: Vec<(usize, usize)>,
    /// Wanted indices without a matching file.
    pub missing: Vec<usize>,
    /// Audio files not matched to any wanted track.
    pub extra: usize,
    /// Fraction of wanted tracks found (0..=1).
    pub coverage: f64,
}

impl TracklistMatch {
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }
}

/// The words of a title / file name ([`lime_search::words`]: folded, so
/// "Beyoncé" = "beyonce", "A$AP" = "asap", "Don't" = "dont"), with the
/// extension and a leading track number removed.
fn title_words(s: &str) -> Vec<lime_search::Word> {
    let base = crate::model::base_name(s);
    let stem = match base.rfind('.') {
        Some(i) if base.len() - i <= 6 => &base[..i],
        _ => base,
    };
    // File names often use "_" between words.
    let stem = stem.replace('_', " ");
    let words = lime_search::words(&stem);
    // Drop a leading track number like "01", "1", "a1", "101" (disc+track).
    let skip = words
        .first()
        .map(|w| {
            let w = &w.joined;
            let digits = w.trim_start_matches(|c: char| c.is_ascii_alphabetic());
            usize::from(
                !digits.is_empty()
                    && digits.len() <= 3
                    && w.len() - digits.len() <= 1
                    && digits.chars().all(|c| c.is_ascii_digit())
                    && words.len() > 1,
            )
        })
        .unwrap_or(0);
    words.into_iter().skip(skip).collect()
}

/// Lower-case word tokens of a title / file name (folded like library
/// search), with the extension and leading track numbers removed.
pub fn normalize_title(s: &str) -> Vec<String> {
    title_words(s)
        .into_iter()
        .flat_map(|w| if w.parts.is_empty() { vec![w.joined] } else { w.parts })
        .collect()
}

/// Similarity of a wanted title to a file name (fraction of the wanted
/// title's words present in the file name). Words match in their joined or
/// split forms ("AC/DC" = "acdc" = "ac dc") and with "&" = "and".
pub fn title_similarity(wanted: &str, file: &str) -> f64 {
    let w = title_words(wanted);
    if w.is_empty() {
        return 0.0;
    }
    let mut have: std::collections::HashSet<String> = std::collections::HashSet::new();
    for f in title_words(file) {
        have.extend(f.alts.iter().map(|a| a.to_string()));
        have.extend(f.parts);
        have.insert(f.joined);
    }
    let hits = w
        .iter()
        .filter(|t| {
            have.contains(&t.joined)
                || (!t.parts.is_empty() && t.parts.iter().all(|p| have.contains(p)))
                || t.alts.iter().any(|a| have.contains(*a))
        })
        .count();
    hits as f64 / w.len() as f64
}

/// Match a candidate folder against a wanted tracklist. A file matches a
/// track if at least 80% of the title words are present and (when both
/// durations are known) the durations differ by at most `tolerance_secs`.
pub fn match_tracklist(
    c: &AlbumCandidate,
    wanted: &[WantedTrack],
    tolerance_secs: u32,
) -> TracklistMatch {
    let audio: Vec<usize> = c
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| is_audio_ext(&f.ext()))
        .map(|(i, _)| i)
        .collect();
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for (wi, w) in wanted.iter().enumerate() {
        for &fi in &audio {
            let f = &c.files[fi];
            let sim = title_similarity(&w.title, &f.path);
            if sim < 0.8 {
                continue;
            }
            let mut score = sim;
            if let (Some(a), Some(b)) = (w.duration_secs, f.duration()) {
                let diff = a.abs_diff(b);
                if diff > tolerance_secs {
                    continue;
                }
                score += 0.5 - (diff as f64 / (tolerance_secs.max(1) as f64 * 2.0));
            }
            pairs.push((score, wi, fi));
        }
    }
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut used_w = vec![false; wanted.len()];
    let mut used_f = vec![false; c.files.len()];
    let mut matched = Vec::new();
    for (_, wi, fi) in pairs {
        if !used_w[wi] && !used_f[fi] {
            used_w[wi] = true;
            used_f[fi] = true;
            matched.push((wi, fi));
        }
    }
    matched.sort();
    let missing: Vec<usize> = (0..wanted.len()).filter(|&i| !used_w[i]).collect();
    let extra = audio.iter().filter(|&&i| !used_f[i]).count();
    let coverage = if wanted.is_empty() {
        1.0
    } else {
        matched.len() as f64 / wanted.len() as f64
    };
    TracklistMatch {
        matched,
        missing,
        extra,
        coverage,
    }
}

/// Ranking preferences.
#[derive(Debug, Clone)]
pub struct Preferences {
    pub prefer_lossless: bool,
    /// Wanted tracklist; empty = no tracklist matching.
    pub wanted: Vec<WantedTrack>,
    pub duration_tolerance_secs: u32,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            prefer_lossless: true,
            wanted: Vec::new(),
            duration_tolerance_secs: 3,
        }
    }
}

/// A ranked candidate.
#[derive(Debug, Clone)]
pub struct Ranked {
    pub candidate: AlbumCandidate,
    pub score: f64,
    pub tracklist: Option<TracklistMatch>,
}

/// Score one candidate (higher is better).
pub fn score(c: &AlbumCandidate, prefs: &Preferences) -> (f64, Option<TracklistMatch>) {
    let mut s = 0.0;
    if c.free_slot {
        s += 30.0;
    }
    if prefs.prefer_lossless && c.is_lossless() {
        s += 40.0;
        if c.audio_files()
            .any(|f| f.bit_depth().is_some_and(|d| d >= 24))
        {
            s += 2.0;
        }
    } else if let Some(b) = c.min_bitrate() {
        s += (b.min(320) as f64) / 32.0; // up to +10
    }
    s -= (c.queue_length.min(100) as f64) * 0.2;
    s += ((c.avg_speed as f64) + 1.0).log10() * 3.0;
    let tl = if prefs.wanted.is_empty() {
        None
    } else {
        let m = match_tracklist(c, &prefs.wanted, prefs.duration_tolerance_secs);
        s += m.coverage * 60.0;
        if m.is_complete() {
            s += 20.0;
        }
        s -= (m.extra.min(20) as f64) * 0.5;
        Some(m)
    };
    (s, tl)
}

/// Rank candidates best-first. Ties break on free slot, then user/dir.
pub fn rank(candidates: Vec<AlbumCandidate>, prefs: &Preferences) -> Vec<Ranked> {
    let mut v: Vec<Ranked> = candidates
        .into_iter()
        .map(|c| {
            let (score, tracklist) = score(&c, prefs);
            Ranked {
                candidate: c,
                score,
                tracklist,
            }
        })
        .collect();
    v.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(b.candidate.free_slot.cmp(&a.candidate.free_slot))
            .then(a.candidate.user.cmp(&b.candidate.user))
            .then(a.candidate.dir.cmp(&b.candidate.dir))
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, dur: u32, attrs: &[(u32, u32)]) -> FileEntry {
        let mut a = vec![(1, dur)];
        a.extend_from_slice(attrs);
        FileEntry {
            path: path.into(),
            size: 1000,
            extension: String::new(),
            attrs: a,
        }
    }

    fn responses() -> Vec<SearchResponse> {
        vec![
            SearchResponse {
                username: "alice".into(),
                token: 1,
                files: vec![
                    f("M\\Band\\Album [FLAC]\\01 - Intro.flac", 60, &[(5, 16)]),
                    f("M\\Band\\Album [FLAC]\\02 - Song Two.flac", 200, &[(5, 16)]),
                    f("M\\Band\\Album [FLAC]\\03 - Outro.flac", 90, &[(5, 16)]),
                    f("M\\Band\\Album [FLAC]\\cover.jpg", 0, &[]),
                    f("M\\Band\\Other\\x.flac", 100, &[]),
                ],
                free_slot: false,
                avg_speed: 1_000_000,
                queue_length: 10,
                private_files: vec![],
            },
            SearchResponse {
                username: "bob".into(),
                token: 1,
                files: vec![
                    f("Music\\Album\\1. Intro.mp3", 61, &[(0, 320)]),
                    f("Music\\Album\\2. Song Two.mp3", 200, &[(0, 320)]),
                    f("Music\\Album\\3. Outro.mp3", 90, &[(0, 320)]),
                ],
                free_slot: true,
                avg_speed: 50_000,
                queue_length: 0,
                private_files: vec![],
            },
            SearchResponse {
                username: "carol".into(),
                token: 1,
                files: vec![
                    f("A\\Album\\01 Intro.mp3", 60, &[(0, 128)]),
                    f("A\\Album\\02 Song Two.mp3", 200, &[(0, 128)]),
                ],
                free_slot: true,
                avg_speed: 50_000,
                queue_length: 0,
                private_files: vec![],
            },
        ]
    }

    fn wanted() -> Vec<WantedTrack> {
        vec![
            WantedTrack {
                title: "Intro".into(),
                duration_secs: Some(60),
            },
            WantedTrack {
                title: "Song Two".into(),
                duration_secs: Some(201),
            },
            WantedTrack {
                title: "Outro".into(),
                duration_secs: Some(90),
            },
        ]
    }

    #[test]
    fn grouping() {
        let g = group_by_folder(&responses());
        assert_eq!(g.len(), 4);
        let a = g.iter().find(|c| c.dir.ends_with("Album [FLAC]")).unwrap();
        assert_eq!(a.user, "alice");
        assert_eq!(a.files.len(), 4);
        assert_eq!(a.track_count(), 3);
        assert!(a.is_lossless());
        assert_eq!(a.dominant_ext().as_deref(), Some("flac"));
        assert_eq!(a.folder_name(), "Album [FLAC]");
    }

    #[test]
    fn normalize() {
        assert_eq!(normalize_title("01 - Song Two.flac"), vec!["song", "two"]);
        assert_eq!(normalize_title("A1. Intro.mp3"), vec!["intro"]);
        assert_eq!(normalize_title("1979.flac"), vec!["1979"]);
        assert!((title_similarity("Song Two", "x\\02 song two.mp3") - 1.0).abs() < 1e-9);
        assert_eq!(normalize_title("01_Song_Two.flac"), vec!["song", "two"]);
        assert_eq!(normalize_title("03 - Don’t Stop Me Now.flac"), vec!["dont", "stop", "me", "now"]);
        let sim = |w: &str, f: &str| title_similarity(w, f);
        assert_eq!(sim("Déjà Vu", "x\\05 - Deja Vu.flac"), 1.0);
        assert_eq!(sim("Praise the Lord (Da Shine)", "A$AP Rocky\\Testing\\07. Praise The Lord (Da Shine).flac"), 1.0);
        assert_eq!(sim("Don't Stop Me Now", "01 Dont Stop Me Now.mp3"), 1.0);
        assert_eq!(sim("Hells Bells", "AC-DC - Hells Bells.flac"), 1.0);
        assert_eq!(sim("Rock & Roll", "02 - Rock and Roll.flac"), 1.0);
        assert_eq!(sim("Rock and Roll", "02 - Rock 'n' Roll.flac"), 1.0);
        assert_eq!(sim("TNT", "04 T-N-T.flac"), 1.0);
        assert_eq!(sim("T.N.T.", "04 TNT.flac"), 1.0);
        assert_eq!(sim("Song Two", "01.Song.Two.flac"), 1.0);
        assert_eq!(sim("Jay Z Interlude", "09 Jay-Z Interlude.flac"), 1.0);
        assert!(sim("Song Two", "x\\02 Song Three.mp3") < 0.8);
    }

    #[test]
    fn filters() {
        let g = group_by_folder(&responses());
        let lossless = Filter {
            lossless_only: true,
            min_tracks: 2,
            ..Default::default()
        }
        .apply(g.clone());
        assert_eq!(lossless.len(), 1);
        let hq = Filter {
            min_bitrate: Some(256),
            free_slot_only: true,
            ..Default::default()
        }
        .apply(g);
        assert_eq!(hq.len(), 1);
        assert_eq!(hq[0].user, "bob");
    }

    #[test]
    fn tracklist_and_rank() {
        let g = group_by_folder(&responses());
        let bob = g.iter().find(|c| c.user == "bob").unwrap();
        let m = match_tracklist(bob, &wanted(), 3);
        assert!(m.is_complete());
        assert_eq!(m.matched.len(), 3);
        let carol = g.iter().find(|c| c.user == "carol").unwrap();
        let m = match_tracklist(carol, &wanted(), 3);
        assert_eq!(m.missing, vec![2]);
        // Duration far off -> no match.
        let strict = match_tracklist(bob, &wanted(), 0);
        assert_eq!(strict.missing, vec![0, 1]);

        let prefs = Preferences {
            wanted: wanted(),
            ..Default::default()
        };
        let r = rank(g, &prefs);
        assert_eq!(r[0].candidate.user, "alice"); // complete + lossless
        assert_eq!(r[1].candidate.user, "bob"); // complete, free slot
        assert!(r.last().unwrap().score < r[1].score);
    }
}
