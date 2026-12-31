//! Album cover for a Soulseek download job (UI-independent).
//!
//! A job of audio files from one remote folder usually leaves the folder's
//! `cover.jpg` behind (files view) — or, for a whole-folder download, would
//! copy whatever images the peer shares verbatim. Instead, every job gets a
//! [`CoverTask`], driven by the "Album covers from Soulseek" setting
//! ([`CoverMode`]):
//!
//! * **Let me choose** (default): nothing is fetched on its own. The safe
//!   candidates of the folder ([`lime_slsk::cover::cover_choices`]) are
//!   shown; the user previews ([`Preview`]) and picks one, before, during
//!   or after the download. The job never waits for that choice.
//! * **Download automatically**: the best-named image is fetched:
//!   1. Find the folder listing (one already received, the job's own files
//!      if they include images, or a `FolderContentsRequest`, ~15 s).
//!   2. Pick at most one image by name rules ([`lime_slsk::cover`]).
//! * **Never**: no images are requested (no task at all).
//!
//! A whole-folder download (or image rows the user selected) fetches the
//! folder's pictures itself: each is checked and re-encoded by the job
//! (`verify::check_image`). The cover task then downloads nothing: it uses
//! the job's re-encoded copy of the best-named picture
//! ([`CoverTask::use_job_image`]) and writes it as `cover.jpg` when the
//! album has no cover of its own; in "Let me choose" the user can still
//! change it afterwards (the picker previews the job's copies).
//!
//! Whatever the mode, an image is only ever downloaded — like any other
//! file, inside the user's request window — into Lime's private quarantine
//! folder, never the destination; validated and re-encoded from pixels
//! ([`lime_art::sanitize`]); the quarantined original deleted; and the
//! clean image written under a name Lime chooses (`cover.jpg`/`cover.png`)
//! into the job's folder (the staging folder for watch-folder delivery, or
//! the library folder for a pick made after the album was imported). An
//! existing cover Lime did not write is never replaced. Otherwise the job
//! falls back to embedded art in the downloaded files, then to the Cover
//! Art Archive lookup the import does when online lookups are on — and says
//! which in the job ("cover: from folder / embedded / …").

use super::config::CoverMode;
use lime_art::sanitize::CleanImage;
use lime_slsk::cover::{is_cover_candidate, pick_cover, MAX_IMAGE_BYTES};
use lime_slsk::{Client, DownloadInfo, DownloadState, FileEntry};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Wait this long for a folder listing.
pub const LISTING_TIMEOUT: Duration = Duration::from_secs(15);
/// After the audio files are done, wait at most this long for the cover.
pub const AFTER_AUDIO_TIMEOUT: Duration = Duration::from_secs(120);
/// Previews nobody looked at for this long leave the quarantine.
pub const PREVIEW_TTL: Duration = Duration::from_secs(30 * 60);
/// Longest side of a preview thumbnail.
pub const THUMB_SIDE: u32 = 220;

/// The network side of a cover fetch (the client; a fake in tests).
pub trait Net {
    fn browse_folder(&self, user: &str, dir: &str);
    fn download(&self, user: &str, remote: &str, size: u64, dest: &Path) -> u64;
    fn cancel(&self, id: u64);
}

impl Net for Client {
    fn browse_folder(&self, user: &str, dir: &str) {
        Client::browse_folder(self, user, dir);
    }
    fn download(&self, user: &str, remote: &str, size: u64, dest: &Path) -> u64 {
        Client::download(self, user, remote, Some(size), Some(dest.to_path_buf()))
    }
    fn cancel(&self, id: u64) {
        self.cancel_download(id, true)
    }
}

/// Where the job's cover came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The remote folder's image, validated and re-encoded.
    Folder,
    /// The image the user picked, validated and re-encoded.
    Chosen,
    /// The folder already had a cover Lime did not write (kept).
    Existing,
    /// Artwork embedded in the downloaded files.
    Embedded,
    /// Looked up on the Cover Art Archive when the album is imported.
    CoverArtArchive,
    None,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Folder => "from folder",
            Source::Chosen => "chosen by you",
            Source::Existing => "already in folder",
            Source::Embedded => "embedded",
            Source::CoverArtArchive => "Cover Art Archive",
            Source::None => "none",
        }
    }
}

/// A cover the user picked for a folder.
#[derive(Debug, Clone)]
pub enum Pick {
    /// A remote image (a safe candidate), not fetched yet.
    Remote { path: String, size: u64 },
    /// An image already previewed: checked and re-encoded.
    Clean(Arc<CleanImage>),
}

#[derive(Debug, Clone)]
pub enum Phase {
    /// Waiting for the folder listing.
    Listing { since: Instant },
    /// Downloading the chosen image into quarantine.
    Fetching { remote: String, size: u64, id: u64, local: Option<PathBuf>, deadline: Option<Instant> },
    /// A previewed (already clean) pick, written once the audio is done.
    Ready(Arc<CleanImage>),
    /// Validation / writing / fallback check running on a worker thread.
    Working,
    /// No usable folder image: check the fallbacks once the audio is done.
    Fallback,
    /// "Let me choose": waiting for the user's pick. Never holds the album
    /// back (it is delivered / offered for import without a cover).
    Choose,
    /// The job downloads this picture itself: wait for its checked,
    /// re-encoded copy (see [`CoverTask::job_image_done`]).
    FromJob { remote: String },
    Done(Source),
}

/// Worker result slot (shared so the task stays `Clone`): `Err` = the
/// user's pick was refused (back to [`Phase::Choose`]).
type Slot = Arc<Mutex<Option<Result<Source, String>>>>;

#[derive(Debug, Clone)]
pub struct CoverTask {
    pub user: String,
    pub dir: String,
    /// Album / folder names a cover may be named after.
    pub hints: Vec<String>,
    /// Folder the clean cover goes into (the job's folder).
    pub dest: PathBuf,
    /// Private folder the untrusted image downloads into.
    pub quarantine: PathBuf,
    /// Online lookups are on (the import may use the Cover Art Archive).
    pub online: bool,
    pub phase: Phase,
    /// The folder image that was tried (for the job's file list).
    pub picked: Option<String>,
    /// The image is the user's pick (not chosen by name rules).
    pub chosen: bool,
    /// A pick made after the album left `dest` (delivered to the watch
    /// folder / imported): write here instead.
    pub late: Vec<PathBuf>,
    /// Library folders whose tracks should pick up the new cover.
    pub lib_refresh: Vec<PathBuf>,
    /// Why the last pick was refused.
    pub error: Option<String>,
    /// "Let me choose": the user may change a cover taken from the folder.
    pub ask: bool,
    slot: Slot,
}

/// Covers Lime wrote this session (may be replaced by a later attempt).
static WRITTEN: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// Lime wrote this cover file (a later pick of the user may replace it).
pub(crate) fn mark_written(p: &Path) {
    WRITTEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(p.to_path_buf());
}

/// A folder Lime wrote covers into moved (staging → downloads / watch
/// folder): its covers are still Lime's (a later pick may replace them).
pub fn folder_moved(from: &Path, to: &Path) {
    let mut w = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(set) = w.as_mut() else { return };
    let moved: Vec<PathBuf> = set.iter().filter(|p| p.starts_with(from)).cloned().collect();
    for p in moved {
        if let Ok(rest) = p.strip_prefix(from) {
            set.insert(to.join(rest));
        }
    }
}

/// The folder has a cover file (`cover.jpg` / `.jpeg` / `.png`).
fn has_cover_file(dir: &Path) -> bool {
    ["cover.jpg", "cover.jpeg", "cover.png"].iter().any(|n| dir.join(n).is_file())
}

fn written_by_us(p: &Path) -> bool {
    WRITTEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(p))
}

/// "Album (2019) [FLAC]" → ["Album (2019) [FLAC]", "Album"].
pub fn hints_for(folder: &str) -> Vec<String> {
    let mut v = vec![folder.to_string()];
    let mut plain = String::new();
    let mut depth = 0i32;
    for c in folder.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = (depth - 1).max(0),
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let plain = plain.trim().to_string();
    // "Artist - Album" folders: the album part too.
    if let Some((_, album)) = plain.rsplit_once(" - ") {
        v.push(album.trim().to_string());
    }
    if !plain.is_empty() && plain != folder {
        v.push(plain);
    }
    v
}

/// The cover task a new job gets for `mode`: `None` for [`CoverMode::Never`]
/// (no image is ever requested). A `pick` the user made beforehand wins;
/// otherwise "Download automatically" starts the name-rule pick (`listing`
/// if known, else a folder request) and "Let me choose" waits without any
/// request. Returns the task and whether a listing was requested.
pub fn plan(net: &dyn Net, mode: CoverMode, pick: Option<Pick>, mut task: CoverTask, listing: Option<&[FileEntry]>) -> (Option<CoverTask>, bool) {
    if mode == CoverMode::Never {
        return (None, false);
    }
    task.ask = mode == CoverMode::Ask;
    match pick {
        Some(Pick::Clean(c)) => task.choose_clean(net, c),
        Some(Pick::Remote { path, size }) if task.choose_remote(net, &path, size) => {}
        _ if mode == CoverMode::Auto => {
            let asked = task.begin(net, listing);
            return (Some(task), asked);
        }
        _ => task.phase = Phase::Choose,
    }
    (Some(task), false)
}

/// The cover task of a job that downloads the folder's pictures `images`
/// itself (full remote paths): nothing more is requested. A pick made
/// beforehand wins (a picture of the job: its copy; a previewed one: as
/// is); otherwise the best-named picture of the folder
/// ([`lime_slsk::cover::pick_cover`]) becomes the cover in "Let me choose"
/// and "Download automatically" alike. No cover-like picture: "Let me
/// choose" waits for the user, "automatically" falls back. `None` for
/// [`CoverMode::Never`] (the pictures are still kept as plain files).
pub fn plan_with_images(net: &dyn Net, mode: CoverMode, pick: Option<Pick>, mut task: CoverTask, images: &[FileEntry]) -> Option<CoverTask> {
    if mode == CoverMode::Never {
        return None;
    }
    task.ask = mode == CoverMode::Ask;
    let has = |p: &str| images.iter().find(|f| f.path.eq_ignore_ascii_case(p)).map(|f| f.path.clone());
    match pick {
        Some(Pick::Clean(c)) => {
            task.choose_clean(net, c);
            return Some(task);
        }
        Some(Pick::Remote { path, .. }) if has(&path).is_some() => {
            task.use_job_image(net, &has(&path).unwrap_or(path), true);
            return Some(task);
        }
        Some(Pick::Remote { path, size }) if task.choose_remote(net, &path, size) => return Some(task),
        _ => {}
    }
    let k = lime_slsk::client::folder_key(&task.dir);
    let dir = images.iter().map(|f| f.dir()).find(|d| lime_slsk::client::folder_key(d) == k).unwrap_or(&task.dir).to_string();
    let hints: Vec<&str> = task.hints.iter().map(String::as_str).collect();
    match pick_cover(images, &dir, &hints).map(|f| f.path.clone()) {
        Some(best) => task.use_job_image(net, &best, false),
        None if mode == CoverMode::Ask => task.phase = Phase::Choose,
        None => task.phase = Phase::Fallback,
    }
    Some(task)
}

impl CoverTask {
    pub fn new(user: &str, dir: &str, hints: Vec<String>, dest: PathBuf, quarantine: PathBuf, online: bool) -> Self {
        CoverTask {
            user: user.into(),
            dir: dir.into(),
            hints,
            dest,
            quarantine,
            online,
            phase: Phase::Fallback,
            picked: None,
            chosen: false,
            late: Vec::new(),
            lib_refresh: Vec::new(),
            error: None,
            ask: false,
            slot: Arc::new(Mutex::new(None)),
        }
    }

    /// Use the job's own (checked, re-encoded) copy of `remote` as the
    /// cover once the job's files are in; nothing is requested.
    pub fn use_job_image(&mut self, net: &dyn Net, remote: &str, chosen: bool) {
        if matches!(self.phase, Phase::Working) {
            return;
        }
        self.drop_current(net);
        self.picked = Some(remote.to_string());
        self.chosen = chosen;
        self.error = None;
        self.phase = Phase::FromJob { remote: remote.to_string() };
    }

    /// The picture the task waits for from the job.
    pub fn job_image(&self) -> Option<&str> {
        match &self.phase {
            Phase::FromJob { remote } => Some(remote),
            _ => None,
        }
    }

    /// Every file of the job is in and checked: `clean` is the job's saved
    /// re-encoded copy of [`Self::job_image`] (`None` if it was rejected or
    /// never arrived); `audio` the downloaded songs. The copy becomes
    /// `cover.jpg` / `cover.png` unless the album already has a cover (a
    /// pick of the user's replaces one Lime wrote).
    pub fn job_image_done(&mut self, clean: Option<PathBuf>, audio: &[PathBuf]) {
        if self.job_image().is_none() {
            return;
        }
        let Some(p) = clean else {
            self.error = self.chosen.then(|| "the picture was rejected".to_string());
            self.phase = if self.chosen || self.ask { Phase::Choose } else { Phase::Fallback };
            return;
        };
        let targets = self.targets(audio);
        if targets.is_empty() {
            self.phase = Phase::Done(Source::None);
            return;
        }
        self.phase = Phase::Working;
        let (slot, chosen) = (self.slot.clone(), self.chosen);
        std::thread::spawn(move || {
            let res = write_job_image(&p, &targets, chosen);
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
        });
    }

    /// "Let me choose" and the cover came from the folder or the user: it
    /// may be changed (the picker writes the new pick over Lime's cover).
    pub fn changeable(&self) -> bool {
        self.ask && matches!(self.phase, Phase::Done(Source::Folder | Source::Chosen))
    }

    /// Start: pick from `listing` when known, otherwise ask the peer for
    /// it. True if a listing was requested.
    pub fn begin(&mut self, net: &dyn Net, listing: Option<&[FileEntry]>) -> bool {
        match listing {
            Some(files) => {
                self.choose(net, files);
                false
            }
            None => {
                net.browse_folder(&self.user, &self.dir);
                self.phase = Phase::Listing { since: Instant::now() };
                true
            }
        }
    }

    pub fn waiting_for_listing(&self) -> bool {
        matches!(self.phase, Phase::Listing { .. })
    }

    /// The folder listing arrived (full remote paths).
    pub fn on_listing(&mut self, net: &dyn Net, files: &[FileEntry]) {
        if self.waiting_for_listing() {
            self.choose(net, files);
        }
    }

    fn choose(&mut self, net: &dyn Net, files: &[FileEntry]) {
        let hints: Vec<&str> = self.hints.iter().map(String::as_str).collect();
        match pick_cover(files, &self.dir, &hints) {
            Some(f) => {
                let id = net.download(&self.user, &f.path, f.size, &self.quarantine);
                self.picked = Some(f.path.clone());
                self.phase = Phase::Fetching { remote: f.path.clone(), size: f.size, id, local: None, deadline: None };
            }
            None => self.phase = Phase::Fallback,
        }
    }

    /// Drop whatever is in flight (a fetch, a quarantined file).
    fn drop_current(&mut self, net: &dyn Net) {
        if let Some(id) = self.download_id() {
            net.cancel(id);
        }
        if let Phase::Fetching { local: Some(p), .. } = &self.phase {
            discard(p, &self.quarantine);
        }
    }

    /// The user picked a remote image of this folder: fetch it (into
    /// quarantine). False (and nothing requested) unless it is a safe
    /// candidate directly in the folder, or while a worker runs.
    pub fn choose_remote(&mut self, net: &dyn Net, remote: &str, size: u64) -> bool {
        if matches!(self.phase, Phase::Working) || lime_slsk::model::base_name(remote).len() == remote.len() || !is_cover_candidate(remote, size) {
            return false;
        }
        let dir = &remote[..remote.len() - lime_slsk::model::base_name(remote).len() - 1];
        if lime_slsk::client::folder_key(dir) != lime_slsk::client::folder_key(&self.dir) {
            return false;
        }
        self.drop_current(net);
        let id = net.download(&self.user, remote, size, &self.quarantine);
        self.picked = Some(remote.to_string());
        self.chosen = true;
        self.error = None;
        self.phase = Phase::Fetching { remote: remote.to_string(), size, id, local: None, deadline: None };
        true
    }

    /// The user picked a previewed (already clean) image.
    pub fn choose_clean(&mut self, net: &dyn Net, clean: Arc<CleanImage>) {
        if matches!(self.phase, Phase::Working) {
            return;
        }
        self.drop_current(net);
        self.chosen = true;
        self.error = None;
        self.phase = Phase::Ready(clean);
    }

    /// Write a later pick into these folders instead of `dest` (the album
    /// moved on); `lib` are the library folders among them.
    pub fn set_late_targets(&mut self, targets: Vec<PathBuf>, lib: Vec<PathBuf>) {
        self.late = targets;
        self.lib_refresh = lib;
    }

    /// "Let me choose" and nothing picked (yet, or the pick was refused).
    pub fn awaiting_choice(&self) -> bool {
        matches!(self.phase, Phase::Choose)
    }

    /// The album waits for this task before it is delivered / offered for
    /// import (never while the user is still to choose).
    pub fn holds_album(&self) -> bool {
        !matches!(self.phase, Phase::Done(_) | Phase::Choose)
    }

    /// Download id of the cover, while it downloads.
    pub fn download_id(&self) -> Option<u64> {
        match &self.phase {
            Phase::Fetching { id, local: None, .. } => Some(*id),
            _ => None,
        }
    }

    /// The fetch failed: auto picks fall back, the user's pick waits for
    /// another choice.
    fn fetch_failed(&mut self, why: &str) {
        if self.chosen {
            self.error = Some(why.to_string());
            self.phase = Phase::Choose;
        } else {
            self.phase = Phase::Fallback;
        }
    }

    /// A client snapshot (any id; ignored unless it is ours).
    pub fn on_download(&mut self, info: &DownloadInfo) {
        let Phase::Fetching { id, local, .. } = &mut self.phase else { return };
        if *id != info.id || local.is_some() {
            return;
        }
        match &info.state {
            DownloadState::Completed => match &info.local_path {
                Some(p) => *local = Some(p.clone()),
                None => self.fetch_failed("the download went missing"),
            },
            DownloadState::Failed { reason } => self.fetch_failed(&format!("download failed: {reason}")),
            DownloadState::Cancelled => self.fetch_failed("download cancelled"),
            _ => {}
        }
    }

    /// After a reconnect the new client knows nothing: ask again.
    pub fn requeue(&mut self, net: &dyn Net) {
        match &mut self.phase {
            Phase::Listing { since } => {
                net.browse_folder(&self.user, &self.dir);
                *since = Instant::now();
            }
            Phase::Fetching { remote, size, id, local: None, .. } => {
                *id = net.download(&self.user, remote, *size, &self.quarantine);
            }
            _ => {}
        }
    }

    /// The user cancelled the job.
    pub fn cancel(&mut self, net: &dyn Net) {
        self.drop_current(net);
        if !self.settled() && !matches!(self.phase, Phase::Working) {
            self.phase = Phase::Done(Source::None);
        }
    }

    /// Where a clean cover goes: the late targets, else the job's folder
    /// (none when nothing was downloaded).
    fn targets(&self, audio: &[PathBuf]) -> Vec<PathBuf> {
        if !self.late.is_empty() {
            self.late.clone()
        } else if audio.is_empty() {
            Vec::new()
        } else {
            vec![self.dest.clone()]
        }
    }

    /// Advance timeouts and workers. `audio_done`: every audio file of the
    /// job reached a final state; `audio`: the downloaded audio files.
    pub fn tick(&mut self, net: &dyn Net, audio_done: bool, audio: &[PathBuf]) {
        let now = Instant::now();
        let targets = self.targets(audio);
        match &mut self.phase {
            Phase::Listing { since } => {
                if now.duration_since(*since) >= LISTING_TIMEOUT {
                    self.phase = Phase::Fallback;
                }
            }
            Phase::Fetching { id, local, deadline, .. } => {
                if !audio_done {
                    return;
                }
                if let Some(p) = local.clone() {
                    if targets.is_empty() {
                        // Nothing downloaded: no album folder to put it in.
                        discard(&p, &self.quarantine);
                        self.phase = Phase::Done(Source::None);
                    } else {
                        self.spawn_install(p, audio.to_vec(), targets);
                    }
                    return;
                }
                let d = *deadline.get_or_insert(now + AFTER_AUDIO_TIMEOUT);
                if now >= d {
                    net.cancel(*id);
                    self.fetch_failed("the image never arrived");
                }
            }
            Phase::Ready(clean) => {
                if !audio_done {
                    return;
                }
                if targets.is_empty() {
                    self.phase = Phase::Done(Source::None);
                } else {
                    let clean = clean.clone();
                    self.spawn_write(clean, targets);
                }
            }
            Phase::Working => {
                let got = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                match got {
                    Some(Ok(Source::Folder)) if self.chosen => self.phase = Phase::Done(Source::Chosen),
                    Some(Ok(src)) => self.phase = Phase::Done(src),
                    Some(Err(e)) => {
                        self.error = Some(e);
                        self.phase = Phase::Choose;
                    }
                    None => {}
                }
            }
            Phase::Fallback => {
                if audio_done {
                    self.spawn_fallback(audio.to_vec());
                }
            }
            Phase::Choose | Phase::Done(_) | Phase::FromJob { .. } => {}
        }
    }

    fn spawn_install(&mut self, quarantined: PathBuf, audio: Vec<PathBuf>, targets: Vec<PathBuf>) {
        self.phase = Phase::Working;
        let (slot, q, online, chosen) = (self.slot.clone(), self.quarantine.clone(), self.online, self.chosen);
        std::thread::spawn(move || {
            let res = match install_cover(&quarantined, &q, &targets) {
                Ok(s) => Ok(s),
                Err(e) if chosen => Err(e),
                Err(_) => Ok(fallback_source(&audio, online)),
            };
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
        });
    }

    fn spawn_write(&mut self, clean: Arc<CleanImage>, targets: Vec<PathBuf>) {
        self.phase = Phase::Working;
        let slot = self.slot.clone();
        std::thread::spawn(move || {
            let res = write_clean(&clean, &targets);
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
        });
    }

    fn spawn_fallback(&mut self, audio: Vec<PathBuf>) {
        self.phase = Phase::Working;
        let (slot, online) = (self.slot.clone(), self.online);
        std::thread::spawn(move || {
            let src = fallback_source(&audio, online);
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(src));
        });
    }

    pub fn settled(&self) -> bool {
        matches!(self.phase, Phase::Done(_))
    }

    #[cfg(test)]
    pub fn source(&self) -> Option<Source> {
        match self.phase {
            Phase::Done(s) => Some(s),
            _ => None,
        }
    }

    /// Job line text: "cover: from folder", "cover: downloading", …
    pub fn label(&self) -> String {
        let s = match &self.phase {
            Phase::Listing { .. } => "looking",
            Phase::Fetching { local: None, .. } if self.chosen => "downloading your pick",
            Phase::Fetching { local: None, .. } => "downloading",
            Phase::Fetching { local: Some(_), .. } | Phase::Ready(_) => "waiting for the album",
            Phase::Working => "checking",
            Phase::Fallback | Phase::FromJob { .. } => "waiting for the album",
            Phase::Choose if self.error.is_some() => "your pick was refused",
            Phase::Choose => "none chosen",
            Phase::Done(s) => s.label(),
        };
        format!("cover: {s}")
    }
}

/// Delete a quarantined file (and its folder once empty).
fn discard(p: &Path, quarantine: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_dir(quarantine);
}

/// The real image check: magic sniff, decode limits, re-encode from pixels.
pub fn sanitize_quarantined(p: &Path) -> Result<CleanImage, String> {
    lime_art::sanitize::sanitize_file(p, &lime_art::sanitize::Limits::default()).map_err(|e| e.to_string())
}

/// The same check for a copy of a job's re-encoded folder picture (may be
/// a large PNG scan).
pub fn sanitize_local(p: &Path) -> Result<CleanImage, String> {
    let l = lime_art::sanitize::Limits { max_input_bytes: MAX_IMAGE_BYTES, ..Default::default() };
    lime_art::sanitize::sanitize_file(p, &l).map_err(|e| e.to_string())
}

/// Validate the quarantined image, re-encode it and write `cover.jpg` /
/// `cover.png` into each of `targets`. The quarantined original is always
/// deleted.
pub fn install_cover(quarantined: &Path, quarantine: &Path, targets: &[PathBuf]) -> Result<Source, String> {
    let clean = sanitize_quarantined(quarantined);
    discard(quarantined, quarantine);
    write_clean(&clean?, targets)
}

/// The job's re-encoded copy at `clean` as the cover of `targets`. Not
/// `chosen` (the name rules picked it): a folder that brought its own
/// cover file keeps it. The bytes are Lime's own re-encode, read back.
fn write_job_image(clean: &Path, targets: &[PathBuf], chosen: bool) -> Result<Source, String> {
    if !chosen && targets.iter().all(|t| has_cover_file(t)) {
        return Ok(Source::Folder);
    }
    let ext = match clean.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()) {
        Some(e) if e == "png" => "png",
        Some(e) if e == "jpg" || e == "jpeg" => "jpg",
        _ => return Err("not a picture Lime saved".into()),
    };
    let f = std::fs::File::open(clean).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(f, MAX_IMAGE_BYTES), &mut bytes).map_err(|e| e.to_string())?;
    // Only bytes Lime's encoder writes (JPEG / PNG), never anything else.
    if lime_art::sanitize::sniff(&bytes).is_none() {
        return Err("not a picture Lime saved".into());
    }
    let img = CleanImage { bytes, ext, width: 0, height: 0 };
    if !chosen {
        // Only folders without a cover file of their own.
        let open: Vec<PathBuf> = targets.iter().filter(|t| !has_cover_file(t)).cloned().collect();
        return write_clean(&img, &open);
    }
    write_clean(&img, targets)
}

/// Write a clean image into every target folder ([`write_cover`]):
/// `Folder` if it went in anywhere, `Existing` if every folder already had
/// a cover of its own, the first error otherwise.
pub fn write_clean(clean: &CleanImage, targets: &[PathBuf]) -> Result<Source, String> {
    let mut first_err = None;
    let mut existing = false;
    let mut wrote = false;
    for t in targets {
        match write_cover(t, clean) {
            Ok(Source::Existing) => existing = true,
            Ok(_) => wrote = true,
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    match (wrote, existing, first_err) {
        (true, _, _) => Ok(Source::Folder),
        (false, true, _) => Ok(Source::Existing),
        (false, false, Some(e)) => Err(e),
        (false, false, None) => Err("no album folder to put the cover in".into()),
    }
}

/// Write `cover.jpg` / `cover.png` (a name Lime chooses, never the remote
/// one) into `dest`. Never replaces a cover Lime did not write.
pub fn write_cover(dest: &Path, clean: &CleanImage) -> Result<Source, String> {
    if !dest.is_dir() {
        return Err("the album folder is missing".into());
    }
    // Never replace a cover we did not write (either format).
    for ext in ["jpg", "png"] {
        let p = dest.join(format!("cover.{ext}"));
        if p.exists() && !written_by_us(&p) {
            return Ok(Source::Existing);
        }
    }
    let target = dest.join(format!("cover.{}", clean.ext));
    let tmp = dest.join(".lime-cover.tmp");
    std::fs::write(&tmp, &clean.bytes).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    mark_written(&target);
    // A different-format cover we wrote earlier would now be stale.
    let other = dest.join(if clean.ext == "jpg" { "cover.png" } else { "cover.jpg" });
    if written_by_us(&other) {
        let _ = std::fs::remove_file(other);
    }
    Ok(Source::Folder)
}

/// No folder cover: embedded art in the downloaded files, else the Cover
/// Art Archive at import time (online lookups on), else none.
pub fn fallback_source(audio: &[PathBuf], online: bool) -> Source {
    if audio.iter().any(|p| lime_art::source::find_embedded(p).is_some()) {
        Source::Embedded
    } else if online && !audio.is_empty() {
        Source::CoverArtArchive
    } else {
        Source::None
    }
}

// --------------------------------------------------------------- preview --

/// The image check a preview runs (the real one: [`sanitize_quarantined`]).
pub type Sanitizer = fn(&Path) -> Result<CleanImage, String>;

/// A small top-down BGRA thumbnail of a clean image.
#[derive(Debug)]
pub struct Thumb {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

#[derive(Debug, Clone)]
pub enum PState {
    /// Downloading into the preview's quarantine folder.
    Fetching { id: u64 },
    /// The picture comes with an album download: waiting for the job's
    /// checked copy (nothing requested).
    Waiting,
    /// Validating and re-encoding on a worker.
    Checking,
    /// Clean (re-encoded) image, kept in quarantine until it is used.
    Ready { clean: Arc<CleanImage>, thumb: Option<Arc<Thumb>> },
    Failed(String),
}

type PSlot = Arc<Mutex<Option<Result<(Arc<CleanImage>, Option<Arc<Thumb>>), String>>>>;

/// One cover candidate fetched for a look: downloaded into its own
/// quarantine folder, checked and re-encoded exactly like a cover that is
/// installed; only the clean result is ever shown or used.
#[derive(Debug, Clone)]
pub struct Preview {
    pub user: String,
    pub remote: String,
    pub size: u64,
    /// Private folder of this preview (deleted by [`Preview::discard`]).
    pub quarantine: PathBuf,
    pub state: PState,
    pub last_used: Instant,
    sanitizer: Sanitizer,
    slot: PSlot,
}

impl Preview {
    /// Ask for `remote` (a safe candidate only; `None` otherwise, and
    /// nothing is requested).
    pub fn start(net: &dyn Net, user: &str, remote: &str, size: u64, quarantine: PathBuf, sanitizer: Sanitizer) -> Option<Preview> {
        if !is_cover_candidate(remote, size) {
            return None;
        }
        let id = net.download(user, remote, size, &quarantine);
        Some(Preview { user: user.into(), remote: remote.into(), size, quarantine, state: PState::Fetching { id }, last_used: Instant::now(), sanitizer, slot: Arc::new(Mutex::new(None)) })
    }

    /// Remote folder of the image.
    pub fn dir(&self) -> &str {
        let name = lime_slsk::model::base_name(&self.remote);
        self.remote[..self.remote.len() - name.len()].trim_end_matches(['\\', '/'])
    }

    pub fn download_id(&self) -> Option<u64> {
        match self.state {
            PState::Fetching { id } => Some(id),
            _ => None,
        }
    }

    /// A preview of a picture an album download is fetching anyway: no
    /// request of its own; [`Preview::resolve`] once the job checked it.
    pub fn waiting(user: &str, remote: &str, size: u64, quarantine: PathBuf, sanitizer: Sanitizer) -> Preview {
        Preview { user: user.into(), remote: remote.into(), size, quarantine, state: PState::Waiting, last_used: Instant::now(), sanitizer, slot: Arc::new(Mutex::new(None)) }
    }

    pub fn is_waiting(&self) -> bool {
        matches!(self.state, PState::Waiting)
    }

    /// The job's copy is there (`Ok`) or the picture was turned away.
    pub fn resolve(&mut self, r: Result<PathBuf, String>) {
        if !self.is_waiting() {
            return;
        }
        match r {
            Ok(local) => self.spawn_check_from(Some(local), self.quarantine.join("album-copy")),
            Err(e) => self.state = PState::Failed(e),
        }
    }

    pub fn clean(&self) -> Option<Arc<CleanImage>> {
        match &self.state {
            PState::Ready { clean, .. } => Some(clean.clone()),
            _ => None,
        }
    }

    pub fn thumb(&self) -> Option<Arc<Thumb>> {
        match &self.state {
            PState::Ready { thumb, .. } => thumb.clone(),
            _ => None,
        }
    }

    /// A client snapshot (ignored unless it is ours). True if it changed.
    pub fn on_download(&mut self, info: &DownloadInfo) -> bool {
        if self.download_id() != Some(info.id) {
            return false;
        }
        match &info.state {
            DownloadState::Completed => match &info.local_path {
                Some(p) => self.spawn_check(p.clone()),
                None => self.state = PState::Failed("the download went missing".into()),
            },
            DownloadState::Failed { reason } => self.state = PState::Failed(format!("download failed: {reason}")),
            DownloadState::Cancelled => self.state = PState::Failed("download cancelled".into()),
            _ => return false,
        }
        true
    }

    fn spawn_check(&mut self, raw: PathBuf) {
        self.spawn_check_from(None, raw);
    }

    /// Check `raw` (first copied from `copy_from` when given).
    fn spawn_check_from(&mut self, copy_from: Option<PathBuf>, raw: PathBuf) {
        self.state = PState::Checking;
        let (slot, q, check) = (self.slot.clone(), self.quarantine.clone(), self.sanitizer);
        std::thread::spawn(move || {
            let copied = match &copy_from {
                Some(src) => std::fs::create_dir_all(&q).and_then(|_| std::fs::copy(src, &raw)).map(|_| ()).map_err(|e| e.to_string()),
                None => Ok(()),
            };
            let res = copied.and_then(|_| check(&raw));
            // The untrusted original never outlives the check.
            let _ = std::fs::remove_file(&raw);
            let out = res.and_then(|clean| {
                // Only the clean copy stays in quarantine, under our name.
                let _ = std::fs::create_dir_all(&q);
                std::fs::write(q.join(format!("clean.{}", clean.ext)), &clean.bytes).map_err(|e| e.to_string())?;
                let thumb = thumb_of(&clean.bytes).map(Arc::new);
                Ok((Arc::new(clean), thumb))
            });
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(out);
        });
    }

    /// Collect the worker's result. True if it changed.
    pub fn tick(&mut self) -> bool {
        if !matches!(self.state, PState::Checking) {
            return false;
        }
        match self.slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(Ok((clean, thumb))) => self.state = PState::Ready { clean, thumb },
            Some(Err(e)) => self.state = PState::Failed(format!("not used: {e}")),
            None => return false,
        }
        true
    }

    /// After a reconnect: ask again.
    pub fn requeue(&mut self, net: &dyn Net) {
        if let PState::Fetching { id } = &mut self.state {
            *id = net.download(&self.user, &self.remote, self.size, &self.quarantine);
        }
    }

    /// Cancel and delete everything of this preview from quarantine.
    pub fn discard(&self, net: &dyn Net) {
        if let Some(id) = self.download_id() {
            net.cancel(id);
        }
        let _ = std::fs::remove_dir_all(&self.quarantine);
    }

    pub fn expired(&self) -> bool {
        self.last_used.elapsed() >= PREVIEW_TTL
    }

    /// "Downloading…", "Checking…", "1200 × 1200 · JPEG · 312 KB", …
    pub fn status_text(&self) -> String {
        match &self.state {
            PState::Fetching { .. } => "Downloading\u{2026}".into(),
            PState::Waiting => "Downloading with the album\u{2026}".into(),
            PState::Checking => "Checking\u{2026}".into(),
            PState::Ready { clean, .. } => format!("{} \u{d7} {} \u{b7} {} \u{b7} {}", clean.width, clean.height, clean.ext.to_ascii_uppercase(), super::model::fmt_size(self.size)),
            PState::Failed(e) => e.clone(),
        }
    }
}

/// Thumbnail of a clean (Lime-encoded) image.
fn thumb_of(bytes: &[u8]) -> Option<Thumb> {
    let img = lime_art::decode_limited(bytes)?.thumbnail(THUMB_SIDE, THUMB_SIDE).into_rgba8();
    let (w, h) = img.dimensions();
    Some(Thumb { w, h, bgra: rgba_to_bgra_on_white(img.as_raw()) })
}

/// Straight RGBA over white as opaque BGRA.
fn rgba_to_bgra_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for p in rgba.chunks_exact(4) {
        let a = p[3] as u32;
        let mix = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
        out.extend_from_slice(&[mix(p[2]), mix(p[1]), mix(p[0]), 255]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct FakeNet {
        browsed: RefCell<Vec<(String, String)>>,
        downloads: RefCell<Vec<(String, PathBuf)>>,
        cancelled: RefCell<Vec<u64>>,
    }

    impl Net for FakeNet {
        fn browse_folder(&self, user: &str, dir: &str) {
            self.browsed.borrow_mut().push((user.into(), dir.into()));
        }
        fn download(&self, _user: &str, remote: &str, _size: u64, dest: &Path) -> u64 {
            let mut d = self.downloads.borrow_mut();
            d.push((remote.into(), dest.to_path_buf()));
            100 + d.len() as u64
        }
        fn cancel(&self, id: u64) {
            self.cancelled.borrow_mut().push(id);
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("lime-cover-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn fe(path: &str, size: u64) -> FileEntry {
        FileEntry { path: path.into(), size, ..Default::default() }
    }

    fn jpeg_bytes() -> Vec<u8> {
        let img = image::RgbImage::from_fn(32, 24, |x, y| image::Rgb([x as u8 * 8, y as u8 * 8, 90]));
        let mut v = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut v, 90).encode_image(&img).unwrap();
        v
    }

    fn info(id: u64, state: DownloadState, local: Option<PathBuf>) -> DownloadInfo {
        DownloadInfo { id, user: "u".into(), remote_path: String::new(), size: Some(1), bytes_done: 1, local_path: local, state, attempts: 1 }
    }

    fn run_until_settled(t: &mut CoverTask, net: &FakeNet, audio: &[PathBuf]) {
        for _ in 0..500 {
            t.tick(net, true, audio);
            if t.settled() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("cover task did not settle: {:?}", t.phase);
    }

    #[test]
    fn hints() {
        assert_eq!(hints_for("Quiet Harbour (2019) [FLAC]"), vec!["Quiet Harbour (2019) [FLAC]".to_string(), "Quiet Harbour".into()]);
        assert_eq!(hints_for("Artist - Album [24-96]"), vec!["Artist - Album [24-96]".to_string(), "Album".into(), "Artist - Album".into()]);
    }

    #[test]
    fn quarantine_then_clean_cover_into_the_album_folder() {
        let root = scratch("flow");
        let (dest, q) = (root.join("Album"), root.join("q"));
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("01 a.flac"), b"x").unwrap();
        let net = FakeNet::default();
        let d = "M\\Album";
        let mut t = CoverTask::new("u", d, hints_for("Album"), dest.clone(), q.clone(), false);
        assert!(t.begin(&net, None), "no listing known: ask for it");
        assert_eq!(net.browsed.borrow().as_slice(), &[("u".to_string(), d.to_string())]);
        assert_eq!(t.label(), "cover: looking");
        t.on_listing(&net, &[fe("M\\Album\\01 a.flac", 9), fe("M\\Album\\cover.jpg.exe", 9), fe("M\\Album\\folder.png", 30 << 20), fe("M\\Album\\cover.jpg", 5000)]);
        // Only cover.jpg, and into quarantine.
        assert_eq!(net.downloads.borrow().as_slice(), &[("M\\Album\\cover.jpg".to_string(), q.clone())]);
        let id = t.download_id().unwrap();
        std::fs::create_dir_all(&q).unwrap();
        let mut evil = jpeg_bytes();
        evil.extend_from_slice(b"PK\x03\x04appended");
        std::fs::write(q.join("cover.jpg"), &evil).unwrap();
        t.on_download(&info(id, DownloadState::Completed, Some(q.join("cover.jpg"))));
        // Not installed before the audio is done.
        t.tick(&net, false, &[]);
        assert!(!dest.join("cover.jpg").exists());
        run_until_settled(&mut t, &net, &[dest.join("01 a.flac")]);
        assert_eq!(t.source(), Some(Source::Folder));
        assert_eq!(t.label(), "cover: from folder");
        let out = std::fs::read(dest.join("cover.jpg")).unwrap();
        assert!(!out.windows(4).any(|w| w == b"PK\x03\x04"));
        assert!(!q.join("cover.jpg").exists(), "quarantined original deleted");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn existing_cover_is_kept_and_ours_may_be_replaced() {
        let root = scratch("existing");
        let (dest, q) = (root.join("Album"), root.join("q"));
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&q).unwrap();
        std::fs::write(dest.join("cover.jpg"), b"user's own").unwrap();
        std::fs::write(q.join("c.jpg"), jpeg_bytes()).unwrap();
        let d = std::slice::from_ref(&dest);
        assert_eq!(install_cover(&q.join("c.jpg"), &q, d), Ok(Source::Existing));
        assert_eq!(std::fs::read(dest.join("cover.jpg")).unwrap(), b"user's own");
        assert!(!q.join("c.jpg").exists());
        // One we wrote may be replaced.
        std::fs::remove_file(dest.join("cover.jpg")).unwrap();
        std::fs::create_dir_all(&q).unwrap();
        std::fs::write(q.join("c.jpg"), jpeg_bytes()).unwrap();
        assert_eq!(install_cover(&q.join("c.jpg"), &q, d), Ok(Source::Folder));
        std::fs::create_dir_all(&q).unwrap();
        std::fs::write(q.join("c.jpg"), jpeg_bytes()).unwrap();
        assert_eq!(install_cover(&q.join("c.jpg"), &q, d), Ok(Source::Folder));
        // Not an image: refused, nothing written, original deleted.
        std::fs::create_dir_all(&q).unwrap();
        std::fs::write(q.join("x.jpg"), b"MZ\x90\0 this is a program").unwrap();
        assert!(install_cover(&q.join("x.jpg"), &q, &[root.join("Other")]).is_err());
        assert!(!q.join("x.jpg").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fallbacks_and_timeouts() {
        let root = scratch("fallback");
        let net = FakeNet::default();
        // No image in the listing: fallback; offline → none, online → CAA.
        let audio = vec![root.join("01.flac")];
        std::fs::write(&audio[0], b"not really flac").unwrap();
        for (online, want) in [(false, Source::None), (true, Source::CoverArtArchive)] {
            let mut t = CoverTask::new("u", "M\\A", vec![], root.clone(), root.join("q"), online);
            assert!(!t.begin(&net, Some(&[fe("M\\A\\01.flac", 5), fe("M\\A\\setup.exe", 5)])));
            assert!(matches!(t.phase, Phase::Fallback));
            t.tick(&net, false, &audio);
            assert!(!t.settled(), "waits for the audio");
            run_until_settled(&mut t, &net, &audio);
            assert_eq!(t.source(), Some(want));
        }
        // Failed download → fallback.
        let mut t = CoverTask::new("u", "M\\A", vec![], root.clone(), root.join("q"), false);
        t.begin(&net, Some(&[fe("M\\A\\cover.jpg", 5)]));
        let id = t.download_id().unwrap();
        t.on_download(&info(id + 1, DownloadState::Failed { reason: "x".into() }, None));
        assert!(t.download_id().is_some(), "other ids are ignored");
        t.on_download(&info(id, DownloadState::Failed { reason: "x".into() }, None));
        assert!(matches!(t.phase, Phase::Fallback));
        // A cover that never arrives is cancelled after the audio deadline.
        let mut t = CoverTask::new("u", "M\\A", vec![], root.clone(), root.join("q"), false);
        t.begin(&net, Some(&[fe("M\\A\\cover.jpg", 5)]));
        let id = t.download_id().unwrap();
        t.tick(&net, true, &audio);
        if let Phase::Fetching { deadline, .. } = &mut t.phase {
            *deadline = Some(Instant::now() - Duration::from_secs(1));
        }
        t.tick(&net, true, &audio);
        assert!(net.cancelled.borrow().contains(&id));
        assert!(matches!(t.phase, Phase::Fallback));
        // Listing timeout.
        let mut t = CoverTask::new("u", "M\\A", vec![], root.clone(), root.join("q"), false);
        t.begin(&net, None);
        t.phase = Phase::Listing { since: Instant::now() - LISTING_TIMEOUT };
        t.tick(&net, false, &[]);
        assert!(matches!(t.phase, Phase::Fallback));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// End to end over the loopback mock: a peer shares a folder with two
    /// songs, a cover.jpg (with appended ZIP + EXIF), a disguised
    /// "cover.jpg.exe" and a huge folder.png. Downloading the two songs
    /// leaves exactly the two songs and one clean cover.jpg.
    #[test]
    fn e2e_mock_peer_only_a_clean_cover_arrives() {
        use super::super::mock::MockServer;
        use lime_slsk::{ClientConfig, Event, Password, ShareConfig, SharedFolder};
        use std::net::{IpAddr, Ipv4Addr};

        let root = scratch("e2e");
        let album = root.join("share").join("Artist").join("Album (2020)");
        std::fs::create_dir_all(&album).unwrap();
        let song = |seed: u8| (0..120_000).map(|i| ((i * 31 + seed as usize) % 251) as u8).collect::<Vec<u8>>();
        std::fs::write(album.join("01 - One.flac"), song(1)).unwrap();
        std::fs::write(album.join("02 - Two.flac"), song(2)).unwrap();
        std::fs::write(album.join("03 - Three.flac"), song(3)).unwrap();
        let mut cover = jpeg_bytes();
        let exif = b"Exif\0\0MM\0*\0\0\0\x08SECRET-GPS";
        let mut app1 = vec![0xFF, 0xE1];
        app1.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        app1.extend_from_slice(exif);
        cover.splice(2..2, app1);
        cover.extend_from_slice(b"PK\x03\x04\x14\0evil.js PK\x05\x06");
        std::fs::write(album.join("cover.jpg"), &cover).unwrap();
        std::fs::write(album.join("cover.jpg.exe"), b"MZ\x90\0\x03 pretend program").unwrap();
        std::fs::write(album.join("folder.png"), vec![0u8; 21 * 1024 * 1024]).unwrap();

        let server = MockServer::start().unwrap();
        let cfg = |user: &str| {
            let mut c = ClientConfig::new(user, Password::new(format!("pw-{user}")));
            c.server = server.addr.to_string();
            c.listen_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
            c.listen_port = 0;
            c.upnp = false;
            c.download_dir = root.join(user).join("complete");
            c.incomplete_dir = root.join(user).join("incomplete");
            c.retry_base = Duration::from_millis(300);
            c.connect_timeout = Duration::from_secs(2);
            c.indirect_timeout = Duration::from_secs(4);
            c
        };
        let mut pc = cfg("peer");
        pc.share = ShareConfig { enabled: true, folders: vec![SharedFolder { path: root.join("share"), virtual_name: Some("@@peer".into()) }], ..Default::default() };
        let peer = Client::connect(pc).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < end, "share scan");
            if let Some(Event::ShareRescanned { files: 6, .. }) = peer.next_event(Duration::from_millis(50)) {
                break;
            }
        }
        let me = Client::connect(cfg("me")).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !(server.wait_port("peer").is_some_and(|p| p != 0) && server.wait_port("me").is_some_and(|p| p != 0)) {
            assert!(Instant::now() < end, "login");
            std::thread::sleep(Duration::from_millis(20));
        }

        let dir = "@@peer\\Artist\\Album (2020)";
        let dest = root.join("downloads").join("Album (2020)");
        let quarantine = root.join("quarantine").join("1");
        let files: Vec<FileEntry> = ["01 - One.flac", "02 - Two.flac"].iter().map(|n| fe(&format!("{dir}\\{n}"), 120_000)).collect();
        let ids = me.download_files("peer", &files, Some(dest.clone()));
        let mut t = CoverTask::new("peer", dir, hints_for("Album (2020)"), dest.clone(), quarantine.clone(), false);
        assert!(t.begin(&me, None));
        let end = Instant::now() + Duration::from_secs(60);
        while !t.settled() {
            assert!(Instant::now() < end, "cover task stuck in {:?}", t.phase);
            while let Some(e) = me.next_event(Duration::from_millis(20)) {
                match e {
                    Event::FolderContents { user, folders, .. } if user == "peer" => {
                        for f in folders.iter().filter(|f| f.path == dir) {
                            let listing: Vec<FileEntry> = f.files.iter().map(|x| FileEntry { path: f.file_path(x), ..x.clone() }).collect();
                            t.on_listing(&me, &listing);
                        }
                    }
                    Event::Download(info) => t.on_download(&info),
                    _ => {}
                }
            }
            let dls = me.downloads();
            let audio: Vec<&DownloadInfo> = dls.iter().filter(|d| ids.contains(&d.id)).collect();
            let done = audio.len() == 2 && audio.iter().all(|d| d.state.is_terminal());
            let paths: Vec<PathBuf> = audio.iter().filter_map(|d| d.local_path.clone()).collect();
            t.tick(&me, done, &paths);
        }
        assert_eq!(t.source(), Some(Source::Folder), "{:?}", t.phase);
        let mut names: Vec<String> = std::fs::read_dir(&dest).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, vec!["01 - One.flac", "02 - Two.flac", "cover.jpg"]);
        let out = std::fs::read(dest.join("cover.jpg")).unwrap();
        let has = |n: &[u8]| out.windows(n.len()).any(|w| w == n);
        assert!(!has(b"PK\x03\x04") && !has(b"evil.js") && !has(b"Exif") && !has(b"SECRET"));
        assert_eq!((image::load_from_memory(&out).unwrap().width(), out[..3] == [0xFF, 0xD8, 0xFF]), (32, true));
        // Quarantine is empty (or gone); nothing else was requested.
        assert!(std::fs::read_dir(&quarantine).map(|mut d| d.next().is_none()).unwrap_or(true));
        let asked: Vec<String> = me.downloads().into_iter().map(|d| d.remote_path).collect();
        assert!(asked.iter().all(|p| !p.ends_with(".exe") && !p.ends_with(".png")), "{asked:?}");
        assert_eq!(asked.len(), 3);
        drop(me);
        drop(peer);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------------------------------------------- let me choose / never --

    fn clean_of(bytes: &[u8]) -> CleanImage {
        CleanImage { bytes: bytes.to_vec(), ext: "jpg", width: 600, height: 600 }
    }

    /// Fake sanitizer: accepts files starting with "IMG", re-"encodes" them
    /// as "CLEAN" + the rest; refuses anything else.
    fn fake_sanitizer(p: &Path) -> Result<CleanImage, String> {
        let b = std::fs::read(p).map_err(|e| e.to_string())?;
        match b.strip_prefix(b"IMG") {
            Some(rest) => Ok(clean_of(&[b"CLEAN".as_slice(), rest].concat())),
            None => Err("not an image".into()),
        }
    }

    fn task(dest: &Path, q: &Path) -> CoverTask {
        CoverTask::new("u", "M\\Album", hints_for("Album"), dest.to_path_buf(), q.to_path_buf(), false)
    }

    fn listing() -> Vec<FileEntry> {
        vec![fe("M\\Album\\01 a.flac", 9), fe("M\\Album\\Front Scan.jpg", 5000), fe("M\\Album\\cover.jpg", 4000), fe("M\\Album\\cover.jpg.exe", 9)]
    }

    fn settle(t: &mut CoverTask, net: &FakeNet, audio: &[PathBuf]) {
        for _ in 0..500 {
            t.tick(net, true, audio);
            if !t.holds_album() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("cover task stuck in {:?}", t.phase);
    }

    fn ready(p: &mut Preview) {
        for _ in 0..500 {
            p.tick();
            if !matches!(p.state, PState::Checking) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("preview stuck");
    }

    /// "Never" requests nothing at all; "Let me choose" requests nothing
    /// until the user acts and never holds the album back; "Download
    /// automatically" behaves as before (best-named image, into quarantine).
    #[test]
    fn modes_never_ask_auto() {
        let root = scratch("modes");
        let (dest, q) = (root.join("Album"), root.join("q"));
        std::fs::create_dir_all(&dest).unwrap();
        let net = FakeNet::default();
        let l = listing();
        let (t, asked) = plan(&net, CoverMode::Never, None, task(&dest, &q), Some(&l));
        assert!(t.is_none() && !asked);
        let (t, asked) = plan(&net, CoverMode::Never, None, task(&dest, &q), None);
        assert!(t.is_none() && !asked);
        assert!(net.browsed.borrow().is_empty() && net.downloads.borrow().is_empty(), "Never made a request");

        let (t, asked) = plan(&net, CoverMode::Ask, None, task(&dest, &q), None);
        let mut t = t.unwrap();
        assert!(!asked && t.awaiting_choice() && !t.holds_album());
        t.tick(&net, true, &[dest.join("01 a.flac")]);
        assert!(t.awaiting_choice());
        assert_eq!(t.label(), "cover: none chosen");
        assert!(net.browsed.borrow().is_empty() && net.downloads.borrow().is_empty(), "Ask fetched on its own");

        // Auto: unchanged — the name rules pick cover.jpg, into quarantine.
        let (t, asked) = plan(&net, CoverMode::Auto, None, task(&dest, &q), Some(&l));
        let t = t.unwrap();
        assert!(!asked && t.holds_album() && !t.chosen);
        assert_eq!(net.downloads.borrow().as_slice(), &[("M\\Album\\cover.jpg".to_string(), q.clone())]);
        let (_, asked) = plan(&net, CoverMode::Auto, None, task(&dest, &q), None);
        assert!(asked);
        assert_eq!(net.browsed.borrow().len(), 1);

        // A pick made beforehand wins in either mode.
        let (t, _) = plan(&net, CoverMode::Ask, Some(Pick::Remote { path: "M\\Album\\Front Scan.jpg".into(), size: 5000 }), task(&dest, &q), None);
        let t = t.unwrap();
        assert!(t.chosen && t.holds_album());
        assert_eq!(net.downloads.borrow().last().unwrap().0, "M\\Album\\Front Scan.jpg");
        // Unsafe or foreign picks are refused without a request.
        let before = net.downloads.borrow().len();
        let mut t = task(&dest, &q);
        t.phase = Phase::Choose;
        assert!(!t.choose_remote(&net, "M\\Album\\cover.jpg.exe", 9));
        assert!(!t.choose_remote(&net, "M\\Other\\cover.jpg", 9));
        assert!(!t.choose_remote(&net, "cover.jpg", 9));
        assert_eq!(net.downloads.borrow().len(), before);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Preview → choose → write: the candidate downloads into its own
    /// quarantine folder, the original is deleted after the check, only the
    /// clean copy is kept and shown; "Use this cover" writes it as
    /// cover.jpg (never under the remote name) and the job never waited.
    #[test]
    fn preview_choose_write() {
        let root = scratch("preview");
        let (dest, q, pq) = (root.join("Album"), root.join("q"), root.join("pq"));
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("01 a.flac"), b"x").unwrap();
        let net = FakeNet::default();
        // Unsafe candidates are never requested.
        assert!(Preview::start(&net, "u", "M\\Album\\cover.jpg.exe", 9, pq.clone(), fake_sanitizer).is_none());
        assert!(Preview::start(&net, "u", "M\\Album\\front.exe.jpg", 9, pq.clone(), fake_sanitizer).is_none());
        assert!(net.downloads.borrow().is_empty());
        let mut p = Preview::start(&net, "u", "M\\Album\\Front Scan.jpg", 5000, pq.clone(), fake_sanitizer).unwrap();
        assert_eq!(net.downloads.borrow().as_slice(), &[("M\\Album\\Front Scan.jpg".to_string(), pq.clone())]);
        assert_eq!(p.dir(), "M\\Album");
        assert_eq!(p.status_text(), "Downloading\u{2026}");
        let id = p.download_id().unwrap();
        std::fs::create_dir_all(&pq).unwrap();
        std::fs::write(pq.join("Front Scan.jpg"), b"IMG-pixels").unwrap();
        assert!(!p.on_download(&info(id + 9, DownloadState::Completed, Some(pq.join("x")))));
        assert!(p.on_download(&info(id, DownloadState::Completed, Some(pq.join("Front Scan.jpg")))));
        ready(&mut p);
        let clean = p.clean().expect("clean preview");
        assert_eq!(clean.bytes, b"CLEAN-pixels");
        assert!(p.status_text().starts_with("600 \u{d7} 600 \u{b7} JPG"), "{}", p.status_text());
        // Quarantine: only our clean copy, under our name.
        let names: Vec<String> = std::fs::read_dir(&pq).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["clean.jpg"]);
        assert!(!dest.join("cover.jpg").exists(), "nothing written before the choice");

        // The job finished meanwhile (Let me choose): "Use this cover".
        let (t, _) = plan(&net, CoverMode::Ask, None, task(&dest, &q), None);
        let mut t = t.unwrap();
        t.tick(&net, true, &[dest.join("01 a.flac")]);
        assert!(!t.holds_album());
        t.choose_clean(&net, clean);
        assert!(t.holds_album());
        settle(&mut t, &net, &[dest.join("01 a.flac")]);
        assert_eq!(t.source(), Some(Source::Chosen));
        assert_eq!(t.label(), "cover: chosen by you");
        assert_eq!(std::fs::read(dest.join("cover.jpg")).unwrap(), b"CLEAN-pixels");
        let mut names: Vec<String> = std::fs::read_dir(&dest).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["01 a.flac", "cover.jpg"], "no remote-named file");
        p.discard(&net);
        assert!(!pq.exists(), "preview removed from quarantine");

        // A refused preview: nothing kept, nothing written.
        let pq2 = root.join("pq2");
        let mut p = Preview::start(&net, "u", "M\\Album\\cover.jpg", 4000, pq2.clone(), fake_sanitizer).unwrap();
        std::fs::create_dir_all(&pq2).unwrap();
        std::fs::write(pq2.join("cover.jpg"), b"MZ program").unwrap();
        p.on_download(&info(p.download_id().unwrap(), DownloadState::Completed, Some(pq2.join("cover.jpg"))));
        ready(&mut p);
        assert!(matches!(p.state, PState::Failed(_)) && p.clean().is_none());
        assert!(std::fs::read_dir(&pq2).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A pick made after the album moved on goes to the late targets (the
    /// library folder); a cover the user already had there is kept; a
    /// remote pick that fails the check goes back to "choose".
    #[test]
    fn late_pick_and_refused_pick() {
        let root = scratch("late");
        let (dest, q, lib) = (root.join("staging"), root.join("q"), root.join("Library").join("Album"));
        std::fs::create_dir_all(&lib).unwrap();
        let net = FakeNet::default();
        let (t, _) = plan(&net, CoverMode::Ask, None, task(&dest, &q), None);
        let mut t = t.unwrap();
        t.set_late_targets(vec![lib.clone()], vec![lib.clone()]);
        t.choose_clean(&net, Arc::new(clean_of(b"CLEAN")));
        settle(&mut t, &net, &[]);
        assert_eq!(t.source(), Some(Source::Chosen));
        assert_eq!(std::fs::read(lib.join("cover.jpg")).unwrap(), b"CLEAN");
        assert!(!dest.exists());
        // The user's own cover in the library folder is never replaced.
        let own = root.join("Library").join("Own");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("cover.png"), b"mine").unwrap();
        let mut t = task(&dest, &q);
        t.phase = Phase::Choose;
        t.set_late_targets(vec![own.clone()], vec![]);
        t.choose_clean(&net, Arc::new(clean_of(b"CLEAN")));
        settle(&mut t, &net, &[]);
        assert_eq!(t.source(), Some(Source::Existing));
        assert!(!own.join("cover.jpg").exists());
        assert_eq!(std::fs::read(own.join("cover.png")).unwrap(), b"mine");
        // A remote pick whose bytes are not an image: back to choosing.
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("01 a.flac"), b"x").unwrap();
        let mut t = task(&dest, &q);
        t.phase = Phase::Choose;
        assert!(t.choose_remote(&net, "M\\Album\\cover.jpg", 4000));
        std::fs::create_dir_all(&q).unwrap();
        std::fs::write(q.join("cover.jpg"), b"MZ\x90\0 program").unwrap();
        t.on_download(&info(t.download_id().unwrap(), DownloadState::Completed, Some(q.join("cover.jpg"))));
        settle(&mut t, &net, &[dest.join("01 a.flac")]);
        assert!(t.awaiting_choice() && t.error.is_some());
        assert_eq!(t.label(), "cover: your pick was refused");
        assert!(!dest.join("cover.jpg").exists() && !q.join("cover.jpg").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A job that brings the folder's pictures: the cover task requests
    /// nothing, takes the job's copy of the best-named picture (both
    /// "Let me choose" and "automatically"), keeps a cover file the folder
    /// brought, and in "Let me choose" may be changed afterwards.
    #[test]
    fn cover_from_the_jobs_own_pictures() {
        use image::ImageEncoder;
        let root = scratch("fromjob");
        let (dest, q) = (root.join("Album"), root.join("q"));
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("01 a.flac"), b"x").unwrap();
        let audio = [dest.join("01 a.flac")];
        let net = FakeNet::default();
        let images = vec![fe("M\\Album\\back.jpg", 900), fe("M\\Album\\Front.png", 500), fe("M\\Album\\scan01.jpg", 900)];
        assert!(plan_with_images(&net, CoverMode::Never, None, task(&dest, &q), &images).is_none());
        for mode in [CoverMode::Ask, CoverMode::Auto] {
            let t = plan_with_images(&net, mode, None, task(&dest, &q), &images).unwrap();
            assert_eq!(t.job_image(), Some("M\\Album\\Front.png"));
            assert!(t.holds_album() && !t.chosen && !t.awaiting_choice());
        }
        assert!(net.downloads.borrow().is_empty() && net.browsed.borrow().is_empty(), "nothing requested");
        // A remote pick among the job's pictures: its copy, as the user's.
        let t = plan_with_images(&net, CoverMode::Ask, Some(Pick::Remote { path: "m\\album\\BACK.jpg".into(), size: 900 }), task(&dest, &q), &images).unwrap();
        assert_eq!((t.job_image(), t.chosen), (Some("M\\Album\\back.jpg"), true));
        // No cover-like name: "Let me choose" waits, "automatically" falls back.
        let plain = vec![fe("M\\Album\\scan01.jpg", 900)];
        assert!(plan_with_images(&net, CoverMode::Ask, None, task(&dest, &q), &plain).unwrap().awaiting_choice());
        assert!(matches!(plan_with_images(&net, CoverMode::Auto, None, task(&dest, &q), &plain).unwrap().phase, Phase::Fallback));
        assert!(net.downloads.borrow().is_empty());

        // The job's copy (Lime's re-encode) becomes cover.png.
        let copy = dest.join("Front.png");
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(&[1, 2, 3, 4, 5, 6], 2, 1, image::ExtendedColorType::Rgb8).unwrap();
        std::fs::write(&copy, &png).unwrap();
        let mut t = plan_with_images(&net, CoverMode::Ask, None, task(&dest, &q), &images).unwrap();
        assert!(!t.changeable());
        t.job_image_done(Some(copy.clone()), &audio);
        settle(&mut t, &net, &audio);
        assert_eq!(t.source(), Some(Source::Folder));
        assert_eq!(std::fs::read(dest.join("cover.png")).unwrap(), png);
        assert!(t.changeable(), "Let me choose: Change… afterwards");
        // The user changes it: their pick replaces Lime's cover.
        t.choose_clean(&net, Arc::new(clean_of(b"CLEAN")));
        settle(&mut t, &net, &audio);
        assert_eq!(t.source(), Some(Source::Chosen));
        assert_eq!(std::fs::read(dest.join("cover.jpg")).unwrap(), b"CLEAN");
        assert!(!dest.join("cover.png").exists(), "the stale cover Lime wrote is gone");

        // A folder that brought its own cover keeps it.
        let own = root.join("Own");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("01 a.flac"), b"x").unwrap();
        std::fs::write(own.join("cover.jpg"), b"theirs, re-encoded").unwrap();
        std::fs::write(own.join("front.png"), &png).unwrap();
        let mut t = plan_with_images(&net, CoverMode::Auto, None, task(&own, &q), &[fe("M\\Album\\front.png", 9)]).unwrap();
        t.job_image_done(Some(own.join("front.png")), &[own.join("01 a.flac")]);
        settle(&mut t, &net, &[own.join("01 a.flac")]);
        assert_eq!(t.source(), Some(Source::Folder));
        assert_eq!(std::fs::read(own.join("cover.jpg")).unwrap(), b"theirs, re-encoded");
        assert!(!own.join("cover.png").exists());
        // The picture was rejected: Ask → choose, Auto → fallback.
        let mut t = plan_with_images(&net, CoverMode::Ask, None, task(&dest, &q), &images).unwrap();
        t.job_image_done(None, &audio);
        assert!(t.awaiting_choice() && t.error.is_none());
        let mut t = plan_with_images(&net, CoverMode::Auto, None, task(&dest, &q), &images).unwrap();
        t.job_image_done(None, &audio);
        assert!(matches!(t.phase, Phase::Fallback));
        // Moved with the folder, Lime's cover stays replaceable.
        let moved = root.join("Moved");
        std::fs::rename(&dest, &moved).unwrap();
        folder_moved(&dest, &moved);
        assert!(written_by_us(&moved.join("cover.jpg")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The picker previews a picture an album download fetches anyway: no
    /// request of its own; the job's copy is copied into quarantine and
    /// checked there (the album's file is never touched).
    #[test]
    fn preview_uses_the_jobs_copy() {
        let root = scratch("pjob");
        let (album, pq) = (root.join("Album"), root.join("pq"));
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(album.join("front.jpg"), b"IMG-front").unwrap();
        let mut p = Preview::waiting("u", "M\\Album\\front.jpg", 9, pq.clone(), fake_sanitizer);
        assert_eq!((p.download_id(), p.status_text().as_str()), (None, "Downloading with the album\u{2026}"));
        assert!(!p.tick());
        p.resolve(Ok(album.join("front.jpg")));
        ready(&mut p);
        assert_eq!(p.clean().unwrap().bytes, b"CLEAN-front");
        assert_eq!(std::fs::read(album.join("front.jpg")).unwrap(), b"IMG-front", "album copy untouched");
        let names: Vec<String> = std::fs::read_dir(&pq).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["clean.jpg"]);
        let mut p = Preview::waiting("u", "M\\Album\\art.jpg", 9, root.join("pq2"), fake_sanitizer);
        p.resolve(Err("not used: ZIP archive, not a picture".into()));
        assert_eq!(p.status_text(), "not used: ZIP archive, not a picture");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// End to end over the loopback mock in "Let me choose": the songs
    /// download without any image request and the album is not held back;
    /// then the user previews cover.jpg (full sanitize pipeline over the
    /// real client) and uses it: exactly one clean cover.jpg arrives.
    #[test]
    fn e2e_mock_peer_let_me_choose() {
        use super::super::mock::MockServer;
        use lime_slsk::{ClientConfig, Event, Password, ShareConfig, SharedFolder};
        use std::net::{IpAddr, Ipv4Addr};

        let root = scratch("e2e-ask");
        let album = root.join("share").join("Artist").join("Album (2020)");
        std::fs::create_dir_all(&album).unwrap();
        let song = |seed: u8| (0..120_000).map(|i| ((i * 31 + seed as usize) % 251) as u8).collect::<Vec<u8>>();
        std::fs::write(album.join("01 - One.flac"), song(1)).unwrap();
        std::fs::write(album.join("02 - Two.flac"), song(2)).unwrap();
        let mut cover = jpeg_bytes();
        cover.extend_from_slice(b"PK\x03\x04\x14\0evil.js PK\x05\x06");
        std::fs::write(album.join("cover.jpg"), &cover).unwrap();
        std::fs::write(album.join("cover.jpg.exe"), b"MZ\x90\0\x03 pretend program").unwrap();

        let server = MockServer::start().unwrap();
        let cfg = |user: &str| {
            let mut c = ClientConfig::new(user, Password::new(format!("pw-{user}")));
            c.server = server.addr.to_string();
            c.listen_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
            c.listen_port = 0;
            c.upnp = false;
            c.download_dir = root.join(user).join("complete");
            c.incomplete_dir = root.join(user).join("incomplete");
            c.retry_base = Duration::from_millis(300);
            c.connect_timeout = Duration::from_secs(2);
            c.indirect_timeout = Duration::from_secs(4);
            c
        };
        let mut pc = cfg("peer");
        pc.share = ShareConfig { enabled: true, folders: vec![SharedFolder { path: root.join("share"), virtual_name: Some("@@peer".into()) }], ..Default::default() };
        let peer = Client::connect(pc).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < end, "share scan");
            if let Some(Event::ShareRescanned { files: 4, .. }) = peer.next_event(Duration::from_millis(50)) {
                break;
            }
        }
        let me = Client::connect(cfg("me")).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !(server.wait_port("peer").is_some_and(|p| p != 0) && server.wait_port("me").is_some_and(|p| p != 0)) {
            assert!(Instant::now() < end, "login");
            std::thread::sleep(Duration::from_millis(20));
        }

        let dir = "@@peer\\Artist\\Album (2020)";
        let dest = root.join("downloads").join("Album (2020)");
        let files: Vec<FileEntry> = ["01 - One.flac", "02 - Two.flac"].iter().map(|n| fe(&format!("{dir}\\{n}"), 120_000)).collect();
        let ids = me.download_files("peer", &files, Some(dest.clone()));
        let t0 = CoverTask::new("peer", dir, hints_for("Album (2020)"), dest.clone(), root.join("quarantine").join("1"), false);
        let (t, asked) = plan(&me, CoverMode::Ask, None, t0, None);
        let mut t = t.unwrap();
        assert!(!asked);
        let audio_state = |me: &Client| {
            let dls = me.downloads();
            let audio: Vec<&DownloadInfo> = dls.iter().filter(|d| ids.contains(&d.id)).collect();
            let done = audio.len() == 2 && audio.iter().all(|d| d.state.is_terminal());
            (done, audio.iter().filter_map(|d| d.local_path.clone()).collect::<Vec<PathBuf>>())
        };
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < end, "songs");
            while me.next_event(Duration::from_millis(20)).is_some() {}
            let (done, paths) = audio_state(&me);
            t.tick(&me, done, &paths);
            if done {
                break;
            }
        }
        assert!(t.awaiting_choice() && !t.holds_album(), "album not held back");
        assert_eq!(me.downloads().len(), 2, "no image requested on its own");
        assert!(!dest.join("cover.jpg").exists());

        // The user previews cover.jpg, then uses it.
        let pq = root.join("quarantine").join("p1");
        let mut p = Preview::start(&me, "peer", &format!("{dir}\\cover.jpg"), cover.len() as u64, pq.clone(), sanitize_quarantined).unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        while !matches!(p.state, PState::Ready { .. } | PState::Failed(_)) {
            assert!(Instant::now() < end, "preview stuck in {:?}", p.state);
            while let Some(e) = me.next_event(Duration::from_millis(20)) {
                if let Event::Download(info) = e {
                    p.on_download(&info);
                }
            }
            for d in me.downloads() {
                p.on_download(&d);
            }
            p.tick();
        }
        let clean = p.clean().unwrap_or_else(|| panic!("{:?}", p.state));
        assert_eq!((clean.width, clean.height), (32, 24));
        let th = p.thumb().expect("thumbnail");
        assert!(th.w <= THUMB_SIDE && th.bgra.len() == (th.w * th.h * 4) as usize);
        t.choose_clean(&me, clean);
        let (_, paths) = audio_state(&me);
        let end = Instant::now() + Duration::from_secs(20);
        while t.holds_album() {
            assert!(Instant::now() < end);
            t.tick(&me, true, &paths);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(t.source(), Some(Source::Chosen));
        let mut names: Vec<String> = std::fs::read_dir(&dest).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, vec!["01 - One.flac", "02 - Two.flac", "cover.jpg"]);
        let out = std::fs::read(dest.join("cover.jpg")).unwrap();
        assert!(!out.windows(4).any(|w| w == b"PK\x03\x04"));
        let asked: Vec<String> = me.downloads().into_iter().map(|d| d.remote_path).collect();
        assert_eq!(asked.len(), 3, "{asked:?}");
        assert!(asked.iter().all(|p| !p.ends_with(".exe")));
        p.discard(&me);
        assert!(!pq.exists());
        drop(me);
        drop(peer);
        let _ = std::fs::remove_dir_all(&root);
    }
}
