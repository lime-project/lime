//! Watch-folder auto-import.
//!
//! An import takes a file, folder or `.zip` (extracted first) and adds its
//! songs to the library:
//!
//! * [`Mode::InPlace`] — the files stay where they are.
//! * [`Mode::Copy`] / [`Mode::Move`] — the files are organized into the
//!   library folder with lime-organize's template (cross-volume moves are
//!   copy + byte-compare + delete; a source is only deleted once its copy
//!   verified). `.cue`, `.log` and cover images travel with their album.
//!
//! When tags are poor (no album, artist or track number) and a network
//! fetcher is given, the album is matched on MusicBrainz. Changes are never
//! written silently: they go into a review attached to the import, except
//! when the caller allows automatic application and the match is
//! confident — and even then only empty fields are filled; replacing an
//! existing value always needs the review.
//!
//! Every import is recorded (`import_batches`) with its organize journal so
//! [`undo`] can move files back / delete the copies and remove the songs
//! from the library. Handled source files are remembered (`import_seen`) so
//! a watch folder does not import them twice.

use crate::missing::{self, LocalAlbum, LocalTrack, Match, ReleaseInfo};
use crate::mb::{self, Fetcher};
use crate::Result;
use lime_db::{Db, ImportBatch};
use lime_organize::{Item, Journal, Op, Options, Plan, Template};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub mod watcher;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    InPlace,
    Copy,
    Move,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::InPlace => "in_place",
            Mode::Copy => "copy",
            Mode::Move => "move",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "in_place" | "inplace" | "in-place" | "add" => Some(Mode::InPlace),
            "copy" => Some(Mode::Copy),
            "move" => Some(Mode::Move),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Mode::InPlace => "Add in place",
            Mode::Copy => "Copy into library (organize)",
            Mode::Move => "Move into library (organize)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub mode: Mode,
    /// Library folder for Copy/Move (the first library folder).
    pub library_root: Option<PathBuf>,
    pub template: Template,
    /// Fill empty tags from a confident MusicBrainz match without review.
    pub auto_tags: bool,
    /// Fetch a front cover from the Cover Art Archive when an album has none.
    pub cover_art: bool,
    /// Where organize journals are written.
    pub journal_dir: PathBuf,
    /// Scratch space for zip extraction (Copy/Move).
    pub work_dir: PathBuf,
    /// Files are only ever moved or deleted inside these folders (the watch
    /// folder); empty = the imported path's own folder.
    pub allowed_roots: Vec<PathBuf>,
}

impl ImportOptions {
    pub fn new(mode: Mode, journal_dir: PathBuf, work_dir: PathBuf) -> ImportOptions {
        ImportOptions { mode, library_root: None, template: Template::Default, auto_tags: false, cover_art: true, journal_dir, work_dir, allowed_roots: Vec::new() }
    }
}

/// One proposed field change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagChange {
    pub field: String,
    pub old: Option<String>,
    pub new: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileProposal {
    pub track_id: i64,
    pub path: String,
    pub changes: Vec<TagChange>,
}

/// Tag changes waiting for the user's review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TagReview {
    pub release: ReleaseInfo,
    pub confidence: f32,
    pub files: Vec<FileProposal>,
    /// Release whose Cover Art Archive front cover would be added, and the
    /// album folder it would be saved in.
    pub cover: Option<(String, String)>,
}

impl TagReview {
    pub fn change_count(&self) -> usize {
        self.files.iter().map(|f| f.changes.len()).sum::<usize>() + usize::from(self.cover.is_some())
    }
}

#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub batch_id: Option<i64>,
    pub track_ids: Vec<i64>,
    /// "Imported 12 songs (Album — Artist)"; empty when nothing was new.
    pub summary: String,
    pub failed: Vec<(PathBuf, String)>,
    pub reviews: Vec<TagReview>,
    /// Fields filled automatically from confident matches.
    pub auto_filled: usize,
    pub covers_added: usize,
    /// Files skipped as already imported / already in the library.
    pub skipped: usize,
}

pub const SIDECAR_EXT: &[&str] = &["cue", "log", "jpg", "jpeg", "png", "gif", "webp", "bmp", "accurip", "m3u", "m3u8", "nfo", "txt", "pdf"];

fn ext_lower(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

pub fn is_zip(p: &Path) -> bool {
    ext_lower(p) == "zip"
}

pub fn is_sidecar(p: &Path) -> bool {
    SIDECAR_EXT.contains(&ext_lower(p).as_str())
}

/// Download-in-progress names (browsers, torrent and p2p clients, Lime).
pub fn is_partial(p: &Path) -> bool {
    let e = ext_lower(p);
    let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(e.as_str(), "part" | "partial" | "crdownload" | "download" | "tmp" | "!qb" | "!ut" | "incomplete" | "lime-part" | "lime-unzip" | "opdownload")
        || n.starts_with("~$")
        || n.starts_with(".lime-")
        || n.starts_with("incomplete_")
}

pub(crate) fn lower(p: &Path) -> String {
    p.to_string_lossy().to_lowercase().replace('/', "\\").trim_end_matches('\\').to_string()
}

/// `p` is `root` or inside it (case-insensitive, Windows separators).
pub fn within(root: &Path, p: &Path) -> bool {
    let (r, p) = (lower(root), lower(p));
    p == r || (p.len() > r.len() && p.starts_with(&r) && p.as_bytes()[r.len()] == b'\\')
}

fn mtime_of(md: &std::fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn stat(p: &Path) -> Option<(i64, i64)> {
    std::fs::metadata(p).ok().map(|m| (m.len() as i64, mtime_of(&m)))
}

fn walk_files(p: &Path) -> Vec<PathBuf> {
    if p.is_file() {
        return vec![p.to_path_buf()];
    }
    let mut v: Vec<PathBuf> = walkdir::WalkDir::new(p).follow_links(false).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| e.into_path()).collect();
    v.sort();
    v
}

fn unique_dir(base: &Path) -> PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    for i in 2..1000 {
        let p = PathBuf::from(format!("{} ({i})", base.display()));
        if !p.exists() {
            return p;
        }
    }
    base.to_path_buf()
}

/// Tags missing something an organized library needs.
/// `lime_tags::read`, with a panic in the third-party tag/audio decoders
/// turned into an error for this file.
pub(crate) fn read_tags_guarded(p: &Path) -> std::result::Result<lime_tags::TrackMeta, String> {
    match std::panic::catch_unwind(|| lime_tags::read(p)) {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(_) => Err("tag reader panicked".into()),
    }
}

pub fn tags_poor(m: &lime_tags::TrackMeta) -> bool {
    m.album.as_deref().is_none_or(|a| a.trim().is_empty()) || m.artist.as_deref().is_none_or(|a| a.trim().is_empty()) || m.track_no.is_none()
}

struct Source {
    /// File to import (after extraction for zips).
    path: PathBuf,
    /// The original file to mark as seen (the zip for extracted files).
    origin: PathBuf,
    meta: lime_tags::TrackMeta,
}

/// Import `path` (file, folder or zip).
pub fn import_path(db: &mut Db, path: &Path, opts: &ImportOptions, fetcher: Option<&Fetcher>) -> Result<ImportReport> {
    let mut rep = ImportReport::default();
    let roots: Vec<PathBuf> = if opts.allowed_roots.is_empty() {
        vec![if path.is_dir() { path.to_path_buf() } else { path.parent().unwrap_or(path).to_path_buf() }]
    } else {
        opts.allowed_roots.clone()
    };
    let in_roots = |p: &Path| roots.iter().any(|r| within(r, p));
    if !in_roots(path) {
        return Err(crate::Error::Other(format!("{} is outside the watched folders", path.display())));
    }
    if opts.mode != Mode::InPlace && opts.library_root.is_none() {
        return Err(crate::Error::Other("add a library folder first (Copy/Move imports organize into it)".into()));
    }

    // 1. Collect files; extract zips.
    let mut audio: Vec<(PathBuf, PathBuf)> = Vec::new(); // (file, origin)
    let mut sidecars: Vec<PathBuf> = Vec::new();
    let mut temp_dirs: Vec<PathBuf> = Vec::new();
    let mut zips_done: Vec<PathBuf> = Vec::new();
    for f in walk_files(path) {
        if is_partial(&f) {
            continue;
        }
        if is_zip(&f) {
            let Some((size, mtime)) = stat(&f) else { continue };
            if db.import_seen(&f.to_string_lossy(), size, mtime)? {
                rep.skipped += 1;
                continue;
            }
            let stem = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into());
            let dest = match opts.mode {
                // In place: the songs must live on, next to the zip.
                Mode::InPlace => unique_dir(&f.with_file_name(&stem)),
                _ => unique_dir(&opts.work_dir.join(format!("{stem}-{}", lime_db::now_unix()))),
            };
            let want = |rel: &Path| lime_tags::is_audio_path(rel) || is_sidecar(rel);
            let extracted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::zipread::extract(&f, &dest, want)))
                .unwrap_or_else(|_| Err(std::io::Error::other("zip decoder panicked")));
            match extracted {
                Ok(files) => {
                    if opts.mode != Mode::InPlace {
                        temp_dirs.push(dest.clone());
                    }
                    for x in files {
                        if lime_tags::is_audio_path(&x) {
                            audio.push((x, f.clone()));
                        } else {
                            sidecars.push(x);
                        }
                    }
                    zips_done.push(f.clone());
                }
                Err(e) => rep.failed.push((f.clone(), format!("could not extract: {e}"))),
            }
        } else if lime_tags::is_audio_path(&f) {
            audio.push((f.clone(), f));
        } else if is_sidecar(&f) {
            sidecars.push(f);
        }
    }

    // 2. Skip what was handled before or is already in the library.
    let mut sources = Vec::new();
    for (f, origin) in audio {
        let key = f.to_string_lossy().into_owned();
        if db.id_for_path(&key)?.is_some() {
            rep.skipped += 1;
            continue;
        }
        if origin == f {
            if let Some((size, mtime)) = stat(&f) {
                if db.import_seen(&key, size, mtime)? {
                    rep.skipped += 1;
                    continue;
                }
            }
        }
        match read_tags_guarded(&f) {
            Ok(meta) => sources.push(Source { path: f, origin, meta }),
            Err(e) => rep.failed.push((f, e)),
        }
    }
    if sources.is_empty() {
        for d in &temp_dirs {
            let _ = std::fs::remove_dir_all(d);
        }
        for z in &zips_done {
            if let Some((s, m)) = stat(z) {
                db.import_mark_seen(&z.to_string_lossy(), s, m, None)?;
            }
        }
        return Ok(rep);
    }
    let src_stats: Vec<Option<(i64, i64)>> = sources.iter().map(|s| stat(&s.origin)).collect();

    // 3. Place the files.
    let mut journal: Option<(PathBuf, Journal)> = None;
    // Album folder name per source ("Artist - Album"), for matching hints.
    let hints: Vec<String> = sources
        .iter()
        .map(|s| {
            let d = album_dir(&s.path);
            let in_temp_root = temp_dirs.iter().any(|t| lower(t) == lower(&d)) || (opts.mode == Mode::InPlace && s.origin != s.path && d.parent().is_some_and(|p| lower(p) == lower(s.origin.parent().unwrap_or(&s.origin))));
            if in_temp_root {
                s.origin.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            } else {
                d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            }
        })
        .collect();
    let mut finals: Vec<PathBuf> = Vec::with_capacity(sources.len());
    // library path → (album folder hint, original file).
    let mut final_hint: HashMap<String, (String, PathBuf)> = HashMap::new();
    match opts.mode {
        Mode::InPlace => {
            for (s, h) in sources.iter().zip(&hints) {
                finals.push(s.path.clone());
                final_hint.insert(lower(&s.path), (h.clone(), s.path.clone()));
            }
        }
        Mode::Copy | Mode::Move => {
            let root = opts.library_root.clone().expect("checked above");
            // Extracted files are always copied out of the scratch folder.
            let op_for = |s: &Source| if opts.mode == Mode::Move && s.origin == s.path { Op::Move } else { Op::Copy };
            let mut plan = Plan { root: root.clone(), ..Default::default() };
            let mut in_place_idx = Vec::new();
            for op in [Op::Move, Op::Copy] {
                let items: Vec<Item> = sources
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| op_for(s) == op)
                    .map(|(i, s)| {
                        // Untagged downloads: place them by their folder name
                        // ("Artist - Album") rather than under "Unknown".
                        let mut meta = s.meta.clone();
                        let (fa, fb) = parse_folder(&hints[i]);
                        if meta.album.as_deref().is_none_or(|a| a.trim().is_empty()) && !fb.is_empty() {
                            meta.album = Some(fb);
                        }
                        if meta.artist.as_deref().is_none_or(|a| a.trim().is_empty()) && meta.album_artist.is_none() {
                            meta.album_artist = fa;
                        }
                        Item { id: i as i64, path: s.path.clone(), meta }
                    })
                    .collect();
                if items.is_empty() {
                    continue;
                }
                let o = Options { template: opts.template.clone(), op, include_outside_root: true, ..Options::new(&root) };
                let p = lime_organize::plan(&items, &o);
                for sk in &p.skipped {
                    // Already inside the library folder / already in place: add as is.
                    if matches!(sk.reason, lime_organize::SkipReason::InsideRoot | lime_organize::SkipReason::InPlace) {
                        in_place_idx.push(sk.id as usize);
                    } else {
                        rep.failed.push((sk.path.clone(), format!("{:?}", sk.reason)));
                    }
                }
                plan.moves.extend(p.moves);
            }
            // Moves must never take files from outside the watched folders.
            plan.moves.retain(|m| {
                let ok = m.op == Op::Copy || in_roots(&m.from);
                if !ok {
                    rep.failed.push((m.from.clone(), "outside the watched folders".into()));
                }
                ok
            });
            // Sidecars follow the first song of their folder.
            let mut dest_of_dir: HashMap<String, PathBuf> = HashMap::new();
            for m in &plan.moves {
                if let (Some(sd), Some(td)) = (m.from.parent(), m.to.parent()) {
                    dest_of_dir.entry(lower(sd)).or_insert_with(|| td.to_path_buf());
                }
            }
            let mut taken: HashSet<String> = plan.moves.iter().map(|m| lower(&m.to)).collect();
            for sc in &sidecars {
                let Some(dir) = sc.parent() else { continue };
                // A scan folder ("Scans", "Artwork") one level down follows its album.
                let td = dest_of_dir.get(&lower(dir)).cloned().or_else(|| dir.parent().and_then(|pd| dest_of_dir.get(&lower(pd)).map(|t| t.join(dir.file_name().unwrap_or_default()))));
                let Some(td) = td else { continue };
                let to = td.join(sc.file_name().unwrap_or_default());
                if to.exists() || !taken.insert(lower(&to)) {
                    continue;
                }
                let from_temp = temp_dirs.iter().any(|t| within(t, sc));
                let op = if opts.mode == Mode::Move && !from_temp && in_roots(sc) { Op::Move } else { Op::Copy };
                plan.moves.push(lime_organize::Move { id: -1, from: sc.clone(), to, op });
            }
            std::fs::create_dir_all(&opts.journal_dir)?;
            let jp = opts.journal_dir.join(format!("import-{}-{}.json", lime_db::now_unix(), std::process::id()));
            let ex = lime_organize::execute(&plan, Some(&jp));
            let mut final_of: HashMap<usize, PathBuf> = HashMap::new();
            for m in &ex.done {
                if m.id >= 0 {
                    final_of.insert(m.id as usize, m.to.clone());
                }
            }
            for (m, e) in &ex.failed {
                rep.failed.push((m.from.clone(), e.clone()));
            }
            for i in in_place_idx {
                final_of.insert(i, sources[i].path.clone());
            }
            for (i, h) in hints.iter().enumerate() {
                if let Some(p) = final_of.get(&i) {
                    finals.push(p.clone());
                    final_hint.insert(lower(p), (h.clone(), sources[i].path.clone()));
                }
            }
            // Tidy emptied folders inside the watch folder (never the root).
            if opts.mode == Mode::Move {
                let mut dirs: Vec<PathBuf> = ex.done.iter().filter(|m| m.op == Op::Move).filter_map(|m| m.from.parent().map(Path::to_path_buf)).collect();
                dirs.sort();
                dirs.dedup();
                for d in dirs {
                    let mut cur = Some(d.as_path());
                    while let Some(dir) = cur.filter(|c| roots.iter().any(|r| within(r, c) && lower(r) != lower(c))) {
                        if std::fs::remove_dir(dir).is_err() {
                            break;
                        }
                        cur = dir.parent();
                    }
                }
            }
            journal = Some((jp, ex.journal));
        }
    }
    for d in &temp_dirs {
        let _ = std::fs::remove_dir_all(d);
    }

    // 4. Into the library.
    let scan_opts = lime_scan::ScanOptions { artwork: true, import_rating: true };
    let p = lime_scan::refresh_files(db, &finals, &scan_opts)?;
    rep.failed.extend(p.failed);
    let mut by_path: Vec<(PathBuf, i64)> = Vec::new();
    for f in &finals {
        if let Some(id) = db.id_for_path(&f.to_string_lossy())? {
            by_path.push((f.clone(), id));
            rep.track_ids.push(id);
        }
    }

    // In-place imports get a journal too, for files Lime creates (covers).
    let organized = journal.is_some();
    let (jp, mut journal) = journal.unwrap_or_else(|| {
        let jp = opts.journal_dir.join(format!("import-{}-{}.json", lime_db::now_unix(), std::process::id()));
        (jp, Journal { version: 1, created: lime_db::now_unix() as u64, root: path.to_path_buf(), ..Default::default() })
    });

    // 5. MusicBrainz for poorly tagged albums.
    let mut retag: Vec<i64> = Vec::new();
    if let Some(f) = fetcher.filter(|f| f.is_online()) {
        for group in groups(&by_path, &final_hint) {
            let poor = group.iter().any(|(_, _, m, _, _)| tags_poor(m));
            if !poor {
                continue;
            }
            match propose(db, f, &group) {
                Ok(Some(mut review)) => {
                    let confident = review.confidence >= 0.9 && review.files.len() == group.len();
                    if opts.auto_tags && confident {
                        // Fill empty fields now; replacements stay in the review.
                        let (filled, ids) = apply_fills(db, &mut review)?;
                        // Lime changed its own copies: keep undo recognising them.
                        for id in &ids {
                            if let Some(p) = db.path_of(*id)? {
                                journal.refresh(Path::new(&p));
                            }
                        }
                        rep.auto_filled += filled;
                        retag.extend(ids);
                        if let Some((rel, dir)) = review.cover.take().filter(|_| opts.cover_art) {
                            if let Some(c) = save_cover(f, &rel, Path::new(&dir)) {
                                record_created(&mut journal, &c);
                                rep.covers_added += 1;
                            }
                        }
                    } else if !opts.cover_art {
                        review.cover = None;
                    }
                    if review.change_count() > 0 {
                        rep.reviews.push(review);
                    }
                }
                Ok(None) => {}
                Err(e) => rep.failed.push((group[0].1.clone(), format!("MusicBrainz: {e}"))),
            }
        }
    }
    // Re-read files whose tags changed; organize them again.
    if !retag.is_empty() {
        let paths: Vec<PathBuf> = retag.iter().filter_map(|id| db.path_of(*id).ok().flatten().map(PathBuf::from)).collect();
        lime_scan::refresh_files(db, &paths, &scan_opts)?;
        if let (true, Some(root)) = (organized, opts.library_root.as_ref()) {
            reorganize(db, &retag, root, &opts.template, &jp, &mut journal)?;
        }
    }
    // Always kept: a later review may add covers to it.
    std::fs::create_dir_all(&opts.journal_dir)?;
    lime_organize::save_journal(&journal, &jp)?;
    let journal_path = Some(jp.to_string_lossy().into_owned());

    // 6. Record the batch, remember the sources.
    rep.summary = summary(db, &rep.track_ids);
    let review_json = (!rep.reviews.is_empty()).then(|| serde_json::to_string(&rep.reviews).unwrap_or_default());
    let batch = ImportBatch {
        source: path.to_string_lossy().into_owned(),
        mode: opts.mode.as_str().into(),
        summary: rep.summary.clone(),
        track_ids: rep.track_ids.clone(),
        journal: journal_path,
        review: review_json,
        ..Default::default()
    };
    let bid = db.import_batch_add(&batch)?;
    rep.batch_id = Some(bid);
    for (s, st) in sources.iter().zip(&src_stats) {
        if s.origin == s.path {
            if let Some((size, mtime)) = st {
                db.import_mark_seen(&s.origin.to_string_lossy(), *size, *mtime, Some(bid))?;
            }
        }
    }
    for z in &zips_done {
        if let Some((s, m)) = stat(z) {
            db.import_mark_seen(&z.to_string_lossy(), s, m, Some(bid))?;
        }
    }
    Ok(rep)
}

/// "Imported 12 songs (Album — Artist)" / "Imported 20 songs from 2 albums".
pub fn summary(db: &Db, ids: &[i64]) -> String {
    if ids.is_empty() {
        return String::new();
    }
    let mut albums: BTreeMap<(String, String), usize> = BTreeMap::new();
    for c in ids.chunks(900) {
        for r in db.rows(c).unwrap_or_default() {
            let artist = if r.album_artist.is_empty() { r.artist } else { r.album_artist };
            *albums.entry((r.album, artist)).or_default() += 1;
        }
    }
    let n = ids.len();
    let songs = if n == 1 { "1 song".to_string() } else { format!("{n} songs") };
    match albums.len() {
        1 => {
            let ((album, artist), _) = albums.into_iter().next().unwrap();
            match (album.is_empty(), artist.is_empty()) {
                (false, false) => format!("Imported {songs} ({album} by {artist})"),
                (false, true) => format!("Imported {songs} ({album})"),
                (true, false) => format!("Imported {songs} ({artist})"),
                _ => format!("Imported {songs}"),
            }
        }
        k => format!("Imported {songs} from {k} albums"),
    }
}

/// (track id, library path, tags, album folder hint, original file).
type Member = (i64, PathBuf, lime_tags::TrackMeta, String, PathBuf);

/// Imported tracks grouped into albums: by album tag when present, else
/// by folder (multi-disc subfolders "CD1"/"Disc 2" join their parent).
fn groups(by_path: &[(PathBuf, i64)], hints: &HashMap<String, (String, PathBuf)>) -> Vec<Vec<Member>> {
    let mut g: BTreeMap<String, Vec<Member>> = BTreeMap::new();
    for (p, id) in by_path {
        let meta = read_tags_guarded(p).unwrap_or_default();
        let dir = album_dir(p);
        let key = match meta.album.as_deref().filter(|a| !a.trim().is_empty()) {
            Some(a) => format!("a:{}|{}", a.to_lowercase(), lower(&dir)),
            None => format!("d:{}", lower(&dir)),
        };
        let (hint, src) = hints.get(&lower(p)).cloned().unwrap_or_else(|| (String::new(), p.clone()));
        g.entry(key).or_default().push((*id, p.clone(), meta, hint, src));
    }
    g.into_values().collect()
}

fn is_disc_folder(name: &str) -> bool {
    let l = name.to_lowercase();
    let l = l.trim();
    ["cd", "disc", "disk", "cd ", "disc ", "disk "].iter().any(|k| l.strip_prefix(k).is_some_and(|r| !r.is_empty() && r.trim().chars().all(|c| c.is_ascii_digit())))
}

/// The album folder of a file (skipping a "CD2"-style disc folder).
fn album_dir(p: &Path) -> PathBuf {
    let dir = p.parent().unwrap_or(p).to_path_buf();
    match dir.file_name().map(|n| n.to_string_lossy().into_owned()) {
        Some(n) if is_disc_folder(&n) => dir.parent().map(Path::to_path_buf).unwrap_or(dir),
        _ => dir,
    }
}

/// "Artist - Album (2001)" → (Some(artist), album).
fn parse_folder(name: &str) -> (Option<String>, String) {
    // Drop trailing "(2001)", "[FLAC]" groups.
    let clean = |s: &str| {
        let mut s = s.trim().to_string();
        while s.ends_with(')') || s.ends_with(']') {
            let open = if s.ends_with(')') { '(' } else { '[' };
            match s.rfind(open) {
                Some(i) if i > 0 => s = s[..i].trim().to_string(),
                _ => break,
            }
        }
        s
    };
    match name.split_once(" - ") {
        Some((a, b)) => (Some(a.trim().to_string()), clean(b)),
        None => (None, clean(name)),
    }
}

/// Match one imported album; `None` when nothing fits.
fn propose(db: &Db, f: &Fetcher, group: &[Member]) -> std::result::Result<Option<TagReview>, mb::FetchError> {
    let first = &group[0];
    let (f_artist, f_album) = parse_folder(&first.3);
    let album = first.2.album.clone().filter(|a| !a.trim().is_empty()).unwrap_or(f_album);
    let artist = first.2.album_artist.clone().or(first.2.artist.clone()).filter(|a| !a.trim().is_empty()).or(f_artist).unwrap_or_default();
    let local = LocalAlbum {
        key: String::new(),
        album,
        artist,
        compilation: false,
        first_track: first.0,
        tracks: group
            .iter()
            .map(|(id, _, m, _, src)| {
                let mut guess = lime_tags::TrackMeta::default();
                lime_tags::fill_from_filename(&mut guess, src);
                LocalTrack { id: *id, title: m.title.clone().or(guess.title).unwrap_or_default(), track_no: m.track_no.or(guess.track_no), disc_no: m.disc_no, duration_ms: m.duration_ms }
            })
            .collect(),
    };
    let rep = match missing::match_album(db, f, &local, None)? {
        Match::Found(r) => r,
        Match::NoMatch => return Ok(None),
    };
    let rel = mb::release(f, db, &rep.release.id)?;
    let a = missing::assign(&local.tracks, &rel);
    let media = rel.audio_media();
    let flat: Vec<(usize, &mb::Medium, &mb::RelTrack)> = media.iter().enumerate().flat_map(|(i, m)| m.tracks.iter().map(move |t| (i, *m, t))).collect();
    // The album's original year, as most libraries tag it.
    let year = rel.original_date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse::<u32>().ok()).or(rel.year());
    let multi = media.len() > 1;
    let mut files = Vec::new();
    for (li, ri) in &a.pairs {
        let (_, m, t) = flat[*ri];
        let (id, path, cur, _, src) = &group[*li];
        // Title/artist that only came from the (original) file name are
        // not real tags.
        let mut guess = lime_tags::TrackMeta::default();
        lime_tags::fill_from_filename(&mut guess, src);
        let cur_title = cur.title.clone().filter(|t| Some(t) != guess.title.as_ref() || cur.album.is_some());
        let cur_artist = cur.artist.clone().filter(|a| Some(a) != guess.artist.as_ref() || cur.album.is_some());
        let mut ch = Vec::new();
        let mut push = |field: &str, old: Option<String>, new: String| {
            if new.is_empty() {
                return;
            }
            let same = old.as_deref().is_some_and(|o| o.trim() == new.trim());
            if !same {
                ch.push(TagChange { field: field.into(), old, new });
            }
        };
        push("title", cur_title, t.title.clone());
        push("artist", cur_artist, t.artist.clone());
        push("album", cur.album.clone(), rel.title.clone());
        push("album_artist", cur.album_artist.clone(), rel.artist.clone());
        push("track", cur.track_no.map(|n| n.to_string()), t.position.to_string());
        push("track_total", cur.track_total.map(|n| n.to_string()), m.track_count.max(m.tracks.len() as u32).to_string());
        if multi {
            push("disc", cur.disc_no.map(|n| n.to_string()), m.position.to_string());
            push("disc_total", cur.disc_total.map(|n| n.to_string()), media.len().to_string());
        }
        if let Some(y) = year {
            push("year", cur.year.map(|n| n.to_string()), y.to_string());
        }
        if !ch.is_empty() {
            files.push(FileProposal { track_id: *id, path: path.to_string_lossy().into_owned(), changes: ch });
        }
    }
    let dir = first.1.parent().map(Path::to_path_buf).unwrap_or_default();
    let has_art = group.iter().any(|(_, _, m, _, _)| m.has_artwork) || lime_art::source::find_folder_image(&dir).is_some();
    let cover = (rel.has_front_cover && !has_art).then(|| (rel.id.clone(), dir.to_string_lossy().into_owned()));
    Ok(Some(TagReview { release: rep.release.clone(), confidence: rep.confidence * (a.pairs.len() as f32 / group.len().max(1) as f32).min(1.0), files, cover }))
}

fn edit_for(changes: &[&TagChange]) -> lime_tags::TagEdit {
    let mut e = lime_tags::TagEdit::default();
    let num = |s: &str| s.trim().parse::<u16>().ok();
    for c in changes {
        let v = c.new.clone();
        match c.field.as_str() {
            "title" => e.title = Some(Some(v)),
            "artist" => e.artist = Some(Some(v)),
            "album" => e.album = Some(Some(v)),
            "album_artist" => e.album_artist = Some(Some(v)),
            "track" => e.track_no = Some(num(&v)),
            "track_total" => e.track_total = Some(num(&v)),
            "disc" => e.disc_no = Some(num(&v)),
            "disc_total" => e.disc_total = Some(num(&v)),
            "year" => e.year = Some(v.trim().parse().ok()),
            _ => {}
        }
    }
    e
}

/// Write fill-only changes (old value empty); keep the rest in the review.
fn apply_fills(db: &Db, review: &mut TagReview) -> Result<(usize, Vec<i64>)> {
    let mut n = 0;
    let mut ids = Vec::new();
    for fp in &mut review.files {
        let fills: Vec<&TagChange> = fp.changes.iter().filter(|c| c.old.as_deref().is_none_or(|o| o.trim().is_empty())).collect();
        if fills.is_empty() {
            continue;
        }
        let path = db.path_of(fp.track_id)?.map(PathBuf::from).unwrap_or_else(|| PathBuf::from(&fp.path));
        lime_tags::write(&path, &edit_for(&fills))?;
        n += fills.len();
        ids.push(fp.track_id);
        fp.changes.retain(|c| !c.old.as_deref().is_none_or(|o| o.trim().is_empty()));
    }
    review.files.retain(|f| !f.changes.is_empty());
    Ok((n, ids))
}

/// Note a file Lime created (a downloaded cover) so undo deletes it.
fn record_created(j: &mut Journal, p: &Path) {
    j.entries.push(lime_organize::JournalEntry::new(-1, Op::Copy, p.to_path_buf(), p.to_path_buf()));
}

fn save_cover(f: &Fetcher, release_id: &str, dir: &Path) -> Option<PathBuf> {
    let get = f.net?;
    let art = lime_rip::verify::musicbrainz::fetch_front_cover(release_id, get).ok()?;
    let ext = if art.mime == "image/png" { "png" } else { "jpg" };
    let p = dir.join(format!("cover.{ext}"));
    if p.exists() || lime_art::source::find_folder_image(dir).is_some() {
        return None;
    }
    std::fs::write(&p, &art.data).ok()?;
    Some(p)
}

/// Move retagged library files to where the template now puts them,
/// appending to the import's journal.
fn reorganize(db: &mut Db, ids: &[i64], root: &Path, template: &Template, jp: &Path, j: &mut Journal) -> Result<()> {
    let items = crate::organize::items(db, ids)?;
    let o = Options { template: template.clone(), op: Op::Move, ..Options::new(root) };
    let plan = lime_organize::plan(&items, &o);
    if plan.moves.is_empty() {
        return Ok(());
    }
    // Sidecars of each moved folder go along.
    let mut plan = plan;
    let mut extra = Vec::new();
    let mut seen_dirs = HashSet::new();
    for m in &plan.moves {
        let (Some(sd), Some(td)) = (m.from.parent(), m.to.parent()) else { continue };
        if lower(sd) == lower(td) || !seen_dirs.insert(lower(sd)) {
            continue;
        }
        for e in std::fs::read_dir(sd).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_file() && is_sidecar(&p) {
                let to = td.join(p.file_name().unwrap_or_default());
                if !to.exists() {
                    extra.push(lime_organize::Move { id: -1, from: p, to, op: Op::Move });
                }
            }
        }
    }
    plan.moves.extend(extra);
    let ex = lime_organize::execute(&plan, None);
    db.batch(|db| {
        for m in ex.done.iter().filter(|m| m.id >= 0) {
            db.set_track_path(m.id, &m.to.to_string_lossy())?;
        }
        Ok(())
    })?;
    j.entries.extend(ex.journal.entries);
    j.created_dirs.extend(ex.journal.created_dirs);
    j.removed_dirs.extend(ex.journal.removed_dirs);
    lime_organize::save_journal(j, jp)?;
    Ok(())
}

/// Apply (all) pending reviewed tag changes of a batch. `accept[i]` per
/// review (missing entries = accepted).
pub fn apply_review(db: &mut Db, batch_id: i64, accept: &[bool], fetcher: Option<&Fetcher>, template: &Template) -> Result<usize> {
    let Some(mut b) = db.import_batch(batch_id)? else { return Err(crate::Error::Other(format!("no import {batch_id}"))) };
    let reviews: Vec<TagReview> = b.review.as_deref().and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default();
    let mut n = 0;
    let mut ids = Vec::new();
    let mut covers = Vec::new();
    for (i, r) in reviews.iter().enumerate() {
        if !accept.get(i).copied().unwrap_or(true) {
            continue;
        }
        for fp in &r.files {
            let Some(path) = db.path_of(fp.track_id)? else { continue };
            let refs: Vec<&TagChange> = fp.changes.iter().collect();
            lime_tags::write(Path::new(&path), &edit_for(&refs))?;
            n += refs.len();
            ids.push(fp.track_id);
        }
        if let (Some((rel, _)), Some(f)) = (&r.cover, fetcher) {
            // The folder may have moved since: use the first track's folder.
            let dir = r.files.first().and_then(|fp| db.path_of(fp.track_id).ok().flatten()).and_then(|p| Path::new(&p).parent().map(Path::to_path_buf));
            if let Some(d) = dir {
                if let Some(c) = save_cover(f, rel, &d) {
                    n += 1;
                    covers.push(c);
                }
            }
        }
    }
    let paths: Vec<PathBuf> = ids.iter().filter_map(|id| db.path_of(*id).ok().flatten().map(PathBuf::from)).collect();
    lime_scan::refresh_files(db, &paths, &lime_scan::ScanOptions { artwork: true, import_rating: false })?;
    // Covers go into the journal (undo deletes them), then — for organized
    // imports — the retagged files move to their new names.
    if let Some(jp) = b.journal.as_ref().map(PathBuf::from) {
        let mut j = lime_organize::load_journal(&jp)?;
        for p in &paths {
            j.refresh(p);
        }
        for c in &covers {
            record_created(&mut j, c);
        }
        if b.mode != Mode::InPlace.as_str() {
            let root = j.root.clone();
            reorganize(db, &ids, &root, template, &jp, &mut j)?;
        }
        lime_organize::save_journal(&j, &jp)?;
    }
    b.review = None;
    b.summary = summary(db, &b.track_ids);
    db.import_batch_update(&b)?;
    Ok(n)
}

/// Pending reviews of a batch.
pub fn reviews_of(b: &ImportBatch) -> Vec<TagReview> {
    b.review.as_deref().and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default()
}

/// Drop a batch's pending review without applying it.
pub fn discard_review(db: &Db, batch_id: i64) -> Result<()> {
    if let Some(mut b) = db.import_batch(batch_id)? {
        b.review = None;
        db.import_batch_update(&b)?;
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct UndoOutcome {
    pub removed_from_library: usize,
    pub files_restored: usize,
    pub failed: Vec<(PathBuf, String)>,
}

/// Undo an import: copies are deleted, moved files go back, the songs leave
/// the library. In-place imports only leave the library (files untouched).
pub fn undo(db: &mut Db, batch_id: i64) -> Result<UndoOutcome> {
    let Some(mut b) = db.import_batch(batch_id)? else { return Err(crate::Error::Other(format!("no import {batch_id}"))) };
    if b.undone {
        return Err(crate::Error::Other("this import was already undone".into()));
    }
    let mut out = UndoOutcome::default();
    if let Some(jp) = &b.journal {
        let j = lime_organize::load_journal(Path::new(jp))?;
        let r = lime_organize::undo(&j);
        out.files_restored = r.restored.len();
        for (e, err) in r.failed {
            out.failed.push((e.to, err));
        }
        // Files moved back must not be imported again by the watcher.
        for e in r.restored.iter().filter(|e| e.op == Op::Move) {
            if let Some((s, m)) = stat(&e.from) {
                db.import_mark_seen(&e.from.to_string_lossy(), s, m, Some(batch_id))?;
            }
        }
    }
    let ids: Vec<i64> = b.track_ids.iter().copied().filter(|id| db.path_of(*id).ok().flatten().is_some()).collect();
    out.removed_from_library = ids.len();
    db.remove_ids(&ids)?;
    b.undone = true;
    b.review = None;
    db.import_batch_update(&b)?;
    Ok(out)
}

/// Mark every audio file / zip under `root` as handled (adding a watch
/// folder without importing what is already there).
pub fn mark_existing_seen(db: &Db, root: &Path) -> Result<usize> {
    let mut n = 0;
    for f in walk_files(root) {
        if lime_tags::is_audio_path(&f) || is_zip(&f) {
            if let Some((s, m)) = stat(&f) {
                db.import_mark_seen(&f.to_string_lossy(), s, m, None)?;
                n += 1;
            }
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests;
