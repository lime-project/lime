//! Incremental library scanner.
//!
//! Walks the watched folders, compares (path, size, mtime) with the
//! database, reads tags only for new or changed files (in parallel), writes
//! in batched transactions, and removes tracks whose files are gone.
//!
//! For every file it (re-)reads it also resolves the artwork (embedded
//! picture, else a cover image in the folder) and links the track to an
//! `artwork` row keyed by the lime-art [`lime_art::ArtId`] content hash.
//! Unchanged files cost nothing extra on a rescan.
#![forbid(unsafe_code)]

use lime_db::{Db, FileRecord};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

pub mod watch;

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub files_seen: usize,
    pub to_read: usize,
    pub read: usize,
    pub added_or_updated: usize,
    pub removed: usize,
    pub errors: usize,
    /// Tracks linked to an artwork record (embedded or folder image).
    pub with_artwork: usize,
    /// Files that could not be read, with the reason.
    pub failed: Vec<(PathBuf, String)>,
}

/// Scan settings.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Resolve artwork ids for (re-)read files and link them in the DB.
    pub artwork: bool,
    /// Take a file's rating tag as the initial rating of a *new* track.
    pub import_rating: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions { artwork: true, import_rating: true }
    }
}

const BATCH: usize = 1000;

struct Found {
    path: PathBuf,
    size: i64,
    mtime: i64,
}

fn mtime_of(md: &std::fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn walk(roots: &[PathBuf], progress: &mut Progress) -> Vec<Found> {
    let mut out = Vec::new();
    for root in roots {
        for entry in walkdir::WalkDir::new(root).follow_links(true).into_iter().flatten() {
            // Music only: music videos (.mp4 with a video track) are skipped,
            // so ones already in the library are removed below.
            if !entry.file_type().is_file() || !lime_tags::is_audio_file(entry.path()) {
                continue;
            }
            let Ok(md) = entry.metadata() else { continue };
            out.push(Found { size: md.len() as i64, mtime: mtime_of(&md), path: entry.into_path() });
            progress.files_seen += 1;
        }
    }
    out
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Map tag-reader output to the database's file record.
pub fn record_from_meta(path: &Path, size: i64, mtime: i64, m: lime_tags::TrackMeta) -> FileRecord {
    FileRecord {
        path: path_key(path),
        size,
        mtime,
        title: m.title,
        artist: m.artist,
        album_artist: m.album_artist,
        album: m.album,
        composer: m.composer,
        genre: m.genre,
        year: m.year,
        track_no: m.track_no,
        track_total: m.track_total,
        disc_no: m.disc_no,
        disc_total: m.disc_total,
        compilation: m.compilation,
        duration_ms: m.duration_ms,
        bitrate: m.bitrate_kbps,
        sample_rate: m.sample_rate,
        channels: m.channels,
        bit_depth: m.bit_depth,
        codec: m.codec,
        rg: [m.rg_track_gain, m.rg_track_peak, m.rg_album_gain, m.rg_album_peak],
        has_artwork: m.has_artwork,
        sort_title: m.sort_title,
        sort_artist: m.sort_artist,
        sort_album_artist: m.sort_album_artist,
        sort_album: m.sort_album,
        sort_composer: m.sort_composer,
        grouping: m.grouping,
        comments: m.comment,
        bpm: m.bpm,
    }
}

/// Read one file into a [`FileRecord`] (size/mtime from the file system).
pub fn file_record(path: &Path) -> Result<FileRecord, lime_tags::Error> {
    let md = std::fs::metadata(path).map_err(lime_tags::Error::from)?;
    let meta = lime_tags::read(path)?;
    Ok(record_from_meta(path, md.len() as i64, mtime_of(&md), meta))
}

/// Artwork reference as stored in the `artwork` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtRef {
    /// lime-art `ArtId` hex (content hash of the original image bytes).
    pub hash: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
}

impl ArtRef {
    /// Hash + sniff an encoded image (dimensions from the header only).
    pub fn of_bytes(bytes: &[u8]) -> ArtRef {
        let (width, height) = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
            .unwrap_or((0, 0));
        ArtRef {
            hash: lime_art::ArtId::of_bytes(bytes).to_hex(),
            mime: lime_tags::sniff_mime(bytes).unwrap_or("").to_string(),
            width,
            height,
        }
    }
}

/// Per-directory memo of folder-image lookups (one `read_dir` per album).
#[derive(Default)]
pub struct ArtResolver {
    folders: Mutex<HashMap<PathBuf, Option<Arc<ArtRef>>>>,
}

impl ArtResolver {
    /// Artwork of a track: the embedded picture when `has_embedded`, else
    /// the folder's cover image.
    pub fn resolve(&self, track: &Path, has_embedded: bool) -> Option<Arc<ArtRef>> {
        if has_embedded {
            if let Some(bytes) = lime_art::source::find_embedded(track) {
                return Some(Arc::new(ArtRef::of_bytes(&bytes)));
            }
        }
        let dir = track.parent()?;
        if let Some(hit) = self.folders.lock().unwrap_or_else(|e| e.into_inner()).get(dir) {
            return hit.clone();
        }
        let found = lime_art::source::find_folder_image(dir)
            .and_then(|img| lime_art::source::read_image_capped(&img))
            .map(|b| Arc::new(ArtRef::of_bytes(&b)));
        self.folders.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.to_path_buf(), found.clone());
        found
    }
}

/// Scan `roots` into `db` with default options. `on_progress` is called after each batch.
pub fn scan(db: &mut Db, roots: &[PathBuf], on_progress: impl FnMut(&Progress)) -> lime_db::Result<Progress> {
    scan_with(db, roots, &ScanOptions::default(), on_progress)
}

/// [`scan`] with explicit options.
pub fn scan_with(
    db: &mut Db,
    roots: &[PathBuf],
    opts: &ScanOptions,
    mut on_progress: impl FnMut(&Progress),
) -> lime_db::Result<Progress> {
    let mut p = Progress::default();
    let index = db.file_index()?;
    let reread_all = db.meta_get("reader_version")?.unwrap_or(0) < lime_tags::READER_VERSION;
    let found = walk(roots, &mut p);

    // Which files are new or changed?
    let mut seen = std::collections::HashSet::with_capacity(found.len());
    let todo: Vec<&Found> = found
        .iter()
        .filter(|f| {
            let key = path_key(&f.path);
            let changed = reread_all
                || match index.get(&key) {
                    Some(&(_, size, mtime)) => size != f.size || mtime != f.mtime,
                    None => true,
                };
            seen.insert(key);
            changed
        })
        .collect();
    p.to_read = todo.len();
    on_progress(&p);

    let resolver = ArtResolver::default();
    for chunk in todo.chunks(BATCH) {
        read_and_store(db, chunk, opts, &resolver, |k| index.contains_key(k), &mut p)?;
        on_progress(&p);
    }

    // Tracks under the scanned roots whose files disappeared.
    let roots_s: Vec<String> = roots.iter().map(|r| path_key(r)).collect();
    let gone: Vec<i64> = index
        .iter()
        .filter(|(path, _)| !seen.contains(*path) && roots_s.iter().any(|r| path.starts_with(r.as_str())))
        .map(|(_, &(id, _, _))| id)
        .collect();
    p.removed = gone.len();
    db.remove_ids(&gone)?;
    db.meta_set("reader_version", lime_tags::READER_VERSION)?;
    on_progress(&p);
    Ok(p)
}

/// Re-read specific files (after a tag edit, a rip, an import) and store
/// them, artwork included, whether or not they changed. Missing files are
/// reported as failures; nothing is removed.
pub fn refresh_files(db: &mut Db, paths: &[PathBuf], opts: &ScanOptions) -> lime_db::Result<Progress> {
    let mut p = Progress::default();
    let found: Vec<Found> = paths
        .iter()
        // Never add a video (an import or a tag edit of one).
        .filter(|path| !lime_tags::has_video_track(path))
        .filter_map(|path| match std::fs::metadata(path) {
            Ok(md) => Some(Found { path: path.clone(), size: md.len() as i64, mtime: mtime_of(&md) }),
            Err(e) => {
                p.errors += 1;
                p.failed.push((path.clone(), e.to_string()));
                None
            }
        })
        .collect();
    p.files_seen = found.len();
    p.to_read = found.len();
    let known: std::collections::HashSet<String> = found
        .iter()
        .filter_map(|f| db.id_for_path(&path_key(&f.path)).ok().flatten().map(|_| path_key(&f.path)))
        .collect();
    let refs: Vec<&Found> = found.iter().collect();
    let resolver = ArtResolver::default();
    for chunk in refs.chunks(BATCH) {
        read_and_store(db, chunk, opts, &resolver, |k| known.contains(k), &mut p)?;
    }
    Ok(p)
}

type ReadResult = (FileRecord, Option<u8>, Option<Arc<ArtRef>>, Option<(PathBuf, String)>);

/// Read one file's tags (and artwork). Third-party decoders run here, so a
/// panic in them is caught and reported as that file's read error instead
/// of taking down the scan.
fn read_one(
    f: &Found,
    opts: &ScanOptions,
    resolver: &ArtResolver,
    read: impl Fn(&Path) -> Result<lime_tags::TrackMeta, lime_tags::Error>,
) -> ReadResult {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let failed = |msg: String, art: bool| {
        // Still list the file (titled by its name) so it can be played; it
        // is re-read when it changes.
        let ext = f.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_uppercase();
        let meta = lime_tags::TrackMeta { codec: ext, ..Default::default() };
        let art = if art && opts.artwork {
            catch_unwind(AssertUnwindSafe(|| resolver.resolve(&f.path, false))).ok().flatten()
        } else {
            None
        };
        (record_from_meta(&f.path, f.size, f.mtime, meta), None, art, Some((f.path.clone(), msg)))
    };
    let res = catch_unwind(AssertUnwindSafe(|| match read(&f.path) {
        Ok(m) => {
            let rating = m.rating;
            let art = if opts.artwork { resolver.resolve(&f.path, m.has_artwork) } else { None };
            Ok((record_from_meta(&f.path, f.size, f.mtime, m), rating, art, None))
        }
        Err(e) => Err(e.to_string()),
    }));
    match res {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => failed(e, true),
        Err(_) => failed("tag reader panicked".into(), false),
    }
}

fn read_and_store(
    db: &mut Db,
    chunk: &[&Found],
    opts: &ScanOptions,
    resolver: &ArtResolver,
    known: impl Fn(&str) -> bool,
    p: &mut Progress,
) -> lime_db::Result<()> {
    let results: Vec<ReadResult> = chunk.par_iter().map(|f| read_one(f, opts, resolver, lime_tags::read)).collect();
    p.read += chunk.len();
    let mut recs = Vec::with_capacity(results.len());
    let mut extras = Vec::with_capacity(results.len());
    for (rec, rating, art, fail) in results {
        if let Some(fail) = fail {
            p.errors += 1;
            p.failed.push(fail);
        }
        let is_new = !known(&rec.path);
        extras.push((rec.path.clone(), is_new.then_some(rating).flatten(), art));
        recs.push(rec);
    }
    p.added_or_updated += recs.len();
    db.batch(|db| {
        db.upsert_files(&recs)?;
        if !opts.artwork && !opts.import_rating {
            return Ok(());
        }
        for (path, rating, art) in &extras {
            let Some(id) = db.id_for_path(path)? else { continue };
            if opts.import_rating {
                if let Some(r) = rating {
                    db.set_rating(id, *r)?;
                }
            }
            if opts.artwork {
                match art {
                    Some(a) => {
                        db.set_track_artwork(id, &a.hash, &a.mime, a.width, a.height)?;
                        p.with_artwork += 1;
                    }
                    None => db.set_artwork(&[id], None)?,
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod panic_tests {
    use super::*;

    /// Audit F14: a decoder panic becomes an error for that file only.
    #[test]
    fn reader_panic_becomes_file_error() {
        let f = Found { path: PathBuf::from("x:/nope/a.flac"), size: 1, mtime: 0 };
        let opts = ScanOptions { artwork: false, ..Default::default() };
        let r = read_one(&f, &opts, &ArtResolver::default(), |_| panic!("boom from decoder"));
        let (rec, rating, art, fail) = r;
        assert_eq!(rec.path, f.path.to_string_lossy());
        assert!(rating.is_none() && art.is_none());
        assert_eq!(fail.unwrap().1, "tag reader panicked");
        // Poisoned resolver mutex is still usable.
        let res = ArtResolver::default();
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let _g = res.folders.lock().unwrap();
            panic!("poison");
        }));
        assert!(res.folders.is_poisoned());
        assert!(res.resolve(Path::new("x:/nope/b.flac"), false).is_none());
    }
    use std::panic::AssertUnwindSafe;
}

