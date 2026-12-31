//! On-disk thumbnail cache.
//!
//! Layout under the cache dir:
//! * `ab/abcdef…(32 hex)_64.jpg`, `_160.jpg`, `_320.jpg` — thumbs, sharded
//!   by the first two hex digits of the [`ArtId`] (256 shards). The path is a
//!   pure function of (id, size), so lookups are O(1) with no index.
//! * `sources.idx` — append-only log mapping a source path + its file stamp
//!   (mtime, length, and for folder-image/no-art results the folder mtime) to
//!   an [`ArtId`] or "no art". A warm lookup is two `stat`s and one small
//!   JPEG read; the audio file is not opened.

use crate::source::{find_cover_source, ArtOrigin};
use crate::thumb::{self, Thumb, ThumbSize};
use crate::{ArtError, ArtId, Result};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const INDEX_FILE: &str = "sources.idx";
const INDEX_HEADER: &str = "lime-art-index 1";
/// Header written before the rename to Lime; same format, still accepted.
const LEGACY_INDEX_HEADER: &str = "amuse-art-index 1";
/// Disk hits refresh the thumb's mtime (the prune LRU clock) at most this often.
const TOUCH_INTERVAL: Duration = Duration::from_secs(24 * 3600);

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    mtime: u64,
    len: u64,
    /// Folder mtime, when the result depends on the folder's contents.
    dir: Option<u64>,
    id: Option<ArtId>,
}

struct Index {
    map: HashMap<String, Entry>,
    log: Option<File>,
}

/// Cache size statistics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub thumb_files: u64,
    pub thumb_bytes: u64,
    /// Bytes of the source index file.
    pub index_bytes: u64,
    /// Distinct source paths in the index (including "no art" entries).
    pub indexed_sources: u64,
    pub oldest: Option<SystemTime>,
}

/// What [`ArtCache::prune`] removes. Thumb mtime is the LRU clock (refreshed
/// on disk hits at most once a day).
#[derive(Debug, Clone, Default)]
pub struct PrunePolicy {
    /// Remove thumbs not used for longer than this.
    pub max_age: Option<Duration>,
    /// Then remove least-recently-used thumbs until the total is ≤ this.
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub removed_files: u64,
    pub freed_bytes: u64,
    pub remaining_bytes: u64,
}

/// Thread-safe thumbnail cache (share it as `Arc<ArtCache>`).
pub struct ArtCache {
    dir: PathBuf,
    index: Mutex<Index>,
}

fn stamp_of(md: &fs::Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn dir_stamp(p: &Path) -> u64 {
    p.parent().and_then(|d| fs::metadata(d).ok()).map(|m| stamp_of(&m)).unwrap_or(0)
}

fn is_shard_name(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

impl ArtCache {
    /// `art` in Lime's cache folder (not created here): `%LOCALAPPDATA%\Lime`
    /// on Windows, `~/Library/Caches/Lime` on macOS, `$XDG_CACHE_HOME/lime`
    /// elsewhere (the same folder as `lime_db::paths::local_dir`).
    pub fn default_dir() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Lime").join("art"))
        }
        #[cfg(not(windows))]
        {
            let home = || std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute());
            if cfg!(target_os = "macos") {
                return home().map(|h| h.join("Library/Caches/Lime/art"));
            }
            let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home().map(|h| h.join(".cache")))?;
            Some(base.join("lime").join("art"))
        }
    }

    /// Open (creating if needed) a cache rooted at `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        let (map, lines) = load_index(&dir.join(INDEX_FILE));
        let cache = ArtCache { dir, index: Mutex::new(Index { map, log: None }) };
        {
            let mut ix = cache.index.lock().unwrap_or_else(|e| e.into_inner());
            if lines > ix.map.len() * 2 + 1024 {
                let _ = cache.rewrite_index(&ix.map);
            }
            ix.log = cache.open_log();
        }
        Ok(cache)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the thumb for (`id`, `size`) lives (whether or not it exists).
    pub fn thumb_path(&self, id: ArtId, size: ThumbSize) -> PathBuf {
        let hex = id.to_hex();
        self.dir.join(&hex[..2]).join(format!("{hex}_{}.jpg", size.px()))
    }

    pub fn has_thumb(&self, id: ArtId, size: ThumbSize) -> bool {
        self.thumb_path(id, size).is_file()
    }

    /// The cached thumb for a known id, if present on disk.
    pub fn get_by_id(&self, id: ArtId, size: ThumbSize) -> Result<Option<Thumb>> {
        let path = self.thumb_path(id, size);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        touch_if_stale(&path);
        match thumb::decode_thumb(id, size, &bytes) {
            Ok(t) => Ok(Some(t)),
            Err(_) => {
                // Corrupt (e.g. torn write from a crash): drop it, regenerate.
                let _ = fs::remove_file(&path);
                Ok(None)
            }
        }
    }

    /// The thumb for a track (or an image file path): cached if possible,
    /// otherwise resolved, decoded, and all three sizes written to the cache.
    /// `Err(ArtError::NoArt)` when the track has no artwork.
    pub fn get_or_create(&self, source: &Path, size: ThumbSize) -> Result<Thumb> {
        let md = fs::metadata(source)?;
        let (mtime, len) = (stamp_of(&md), md.len());
        let key = source.to_str();
        if let Some(e) = key.and_then(|k| self.lookup(k, mtime, len, source)) {
            match e.id {
                None => return Err(ArtError::NoArt),
                Some(id) => {
                    if let Some(t) = self.get_by_id(id, size)? {
                        return Ok(t);
                    }
                }
            }
        }
        let Some(art) = find_cover_source(source) else {
            if let Some(k) = key {
                self.record(k, Entry { mtime, len, dir: Some(dir_stamp(source)), id: None });
            }
            return Err(ArtError::NoArt);
        };
        let id = ArtId::of_bytes(&art.bytes);
        if let Some(k) = key {
            let dir = matches!(art.origin, ArtOrigin::Folder(_)).then(|| dir_stamp(source));
            self.record(k, Entry { mtime, len, dir, id: Some(id) });
        }
        if let Some(t) = self.get_by_id(id, size)? {
            return Ok(t); // same art already cached via another track
        }
        self.store(id, &art.bytes, size)
    }

    /// The art id for a source without generating thumbs (hashes the source
    /// bytes on an index miss). `Ok(None)` = no artwork. Handy for filling a
    /// DB `artwork_id` column during a scan.
    pub fn resolve_id(&self, source: &Path) -> Result<Option<ArtId>> {
        let md = fs::metadata(source)?;
        let (mtime, len) = (stamp_of(&md), md.len());
        let key = source.to_str();
        if let Some(e) = key.and_then(|k| self.lookup(k, mtime, len, source)) {
            return Ok(e.id);
        }
        let art = find_cover_source(source);
        let id = art.as_ref().map(|a| ArtId::of_bytes(&a.bytes));
        if let Some(k) = key {
            let folder = art.as_ref().is_none_or(|a| matches!(a.origin, ArtOrigin::Folder(_)));
            let dir = folder.then(|| dir_stamp(source));
            self.record(k, Entry { mtime, len, dir, id });
        }
        Ok(id)
    }

    /// Thumbnail arbitrary image bytes (e.g. art pasted in Song Info): writes
    /// all sizes and returns `size`. The id is `thumb.id`.
    pub fn create_from_bytes(&self, bytes: &[u8], size: ThumbSize) -> Result<Thumb> {
        let id = ArtId::of_bytes(bytes);
        if let Some(t) = self.get_by_id(id, size)? {
            return Ok(t);
        }
        self.store(id, bytes, size)
    }

    /// Forget the index entry for `source` (e.g. after editing its artwork).
    pub fn invalidate(&self, source: &Path) {
        if let Some(k) = source.to_str() {
            let mut ix = self.index.lock().unwrap_or_else(|e| e.into_inner());
            if ix.map.remove(k).is_some() {
                append_line(&mut ix.log, &format!("x\t\t\t\t{k}\n"));
            }
        }
    }

    fn lookup(&self, key: &str, mtime: u64, len: u64, source: &Path) -> Option<Entry> {
        let e = *self.index.lock().unwrap_or_else(|e| e.into_inner()).map.get(key)?;
        if e.mtime != mtime || e.len != len {
            return None;
        }
        if let Some(d) = e.dir {
            if dir_stamp(source) != d {
                return None;
            }
        }
        Some(e)
    }

    fn record(&self, key: &str, e: Entry) {
        let mut ix = self.index.lock().unwrap_or_else(|e| e.into_inner());
        if ix.map.get(key) == Some(&e) {
            return;
        }
        ix.map.insert(key.to_owned(), e);
        if !key.contains(['\n', '\r']) {
            append_line(&mut ix.log, &format_entry(key, &e));
        }
    }

    fn store(&self, id: ArtId, bytes: &[u8], want: ThumbSize) -> Result<Thumb> {
        let img = thumb::decode_image(bytes)?;
        let mut result = None;
        for (size, px) in thumb::make_all(img)? {
            let jpg = thumb::encode_jpeg(&px)?;
            self.write_atomic(&self.thumb_path(id, size), &jpg)?;
            if size == want {
                result = Some(thumb::to_thumb(id, size, &px));
            }
        }
        Ok(result.expect("make_all yields every size"))
    }

    fn write_atomic(&self, path: &Path, data: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("{}-{n}.tmp", std::process::id()));
        fs::write(&tmp, data)?;
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            // A concurrent writer of the same id beat us (and the target may
            // be open for reading): its content is identical.
            if !path.is_file() {
                return Err(e.into());
            }
        }
        Ok(())
    }

    fn open_log(&self) -> Option<File> {
        let p = self.dir.join(INDEX_FILE);
        let fresh = !p.exists();
        let mut f = OpenOptions::new().create(true).append(true).open(p).ok()?;
        if fresh {
            f.write_all(format!("{INDEX_HEADER}\n").as_bytes()).ok()?;
        }
        Some(f)
    }

    fn rewrite_index(&self, map: &HashMap<String, Entry>) -> std::io::Result<()> {
        let mut s = String::with_capacity(map.len() * 96 + 32);
        s.push_str(INDEX_HEADER);
        s.push('\n');
        for (k, e) in map {
            if !k.contains(['\n', '\r']) {
                s.push_str(&format_entry(k, e));
            }
        }
        let p = self.dir.join(INDEX_FILE);
        let tmp = self.dir.join("sources.idx.tmp");
        fs::write(&tmp, s)?;
        fs::rename(&tmp, &p)
    }

    /// Compact the source index log (drops superseded lines).
    pub fn compact_index(&self) -> Result<()> {
        let mut ix = self.index.lock().unwrap_or_else(|e| e.into_inner());
        ix.log = None;
        let r = self.rewrite_index(&ix.map);
        ix.log = self.open_log();
        Ok(r?)
    }

    fn thumb_files(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir(&self.dir) else { return out };
        for shard in rd.flatten() {
            if !shard.file_name().to_str().is_some_and(is_shard_name) {
                continue;
            }
            let Ok(files) = fs::read_dir(shard.path()) else { continue };
            for f in files.flatten() {
                let Ok(md) = f.metadata() else { continue };
                if md.is_file() {
                    out.push((f.path(), md.len(), md.modified().unwrap_or(UNIX_EPOCH)));
                }
            }
        }
        out
    }

    /// Size statistics (walks the shard dirs).
    pub fn stats(&self) -> Result<CacheStats> {
        let mut st = CacheStats::default();
        for (_, len, mtime) in self.thumb_files() {
            st.thumb_files += 1;
            st.thumb_bytes += len;
            st.oldest = Some(st.oldest.map_or(mtime, |o| o.min(mtime)));
        }
        st.index_bytes = fs::metadata(self.dir.join(INDEX_FILE)).map(|m| m.len()).unwrap_or(0);
        st.indexed_sources = self.index.lock().unwrap_or_else(|e| e.into_inner()).map.len() as u64;
        Ok(st)
    }

    /// Remove old / least-recently-used thumbs (and stray temp files).
    /// Removed thumbs are simply regenerated on next use.
    pub fn prune(&self, policy: &PrunePolicy) -> Result<PruneReport> {
        let now = SystemTime::now();
        let mut files = self.thumb_files();
        files.sort_by_key(|f| f.2);
        let mut rep = PruneReport::default();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        for (path, len, mtime) in files {
            let age = now.duration_since(mtime).unwrap_or_default();
            let is_tmp = path.extension().is_some_and(|e| e == "tmp");
            let expired = policy.max_age.is_some_and(|m| age > m) || (is_tmp && age > Duration::from_secs(3600));
            let over = policy.max_bytes.is_some_and(|m| total > m);
            if !(expired || over) {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                rep.removed_files += 1;
                rep.freed_bytes += len;
                total -= len;
            }
        }
        rep.remaining_bytes = total;
        Ok(rep)
    }

    /// Delete every thumb and the source index. Only removes what this cache
    /// creates (2-hex-digit shard dirs and the index file).
    pub fn clear(&self) -> Result<()> {
        let mut ix = self.index.lock().unwrap_or_else(|e| e.into_inner());
        ix.log = None;
        ix.map.clear();
        for e in fs::read_dir(&self.dir)?.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if is_shard_name(&name) && e.path().is_dir() {
                fs::remove_dir_all(e.path())?;
            } else if name == INDEX_FILE || name == "sources.idx.tmp" {
                fs::remove_file(e.path())?;
            }
        }
        ix.log = self.open_log();
        Ok(())
    }
}

fn touch_if_stale(path: &Path) {
    let Ok(md) = fs::metadata(path) else { return };
    let stale = md.modified().ok().and_then(|m| SystemTime::now().duration_since(m).ok()).is_some_and(|a| a > TOUCH_INTERVAL);
    if stale {
        if let Ok(f) = OpenOptions::new().write(true).open(path) {
            let _ = f.set_modified(SystemTime::now());
        }
    }
}

fn format_entry(key: &str, e: &Entry) -> String {
    let id = e.id.map_or_else(|| "-".to_owned(), ArtId::to_hex);
    let dir = e.dir.map_or_else(|| "-".to_owned(), |d| d.to_string());
    format!("{id}\t{}\t{}\t{dir}\t{key}\n", e.mtime, e.len)
}

fn append_line(log: &mut Option<File>, line: &str) {
    if let Some(f) = log {
        if f.write_all(line.as_bytes()).is_err() {
            *log = None; // stop logging; in-memory index still works
        }
    }
}

/// Parse the index log. Returns (map, line count). Unknown/corrupt lines are
/// skipped; a missing or foreign header yields an empty index.
fn load_index(path: &Path) -> (HashMap<String, Entry>, usize) {
    let mut map = HashMap::new();
    let Ok(f) = File::open(path) else { return (map, 0) };
    let mut lines = BufReader::new(f).lines();
    match lines.next() {
        Some(Ok(h)) if h == INDEX_HEADER || h == LEGACY_INDEX_HEADER => {}
        _ => return (map, usize::MAX / 4), // force a rewrite
    }
    let mut n = 0;
    for line in lines.map_while(|l| l.ok()) {
        n += 1;
        let mut it = line.splitn(5, '\t');
        let (Some(id), Some(mt), Some(len), Some(dir), Some(key)) = (it.next(), it.next(), it.next(), it.next(), it.next())
        else {
            continue;
        };
        if id == "x" {
            map.remove(key);
            continue;
        }
        let id = if id == "-" {
            None
        } else {
            match ArtId::from_hex(id) {
                Some(i) => Some(i),
                None => continue,
            }
        };
        let (Ok(mtime), Ok(len)) = (mt.parse(), len.parse()) else { continue };
        let dir = if dir == "-" { None } else { dir.parse().ok() };
        map.insert(key.to_owned(), Entry { mtime, len, dir, id });
    }
    (map, n)
}
