//! The full "CD → library" pipeline on top of [`lime_rip`]:
//!
//! * [`AlbumRipRequest`] — everything of [`RipRequest`] plus extra-file
//!   switches, ReplayGain / de-emphasis, additional ALAC/AAC copies
//!   (lime-encode) and a library target (lime-organize naming, database
//!   import, embedded cover + `cover.jpg`).
//! * [`rip_album`] / [`rerip_album`] — rip (or re-rip problem tracks) and
//!   run every post-processing step, reporting through the same
//!   [`RipEvent`] stream (`Note` events for copies / import).
//! * Drive profiles and read-offset confirmation persisted in a
//!   [`DriveDb`] ([`probe_and_store`], [`confirm_offset`]).
//! * [`AutoBatch`] — a [`BatchHandler`] for `lime_rip::batch::run_batch`
//!   (lookup → auto rip → copies → library), and [`verify_folder`].

use crate::rip::{embed_cover, fetch_cover, lookup, release_candidates, RipFormat, RipRequest};
use crate::Result;
use lime_db::Db;
use lime_rip::batch::{BatchDecision, BatchEvent, BatchHandler, PreparedRip};
use lime_rip::encode::{EncoderFactory, FlacFormat, WavFormat};
use lime_rip::extras::{ExtraFiles, VerifyReport};
use lime_rip::online::{OnlineOptions, OnlineResults};
use lime_rip::profile::{DriveDb, DriveProfile, OffsetStatus, ProbeOptions};
use lime_rip::session::{AlbumMetadata, DiscInfo, RipEvent, RipOptions, RipOutcome, RipSession};
use lime_rip::verify::musicbrainz::CoverArt;
use lime_rip::{CancelToken, CdDrive, ReadOptions};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// An additional lossy/lossless copy made from the ripped FLAC files.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyTarget {
    pub profile: lime_encode::Profile,
    /// Root folder of the copies; the album keeps its relative layout.
    pub root: PathBuf,
}

impl CopyTarget {
    pub fn label(&self) -> String {
        match self.profile {
            lime_encode::Profile::Alac => "ALAC".into(),
            lime_encode::Profile::Aac { kbps } => format!("AAC {kbps} kbps"),
            lime_encode::Profile::Copy => "copy".into(),
        }
    }
}

/// Rip straight into the library folder.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryTarget {
    /// Library music folder (e.g. `…\Lime Media\Music`).
    pub root: PathBuf,
    /// lime-organize naming (default classic layout or a title-format script).
    pub template: lime_organize::Template,
    /// Replace files that already exist at the target paths.
    pub overwrite: bool,
}

/// Everything for one album rip.
#[derive(Debug, Clone)]
pub struct AlbumRipRequest {
    /// The basic request (output folder, tracks, format, mode, offset, image,
    /// test & copy, online, verification, metadata source, cover).
    pub base: RipRequest,
    /// Full read settings (e.g. [`DriveDb::read_options`]); overrides
    /// `base.mode` / `base.offset` when set.
    pub read: Option<ReadOptions>,
    pub extras: ExtraFiles,
    pub replaygain: bool,
    pub deemphasis: bool,
    pub skip_silent_htoa: bool,
    /// Rip hidden track one audio as track 00.
    pub rip_htoa: bool,
    /// Additional copies (ALAC / AAC) in separate folders.
    pub copies: Vec<CopyTarget>,
    /// Organise into the library (paths from lime-organize) instead of
    /// `base.output_dir`.
    pub library: Option<LibraryTarget>,
    /// Convert the cover to JPEG for embedding and `cover.jpg`.
    pub cover_jpeg: bool,
    /// One-line drive profile for the log.
    pub drive_profile: Option<String>,
}

impl AlbumRipRequest {
    pub fn new(base: RipRequest) -> Self {
        AlbumRipRequest {
            base,
            read: None,
            extras: ExtraFiles::default(),
            replaygain: true,
            deemphasis: false,
            skip_silent_htoa: true,
            rip_htoa: true,
            copies: Vec::new(),
            library: None,
            cover_jpeg: true,
            drive_profile: None,
        }
    }

    fn ext(&self) -> &'static str {
        match self.base.format {
            RipFormat::Flac => "flac",
            RipFormat::Wav => "wav",
        }
    }

    /// The engine options for `meta` (library paths resolved).
    pub fn options_for(&self, info: &DiscInfo, meta: &AlbumMetadata) -> Result<RipOptions> {
        let mut o = self.base.options();
        if let Some(r) = &self.read {
            o.read = r.clone();
            if let Some(off) = self.base.offset {
                o.read.read_offset = off;
            }
        }
        o.extras = self.extras.clone();
        o.replaygain = self.replaygain;
        o.deemphasis = self.deemphasis;
        o.skip_silent_htoa = self.skip_silent_htoa;
        o.rip_htoa = self.rip_htoa;
        o.drive_profile = self.drive_profile.clone();
        o.copies_note = self.copies.iter().map(|c| format!("{} copies in {}", c.label(), c.root.display())).collect();
        if let Some(lib) = &self.library {
            let (paths, album) = library_paths(info, meta, lib, self.ext())?;
            o.output_dir = lib.root.clone();
            o.track_paths = paths;
            o.album_path = Some(album);
        }
        Ok(o)
    }
}

/// lime-organize view of one track.
fn track_meta(meta: &AlbumMetadata, info: &DiscInfo, n: u8) -> lime_tags::TrackMeta {
    let tm = meta.tracks.get(&n);
    lime_tags::TrackMeta {
        title: Some(if n == 0 { "Hidden Track".to_string() } else { tm.map(|t| t.title.clone()).unwrap_or_else(|| format!("Track {n:02}")) }),
        artist: Some(meta.track_artist(n)),
        album_artist: Some(meta.artist.clone()),
        album: Some(meta.title.clone()),
        composer: tm.and_then(|t| t.composer.clone()),
        genre: meta.genre.clone(),
        year: meta.date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse().ok()),
        track_no: Some(n as u16),
        track_total: Some(info.toc.audio_track_count() as u16),
        disc_no: meta.disc_number.map(|d| d as u16),
        disc_total: meta.disc_total.map(|d| d as u16),
        compilation: meta.compilation,
        ..Default::default()
    }
}

/// Per-track relative paths (no extension) and the album base path inside
/// the library, from lime-organize's naming.
pub fn library_paths(info: &DiscInfo, meta: &AlbumMetadata, lib: &LibraryTarget, ext: &str) -> Result<(BTreeMap<u8, PathBuf>, PathBuf)> {
    let o = lime_organize::Options { template: lib.template.clone(), ..lime_organize::Options::new(&lib.root) };
    let src = PathBuf::from(format!("x.{ext}"));
    let mut paths = BTreeMap::new();
    let numbers: Vec<u8> = info.toc.audio_tracks().map(|t| t.number).collect();
    for n in numbers {
        let full = lime_organize::target_path(&track_meta(meta, info, n), &src, &o)
            .ok_or_else(|| crate::Error::Other(format!("no library path fits for track {n}")))?;
        let rel = full.strip_prefix(&lib.root).unwrap_or(&full).with_extension("");
        if !lib.overwrite && full.exists() {
            return Err(crate::Error::Other(format!("{} already exists in the library", full.display())));
        }
        paths.insert(n, rel);
    }
    let first = paths.values().find(|_| true).cloned().unwrap_or_default();
    let dir = first.parent().map(Path::to_path_buf).unwrap_or_default();
    if info.htoa().is_some() {
        // HTOA sits next to track 1 as "00 Hidden Track".
        paths.insert(0, dir.join("00 Hidden Track"));
    }
    let name = lime_organize::sanitize_component(&format!("{} - {}", meta.artist, meta.title), lime_organize::DEFAULT_COMPONENT_MAX);
    Ok((paths, dir.join(name)))
}

/// Re-encode a cover as JPEG (quality 90); JPEGs are kept as they are.
pub fn cover_as_jpeg(c: &CoverArt) -> CoverArt {
    if c.mime == "image/jpeg" {
        return c.clone();
    }
    let Some(img) = lime_art::decode_limited(&c.data) else { return c.clone() };
    let mut buf = std::io::Cursor::new(Vec::new());
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90);
    match img.to_rgb8().write_with_encoder(enc) {
        Ok(()) => CoverArt { release_id: c.release_id.clone(), mime: "image/jpeg".into(), data: buf.into_inner() },
        Err(_) => c.clone(),
    }
}

/// What [`rip_album`] produced besides the rip itself.
#[derive(Debug, Clone)]
pub struct AlbumRipResult {
    pub outcome: RipOutcome,
    /// Copies written, per target label.
    pub copies: Vec<(String, PathBuf)>,
    /// Copy failures (the rip itself is fine).
    pub copy_errors: Vec<String>,
    /// Library rows added / updated.
    pub imported: usize,
    pub covers_embedded: usize,
}

fn encoder_for(f: RipFormat) -> Box<dyn EncoderFactory> {
    match f {
        RipFormat::Flac => Box::new(FlacFormat::default()),
        RipFormat::Wav => Box::new(WavFormat::default()),
    }
}

/// Verification data per the request (fetched here so the demo disc is
/// answered from its recorded responses).
fn verification_for<D: CdDrive>(session: &RipSession<D>, req: &RipRequest) -> Option<lime_rip::session::Verification> {
    if req.verification.is_none() && (req.online.use_accuraterip() || req.online.use_ctdb()) {
        let o = OnlineOptions { musicbrainz: false, cover_art: false, ..req.online.clone() };
        return Some(lookup(session.info(), &o).verification());
    }
    req.verification.clone()
}

/// Rip, then cover / copies / library import.
pub fn rip_album<D: CdDrive>(
    session: &mut RipSession<D>,
    req: &AlbumRipRequest,
    meta: &AlbumMetadata,
    db: Option<&mut Db>,
    events: &mut dyn FnMut(RipEvent),
    cancel: &CancelToken,
) -> Result<AlbumRipResult> {
    let mut opts = req.options_for(session.info(), meta)?;
    if let Some(v) = verification_for(session, &req.base) {
        opts.verification = v;
    }
    let cover = req.base.cover.as_ref().map(|c| if req.cover_jpeg { cover_as_jpeg(c) } else { c.clone() });
    opts.cover = cover.clone();
    let enc = encoder_for(req.base.format);
    let outcome = session.rip(&req.base.tracks, meta, &opts, enc.as_ref(), events, cancel)?;
    post_process(outcome, req, cover.as_ref(), db, None, events, cancel)
}

/// Re-rip the problem tracks of `previous` (or `tracks`) and redo the
/// post-processing for the changed files.
#[allow(clippy::too_many_arguments)]
pub fn rerip_album<D: CdDrive>(
    session: &mut RipSession<D>,
    previous: &RipOutcome,
    tracks: Option<&[u8]>,
    req: &AlbumRipRequest,
    meta: &AlbumMetadata,
    db: Option<&mut Db>,
    events: &mut dyn FnMut(RipEvent),
    cancel: &CancelToken,
) -> Result<AlbumRipResult> {
    let mut opts = req.options_for_existing(session.info(), meta)?;
    let cover = req.base.cover.as_ref().map(|c| if req.cover_jpeg { cover_as_jpeg(c) } else { c.clone() });
    opts.cover = cover.clone();
    let enc = encoder_for(req.base.format);
    let outcome = session.rerip(previous, tracks, req.read.clone().map(|r| r.paranoid_retry(4)), meta, &opts, enc.as_ref(), events, cancel)?;
    let changed: Vec<u8> = outcome.log.rerips.last().map(|r| r.changed.clone()).unwrap_or_default();
    post_process(outcome, req, cover.as_ref(), db, Some(&changed), events, cancel)
}

impl AlbumRipRequest {
    /// Like [`AlbumRipRequest::options_for`] but allows existing files (re-rip).
    fn options_for_existing(&self, info: &DiscInfo, meta: &AlbumMetadata) -> Result<RipOptions> {
        let mut r = self.clone();
        if let Some(l) = r.library.as_mut() {
            l.overwrite = true;
        }
        r.options_for(info, meta)
    }
}

fn post_process(
    outcome: RipOutcome,
    req: &AlbumRipRequest,
    cover: Option<&CoverArt>,
    db: Option<&mut Db>,
    only: Option<&[u8]>,
    events: &mut dyn FnMut(RipEvent),
    cancel: &CancelToken,
) -> Result<AlbumRipResult> {
    let mut res = AlbumRipResult { outcome, copies: Vec::new(), copy_errors: Vec::new(), imported: 0, covers_embedded: 0 };
    // lime-rip embeds the cover into FLAC files itself (before hashing the
    // manifests); other formats get it here.
    if let Some(c) = cover {
        res.covers_embedded = if req.base.format == RipFormat::Flac {
            res.outcome.files.iter().filter(|f| f.path.is_some()).count()
        } else {
            embed_cover(&res.outcome, c)
        };
    }
    let base_dir = match &req.library {
        Some(l) => l.root.clone(),
        None => req.base.output_dir.clone(),
    };
    let stop = AtomicBool::new(false);
    for target in &req.copies {
        let files: Vec<(u8, PathBuf)> = res
            .outcome
            .files
            .iter()
            .filter(|f| only.is_none_or(|o| o.contains(&f.track)))
            .filter_map(|f| f.path.clone().map(|p| (f.track, p)))
            .collect();
        for (i, (_, src)) in files.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(lime_rip::RipError::Cancelled.into());
            }
            let rel = src.strip_prefix(&base_dir).unwrap_or(src.file_name().map(Path::new).unwrap_or(src));
            let dst = target.root.join(rel).with_extension(target.profile.extension(src));
            if let Some(d) = dst.parent() {
                std::fs::create_dir_all(d)?;
            }
            events(RipEvent::Note(format!("{} copy {}/{}: {}", target.label(), i + 1, files.len(), dst.display())));
            match lime_encode::transcode(src, &dst, target.profile, &lime_encode::EncodeOptions::default(), &|_| {}, &stop) {
                Ok(_) => res.copies.push((target.label(), dst)),
                Err(e) => res.copy_errors.push(format!("{}: {e}", src.display())),
            }
        }
        if let (Some(c), Some(first)) = (cover, res.copies.iter().find(|(l, _)| *l == target.label())) {
            if let Some(d) = first.1.parent() {
                let p = d.join("cover.jpg");
                if !p.exists() && c.mime == "image/jpeg" {
                    let _ = std::fs::write(p, &c.data);
                }
            }
        }
    }
    if let (Some(db), Some(_)) = (db, &req.library) {
        res.imported = crate::rip::add_to_library(db, &res.outcome)?;
        events(RipEvent::Note(format!("{} track(s) added to the library", res.imported)));
    }
    Ok(res)
}

/// Check `.sfv` / `.md5` / `.sha256` manifests and FLAC MD5s in a folder.
pub fn verify_folder(dir: &Path, progress: &mut dyn FnMut(usize, usize, &Path)) -> Result<VerifyReport> {
    Ok(lime_rip::extras::verify_folder(dir, progress)?)
}

// ------------------------------------------------------------ drive db ---

/// Default drive database: `drives.json` in the data folder
/// ([`lime_db::paths::roaming_dir`]; `LIME_DRIVE_DB` overrides).
pub fn drive_db_path() -> PathBuf {
    if let Ok(p) = std::env::var("LIME_DRIVE_DB") {
        return PathBuf::from(p);
    }
    let dir = lime_db::paths::roaming_dir().unwrap_or_else(|| std::env::temp_dir().join(lime_db::paths::APP_DIR));
    dir.join("drives.json")
}

/// Default MusicBrainz / cover response cache: `cache/online` in the cache
/// folder ([`lime_db::paths::local_dir`]).
pub fn online_cache_dir() -> PathBuf {
    let dir = lime_db::paths::local_dir().unwrap_or_else(|| std::env::temp_dir().join(lime_db::paths::APP_DIR));
    dir.join("cache").join("online")
}

/// `opts` with the default response cache when none is set.
pub fn with_cache(mut opts: OnlineOptions) -> OnlineOptions {
    if opts.cache_dir.is_none() {
        opts.cache_dir = Some(online_cache_dir());
    }
    opts
}

/// "Retry MusicBrainz" (cache bypassed, extra attempts). Demo disc answered offline.
pub fn retry_musicbrainz(info: &DiscInfo, opts: &OnlineOptions) -> lime_rip::verify::musicbrainz::MbLookup {
    if crate::rip::is_demo(info) {
        let get = crate::rip::demo_http_get(info);
        return lime_rip::online::retry_musicbrainz_with(info, opts, &get);
    }
    lime_rip::online::retry_musicbrainz(info, opts)
}

/// Probe the drive (with the inserted disc) and store the profile.
pub fn probe_and_store<D: CdDrive>(
    session: &mut RipSession<D>,
    db: &mut DriveDb,
    opts: &ProbeOptions,
    cancel: &CancelToken,
) -> Result<DriveProfile> {
    let toc = session.info().toc.clone();
    let p = lime_rip::profile::probe_drive(session.drive_mut(), &toc, opts, cancel)?;
    db.set_profile(p.clone());
    Ok(p)
}

/// Detect the read offset with this disc as a key disc, record it in the
/// drive database (with the AccurateRip drive-table value, if looked up)
/// and return the combined status.
pub fn confirm_offset<D: CdDrive>(
    session: &mut RipSession<D>,
    results: &OnlineResults,
    db: &mut DriveDb,
    cancel: &CancelToken,
) -> Result<(lime_rip::verify::accuraterip::OffsetDetection, OffsetStatus)> {
    let det = crate::rip::detect_offset(session, results, cancel)?;
    let info = session.info().drive.clone();
    if let Some((o, _)) = crate::rip::offset_suggestion(results) {
        db.entry(&info).offset.database_offset = Some(o);
    }
    let st = db.record_offset(&info, &session.info().ids.accuraterip.display(), &det);
    Ok((det, st))
}

// --------------------------------------------------------------- batch ---

/// Batch handler: lookup → first exact candidate (or skip) → rip with the
/// template request → copies / library import.
pub struct AutoBatch<'a> {
    pub request: AlbumRipRequest,
    pub online: OnlineOptions,
    /// Skip discs without a metadata match (otherwise rip with CD-Text /
    /// placeholders).
    pub require_match: bool,
    pub db: Option<&'a mut Db>,
    /// Drive database for per-drive read settings / offsets.
    pub drives: Option<&'a DriveDb>,
    encoder: Box<dyn EncoderFactory>,
    results: Vec<AlbumRipResult>,
    pending: Option<AlbumRipRequest>,
}

impl<'a> AutoBatch<'a> {
    pub fn new(request: AlbumRipRequest, online: OnlineOptions) -> Self {
        let encoder = encoder_for(request.base.format);
        AutoBatch { request, online, require_match: false, db: None, drives: None, encoder, results: Vec::new(), pending: None }
    }

    /// Per-disc results (copies, imports) in batch order.
    pub fn results(&self) -> &[AlbumRipResult] {
        &self.results
    }
}

impl<D: CdDrive> BatchHandler<D> for AutoBatch<'_> {
    fn prepare(&mut self, session: &mut RipSession<D>, index: usize, events: &mut dyn FnMut(BatchEvent)) -> BatchDecision {
        let info = session.info().clone();
        let r = lookup(&info, &self.online);
        let cands = release_candidates(&info, &r);
        events(BatchEvent::Lookup { index, text: format!("{}; {}", crate::rip::mb_status_text(&r), crate::rip::ar_status_text(&r)) });
        let chosen = cands.iter().find(|c| c.release.exact_disc_id).or(cands.first());
        let mut req = self.request.clone();
        let meta = match chosen {
            Some(c) => {
                req.base.metadata_source = Some(c.source());
                if req.base.cover.is_none() && c.release.has_front_cover {
                    req.base.cover = fetch_cover(&info, &c.release.id, &self.online).or(r.cover_art.clone());
                }
                c.release.to_metadata(&info.toc)
            }
            None if self.require_match => return BatchDecision::Skip("no metadata match".into()),
            None => session.metadata_placeholder(),
        };
        if let Some(dbs) = self.drives {
            if req.read.is_none() {
                req.read = Some(dbs.read_options(&info.drive));
            }
            if let Some(p) = dbs.get(&info.drive).and_then(|d| d.profile.as_ref()) {
                req.drive_profile = Some(p.summary_line());
            }
        }
        if req.base.verification.is_none() {
            req.base.verification = Some(r.verification());
        }
        let mut opts = match req.options_for(&info, &meta) {
            Ok(o) => o,
            Err(e) => return BatchDecision::Skip(e.to_string()),
        };
        opts.cover = req.base.cover.as_ref().map(|c| if req.cover_jpeg { cover_as_jpeg(c) } else { c.clone() });
        let tracks = req.base.tracks.clone();
        // Remember the per-disc request for post-processing.
        self.pending = Some(req);
        BatchDecision::Rip(Box::new(PreparedRip { meta, opts, tracks }))
    }

    fn encoder(&self) -> &dyn EncoderFactory {
        self.encoder.as_ref()
    }

    fn finished(&mut self, _session: &mut RipSession<D>, outcome: &RipOutcome, events: &mut dyn FnMut(BatchEvent)) -> std::result::Result<Vec<String>, String> {
        let req = self.pending.take().unwrap_or_else(|| self.request.clone());
        let cover = req.base.cover.as_ref().map(|c| if req.cover_jpeg { cover_as_jpeg(c) } else { c.clone() });
        let mut evs = Vec::new();
        let db = self.db.as_deref_mut();
        let r = post_process(outcome.clone(), &req, cover.as_ref(), db, None, &mut |e| evs.push(e), &CancelToken::new())
            .map_err(|e| e.to_string())?;
        let _ = events;
        let mut notes = Vec::new();
        if !r.copies.is_empty() {
            notes.push(format!("{} copies written", r.copies.len()));
        }
        notes.extend(r.copy_errors.iter().cloned());
        if r.imported > 0 {
            notes.push(format!("{} tracks imported", r.imported));
        }
        self.results.push(r);
        Ok(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rip::{demo_drive, inspect, mb_releases, DEMO_DRIVE_OFFSET};
    use lime_rip::batch::{run_batch, BatchOptions};
    use lime_rip::sim::{DiscChanger, SimConfig, SimDisc};
    use lime_rip::toc::{Toc, TocTrack};
    use lime_rip::ReadMode;

    /// Audit F8: cover re-encoding decodes through lime-art's limited
    /// decoder (oversized images are left as they are, not decoded).
    #[test]
    fn cover_as_jpeg_uses_limited_decoder() {
        let png = |w: u32, h: u32| {
            let mut b = std::io::Cursor::new(Vec::new());
            image::GrayImage::new(w, h).write_to(&mut b, image::ImageFormat::Png).unwrap();
            CoverArt { release_id: "r".into(), mime: "image/png".into(), data: b.into_inner() }
        };
        let small = png(4, 4);
        assert_eq!(cover_as_jpeg(&small).mime, "image/jpeg");
        let huge = png(lime_art::MAX_DECODE_DIM + 1, 1);
        let out = cover_as_jpeg(&huge);
        assert_eq!((out.mime.as_str(), out.data.len()), ("image/png", huge.data.len()));
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-ops-pipeline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn demo_into_library_with_alac_copy_and_verify() {
        let mut s = inspect(demo_drive()).unwrap();
        let info = s.info().clone();
        let r = lookup(&info, &OnlineOptions::all());
        let rel = mb_releases(&r)[0].clone();
        let meta = rel.to_metadata(&info.toc);
        assert_eq!(meta.label.as_deref(), Some("Lime Records"));
        assert_eq!(meta.catalog_number.as_deref(), Some("AMU-001"));
        let root = tmp("lib");
        let mut base = RipRequest::new(root.join("unused"));
        base.mode = ReadMode::Burst;
        base.test_and_copy = false;
        base.offset = Some(DEMO_DRIVE_OFFSET);
        base.verification = Some(r.verification());
        base.metadata_source = Some(crate::rip::metadata_source(&rel));
        base.cover = r.cover_art.clone();
        let mut req = AlbumRipRequest::new(base);
        req.library = Some(LibraryTarget { root: root.join("Music"), template: lime_organize::Template::Default, overwrite: false });
        req.copies.push(CopyTarget { profile: lime_encode::Profile::Alac, root: root.join("ALAC") });
        req.extras.md5 = true;
        let mut db = Db::open_in_memory().unwrap();
        let mut notes = Vec::new();
        let res = rip_album(&mut s, &req, &meta, Some(&mut db), &mut |e| if let RipEvent::Note(n) = e { notes.push(n) }, &CancelToken::new())
            .unwrap();
        let o = &res.outcome;
        // Library layout from lime-organize: Music / Artist / Album / "NN Title.flac".
        let album_dir = root.join("Music").join("The Lime Ensemble").join("Simulated Sessions");
        let f2 = o.files.iter().find(|f| f.track == 2).unwrap().path.clone().unwrap();
        assert_eq!(f2, album_dir.join("02 Steady State.flac"));
        assert_eq!(o.album_dir, album_dir);
        assert!(o.album_dir.join("cover.jpg").is_file());
        assert_eq!(lime_tags::read_front_cover(&f2).unwrap().unwrap().mime, "image/jpeg");
        let cue = std::fs::read_to_string(o.cue_path.as_ref().unwrap()).unwrap();
        assert!(cue.contains("FILE \"02 Steady State.flac\" WAVE"), "{cue}");
        assert_eq!(res.imported, o.files.len());
        assert_eq!(db.track_count().unwrap() as usize, o.files.len());
        assert_eq!(res.copies.len(), o.files.len(), "{:?}", res.copy_errors);
        let alac2 = root.join("ALAC").join("The Lime Ensemble").join("Simulated Sessions").join("02 Steady State.m4a");
        assert!(alac2.is_file(), "{:?}", res.copies);
        assert!(notes.iter().any(|n| n.starts_with("ALAC copy")));
        assert!(o.log_text.contains("Copy                       : ALAC copies in"));
        let tags = lime_tags::read(&f2).unwrap();
        assert!(tags.rg_track_gain.is_some() && tags.rg_album_gain.is_some());
        assert!(o.quality.reasons.iter().any(|r| r.text.starts_with("burst mode")), "{:#?}", o.quality);
        let rep = verify_folder(&o.album_dir, &mut |_, _, _| {}).unwrap();
        assert!(rep.all_ok(), "{}", rep.render());
        // The same album again is refused (no silent overwrite).
        let mut s2 = inspect(demo_drive()).unwrap();
        assert!(rip_album(&mut s2, &req, &meta, None, &mut |_| {}, &CancelToken::new()).is_err());
        // Re-rip of one track replaces it in place (and its ALAC copy).
        let prev = RipOutcome::load_state(o.state_path().unwrap()).unwrap();
        let res2 = rerip_album(&mut s2, &prev, Some(&[3]), &req, &meta, None, &mut |_| {}, &CancelToken::new()).unwrap();
        assert_eq!(res2.outcome.log.rerips.len(), 1);
        assert!(res2.outcome.log.rerips[0].changed.is_empty(), "same audio again");
        assert!(res2.copies.is_empty(), "copies are only redone for tracks whose audio changed");
        let rep = verify_folder(&o.album_dir, &mut |_, _, _| {}).unwrap();
        assert!(rep.all_ok(), "{}", rep.render());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn drive_profile_and_offset_confirmation_persist() {
        let mut s = inspect(demo_drive()).unwrap();
        let mut db = DriveDb::default();
        let p = probe_and_store(&mut s, &mut db, &ProbeOptions { speed_test_sectors: 50, ..Default::default() }, &CancelToken::new()).unwrap();
        assert!(p.overread_leadin == Some(true) && p.recommended.overread_leadin_leadout);
        let r = lookup(s.info(), &OnlineOptions::all());
        let (det, st) = confirm_offset(&mut s, &r, &mut db, &CancelToken::new()).unwrap();
        assert_eq!(det.best(), Some(DEMO_DRIVE_OFFSET));
        assert_eq!(st.confidence, lime_rip::profile::OffsetConfidence::Tentative);
        assert!(st.text.contains("matches the AccurateRip drive table"), "{}", st.text);
        assert_eq!(db.read_options(&s.info().drive).read_offset, DEMO_DRIVE_OFFSET);
    }

    #[test]
    fn auto_batch_over_a_disc_changer() {
        let root = tmp("batch");
        let discs = (0..2).map(|i| {
            SimDisc::generated(Toc::new(vec![TocTrack::audio(1, 0), TocTrack::audio(2, 300 + i)], 600 + i * 7).unwrap(), 40 + i as u64)
        });
        let mut changer = DiscChanger::new(SimConfig::default(), discs);
        let mut base = RipRequest::new(root.join("unused"));
        base.mode = ReadMode::Burst;
        base.test_and_copy = false;
        let mut req = AlbumRipRequest::new(base);
        req.library = Some(LibraryTarget {
            root: root.join("Music"),
            template: lime_organize::Template::Custom("%album%/%tracknumber% %title%".into()),
            overwrite: true,
        });
        let mut db = Db::open_in_memory().unwrap();
        let mut h = AutoBatch::new(req, OnlineOptions::default());
        h.db = Some(&mut db);
        let sum = run_batch(&mut changer, &mut h, &BatchOptions::default(), &mut |_| {}, &CancelToken::new());
        assert_eq!(sum.ripped(), 2, "{}", sum.render());
        assert_eq!(h.results().len(), 2);
        drop(h);
        assert!(db.track_count().unwrap() >= 2);
        assert_eq!(changer.ejects, 2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
