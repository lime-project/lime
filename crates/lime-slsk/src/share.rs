//! Optional sharing: configuration and the share index.
//!
//! Sharing is OFF by default. When enabled, only files inside the folders
//! the user picked are indexed; symlinks are never followed and every
//! resolved path is checked to still lie inside its root. Peers only ever
//! see virtual paths (`<alias>\sub\file.ext`), never real local paths.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::model::{attr, FileEntry, Folder};

/// One shared root folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolder {
    pub path: PathBuf,
    /// Name peers see instead of the real path. Defaults to the folder name.
    pub virtual_name: Option<String>,
}

/// Sharing / upload configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareConfig {
    /// Master switch; nothing is shared or uploaded when false.
    pub enabled: bool,
    pub folders: Vec<SharedFolder>,
    /// Case-insensitive glob patterns (`*`, `?`) matched against file and
    /// directory names, e.g. `*.tmp`, `private`, `*.cue`.
    pub exclude: Vec<String>,
    /// Share hidden files/dirs (names starting with `.`; Windows hidden attr).
    pub include_hidden: bool,
    /// Concurrent upload slots.
    pub upload_slots: u32,
    /// Global upload speed limit in KiB/s; 0 = unlimited.
    pub speed_limit_kib: u32,
    /// Max files a single user may have queued.
    pub max_queued_per_user: u32,
    /// Users who may not browse, search or download from us.
    pub banned_users: Vec<String>,
    /// Max results returned per search request.
    pub max_search_results: usize,
}

impl Default for ShareConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            folders: Vec::new(),
            exclude: Vec::new(),
            include_hidden: false,
            upload_slots: 2,
            speed_limit_kib: 0,
            max_queued_per_user: 100,
            banned_users: Vec::new(),
            max_search_results: 100,
        }
    }
}

impl ShareConfig {
    pub fn is_banned(&self, user: &str) -> bool {
        self.banned_users
            .iter()
            .any(|b| b.eq_ignore_ascii_case(user))
    }
}

/// Case-insensitive glob match supporting `*` and `?`.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[derive(Debug, Clone)]
struct IndexedFile {
    dir: u32,
    name: String,
    size: u64,
    attrs: Vec<(u32, u32)>,
    real: PathBuf,
    root: u32,
}

/// Optional attribute provider (bitrate, duration, ...) for a local file.
pub type AttrFn<'a> = &'a dyn Fn(&Path) -> Vec<(u32, u32)>;

/// Immutable index of shared files.
#[derive(Debug, Clone, Default)]
pub struct ShareIndex {
    roots: Vec<PathBuf>,
    dirs: Vec<String>,
    dir_files: Vec<Vec<u32>>,
    dir_by_name: HashMap<String, u32>,
    files: Vec<IndexedFile>,
    by_path: HashMap<String, u32>,
    words: HashMap<String, Vec<u32>>,
}

/// Lower-case alphanumeric words of a string.
fn words_of(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
}

fn sanitize_alias(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| {
            if c == '\\' || c == '/' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let t = t.trim().to_string();
    if t.is_empty() {
        "Shared".into()
    } else {
        t
    }
}

#[cfg(windows)]
fn is_hidden_attr(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x2 != 0
}

#[cfg(not(windows))]
fn is_hidden_attr(_md: &fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
fn is_reparse_point(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_md: &fs::Metadata) -> bool {
    false
}

impl ShareIndex {
    /// An empty index (sharing disabled).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Scan the configured folders using the built-in attribute reader
    /// (FLAC STREAMINFO). Returns an empty index when sharing is disabled.
    pub fn scan(cfg: &ShareConfig) -> io::Result<Self> {
        Self::scan_with(cfg, &basic_audio_attrs)
    }

    /// Scan with a caller-supplied attribute provider.
    pub fn scan_with(cfg: &ShareConfig, attrs: AttrFn) -> io::Result<Self> {
        let mut idx = Self::default();
        if !cfg.enabled {
            return Ok(idx);
        }
        let mut aliases = BTreeSet::new();
        for sf in &cfg.folders {
            let root = match fs::canonicalize(&sf.path) {
                Ok(r) if r.is_dir() => r,
                _ => continue,
            };
            let base = sf.virtual_name.clone().unwrap_or_else(|| {
                root.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Shared".into())
            });
            let base = sanitize_alias(&base);
            let mut alias = base.clone();
            let mut n = 2;
            while !aliases.insert(alias.to_lowercase()) {
                alias = format!("{base} ({n})");
                n += 1;
            }
            let root_id = idx.roots.len() as u32;
            idx.roots.push(root.clone());
            idx.walk(cfg, attrs, root_id, &root, &alias, 0)?;
        }
        Ok(idx)
    }

    fn walk(
        &mut self,
        cfg: &ShareConfig,
        attrs: AttrFn,
        root_id: u32,
        dir: &Path,
        vdir: &str,
        depth: usize,
    ) -> io::Result<()> {
        if depth > 64 {
            return Ok(());
        }
        let rd = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => return Ok(()),
        };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        let mut files = Vec::new();
        let mut subdirs = Vec::new();
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            // symlink_metadata: never follow links/junctions out of the root.
            let md = match fs::symlink_metadata(e.path()) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if md.file_type().is_symlink() || is_reparse_point(&md) {
                continue;
            }
            if !cfg.include_hidden && (name.starts_with('.') || is_hidden_attr(&md)) {
                continue;
            }
            if cfg.exclude.iter().any(|p| glob_match(p, &name)) {
                continue;
            }
            if md.is_dir() {
                subdirs.push((name, e.path()));
            } else if md.is_file() && !name.ends_with(".part") {
                files.push((name, e.path(), md.len()));
            }
        }
        if !files.is_empty() {
            let dir_id = self.dirs.len() as u32;
            self.dirs.push(vdir.to_string());
            self.dir_by_name.insert(vdir.to_string(), dir_id);
            let mut ids = Vec::new();
            for (name, real, size) in files {
                let id = self.files.len() as u32;
                let vpath = format!("{vdir}\\{name}");
                for w in words_of(&vpath).collect::<BTreeSet<_>>() {
                    self.words.entry(w).or_default().push(id);
                }
                self.by_path.insert(vpath, id);
                self.files.push(IndexedFile {
                    dir: dir_id,
                    attrs: attrs(&real),
                    name,
                    size,
                    real,
                    root: root_id,
                });
                ids.push(id);
            }
            self.dir_files.push(ids);
        }
        for (name, path) in subdirs {
            self.walk(
                cfg,
                attrs,
                root_id,
                &path,
                &format!("{vdir}\\{name}"),
                depth + 1,
            )?;
        }
        Ok(())
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn dir_count(&self) -> usize {
        self.dirs.len()
    }

    fn entry(&self, id: u32, full_path: bool) -> FileEntry {
        let f = &self.files[id as usize];
        let ext = match f.name.rfind('.') {
            Some(i) => f.name[i + 1..].to_ascii_lowercase(),
            None => String::new(),
        };
        FileEntry {
            path: if full_path {
                format!("{}\\{}", self.dirs[f.dir as usize], f.name)
            } else {
                f.name.clone()
            },
            size: f.size,
            extension: ext,
            attrs: f.attrs.clone(),
        }
    }

    /// Resolve a virtual path to `(real path, size)`, re-checking that the
    /// real file still exists and lies inside its share root.
    pub fn resolve(&self, virtual_path: &str) -> Option<(PathBuf, u64)> {
        let id = *self.by_path.get(virtual_path)?;
        let f = &self.files[id as usize];
        let real = fs::canonicalize(&f.real).ok()?;
        if !real.starts_with(&self.roots[f.root as usize]) {
            return None;
        }
        let md = fs::metadata(&real).ok()?;
        md.is_file().then_some((real, md.len()))
    }

    pub fn contains(&self, virtual_path: &str) -> bool {
        self.by_path.contains_key(virtual_path)
    }

    /// Search with Soulseek-style terms: all words must match; `-word`
    /// excludes; `*part` matches a word substring. `excluded_phrases`
    /// (from the server) are filtered out.
    pub fn search(&self, query: &str, max: usize, excluded_phrases: &[String]) -> Vec<FileEntry> {
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        let mut partial = Vec::new();
        for t in query.split_whitespace() {
            if let Some(x) = t.strip_prefix('-') {
                exclude.extend(words_of(x));
            } else if let Some(x) = t.strip_prefix('*') {
                partial.extend(words_of(x));
            } else {
                include.extend(words_of(t));
            }
        }
        if include.is_empty() || max == 0 {
            return Vec::new();
        }
        let mut lists: Vec<&Vec<u32>> = Vec::new();
        for w in &include {
            match self.words.get(w) {
                Some(l) => lists.push(l),
                None => return Vec::new(),
            }
        }
        lists.sort_by_key(|l| l.len());
        let mut out = Vec::new();
        'cand: for &id in lists[0] {
            for l in &lists[1..] {
                if l.binary_search(&id).is_err() {
                    continue 'cand;
                }
            }
            let entry = self.entry(id, true);
            let lower = entry.path.to_lowercase();
            if exclude.iter().any(|x| words_of(&lower).any(|w| w == *x))
                || !partial.iter().all(|p| lower.contains(p.as_str()))
                || excluded_phrases
                    .iter()
                    .any(|p| !p.is_empty() && lower.contains(&p.to_lowercase()))
            {
                continue;
            }
            out.push(entry);
            if out.len() >= max {
                break;
            }
        }
        out
    }

    /// Contents of a virtual directory and all its subfolders (as the
    /// protocol documents the answer), or empty if not shared. The path
    /// matches exactly, or else ignoring case and separators.
    pub fn folder_contents(&self, vdir: &str) -> Vec<Folder> {
        let exact = vdir.trim_end_matches('\\');
        let root = match self.dir_by_name.get(exact) {
            Some(&d) => self.dirs[d as usize].clone(),
            None => exact.to_string(),
        };
        if root.is_empty() {
            return Vec::new();
        }
        (0..self.dirs.len())
            .filter(|&d| crate::client::folder_within(&self.dirs[d], &root))
            .map(|d| Folder {
                path: self.dirs[d].clone(),
                files: self.dir_files[d]
                    .iter()
                    .map(|&id| self.entry(id, false))
                    .collect(),
            })
            .collect()
    }

    /// The complete share list (for `SharedFileListResponse`).
    pub fn all_folders(&self) -> Vec<Folder> {
        (0..self.dirs.len())
            .map(|d| Folder {
                path: self.dirs[d].clone(),
                files: self.dir_files[d]
                    .iter()
                    .map(|&id| self.entry(id, false))
                    .collect(),
            })
            .collect()
    }
}

/// Built-in attribute reader: FLAC STREAMINFO (sample rate, bit depth,
/// duration). Other formats get no attributes unless the caller supplies a
/// provider via [`ShareIndex::scan_with`].
pub fn basic_audio_attrs(path: &Path) -> Vec<(u32, u32)> {
    let is_flac = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("flac"));
    if !is_flac {
        return Vec::new();
    }
    let mut head = [0u8; 42];
    let ok = fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok();
    if !ok {
        return Vec::new();
    }
    parse_flac_streaminfo(&head).unwrap_or_default()
}

/// Parse the first 42 bytes of a FLAC file (`fLaC` + STREAMINFO block).
pub fn parse_flac_streaminfo(b: &[u8]) -> Option<Vec<(u32, u32)>> {
    if b.len() < 42 || &b[0..4] != b"fLaC" || b[4] & 0x7f != 0 {
        return None;
    }
    let si = &b[8..42];
    // Bytes 10..18 of STREAMINFO: 20 bits sample rate, 3 bits channels-1,
    // 5 bits bps-1, 36 bits total samples.
    let x = u64::from_be_bytes([
        si[10], si[11], si[12], si[13], si[14], si[15], si[16], si[17],
    ]);
    let rate = (x >> 44) as u32;
    let bps = ((x >> 36) & 0x1f) as u32 + 1;
    let total = x & 0xF_FFFF_FFFF;
    if rate == 0 {
        return None;
    }
    let mut v = vec![(attr::SAMPLE_RATE, rate), (attr::BIT_DEPTH, bps)];
    if total > 0 {
        v.push((attr::DURATION, (total / rate as u64) as u32));
    }
    Some(v)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Minimal FLAC header with the given rate / bits / total samples.
    pub fn flac_header(rate: u32, bits: u32, total: u64) -> Vec<u8> {
        let mut v = b"fLaC".to_vec();
        v.extend_from_slice(&[0x80, 0, 0, 34]); // last block, STREAMINFO, len 34
        let mut si = [0u8; 34];
        let x: u64 = ((rate as u64) << 44) | (1u64 << 41) | (((bits - 1) as u64) << 36) | total;
        si[10..18].copy_from_slice(&x.to_be_bytes());
        v.extend_from_slice(&si);
        v
    }

    #[test]
    fn globbing() {
        assert!(glob_match("*.tmp", "a.TMP"));
        assert!(glob_match("priv*", "Private stuff"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("*.tmp", "a.tmpx"));
        assert!(glob_match("*", ""));
    }

    #[test]
    fn flac_streaminfo() {
        let h = flac_header(96000, 24, 96000 * 125);
        let a = parse_flac_streaminfo(&h).unwrap();
        assert!(a.contains(&(attr::SAMPLE_RATE, 96000)));
        assert!(a.contains(&(attr::BIT_DEPTH, 24)));
        assert!(a.contains(&(attr::DURATION, 125)));
        assert!(parse_flac_streaminfo(b"nope").is_none());
    }

    pub fn make_tree(root: &Path) {
        let album = root.join("Artist").join("Album");
        fs::create_dir_all(&album).unwrap();
        fs::write(
            album.join("01 - Intro.flac"),
            flac_header(44100, 16, 44100 * 60),
        )
        .unwrap();
        fs::write(album.join("02 - Song Two.flac"), vec![1u8; 5000]).unwrap();
        fs::write(album.join("cover.jpg"), b"jpg").unwrap();
        fs::write(album.join("notes.tmp"), b"x").unwrap();
        fs::create_dir_all(root.join("Private")).unwrap();
        fs::write(root.join("Private").join("secret song.flac"), b"x").unwrap();
        fs::write(root.join(".hidden.flac"), b"x").unwrap();
    }

    #[test]
    fn scan_search_browse() {
        let tmp = tempfile::tempdir().unwrap();
        make_tree(tmp.path());
        let mut cfg = ShareConfig {
            folders: vec![SharedFolder {
                path: tmp.path().to_path_buf(),
                virtual_name: Some("Lime".into()),
            }],
            exclude: vec!["*.tmp".into(), "private".into()],
            ..Default::default()
        };
        // Disabled -> empty.
        assert_eq!(ShareIndex::scan(&cfg).unwrap().file_count(), 0);
        cfg.enabled = true;
        let idx = ShareIndex::scan(&cfg).unwrap();
        assert_eq!(idx.file_count(), 3, "{:?}", idx.by_path.keys());
        assert_eq!(idx.dir_count(), 1);
        let r = idx.search("song two", 10, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].path, "Lime\\Artist\\Album\\02 - Song Two.flac");
        assert!(idx.search("secret", 10, &[]).is_empty());
        assert!(idx.search("hidden", 10, &[]).is_empty());
        assert_eq!(idx.search("album", 10, &[]).len(), 3);
        assert_eq!(idx.search("album -intro", 10, &[]).len(), 2);
        assert_eq!(idx.search("album *son", 10, &[]).len(), 1);
        assert_eq!(idx.search("album", 2, &[]).len(), 2);
        assert!(idx.search("album", 10, &["song two".into()]).len() == 2);
        assert!(idx.search("", 10, &[]).is_empty());
        let intro = idx.search("intro", 10, &[]);
        assert_eq!(intro[0].duration(), Some(60));

        let f = idx.folder_contents("Lime\\Artist\\Album");
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].files.len(), 3);
        assert_eq!(f[0].files[0].path, "01 - Intro.flac");
        assert!(idx.folder_contents("Lime\\Private").is_empty());
        assert_eq!(idx.all_folders().len(), 1);

        let (real, size) = idx
            .resolve("Lime\\Artist\\Album\\02 - Song Two.flac")
            .unwrap();
        assert_eq!(size, 5000);
        assert!(real.starts_with(fs::canonicalize(tmp.path()).unwrap()));
        assert!(idx.resolve("Lime\\Private\\secret song.flac").is_none());
        assert!(idx.resolve("..\\..\\Windows\\win.ini").is_none());
        // No real path leaks into virtual paths.
        let tmp_str = tmp.path().to_string_lossy().to_lowercase();
        for f in idx.all_folders() {
            assert!(!f.path.to_lowercase().contains(&tmp_str));
        }
    }

    #[test]
    fn duplicate_aliases_are_disambiguated() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        fs::write(a.path().join("x.mp3"), b"1").unwrap();
        fs::write(b.path().join("y.mp3"), b"1").unwrap();
        let cfg = ShareConfig {
            enabled: true,
            folders: vec![
                SharedFolder {
                    path: a.path().into(),
                    virtual_name: Some("M".into()),
                },
                SharedFolder {
                    path: b.path().into(),
                    virtual_name: Some("m".into()),
                },
            ],
            ..Default::default()
        };
        let idx = ShareIndex::scan(&cfg).unwrap();
        assert!(idx.contains("M\\x.mp3"));
        assert!(idx.contains("m (2)\\y.mp3"));
    }
}
