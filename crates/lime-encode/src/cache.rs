//! On-disk transcode cache (`%LOCALAPPDATA%\Lime\transcode`).
//!
//! Entries are keyed by SHA-1 of (source path, size, mtime, profile,
//! options, [`ENCODER_VERSION`]); each is `<key>.m4a` plus a `<key>.rep`
//! sidecar holding the [`EncodeReport`]. Recency is the file's mtime
//! (touched on every hit); when the cache exceeds its byte cap the least
//! recently used entries are deleted. Concurrent requests for the same key
//! encode once (the others wait), so the cache is safe to share between
//! threads.
//!
//! Safety: a cache directory must carry a [`MARKER`] file written by Lime;
//! [`TranscodeCache::open`] refuses a non-empty folder without one (so a
//! mistyped `--cache C:\Users\me\Music` can never be "evicted"), and only
//! names of the form `<40 hex>.m4a` / `<40 hex>.rep` (plus their temp
//! files) are ever counted or deleted.

use crate::{transcode, EncodeOptions, EncodeReport, Error, Gapless, Profile, Result, ENCODER_VERSION};
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// One file to prepare for sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub src: PathBuf,
    pub profile: Profile,
}

/// A ready-to-copy file.
#[derive(Debug, Clone, PartialEq)]
pub struct JobOutput {
    /// The file to copy to the device: a cache entry, or the source itself
    /// for [`Profile::Copy`].
    pub path: PathBuf,
    pub report: EncodeReport,
    /// Served from the cache without encoding.
    pub cached: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheStats {
    pub entries: usize,
    pub bytes: u64,
    pub cap_bytes: u64,
}

pub struct TranscodeCache {
    dir: PathBuf,
    cap: u64,
    total: Mutex<u64>,
    inflight: Mutex<HashSet<String>>,
    cv: Condvar,
}

/// Marker file Lime writes into every transcode cache folder it owns.
pub const MARKER: &str = ".lime-transcode-cache";

/// What a file name in the cache folder is, by its exact shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameKind {
    /// `<key>.m4a`
    Entry,
    /// `<key>.rep`
    Report,
    /// Leftover temp file of an entry (`<key>.m4a.lime-part`, `.rep-tmp`…).
    Temp,
}

/// Classify `name`: `Some` only for `^[0-9a-f]{40}\.(m4a|rep)$` and the
/// cache's own temp suffixes on the same 40-hex key.
fn classify(name: &str) -> Option<NameKind> {
    let (key, rest) = (name.get(..40)?, name.get(40..)?);
    if !key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    match rest {
        ".m4a" => Some(NameKind::Entry),
        ".rep" => Some(NameKind::Report),
        ".rep-tmp" | ".m4a.lime-part" | ".m4a.lime-part.mdat" | ".m4a.amuse-part" | ".m4a.amuse-part.mdat" | ".m4a.mdat" => Some(NameKind::Temp),
        _ => None,
    }
}

fn name_of(p: &Path) -> &str {
    p.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// Make sure `dir` is a cache folder Lime may manage: it has the marker, or
/// is empty/new (the marker is then created). With `adopt_legacy`, a folder
/// that holds only cache-shaped files (a cache from before markers existed)
/// is adopted too. Anything else is refused.
fn claim_dir(dir: &Path, adopt_legacy: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let marker = dir.join(MARKER);
    if std::fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file()) {
        return Ok(());
    }
    let mut empty = true;
    let mut all_ours = true;
    for e in std::fs::read_dir(dir)?.flatten() {
        empty = false;
        let ours = e.file_type().is_ok_and(|t| t.is_file()) && e.file_name().to_str().and_then(classify).is_some();
        all_ours &= ours;
    }
    if empty || (adopt_legacy && all_ours) {
        return std::fs::write(&marker, b"Lime transcode cache. Files here are deleted automatically.\r\n");
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("{} is not a Lime transcode cache (no {MARKER} marker and not empty); refusing to use it", dir.display()),
    ))
}

impl TranscodeCache {
    /// `transcode` in Lime's cache folder: `%LOCALAPPDATA%\Lime` on
    /// Windows, `~/Library/Caches/Lime` on macOS, `$XDG_CACHE_HOME/lime`
    /// elsewhere (the same folder as `lime_db::paths::local_dir`).
    pub fn default_dir() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Lime").join("transcode"))
        }
        #[cfg(not(windows))]
        {
            let home = || std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute());
            if cfg!(target_os = "macos") {
                return home().map(|h| h.join("Library/Caches/Lime/transcode"));
            }
            let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home().map(|h| h.join(".cache")))?;
            Some(base.join("lime").join("transcode"))
        }
    }

    /// Open (creating) a cache in `dir` holding at most `cap_bytes`.
    /// `dir` must be new/empty or carry the [`MARKER`] file; any other
    /// folder is refused. Leftover partial files are removed.
    pub fn open(dir: impl Into<PathBuf>, cap_bytes: u64) -> std::io::Result<Self> {
        Self::open_inner(dir.into(), cap_bytes, false)
    }

    /// Open the cache in [`TranscodeCache::default_dir`]; a pre-marker
    /// cache there (only cache-shaped files) is adopted.
    pub fn open_default(cap_bytes: u64) -> std::io::Result<Self> {
        let dir = Self::default_dir().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no cache folder (LOCALAPPDATA / HOME is not set)"))?;
        Self::open_inner(dir, cap_bytes, true)
    }

    fn open_inner(dir: PathBuf, cap_bytes: u64, adopt_legacy: bool) -> std::io::Result<Self> {
        claim_dir(&dir, adopt_legacy)?;
        let mut total = 0;
        for e in std::fs::read_dir(&dir)?.flatten() {
            let p = e.path();
            if !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            match classify(name_of(&p)) {
                // ".amuse-part": leftovers from before the rename to Lime.
                Some(NameKind::Temp) => {
                    let _ = std::fs::remove_file(&p);
                }
                Some(_) => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                None => {}
            }
        }
        let c = Self { dir, cap: cap_bytes, total: Mutex::new(total), inflight: Mutex::new(HashSet::new()), cv: Condvar::new() };
        c.evict()?;
        Ok(c)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Cache key for a source/profile/options triple (changes whenever the
    /// source file's size or mtime changes).
    pub fn key(src: &Path, profile: Profile, opts: &EncodeOptions) -> std::io::Result<String> {
        let m = std::fs::metadata(src)?;
        let mtime = m.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let abs = std::path::absolute(src).unwrap_or_else(|_| src.to_path_buf());
        let mut path = abs.to_string_lossy().to_string();
        if cfg!(windows) {
            path = path.to_lowercase();
        }
        let mut h = Sha1::new();
        h.update(format!("{path}\0{}\0{mtime}\0{}\0{ENCODER_VERSION}\0{opts:?}", m.len(), profile.id()).as_bytes());
        Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    fn entry(&self, key: &str) -> (PathBuf, PathBuf) {
        (self.dir.join(format!("{key}.m4a")), self.dir.join(format!("{key}.rep")))
    }

    /// A cached output for this source, if present (marks it recently used).
    pub fn lookup(&self, src: &Path, profile: Profile, opts: &EncodeOptions) -> Option<JobOutput> {
        let key = Self::key(src, profile, opts).ok()?;
        self.lookup_key(&key)
    }

    /// Exact output size if this source is cached (for the planner).
    pub fn cached_size(&self, src: &Path, profile: Profile, opts: &EncodeOptions) -> Option<u64> {
        let key = Self::key(src, profile, opts).ok()?;
        std::fs::metadata(self.entry(&key).0).ok().map(|m| m.len())
    }

    fn lookup_key(&self, key: &str) -> Option<JobOutput> {
        let (m4a, rep) = self.entry(key);
        let text = std::fs::read_to_string(&rep).ok()?;
        let report = parse_report(&text)?;
        let f = std::fs::File::options().write(true).open(&m4a).ok()?;
        if f.metadata().ok()?.len() != report.output_bytes {
            return None;
        }
        let _ = f.set_modified(SystemTime::now());
        Some(JobOutput { path: m4a, report, cached: true })
    }

    /// Return the cached output, encoding it first if needed.
    pub fn get_or_transcode(&self, src: &Path, profile: Profile, opts: &EncodeOptions, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<JobOutput> {
        self.get_or_transcode_with(src, profile, opts, progress, &|key, src| self.encode_entry(key, src, profile, opts, progress, cancel))
    }

    /// [`Self::get_or_transcode`] with the encoder injectable (tests). A
    /// panic in the third-party decoders becomes this file's error, and the
    /// in-flight key is always released so waiters never hang.
    fn get_or_transcode_with(
        &self,
        src: &Path,
        profile: Profile,
        opts: &EncodeOptions,
        progress: &dyn Fn(f32),
        encode: &dyn Fn(&str, &Path) -> Result<JobOutput>,
    ) -> Result<JobOutput> {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        if profile == Profile::Copy {
            return catch_unwind(|| copy_output(src)).unwrap_or_else(|_| Err(Error::Decode("tag reader panicked".into())));
        }
        let key = Self::key(src, profile, opts)?;
        {
            let mut inf = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            while inf.contains(&key) {
                inf = self.cv.wait(inf).unwrap_or_else(|e| e.into_inner());
            }
            if let Some(hit) = self.lookup_key(&key) {
                progress(1.0);
                return Ok(hit);
            }
            inf.insert(key.clone());
        }
        let res = catch_unwind(AssertUnwindSafe(|| encode(&key, src))).unwrap_or_else(|_| {
            let (m4a, rep) = self.entry(&key);
            let _ = std::fs::remove_file(&rep);
            let _ = std::fs::remove_file(&m4a);
            Err(Error::Decode("decoder panicked".into()))
        });
        {
            let mut inf = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            inf.remove(&key);
            self.cv.notify_all();
        }
        if res.is_ok() {
            let _ = self.evict();
        }
        res
    }

    fn encode_entry(&self, key: &str, src: &Path, profile: Profile, opts: &EncodeOptions, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<JobOutput> {
        let (m4a, rep) = self.entry(key);
        let _ = std::fs::remove_file(&rep);
        let report = transcode(src, &m4a, profile, opts, progress, cancel)?;
        let tmp = self.dir.join(format!("{key}.rep-tmp"));
        std::fs::write(&tmp, format_report(&report))?;
        crate::replace_file(&tmp, &rep)?;
        let added = report.output_bytes + std::fs::metadata(&rep).map(|m| m.len()).unwrap_or(0);
        *self.total.lock().unwrap_or_else(|e| e.into_inner()) += added;
        Ok(JobOutput { path: m4a, report, cached: false })
    }

    /// Delete least-recently-used entries until the cache fits its cap.
    /// Returns the bytes freed. Entries being encoded are never touched.
    pub fn evict(&self) -> std::io::Result<u64> {
        if *self.total.lock().unwrap_or_else(|e| e.into_inner()) <= self.cap {
            return Ok(0);
        }
        let inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut entries: Vec<(SystemTime, u64, PathBuf, PathBuf)> = Vec::new();
        let mut total = 0u64;
        if !self.dir.join(MARKER).is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "transcode cache marker missing; not evicting"));
        }
        for e in std::fs::read_dir(&self.dir)?.flatten() {
            let p = e.path();
            let Some(kind) = classify(name_of(&p)) else { continue };
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            total += m.len();
            if kind != NameKind::Entry {
                continue;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            if inflight.contains(&stem) {
                continue;
            }
            let rep = self.dir.join(format!("{stem}.rep"));
            let rl = std::fs::metadata(&rep).map(|m| m.len()).unwrap_or(0);
            entries.push((m.modified().unwrap_or(UNIX_EPOCH), m.len() + rl, p, rep));
        }
        entries.sort_by_key(|e| e.0);
        let mut freed = 0;
        for (_, size, m4a, rep) in entries {
            if total <= self.cap {
                break;
            }
            if std::fs::remove_file(&m4a).is_ok() {
                let _ = std::fs::remove_file(&rep);
                total = total.saturating_sub(size);
                freed += size;
            }
        }
        *self.total.lock().unwrap_or_else(|e| e.into_inner()) = total;
        Ok(freed)
    }

    pub fn stats(&self) -> CacheStats {
        let entries = std::fs::read_dir(&self.dir)
            .map(|r| r.flatten().filter(|e| classify(name_of(&e.path())) == Some(NameKind::Entry)).count())
            .unwrap_or(0);
        CacheStats { entries, bytes: *self.total.lock().unwrap_or_else(|e| e.into_inner()), cap_bytes: self.cap }
    }

    /// Remove every entry (only cache-shaped names; other files are kept).
    pub fn clear(&self) -> std::io::Result<()> {
        if !self.dir.join(MARKER).is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "transcode cache marker missing; not clearing"));
        }
        let inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut total = 0;
        for e in std::fs::read_dir(&self.dir)?.flatten() {
            let p = e.path();
            if classify(name_of(&p)).is_none() || !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let key = &name_of(&p)[..40];
            if inflight.contains(key) || std::fs::remove_file(&p).is_err() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
        *self.total.lock().unwrap_or_else(|e| e.into_inner()) = total;
        Ok(())
    }

    /// Prepare many files with `workers` threads (0 = available cores).
    /// Results are in job order. `progress(job_index, fraction)` is called
    /// from worker threads. On cancel, unstarted jobs fail with
    /// [`Error::Cancelled`].
    pub fn transcode_many(&self, jobs: &[Job], opts: &EncodeOptions, workers: usize, progress: &(dyn Fn(usize, f32) + Sync), cancel: &AtomicBool) -> Vec<Result<JobOutput>> {
        let workers = if workers == 0 { std::thread::available_parallelism().map_or(4, |n| n.get()) } else { workers }.min(jobs.len().max(1));
        let next = AtomicUsize::new(0);
        let results: Mutex<Vec<Option<Result<JobOutput>>>> = Mutex::new((0..jobs.len()).map(|_| None).collect());
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= jobs.len() {
                        break;
                    }
                    let job = &jobs[i];
                    let r = if cancel.load(Ordering::Relaxed) {
                        Err(Error::Cancelled)
                    } else {
                        self.get_or_transcode(&job.src, job.profile, opts, &|f| progress(i, f), cancel)
                    };
                    results.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
                });
            }
        });
        results.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().map(|r| r.unwrap_or(Err(Error::Cancelled))).collect()
    }
}

fn copy_output(src: &Path) -> Result<JobOutput> {
    use lofty::file::AudioFile;
    let size = std::fs::metadata(src)?.len();
    let f = lofty::read_from_path(src).map_err(|e| Error::Tags(e.to_string()))?;
    let p = f.properties();
    let rate = p.sample_rate().unwrap_or(0);
    let duration_ms = p.duration().as_millis() as u64;
    Ok(JobOutput {
        path: src.to_path_buf(),
        report: EncodeReport {
            profile: Profile::Copy,
            output_bytes: size,
            duration_ms,
            bitrate_kbps: p.audio_bitrate().unwrap_or(0) as f64,
            sample_rate: rate,
            channels: p.channels().unwrap_or(0) as u32,
            bits: p.bit_depth().unwrap_or(16) as u32,
            frames: duration_ms * rate as u64 / 1000,
            gapless: None,
            sound_check: None,
            encode_secs: 0.0,
        },
        cached: false,
    })
}

fn format_report(r: &EncodeReport) -> String {
    let mut s = String::new();
    s += &format!("profile={}\n", r.profile.id());
    s += &format!("output_bytes={}\nduration_ms={}\nbitrate_kbps={}\n", r.output_bytes, r.duration_ms, r.bitrate_kbps);
    s += &format!("sample_rate={}\nchannels={}\nbits={}\nframes={}\n", r.sample_rate, r.channels, r.bits, r.frames);
    if let Some(g) = r.gapless {
        s += &format!("gapless={} {} {}\n", g.delay, g.padding, g.frames);
    }
    if let Some(v) = r.sound_check {
        s += &format!("sound_check={v}\n");
    }
    s
}

fn parse_report(text: &str) -> Option<EncodeReport> {
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')));
    let profile = match get("profile")? {
        "alac" => Profile::Alac,
        "copy" => Profile::Copy,
        p => Profile::Aac { kbps: p.strip_prefix("aac")?.parse().ok()? },
    };
    let gapless = get("gapless").and_then(|g| {
        let v: Vec<u64> = g.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        (v.len() == 3).then(|| Gapless { delay: v[0] as u32, padding: v[1] as u32, frames: v[2] })
    });
    Some(EncodeReport {
        profile,
        output_bytes: get("output_bytes")?.parse().ok()?,
        duration_ms: get("duration_ms")?.parse().ok()?,
        bitrate_kbps: get("bitrate_kbps")?.parse().ok()?,
        sample_rate: get("sample_rate")?.parse().ok()?,
        channels: get("channels")?.parse().ok()?,
        bits: get("bits")?.parse().ok()?,
        frames: get("frames")?.parse().ok()?,
        gapless,
        sound_check: get("sound_check").and_then(|v| v.parse().ok()),
        encode_secs: 0.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_roundtrip() {
        let r = EncodeReport {
            profile: Profile::Aac { kbps: 160 },
            output_bytes: 123,
            duration_ms: 4567,
            bitrate_kbps: 161.5,
            sample_rate: 44100,
            channels: 2,
            bits: 16,
            frames: 201_000,
            gapless: Some(Gapless { delay: 2112, padding: 300, frames: 201_000 }),
            sound_check: Some(1500),
            encode_secs: 0.0,
        };
        assert_eq!(parse_report(&format_report(&r)), Some(r));
    }

    /// Audit F14: a decoder panic is that file's error, releases the
    /// in-flight key (no deadlock) and survives poisoned counters.
    #[test]
    fn transcode_panic_is_file_error() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a.flac");
        std::fs::write(&src, b"x").unwrap();
        let cache = TranscodeCache::open(d.path().join("c"), 1 << 30).unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = cache.total.lock().unwrap();
            panic!("poison");
        }));
        let opts = EncodeOptions::default();
        let p = Profile::Aac { kbps: 128 };
        for _ in 0..2 {
            let r = cache.get_or_transcode_with(&src, p, &opts, &|_| {}, &|_, _| panic!("decoder bug"));
            assert!(matches!(r, Err(Error::Decode(ref m)) if m == "decoder panicked"), "{r:?}");
        }
        assert!(cache.inflight.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
        let _ = cache.stats();
    }

    #[test]
    fn classify_only_cache_names() {
        let k = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(classify(&format!("{k}.m4a")), Some(NameKind::Entry));
        assert_eq!(classify(&format!("{k}.rep")), Some(NameKind::Report));
        assert_eq!(classify(&format!("{k}.m4a.lime-part")), Some(NameKind::Temp));
        assert_eq!(classify(&format!("{k}.rep-tmp")), Some(NameKind::Temp));
        assert_eq!(classify(&format!("{}.m4a", k.to_uppercase())), None);
        assert_eq!(classify(&format!("{k}0.m4a")), None);
        assert_eq!(classify("song.m4a"), None);
        assert_eq!(classify("Thesis.docx.lime-part"), None);
        assert_eq!(classify(&format!("{k}.flac")), None);
        assert_eq!(classify("é"), None);
    }

    /// Audit F10: a foreign folder is never managed (or evicted from).
    #[test]
    fn refuses_unmarked_nonempty_dir_and_never_deletes_foreign_files() {
        let d = tempfile::tempdir().unwrap();
        let docs = d.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("thesis.docx"), vec![7u8; 4096]).unwrap();
        std::fs::write(docs.join("x.mdat"), b"user").unwrap();
        let k = "0123456789abcdef0123456789abcdef01234567";
        std::fs::write(docs.join(format!("{k}.m4a")), vec![1u8; 4096]).unwrap();
        let e = TranscodeCache::open(&docs, 0).err().expect("must refuse");
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!docs.join(MARKER).exists());
        assert_eq!(std::fs::read_dir(&docs).unwrap().count(), 3, "nothing deleted");
        assert!(claim_dir(&docs, true).is_err(), "legacy adoption needs cache-only contents");

        // Empty dir: claimed; foreign files later dropped in are never touched.
        let c = d.path().join("cache");
        let cache = TranscodeCache::open(&c, 0).unwrap();
        assert!(c.join(MARKER).is_file());
        std::fs::write(c.join("keep.txt"), vec![1u8; 9000]).unwrap();
        std::fs::write(c.join("keep.mdat"), b"x").unwrap();
        std::fs::write(c.join(format!("{k}.m4a")), vec![1u8; 100]).unwrap();
        std::fs::write(c.join(format!("{k}.rep")), b"r").unwrap();
        *cache.total.lock().unwrap() = u64::MAX;
        cache.evict().unwrap();
        assert!(!c.join(format!("{k}.m4a")).exists(), "cache entry evicted");
        assert!(c.join("keep.txt").exists() && c.join("keep.mdat").exists());
        drop(cache);
        let cache = TranscodeCache::open(&c, 0).unwrap();
        cache.clear().unwrap();
        assert!(c.join("keep.txt").exists() && c.join("keep.mdat").exists() && c.join(MARKER).exists());

        // Legacy cache folder (cache-shaped files only) is adopted by open_default's rule.
        let legacy = d.path().join("legacy");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join(format!("{k}.m4a")), b"a").unwrap();
        assert!(TranscodeCache::open(&legacy, 0).is_err());
        claim_dir(&legacy, true).unwrap();
        assert!(TranscodeCache::open(&legacy, 1 << 20).is_ok());
    }
}
