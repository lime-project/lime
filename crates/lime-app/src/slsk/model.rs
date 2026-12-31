//! UI-independent pieces of the Soulseek screen: turning grouped search
//! results into filtered, scored and sorted rows; download jobs (one per
//! folder) with their progress; formatting helpers.

use super::config::{FilterPrefs, QUALITIES};
use lime_slsk::search::{self, AlbumCandidate, Preferences, TracklistMatch, WantedTrack};
use lime_slsk::{DownloadInfo, DownloadState, FileEntry};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// One album candidate as shown in the results.
#[derive(Debug, Clone)]
pub struct Cand {
    pub c: AlbumCandidate,
    pub score: f64,
    /// Score as 0..=100 for the badge.
    pub pct: u8,
    pub tl: Option<TracklistMatch>,
    pub format: String,
    pub complete: bool,
}

impl Cand {
    pub fn key(&self) -> (String, String) {
        (self.c.user.clone(), self.c.dir.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Score,
    Speed,
    Size,
}

impl Sort {
    pub fn parse(s: &str) -> Sort {
        match s {
            "speed" => Sort::Speed,
            "size" => Sort::Size,
            _ => Sort::Score,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Sort::Score => "score",
            Sort::Speed => "speed",
            Sort::Size => "size",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Sort::Score => "Score",
            Sort::Speed => "Speed",
            Sort::Size => "Size",
        }
    }
}

pub fn to_filter(f: &FilterPrefs) -> search::Filter {
    let q = QUALITIES[f.min_quality.min(QUALITIES.len() - 1)];
    search::Filter {
        lossless_only: f.lossless,
        extensions: Vec::new(),
        min_bitrate: (f.min_bitrate > 0).then_some(f.min_bitrate),
        min_bit_depth: (q.1 > 0).then_some(q.1),
        min_sample_rate: (q.2 > 0).then_some(q.2),
        free_slot_only: f.free_slot,
        max_queue: (f.max_queue > 0).then_some(f.max_queue),
        min_tracks: 1,
    }
}

/// Leading track number of a file name ("03 - x.flac" → 3, "1-04 x" → 4).
fn track_no(name: &str) -> Option<u32> {
    let base = lime_slsk::model::base_name(name);
    let digits: String = base.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 3 {
        return None;
    }
    let rest = &base[digits.len()..];
    // "1-04": disc-track.
    if let Some(r) = rest.strip_prefix('-') {
        let d2: String = r.chars().take_while(|c| c.is_ascii_digit()).collect();
        if (1..=3).contains(&d2.len()) {
            return d2.parse().ok();
        }
    }
    let n: u32 = digits.parse().ok()?;
    // "101" style (disc 1 track 01).
    Some(if digits.len() == 3 { n % 100 } else { n })
}

/// Without a wanted tracklist: numbered tracks 1..=n with no gaps (≥ 3).
pub fn looks_complete(c: &AlbumCandidate) -> bool {
    let mut nums: Vec<u32> = c.audio_files().filter_map(|f| track_no(&f.path)).collect();
    if nums.len() < 3 || nums.len() != c.track_count() {
        return false;
    }
    nums.sort_unstable();
    nums.dedup();
    nums.first() == Some(&1) && nums.last().copied() == Some(nums.len() as u32)
}

/// "FLAC 16/44.1", "MP3 320", "MP3 VBR", "FLAC + MP3".
pub fn format_summary(c: &AlbumCandidate) -> String {
    let Some(ext) = c.dominant_ext() else { return "no audio".into() };
    let mixed = c.audio_files().any(|f| f.ext() != ext);
    let mut s = ext.to_ascii_uppercase();
    if search::is_lossless_ext(&ext) {
        let bits = c.audio_files().filter_map(|f| f.bit_depth()).max();
        let rate = c.audio_files().filter_map(|f| f.sample_rate()).max();
        match (bits, rate) {
            (Some(b), Some(r)) => s.push_str(&format!(" {b}/{}", fmt_rate(r))),
            (None, Some(r)) => s.push_str(&format!(" {}", fmt_rate(r))),
            _ => {}
        }
    } else if c.audio_files().any(|f| f.vbr() == Some(true)) {
        s.push_str(" VBR");
    } else if let Some(b) = c.min_bitrate() {
        s.push_str(&format!(" {b}"));
    }
    if mixed {
        s.push_str(" +");
    }
    s
}

/// 44100 → "44.1", 96000 → "96".
pub fn fmt_rate(r: u32) -> String {
    if r % 1000 == 0 {
        format!("{}", r / 1000)
    } else {
        format!("{:.1}", r as f64 / 1000.0)
    }
}

/// Highest possible score for the badge scale.
fn max_score(wanted: bool) -> f64 {
    let base = 30.0 + 42.0 + (1e7f64).log10() * 3.0;
    if wanted {
        base + 80.0
    } else {
        base
    }
}

/// Filter, score and sort grouped results.
pub fn build(cands: Vec<AlbumCandidate>, f: &FilterPrefs, wanted: &[WantedTrack], sort: Sort) -> Vec<Cand> {
    let prefs = Preferences { wanted: wanted.to_vec(), ..Default::default() };
    let max = max_score(!wanted.is_empty());
    let mut v: Vec<Cand> = to_filter(f)
        .apply(cands)
        .into_iter()
        .map(|c| {
            let (score, tl) = search::score(&c, &prefs);
            let complete = match &tl {
                Some(m) => m.is_complete(),
                None => looks_complete(&c),
            };
            let format = format_summary(&c);
            let pct = (score / max * 100.0).round().clamp(0.0, 100.0) as u8;
            Cand { c, score, pct, tl, format, complete }
        })
        .filter(|c| !f.complete || c.complete)
        .collect();
    sort_cands(&mut v, sort);
    v
}

pub fn sort_cands(v: &mut [Cand], sort: Sort) {
    v.sort_by(|a, b| {
        let primary = match sort {
            Sort::Score => b.score.total_cmp(&a.score),
            Sort::Speed => b.c.avg_speed.cmp(&a.c.avg_speed),
            Sort::Size => b.c.total_size().cmp(&a.c.total_size()),
        };
        primary.then(b.score.total_cmp(&a.score)).then(a.c.user.cmp(&b.c.user)).then(a.c.dir.cmp(&b.c.dir))
    });
}

// ------------------------------------------------------------- downloads --

/// The check of a downloaded file (see `slsk::verify`), done in staging
/// before the album is handed to the download / watch folder.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// Not downloaded yet (or not looked at yet).
    Pending,
    /// With the checking worker.
    Running,
    /// Fine: a short summary ("16-bit 44.1 kHz FLAC · 3:23 · checksum OK").
    Passed(String),
    /// Kept out of the library: moved to Lime's "Rejected" holding area.
    Rejected { problem: lime_slsk::verify::Problem, reason: String, short: String, details: String, held: Option<PathBuf> },
    /// Rejected, then "Keep anyway".
    Kept,
    /// Rejected, then "Delete".
    Deleted,
}

impl Check {
    pub fn settled(&self) -> bool {
        !matches!(self, Check::Pending | Check::Running)
    }
    pub fn rejected(&self) -> bool {
        matches!(self, Check::Rejected { .. } | Check::Deleted)
    }
}

/// One file of a job.
#[derive(Debug, Clone)]
pub struct JobFile {
    pub remote: String,
    pub size: u64,
    /// Attributes the peer advertised (length, bitrate, …).
    pub attrs: Vec<(u32, u32)>,
    pub check: Check,
    /// Transfers: the rejection's Details are expanded.
    pub show_details: bool,
    /// Client download id (changes after a reconnect re-queues it).
    pub id: Option<u64>,
    pub info: Option<DownloadInfo>,
    /// Bytes/s, smoothed.
    pub speed: f64,
    last: Option<(Instant, u64)>,
    /// When the current Retrying state was first seen and its delay.
    retry: Option<(Instant, Duration)>,
    /// A folder picture (downloads into quarantine, not the album folder).
    pub image: Option<ImageFile>,
}

/// Where a folder picture goes.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageFile {
    /// Private quarantine folder the untrusted original downloads into.
    pub dl_dir: PathBuf,
    /// Subfolder of the album its re-encoded copy goes into ("" or
    /// "Scans").
    pub sub: PathBuf,
    /// The saved re-encoded copy, relative to the album folder (after its
    /// check passed).
    pub clean: Option<PathBuf>,
}

impl JobFile {
    pub fn new(remote: String, size: u64, id: Option<u64>) -> JobFile {
        JobFile { remote, size, attrs: Vec::new(), check: Check::Pending, show_details: false, id, info: None, speed: 0.0, last: None, retry: None, image: None }
    }

    /// A folder picture of the job.
    pub fn is_image(&self) -> bool {
        self.image.is_some()
    }

    /// The file as the peer listed it.
    pub fn advertised(&self) -> FileEntry {
        FileEntry { path: self.remote.clone(), size: self.size, extension: String::new(), attrs: self.attrs.clone() }
    }

    /// Downloaded and not turned away.
    pub fn ok(&self) -> bool {
        self.completed() && !self.check.rejected()
    }

    pub fn done(&self) -> u64 {
        self.info.as_ref().map(|i| i.bytes_done).unwrap_or(0)
    }

    pub fn state(&self) -> Option<&DownloadState> {
        self.info.as_ref().map(|i| &i.state)
    }

    pub fn terminal(&self) -> bool {
        self.state().is_some_and(|s| s.is_terminal())
    }

    pub fn completed(&self) -> bool {
        matches!(self.state(), Some(DownloadState::Completed))
    }

    pub fn name(&self) -> &str {
        lime_slsk::model::base_name(&self.remote)
    }

    /// Apply a fresh snapshot (speed from the byte delta).
    pub fn update(&mut self, info: DownloadInfo, retry_base: Duration) {
        let now = Instant::now();
        if info.state == DownloadState::Transferring {
            if let Some((t, b)) = self.last {
                let dt = now.duration_since(t).as_secs_f64();
                if dt > 0.05 && info.bytes_done >= b {
                    let inst = (info.bytes_done - b) as f64 / dt;
                    self.speed = if self.speed == 0.0 { inst } else { self.speed * 0.7 + inst * 0.3 };
                }
            }
            self.last = Some((now, info.bytes_done));
        } else {
            self.last = None;
            self.speed = 0.0;
        }
        if matches!(info.state, DownloadState::Retrying { .. }) {
            let same = self.info.as_ref().is_some_and(|o| matches!(o.state, DownloadState::Retrying { .. }) && o.attempts == info.attempts);
            if !same || self.retry.is_none() {
                let exp = 1u32 << info.attempts.saturating_sub(1).min(16);
                self.retry = Some((now, retry_base.saturating_mul(exp).min(Duration::from_secs(600))));
            }
        } else {
            self.retry = None;
        }
        self.info = Some(info);
    }

    /// Human state line: "Queued (place 4)", "1.2 MB/s, 0:42 left", …
    pub fn state_text(&self) -> String {
        let Some(i) = &self.info else { return "Waiting for the network".into() };
        match &i.state {
            DownloadState::Queued => "Queued".into(),
            DownloadState::QueueLimited => "Waiting: user\u{2019}s queue limit".into(),
            DownloadState::Requested => "Requested".into(),
            DownloadState::RemoteQueued { place: Some(p) } => format!("Queued by user (place {p})"),
            DownloadState::RemoteQueued { place: None } => "Queued by user".into(),
            DownloadState::Connecting => "Connecting".into(),
            DownloadState::Transferring => {
                let total = i.size.unwrap_or(self.size);
                if self.speed > 1.0 && total > i.bytes_done {
                    let eta = ((total - i.bytes_done) as f64 / self.speed) as u64;
                    if eta == 0 {
                        fmt_speed(self.speed as u64)
                    } else {
                        format!("{}, {} left", fmt_speed(self.speed as u64), fmt_eta(eta))
                    }
                } else {
                    "Transferring".into()
                }
            }
            DownloadState::Retrying { reason } => match self.retry {
                Some((t, d)) => {
                    let left = d.saturating_sub(t.elapsed()).as_secs();
                    format!("Retrying in {left}s ({reason})")
                }
                None => format!("Retrying ({reason})"),
            },
            DownloadState::Completed => match &self.check {
                Check::Pending | Check::Running => "Checking\u{2026}".into(),
                Check::Passed(s) => format!("Checked: {s}"),
                Check::Rejected { short, .. } => format!("Rejected: {short}"),
                Check::Kept => "Kept (you chose to keep it)".into(),
                Check::Deleted => "Rejected and deleted".into(),
            },
            DownloadState::Failed { reason } => format!("Failed: {reason}"),
            DownloadState::Cancelled => "Cancelled".into(),
        }
    }
}

/// A folder download.
#[derive(Debug, Clone)]
pub struct Job {
    pub name: String,
    pub user: String,
    /// Local folder the files land in.
    pub dest: PathBuf,
    pub files: Vec<JobFile>,
    /// Watch-folder delivery: files download into `dest` (a staging folder
    /// outside the watch folder) and the finished folder moves here, so
    /// the auto-import never sees a half-downloaded album.
    pub deliver_to: Option<PathBuf>,
    /// The "Downloaded … — Import?" notification was shown.
    pub notified: bool,
    pub open: bool,
    /// Album cover from the remote folder (quarantined, re-encoded); `None`
    /// when "Fetch album cover from the folder" is off.
    pub cover: Option<super::cover::CoverTask>,
    /// Stable id (indices shift when finished jobs are cleared).
    pub seq: u64,
    /// The search filter when the job was queued; downloaded songs are
    /// checked against it (see [`Check`]).
    pub filter: lime_slsk::Filter,
    /// `deliver_to` is a watch folder (imported automatically).
    pub watch: bool,
    /// The folder was moved to `deliver_to` (which then holds the real
    /// place, e.g. "Album (2)").
    pub delivered: bool,
    /// Remote folder (matches the result row's in-place progress pill).
    pub remote_dir: String,
    /// Private folder the job's pictures download into (removed when the
    /// job is done).
    pub img_quarantine: Option<PathBuf>,
}

impl Job {
    /// A job with nothing delivered and no cover task.
    pub fn new(name: String, user: String, dest: PathBuf, files: Vec<JobFile>) -> Job {
        Job { name, user, dest, files, deliver_to: None, notified: false, open: false, cover: None, seq: 0, filter: lime_slsk::Filter::default(), watch: false, delivered: false, remote_dir: String::new(), img_quarantine: None }
    }
    /// The album folder now: the delivered place, else staging.
    pub fn album_dir(&self) -> PathBuf {
        if self.delivered {
            self.deliver_to.clone().unwrap_or_else(|| self.dest.clone())
        } else {
            self.dest.clone()
        }
    }
    /// Where the re-encoded copy of picture `remote` is now, if its check
    /// passed and it is still there.
    pub fn clean_image(&self, remote: &str) -> Option<PathBuf> {
        let f = self.files.iter().find(|f| f.remote.eq_ignore_ascii_case(remote) && f.ok())?;
        let p = self.album_dir().join(f.image.as_ref()?.clean.as_ref()?);
        p.is_file().then_some(p)
    }
    /// "Choose…" (no cover yet, "Let me choose") or "Change…" ("Let me
    /// choose" and the folder's own picture became the cover).
    pub fn cover_link(&self) -> Option<&'static str> {
        let c = self.cover.as_ref()?;
        if c.awaiting_choice() {
            Some("Choose\u{2026}")
        } else if c.changeable() {
            Some("Change\u{2026}")
        } else {
            None
        }
    }
    /// Every downloaded file was checked.
    pub fn checks_done(&self) -> bool {
        self.files.iter().filter(|f| f.completed()).all(|f| f.check.settled())
    }
    /// Downloaded files waiting for (or in) their check.
    pub fn checking_count(&self) -> usize {
        self.files.iter().filter(|f| f.completed() && !f.check.settled()).count()
    }
    pub fn rejected_count(&self) -> usize {
        self.files.iter().filter(|f| f.completed() && f.check.rejected()).count()
    }
    /// Downloaded and not rejected.
    pub fn ok_count(&self) -> usize {
        self.files.iter().filter(|f| f.ok()).count()
    }
    pub fn total(&self) -> u64 {
        self.files.iter().map(|f| f.info.as_ref().and_then(|i| i.size).unwrap_or(f.size)).sum()
    }
    pub fn done_bytes(&self) -> u64 {
        self.files.iter().map(|f| if f.completed() { f.info.as_ref().and_then(|i| i.size).unwrap_or(f.size) } else { f.done() }).sum()
    }
    /// Every file reached a final state and the cover is settled (or the
    /// user is still to choose one: that never holds the album back). Once
    /// delivered, a later pick does not make the job active again.
    pub fn finished(&self) -> bool {
        self.files_finished() && self.checks_done() && (self.notified || self.cover.as_ref().is_none_or(|c| !c.holds_album()))
    }
    /// "Let me choose" and no cover picked (yet): the job offers "Choose…".
    pub fn cover_choice_open(&self) -> bool {
        self.cover.as_ref().is_some_and(|c| c.awaiting_choice())
    }
    /// Every file reached a final state (the cover may still be pending).
    pub fn files_finished(&self) -> bool {
        !self.files.is_empty() && self.files.iter().all(|f| f.terminal())
    }
    /// Local paths of the downloaded files (not pictures: those are only
    /// kept as re-encoded copies).
    pub fn completed_paths(&self) -> Vec<PathBuf> {
        self.files.iter().filter(|f| f.ok() && !f.is_image()).filter_map(|f| f.info.as_ref().and_then(|i| i.local_path.clone())).collect()
    }
    /// "cover: from folder" etc. (`None` when cover fetching is off).
    pub fn cover_text(&self) -> Option<String> {
        self.cover.as_ref().map(|c| c.label())
    }
    pub fn completed_count(&self) -> usize {
        self.files.iter().filter(|f| f.completed()).count()
    }
    pub fn failed_count(&self) -> usize {
        self.files.iter().filter(|f| matches!(f.state(), Some(DownloadState::Failed { .. }) | Some(DownloadState::Cancelled))).count()
    }
    pub fn speed(&self) -> f64 {
        self.files.iter().map(|f| f.speed).sum()
    }
    /// Folder summary line.
    pub fn state_text(&self) -> String {
        let n = self.files.len();
        let ok = self.completed_count();
        if self.finished() {
            let bad = self.failed_count();
            let rej = self.rejected_count();
            if self.files.iter().any(|f| f.is_image()) {
                return self.summary_with_images(bad);
            }
            if rej > 0 {
                // "11 of 12 tracks verified · 1 rejected (02 – Song.flac:
                // MP3 content, not lossless) · 1 text file skipped"
                let tracks = self.files.iter().filter(|f| is_audio_name(&f.remote)).count();
                let rejected: Vec<&JobFile> = self.files.iter().filter(|f| f.completed() && f.check.rejected()).collect();
                let (audio, other): (Vec<&JobFile>, Vec<&JobFile>) = rejected.into_iter().partition(|f| is_audio_name(&f.remote));
                let mut s = if tracks > 0 {
                    let good = self.files.iter().filter(|f| is_audio_name(&f.remote) && f.ok()).count();
                    format!("{good} of {tracks} tracks verified")
                } else {
                    format!("{} of {n} files verified", self.ok_count())
                };
                if !audio.is_empty() {
                    s.push_str(&format!(" \u{b7} {} rejected", audio.len()));
                    if let [f] = audio.as_slice() {
                        match &f.check {
                            Check::Rejected { short, .. } => s.push_str(&format!(" ({}: {short})", f.name())),
                            _ => s.push_str(&format!(" ({}, deleted)", f.name())),
                        }
                    }
                }
                if !other.is_empty() {
                    s.push_str(&format!(" \u{b7} {} text file{} skipped", other.len(), if other.len() == 1 { "" } else { "s" }));
                }
                if bad > 0 {
                    s.push_str(&format!(", {bad} failed"));
                }
                return s;
            }
            return if bad == 0 { format!("Completed: {n} files") } else { format!("{ok} of {n} files downloaded, {bad} failed or cancelled") };
        }
        if self.files_finished() {
            let c = self.checking_count();
            if c > 0 {
                return format!("{ok} of {n} files \u{b7} checking {c} file{}\u{2026}", if c == 1 { "" } else { "s" });
            }
            // Only the cover is still on its way.
            return format!("{ok} of {n} files \u{b7} fetching the album cover");
        }
        let sp = self.speed();
        let mut s = format!("{ok} of {n} files");
        let waiting = self.waiting_count();
        if sp > 1.0 {
            let left = self.total().saturating_sub(self.done_bytes());
            s.push_str(&format!(" \u{b7} {} \u{b7} {} left", fmt_speed(sp as u64), fmt_eta((left as f64 / sp) as u64)));
        } else if waiting > 0 {
            s.push_str(&format!(" \u{b7} {}", waiting_text(waiting)));
        } else if let Some(f) = self.files.iter().find(|f| !f.terminal()) {
            s.push_str(&format!(" \u{b7} {}", f.state_text()));
        }
        s
    }
    /// Finished job with folder pictures: "12 tracks verified · 4 images ·
    /// 1 rejected (art.jpg: ZIP archive, not a picture)".
    fn summary_with_images(&self, bad: usize) -> String {
        let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let audio = |f: &&JobFile| is_audio_name(&f.remote) && !f.is_image();
        let tracks = self.files.iter().filter(audio).count();
        let good = self.files.iter().filter(audio).filter(|f| f.ok()).count();
        let mut parts = Vec::new();
        if tracks > 0 {
            parts.push(if good == tracks { format!("{} verified", plural(tracks, "track", "tracks")) } else { format!("{good} of {tracks} tracks verified") });
        }
        let images = self.files.iter().filter(|f| f.is_image() && f.ok()).count();
        if images > 0 {
            parts.push(plural(images, "image", "images"));
        }
        let rejected: Vec<&JobFile> = self.files.iter().filter(|f| f.completed() && f.check.rejected()).collect();
        let (text, other): (Vec<&JobFile>, Vec<&JobFile>) = rejected.into_iter().partition(|f| !f.is_image() && !is_audio_name(&f.remote));
        if !other.is_empty() {
            let mut s = format!("{} rejected", other.len());
            if let [f] = other.as_slice() {
                match &f.check {
                    Check::Rejected { short, .. } => s.push_str(&format!(" ({}: {short})", f.name())),
                    _ => s.push_str(&format!(" ({}, deleted)", f.name())),
                }
            }
            parts.push(s);
        }
        if !text.is_empty() {
            parts.push(format!("{} skipped", plural(text.len(), "text file", "text files")));
        }
        if parts.is_empty() {
            parts.push(plural(self.files.len(), "file", "files"));
        }
        let mut s = parts.join(" \u{b7} ");
        if bad > 0 {
            s.push_str(&format!(", {bad} failed"));
        }
        s
    }

    /// Files held back in our queue by the user's queue limit (counted only
    /// while the user limits us; then every locally queued file is pending).
    pub fn waiting_count(&self) -> usize {
        if !self.files.iter().any(|f| matches!(f.state(), Some(DownloadState::QueueLimited))) {
            return 0;
        }
        self.files.iter().filter(|f| matches!(f.state(), Some(DownloadState::QueueLimited | DownloadState::Queued))).count()
    }
}

// ------------------------------------------------- in-place progress pill --

/// What a result row's Download button shows once clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DlKind {
    /// Queued / connecting / queue limit (indeterminate sheen).
    Waiting,
    /// Bytes moving (filling bar).
    Transfer,
    /// Checking the downloaded files (sheen).
    Checking,
    Done,
    /// Finished with rejected / failed files (amber).
    Partial,
    /// Nothing usable (red).
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DlView {
    pub kind: DlKind,
    pub frac: f32,
    /// Short pill text: "Queued #4", "42% · 3/12", "Downloaded ✓".
    pub text: String,
    /// Facts for the hover tip.
    pub tip: String,
    /// Index into the jobs.
    pub job: usize,
    /// The file (file rows).
    pub file: Option<usize>,
}

impl DlView {
    /// Animated: the sheen while waiting / checking.
    pub fn animated(&self) -> bool {
        matches!(self.kind, DlKind::Waiting | DlKind::Checking)
    }
    /// Still going (clicking offers Cancel).
    pub fn active(&self) -> bool {
        matches!(self.kind, DlKind::Waiting | DlKind::Transfer | DlKind::Checking)
    }
}

/// Short waiting text for a file's transfer state.
pub fn pill_wait_text(st: Option<&DownloadState>) -> String {
    match st {
        None => "Waiting\u{2026}".into(),
        Some(DownloadState::Queued) | Some(DownloadState::RemoteQueued { place: None }) => "Queued".into(),
        Some(DownloadState::RemoteQueued { place: Some(p) }) => format!("Queued #{p}"),
        Some(DownloadState::QueueLimited) => "Queue limit".into(),
        Some(DownloadState::Requested) | Some(DownloadState::Connecting) => "Connecting\u{2026}".into(),
        Some(DownloadState::Retrying { .. }) => "Retrying\u{2026}".into(),
        Some(_) => "Waiting\u{2026}".into(),
    }
}

/// The pill of an album row: the latest job of remote folder (user, dir).
pub fn folder_view(jobs: &[Job], user: &str, dir: &str) -> Option<DlView> {
    let k = lime_slsk::client::folder_key(dir);
    let (i, j) = jobs.iter().enumerate().rev().find(|(_, j)| j.user == user && lime_slsk::client::folder_key(&j.remote_dir) == k)?;
    let n = j.files.len();
    let ok = j.completed_count();
    let frac = j.done_bytes() as f32 / j.total().max(1) as f32;
    let v = |kind, frac, text: String, tip: String| Some(DlView { kind, frac, text, tip, job: i, file: None });
    if j.finished() {
        let (good, rej, bad) = (j.ok_count(), j.rejected_count(), j.failed_count());
        return if good == 0 {
            v(DlKind::Failed, 1.0, if rej > 0 { "Rejected".into() } else { "Failed".into() }, j.state_text())
        } else if rej + bad > 0 {
            v(DlKind::Partial, 1.0, format!("{good}/{n} \u{2713}"), j.state_text())
        } else {
            v(DlKind::Done, 1.0, "Downloaded \u{2713}".into(), format!("{}. Click to open the folder.", j.state_text()))
        };
    }
    if j.files_finished() {
        let c = j.checking_count();
        return if c > 0 { v(DlKind::Checking, 1.0, "Checking\u{2026}".into(), j.state_text()) } else { v(DlKind::Checking, 1.0, "Cover\u{2026}".into(), j.state_text()) };
    }
    if j.files.iter().any(|f| matches!(f.state(), Some(DownloadState::Transferring))) || j.done_bytes() > 0 {
        let pct = (frac * 100.0).floor() as u32;
        return v(DlKind::Transfer, frac, format!("{pct}% \u{b7} {ok}/{n}"), j.state_text());
    }
    let first = j.files.iter().find(|f| !f.terminal());
    v(DlKind::Waiting, 0.0, pill_wait_text(first.and_then(|f| f.state())), j.state_text())
}

/// The pill of a file row: the latest job holding (user, remote path).
pub fn file_view(jobs: &[Job], user: &str, path: &str) -> Option<DlView> {
    let (i, k, f) = jobs.iter().enumerate().rev().filter(|(_, j)| j.user == user).find_map(|(i, j)| j.files.iter().position(|f| f.remote.eq_ignore_ascii_case(path)).map(|k| (i, k, &j.files[k])))?;
    let v = |kind, frac, text: String, tip: String| Some(DlView { kind, frac, text, tip, job: i, file: Some(k) });
    let total = f.info.as_ref().and_then(|x| x.size).unwrap_or(f.size).max(1);
    match f.state() {
        Some(DownloadState::Completed) => match &f.check {
            Check::Pending | Check::Running => v(DlKind::Checking, 1.0, "Checking\u{2026}".into(), "Checking the downloaded file\u{2026}".into()),
            Check::Rejected { reason, .. } => v(DlKind::Failed, 1.0, "Rejected".into(), format!("{}: {reason}", f.name())),
            Check::Deleted => v(DlKind::Failed, 1.0, "Deleted".into(), format!("{}: rejected and deleted", f.name())),
            Check::Passed(s) => v(DlKind::Done, 1.0, "Downloaded \u{2713}".into(), format!("{}: {s}", f.name())),
            Check::Kept => v(DlKind::Done, 1.0, "Downloaded \u{2713}".into(), format!("{}: kept", f.name())),
        },
        Some(DownloadState::Failed { reason }) => v(DlKind::Failed, 0.0, "Failed".into(), format!("{}: failed ({reason})", f.name())),
        Some(DownloadState::Cancelled) => v(DlKind::Failed, 0.0, "Cancelled".into(), format!("{}: cancelled", f.name())),
        Some(DownloadState::Transferring) => {
            let frac = f.done() as f32 / total as f32;
            v(DlKind::Transfer, frac, format!("{}%", (frac * 100.0).floor() as u32), f.state_text())
        }
        st => v(DlKind::Waiting, 0.0, pill_wait_text(st), f.state_text()),
    }
}

/// A music file by name (not a sidecar).
pub fn is_audio_name(path: &str) -> bool {
    lime_slsk::cover::classify(path, 1) == lime_slsk::cover::FileClass::Audio
}

/// "Waiting — user's queue limit, 6 files pending" (neutral, not an error).
pub fn waiting_text(n: usize) -> String {
    format!("Waiting: user\u{2019}s queue limit, {n} file{} pending", if n == 1 { "" } else { "s" })
}

/// Apply a client snapshot to every job file with that id (the client
/// returns the same id when a file is queued twice, e.g. once as part of a
/// folder and again on its own). True if anything matched.
pub fn apply_download(jobs: &mut [Job], info: &DownloadInfo, retry_base: Duration) -> bool {
    let mut hit = false;
    for j in jobs.iter_mut() {
        for f in j.files.iter_mut().filter(|f| f.id == Some(info.id)) {
            f.update(info.clone(), retry_base);
            hit = true;
        }
        if let Some(c) = j.cover.as_mut().filter(|c| c.download_id() == Some(info.id)) {
            c.on_download(info);
            hit = true;
        }
    }
    hit
}

/// Live one-line summary of unfinished downloads for the header; `None`
/// once everything finished (so no stale "Downloading …" stays behind).
pub fn activity(jobs: &[Job]) -> Option<String> {
    let active: Vec<&Job> = jobs.iter().filter(|j| !j.finished()).collect();
    match active.as_slice() {
        [] => None,
        [j] => {
            let (ok, n) = (j.completed_count(), j.files.len());
            let w = j.waiting_count();
            Some(if w > 0 && j.speed() <= 1.0 {
                format!("{}: {}", j.name, waiting_text(w))
            } else {
                format!("Downloading {}: {ok} of {n} files", j.name)
            })
        }
        many => {
            let ok: usize = many.iter().map(|j| j.completed_count()).sum();
            let n: usize = many.iter().map(|j| j.files.len()).sum();
            Some(format!("Downloading {} folders: {ok} of {n} files", many.len()))
        }
    }
}

// ------------------------------------------------------------ file rows --

/// One search hit shown as a file (the "Complete albums" chip is off).
#[derive(Debug, Clone)]
pub struct FileHit {
    pub user: String,
    pub file: FileEntry,
    pub free_slot: bool,
    pub avg_speed: u32,
    pub queue_length: u32,
    pub score: f64,
    pub pct: u8,
    /// Matches one of the wanted (missing) tracks.
    pub wanted: bool,
    /// A safe cover candidate of a folder whose songs are listed (shown
    /// right after them with a picture icon and a "Cover" tag).
    pub cover: bool,
}

impl FileHit {
    pub fn key(&self) -> (String, String) {
        (self.user.clone(), self.file.path.clone())
    }
    /// Remote folder of the file.
    pub fn dir(&self) -> &str {
        self.file.dir()
    }
    /// "FLAC 16/44.1", "MP3 320".
    pub fn format(&self) -> String {
        let f = &self.file;
        match (f.bitrate(), f.bit_depth(), f.sample_rate()) {
            (_, Some(b), Some(r)) => format!("{} {b}/{}", f.ext().to_ascii_uppercase(), fmt_rate(r)),
            (Some(br), _, _) if !search::is_lossless_ext(&f.ext()) => format!("{} {br}", f.ext().to_ascii_uppercase()),
            _ => f.ext().to_ascii_uppercase(),
        }
    }
}

/// Flatten grouped results into filtered, scored and sorted audio files.
/// With `covers`, each folder's safe cover candidates
/// ([`lime_slsk::cover::cover_choices`]; unsafe images never) follow the
/// folder's last listed song.
pub fn build_files(cands: Vec<AlbumCandidate>, f: &FilterPrefs, wanted: &[WantedTrack], sort: Sort, covers: bool) -> Vec<FileHit> {
    let flt = to_filter(f);
    let max = max_score(!wanted.is_empty());
    let mut v = Vec::new();
    for c in cands {
        if (flt.free_slot_only && !c.free_slot) || flt.max_queue.is_some_and(|m| c.queue_length > m) {
            continue;
        }
        if covers {
            let hints = super::cover::hints_for(c.folder_name());
            let hints: Vec<&str> = hints.iter().map(String::as_str).collect();
            for file in lime_slsk::cover::cover_choices(&c.files, &c.dir, &hints).candidates {
                v.push(FileHit { user: c.user.clone(), file, free_slot: c.free_slot, avg_speed: c.avg_speed, queue_length: c.queue_length, score: 0.0, pct: 0, wanted: false, cover: true });
            }
        }
        for file in c.files.iter().filter(|x| flt.accepts_file(x)) {
            let mut s = 0.0;
            if c.free_slot {
                s += 30.0;
            }
            if search::is_lossless_ext(&file.ext()) {
                s += 40.0;
                if file.bit_depth().is_some_and(|d| d >= 24) {
                    s += 2.0;
                }
            } else if let Some(b) = file.bitrate() {
                s += b.min(320) as f64 / 32.0;
            }
            s -= c.queue_length.min(100) as f64 * 0.2;
            s += (c.avg_speed as f64 + 1.0).log10() * 3.0;
            let is_wanted = wanted.iter().any(|w| {
                search::title_similarity(&w.title, &file.path) >= 0.8 && match (w.duration_secs, file.duration()) {
                    (Some(a), Some(b)) => a.abs_diff(b) <= 3,
                    _ => true,
                }
            });
            if is_wanted {
                s += 80.0;
            }
            let pct = (s / max * 100.0).round().clamp(0.0, 100.0) as u8;
            v.push(FileHit { user: c.user.clone(), file: file.clone(), free_slot: c.free_slot, avg_speed: c.avg_speed, queue_length: c.queue_length, score: s, pct, wanted: is_wanted, cover: false });
        }
    }
    sort_files(&mut v, sort);
    v
}

/// Sort the songs; each folder's cover rows stay right after the folder's
/// last song (and are dropped when none of its songs is listed).
pub fn sort_files(v: &mut Vec<FileHit>, sort: Sort) {
    let (covers, mut audio): (Vec<FileHit>, Vec<FileHit>) = std::mem::take(v).into_iter().partition(|h| h.cover);
    audio.sort_by(|a, b| {
        let primary = match sort {
            Sort::Score => b.score.total_cmp(&a.score),
            Sort::Speed => b.avg_speed.cmp(&a.avg_speed),
            Sort::Size => b.file.size.cmp(&a.file.size),
        };
        primary.then(b.score.total_cmp(&a.score)).then(a.user.cmp(&b.user)).then(a.file.path.cmp(&b.file.path))
    });
    let folder = |h: &FileHit| (h.user.clone(), h.dir().to_string());
    let mut last: std::collections::HashMap<(String, String), usize> = std::collections::HashMap::new();
    for (i, h) in audio.iter().enumerate() {
        last.insert(folder(h), i);
    }
    for (i, h) in audio.into_iter().enumerate() {
        let k = folder(&h);
        v.push(h);
        if last.get(&k) == Some(&i) {
            v.extend(covers.iter().filter(|c| folder(c) == k).cloned());
        }
    }
}

/// Remote path of a candidate's file → path relative to its folder.
pub fn file_title(f: &FileEntry) -> String {
    let name = f.file_name();
    match name.rfind('.') {
        Some(i) if i > 0 => name[..i].to_string(),
        _ => name.to_string(),
    }
}

pub fn fmt_size(b: u64) -> String {
    let b = b as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else {
        format!("{b} B")
    }
}

pub fn fmt_speed(bps: u64) -> String {
    if bps == 0 {
        return "-".into();
    }
    format!("{}/s", fmt_size(bps))
}

pub fn fmt_eta(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

pub fn fmt_len(secs: u32) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// "1 file" / "9 files".
pub fn files_n(n: usize) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

/// A bracket group's text is release noise (year, format, source), not
/// part of the album title: "2024", "FLAC", "24-96", "WEB", "320".
fn is_noise(group: &str) -> bool {
    const WORDS: &[&str] = &[
        "flac", "mp3", "aac", "alac", "ogg", "opus", "wav", "ape", "wv", "m4a", "kbps", "khz", "v0", "v2", "320", "web", "webflac", "cd", "cdrip", "vinyl", "hires", "lossless", "bit", "16bit", "24bit", "remaster", "remastered",
    ];
    let g = group.trim().to_lowercase();
    if g.is_empty() {
        return true;
    }
    let tokens: Vec<&str> = g.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).collect();
    // Years and numeric pairs: "2024", "1999-2003", "24-96", "16 44".
    if tokens.iter().all(|t| t.chars().all(|c| c.is_ascii_digit())) {
        return true;
    }
    g.contains("hi-res") || tokens.iter().any(|t| WORDS.contains(t) || (t.ends_with("bit") && t[..t.len() - 3].chars().all(|c| c.is_ascii_digit())))
}

/// Album name from a downloaded folder's name: bracketed year / format /
/// source noise dropped and "Artist - Album" split.
/// "Ken Carson - A Great Chaos (Deluxe) (2024) [FLAC] {x}" →
/// (Some("Ken Carson"), "A Great Chaos (Deluxe)").
pub fn album_from_folder(name: &str) -> (Option<String>, String) {
    let mut out = String::new();
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        let close = match c {
            '[' => Some(']'),
            '{' => Some('}'),
            '(' => Some(')'),
            _ => None,
        };
        let Some(close) = close else {
            out.push(c);
            continue;
        };
        let mut inner = String::new();
        let mut closed = false;
        for d in chars.by_ref() {
            if d == close {
                closed = true;
                break;
            }
            inner.push(d);
        }
        // Square and curly groups are always tags; round ones only when
        // they hold noise ("(Deluxe)" stays).
        if c == '(' && closed && !is_noise(&inner) {
            out.push('(');
            out.push_str(&inner);
            out.push(')');
        }
    }
    let mut s = if out.contains(' ') { out } else { out.replace('_', " ") };
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let trim = |t: &str| t.trim_matches(|c: char| c.is_whitespace() || "-_.\u{2013}\u{2014}".contains(c)).to_string();
    s = trim(&s);
    // "2024 - Album".
    if s.len() > 5 && s[..4].chars().all(|c| c.is_ascii_digit()) && s[4..].trim_start().starts_with('-') {
        s = trim(&s[4..]);
    }
    let split = [" - ", " \u{2013} ", " \u{2014} "].iter().filter_map(|sep| s.find(sep).map(|i| (i, sep.len()))).min();
    let (artist, album) = match split {
        Some((i, n)) => {
            let (a, b) = (trim(&s[..i]), trim(&s[i + n..]));
            if a.is_empty() || b.is_empty() {
                (None, s.clone())
            } else {
                (Some(a), b)
            }
        }
        None => (None, s.clone()),
    };
    if album.is_empty() {
        return (None, name.trim().to_string());
    }
    (artist, album)
}

/// A passed check's summary as list columns: ("FLAC 24/44.1", "2:21",
/// notes). "MD5 OK" and "re-encoded" are what every passed file has, so
/// they are not repeated per row.
pub fn check_columns(summary: &str) -> (String, String, String) {
    let parts: Vec<&str> = summary.split(" \u{b7} ").map(str::trim).filter(|p| !p.is_empty()).collect();
    let Some(first) = parts.first() else { return Default::default() };
    let mut notes = Vec::new();
    // "PNG content (named .jpg)": the real type, the name as a note.
    let mut fmt = match first.split_once(" content (") {
        Some((kind, rest)) => {
            notes.push(rest.trim_end_matches(')'));
            kind.to_string()
        }
        None => compact_format(first),
    };
    let mut len = String::new();
    for p in &parts[1..] {
        let is_len = len.is_empty() && p.contains(':') && p.chars().all(|c| c.is_ascii_digit() || c == ':');
        if is_len {
            len = p.to_string();
        } else if p.contains('\u{d7}') && !fmt.contains('\u{d7}') {
            fmt = format!("{fmt} {p}");
        } else if *p != "MD5 OK" && *p != "re-encoded" {
            notes.push(*p);
        }
    }
    (fmt, len, notes.join(" \u{b7} "))
}

/// "FLAC 24-bit / 44.1 kHz" → "FLAC 24/44.1"; "320 kbps MP3" → "MP3 320".
fn compact_format(s: &str) -> String {
    if let Some((l, r)) = s.split_once(" / ") {
        if let (Some(l), Some(r)) = (l.strip_suffix("-bit"), r.strip_suffix(" kHz")) {
            return format!("{l}/{r}");
        }
    }
    if let Some((rate, codec)) = s.split_once(" kbps ") {
        if rate.chars().all(|c| c.is_ascii_digit()) && !codec.is_empty() {
            return format!("{codec} {rate}");
        }
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lime_slsk::model::attr;

    fn file(path: &str, size: u64, attrs: &[(u32, u32)]) -> FileEntry {
        FileEntry { path: path.into(), size, extension: String::new(), attrs: attrs.to_vec() }
    }

    fn cand(user: &str, dir: &str, files: Vec<FileEntry>, free: bool, speed: u32, queue: u32) -> AlbumCandidate {
        AlbumCandidate { user: user.into(), dir: dir.into(), files, free_slot: free, avg_speed: speed, queue_length: queue }
    }

    fn flac_album(user: &str, n: u32, free: bool) -> AlbumCandidate {
        let files = (1..=n).map(|i| file(&format!("M\\A\\Album\\{i:02} - Song {i}.flac"), 20_000_000, &[(attr::DURATION, 200), (attr::SAMPLE_RATE, 44_100), (attr::BIT_DEPTH, 16)])).collect();
        cand(user, "M\\A\\Album", files, free, 2_000_000, 0)
    }

    #[test]
    fn album_names_from_folders() {
        let a = |n: &str| album_from_folder(n);
        assert_eq!(a("Ken Carson - A Great Chaos (Deluxe) (2024) [FLAC] {WEB 24-44}"), (Some("Ken Carson".into()), "A Great Chaos (Deluxe)".into()));
        assert_eq!(a("Quiet Harbour (2019) [FLAC]"), (None, "Quiet Harbour".into()));
        assert_eq!(a("2001 - Mezzanine"), (None, "Mezzanine".into()));
        assert_eq!(a("Massive Attack \u{2013} Mezzanine (Remastered 2019) (24bit)"), (Some("Massive Attack".into()), "Mezzanine".into()));
        assert_eq!(a("Some_Album_Name"), (None, "Some Album Name".into()));
        assert_eq!(a("[FLAC]"), (None, "[FLAC]".into()));
        assert_eq!(a("Album (Live at Wembley) (Hi-Res)"), (None, "Album (Live at Wembley)".into()));
        assert_eq!(files_n(1), "1 file");
        assert_eq!(files_n(9), "9 files");
    }

    #[test]
    fn check_summary_columns() {
        let c = |s: &str| check_columns(s);
        assert_eq!(c("FLAC 24-bit / 44.1 kHz \u{b7} 2:21"), ("FLAC 24/44.1".into(), "2:21".into(), String::new()));
        assert_eq!(c("FLAC 16-bit / 44.1 kHz \u{b7} 0:18 \u{b7} MD5 OK"), ("FLAC 16/44.1".into(), "0:18".into(), String::new()));
        assert_eq!(c("320 kbps MP3 \u{b7} 3:12"), ("MP3 320".into(), "3:12".into(), String::new()));
        assert_eq!(c("JPEG \u{b7} 600 \u{d7} 600 \u{b7} re-encoded"), ("JPEG 600 \u{d7} 600".into(), String::new(), String::new()));
        assert_eq!(c("PNG content (named .jpg) \u{b7} 500 \u{d7} 500 \u{b7} re-encoded \u{b7} saved as cover.png"), ("PNG 500 \u{d7} 500".into(), String::new(), "named .jpg \u{b7} saved as cover.png".into()));
        assert_eq!(c(""), Default::default());
    }

    #[test]
    fn summary_and_complete() {
        let c = flac_album("u", 5, true);
        assert_eq!(format_summary(&c), "FLAC 16/44.1");
        assert!(looks_complete(&c));
        let mut gap = c.clone();
        gap.files.remove(2);
        assert!(!looks_complete(&gap));
        let mp3 = cand("v", "x", vec![file("x\\01 a.mp3", 5, &[(attr::BITRATE, 320)]), file("x\\02 b.mp3", 5, &[(attr::BITRATE, 256)])], true, 0, 0);
        assert_eq!(format_summary(&mp3), "MP3 256");
        assert_eq!(track_no("1-04 Song.flac"), Some(4));
        assert_eq!(track_no("104 Song.flac"), Some(4));
        assert_eq!(track_no("Song.flac"), None);
    }

    #[test]
    fn build_filters_scores_sorts() {
        let good = flac_album("good", 6, true);
        let mut slow = flac_album("slow", 6, false);
        slow.avg_speed = 1000;
        slow.queue_length = 40;
        let mp3 = cand("mp3", "Music\\Album", (1..=6).map(|i| file(&format!("Music\\Album\\{i:02} Song {i}.mp3"), 8_000_000, &[(attr::BITRATE, 320)])).collect(), true, 9_000_000, 0);
        let all = vec![slow.clone(), mp3.clone(), good.clone()];
        let v = build(all.clone(), &FilterPrefs::default(), &[], Sort::Score);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].c.user, "good");
        assert!(v[0].pct > v[2].pct && v[0].pct <= 100);
        let v = build(all.clone(), &FilterPrefs { lossless: true, free_slot: true, ..Default::default() }, &[], Sort::Score);
        assert_eq!(v.iter().map(|c| c.c.user.as_str()).collect::<Vec<_>>(), vec!["good"]);
        let v = build(all.clone(), &FilterPrefs::default(), &[], Sort::Speed);
        assert_eq!(v[0].c.user, "mp3");
        // Wanted tracklist: a folder missing the wanted song drops with "complete".
        let wanted = vec![WantedTrack { title: "Song 6".into(), duration_secs: Some(200) }];
        let mut partial = good.clone();
        partial.user = "partial".into();
        partial.files.truncate(5);
        let v = build(vec![partial, good], &FilterPrefs { complete: true, ..Default::default() }, &wanted, Sort::Score);
        assert_eq!(v.len(), 1);
        assert!(v[0].tl.as_ref().unwrap().is_complete());
    }

    #[test]
    fn job_progress_and_states() {
        let mut j = Job::new("Album".into(), "u".into(), PathBuf::from("x"), vec![JobFile::new("d\\01 a.flac".into(), 100, Some(1)), JobFile::new("d\\02 b.flac".into(), 300, Some(2))]);
        j.files.iter_mut().for_each(|f| f.check = Check::Passed(String::new()));
        let info = |id, done, state| DownloadInfo { id, user: "u".into(), remote_path: String::new(), size: None, bytes_done: done, local_path: None, state, attempts: 1 };
        j.files[0].update(info(1, 100, DownloadState::Completed), Duration::from_secs(10));
        j.files[1].update(info(2, 0, DownloadState::RemoteQueued { place: Some(4) }), Duration::from_secs(10));
        assert_eq!(j.done_bytes(), 100);
        assert_eq!(j.total(), 400);
        assert!(!j.finished());
        assert_eq!(j.files[1].state_text(), "Queued by user (place 4)");
        j.files[1].update(info(2, 0, DownloadState::Retrying { reason: "peer offline".into() }), Duration::from_secs(10));
        let t = j.files[1].state_text();
        assert!(t.starts_with("Retrying in ") && t.ends_with("(peer offline)"), "{t}");
        j.files[1].update(info(2, 0, DownloadState::Failed { reason: "File not shared".into() }), Duration::from_secs(10));
        assert!(j.finished());
        assert_eq!(j.state_text(), "1 of 2 files downloaded, 1 failed or cancelled");
        assert_eq!(fmt_eta(3725), "1:02:05");
        assert_eq!(fmt_size(1_500_000), "1.5 MB");
    }

    fn dl(id: u64, done: u64, state: DownloadState) -> DownloadInfo {
        DownloadInfo { id, user: "u".into(), remote_path: String::new(), size: Some(100), bytes_done: done, local_path: None, state, attempts: 0 }
    }

    fn job(name: &str, ids: &[u64]) -> Job {
        let mut j = Job::new(name.into(), "u".into(), PathBuf::from("x"), ids.iter().map(|i| JobFile::new(format!("d\\{i:02} t.flac"), 100, Some(*i))).collect());
        // These tests are about transfers: the files' checks are done.
        j.files.iter_mut().for_each(|f| f.check = Check::Passed(String::new()));
        j
    }

    /// The in-place pill follows the same job state as Transfers.
    #[test]
    fn download_pill_states() {
        let rb = Duration::from_secs(10);
        let mut jobs = vec![Job::new("Album".into(), "u".into(), PathBuf::from("x"), (1..=4).map(|i| JobFile::new(format!("M\\Album\\{i:02} t.flac"), 100, Some(i))).collect())];
        jobs[0].remote_dir = "M\\Album".into();
        assert!(folder_view(&jobs, "other", "M\\Album").is_none());
        let v = folder_view(&jobs, "u", "m\\album\\").unwrap();
        assert_eq!((v.kind, v.text.as_str()), (DlKind::Waiting, "Waiting\u{2026}"));
        apply_download(&mut jobs, &dl(1, 0, DownloadState::RemoteQueued { place: Some(4) }), rb);
        assert_eq!(folder_view(&jobs, "u", "M\\Album").unwrap().text, "Queued #4");
        assert_eq!(file_view(&jobs, "u", "M\\Album\\01 t.flac").unwrap().text, "Queued #4");
        apply_download(&mut jobs, &dl(1, 100, DownloadState::Completed), rb);
        apply_download(&mut jobs, &dl(2, 50, DownloadState::Transferring), rb);
        let v = folder_view(&jobs, "u", "M\\Album").unwrap();
        assert_eq!((v.kind, v.text.as_str()), (DlKind::Transfer, "37% \u{b7} 1/4"));
        assert_eq!(file_view(&jobs, "u", "M\\Album\\02 t.flac").unwrap().text, "50%");
        assert_eq!(file_view(&jobs, "u", "M\\Album\\01 t.flac").unwrap().kind, DlKind::Checking);
        for id in 2..=4 {
            apply_download(&mut jobs, &dl(id, 100, DownloadState::Completed), rb);
        }
        let v = folder_view(&jobs, "u", "M\\Album").unwrap();
        assert_eq!((v.kind, v.text.as_str()), (DlKind::Checking, "Checking\u{2026}"));
        assert!(v.animated() && v.active());
        for f in &mut jobs[0].files {
            f.check = Check::Passed("FLAC".into());
        }
        jobs[0].files[1].check = Check::Rejected { problem: lime_slsk::verify::Problem::Disguised, reason: "rejected. The content is MP3.".into(), short: "MP3 content, not lossless".into(), details: String::new(), held: None };
        let v = folder_view(&jobs, "u", "M\\Album").unwrap();
        assert_eq!((v.kind, v.text.as_str()), (DlKind::Partial, "3/4 \u{2713}"));
        assert!(v.tip.contains("1 rejected (02 t.flac: MP3 content, not lossless)"), "{}", v.tip);
        let f = file_view(&jobs, "u", "M\\Album\\02 t.flac").unwrap();
        assert_eq!((f.kind, f.text.as_str(), f.tip.as_str()), (DlKind::Failed, "Rejected", "02 t.flac: rejected. The content is MP3."));
        jobs[0].files[1].check = Check::Kept;
        let v = folder_view(&jobs, "u", "M\\Album").unwrap();
        assert_eq!((v.kind, v.text.as_str()), (DlKind::Done, "Downloaded \u{2713}"));
        assert!(!v.active());
        assert_eq!(pill_wait_text(Some(&DownloadState::QueueLimited)), "Queue limit");
        assert_eq!(pill_wait_text(Some(&DownloadState::Connecting)), "Connecting\u{2026}");
    }

    /// A job finishes only after every downloaded file was checked; the
    /// summary counts rejected files.
    #[test]
    fn job_waits_for_checks_and_counts_rejections() {
        let rb = Duration::from_secs(10);
        let mut jobs = vec![Job::new("Album".into(), "u".into(), PathBuf::from("x"), (1..=3).map(|i| JobFile::new(format!("d\\{i:02} t.flac"), 100, Some(i))).chain([JobFile::new("d\\notes.txt".into(), 10, Some(9))]).collect())];
        for id in [1, 2, 3, 9] {
            apply_download(&mut jobs, &dl(id, 100, DownloadState::Completed), rb);
        }
        assert!(jobs[0].files_finished() && !jobs[0].finished());
        assert_eq!(jobs[0].state_text(), "4 of 4 files \u{b7} checking 4 files\u{2026}");
        assert_eq!(jobs[0].files[0].state_text(), "Checking\u{2026}");
        assert!(activity(&jobs).is_some(), "still busy while checking");
        let rej = |reason: &str| Check::Rejected { problem: lime_slsk::verify::Problem::Disguised, reason: reason.into(), short: "MP3 content, not lossless".into(), details: String::new(), held: None };
        jobs[0].files[0].check = Check::Passed("FLAC".into());
        jobs[0].files[1].check = rej("rejected. The content is MP3 with a .flac name.");
        jobs[0].files[2].check = Check::Passed("FLAC".into());
        assert!(!jobs[0].finished());
        jobs[0].files[3].check = Check::Passed("text".into());
        assert!(jobs[0].finished());
        assert_eq!(jobs[0].state_text(), "2 of 3 tracks verified \u{b7} 1 rejected (02 t.flac: MP3 content, not lossless)");
        assert_eq!((jobs[0].ok_count(), jobs[0].rejected_count()), (3, 1));
        assert_eq!(jobs[0].files[1].state_text(), "Rejected: MP3 content, not lossless");
        // "Keep anyway" counts it as fine again.
        jobs[0].files[1].check = Check::Kept;
        assert_eq!(jobs[0].state_text(), "Completed: 4 files");
        assert!(is_audio_name("x\\a.flac") && !is_audio_name("x\\a.cue"));
    }

    /// A job with folder pictures counts them: "12 tracks verified · 4
    /// images · 1 rejected (…)".
    #[test]
    fn summary_counts_pictures() {
        let rb = Duration::from_secs(10);
        let img = |name: &str, id: u64| {
            let mut f = JobFile::new(format!("d\\{name}"), 10, Some(id));
            f.image = Some(ImageFile { dl_dir: PathBuf::from("q"), sub: PathBuf::new(), clean: None });
            f
        };
        let mut files: Vec<JobFile> = (1..=12).map(|i| JobFile::new(format!("d\\{i:02} t.flac"), 100, Some(i))).collect();
        files.extend([img("front.jpg", 20), img("back.jpg", 21), img("inlay.jpg", 22), img("disc.png", 23), img("art.jpg", 24)]);
        let mut jobs = vec![Job::new("Album".into(), "u".into(), PathBuf::from("x"), files)];
        for id in (1..=12).chain(20..=24) {
            apply_download(&mut jobs, &dl(id, 100, DownloadState::Completed), rb);
        }
        for f in &mut jobs[0].files {
            f.check = Check::Passed("ok".into());
        }
        jobs[0].files[16].check = Check::Rejected { problem: lime_slsk::verify::Problem::NotImage, reason: "rejected. The content is a ZIP archive.".into(), short: "ZIP archive, not a picture".into(), details: String::new(), held: None };
        assert!(jobs[0].finished());
        assert_eq!(jobs[0].state_text(), "12 tracks verified \u{b7} 4 images \u{b7} 1 rejected (art.jpg: ZIP archive, not a picture)");
        jobs[0].files[0].check = Check::Rejected { problem: lime_slsk::verify::Problem::Disguised, reason: String::new(), short: "MP3".into(), details: String::new(), held: None };
        assert_eq!(jobs[0].state_text(), "11 of 12 tracks verified \u{b7} 4 images \u{b7} 2 rejected");
    }

    /// Every indicator (job line, header activity) follows the files to
    /// their final state; nothing says "Downloading" afterwards.
    #[test]
    fn indicators_follow_downloads_to_the_end() {
        let rb = Duration::from_secs(10);
        // The same file queued twice (folder + single file) shares one id.
        let mut jobs = vec![job("Album", &[1, 2, 3]), job("Single", &[2])];
        assert_eq!(activity(&jobs).as_deref(), Some("Downloading 2 folders: 0 of 4 files"));
        for id in 1..=3 {
            assert!(apply_download(&mut jobs, &dl(id, 0, DownloadState::Queued), rb));
        }
        // The user's queue limit: neutral waiting text, not an error.
        apply_download(&mut jobs, &dl(1, 0, DownloadState::Transferring), rb);
        apply_download(&mut jobs, &dl(2, 0, DownloadState::RemoteQueued { place: None }), rb);
        apply_download(&mut jobs, &dl(3, 0, DownloadState::QueueLimited), rb);
        assert_eq!(jobs[0].waiting_count(), 1);
        assert!(jobs[0].state_text().contains("Waiting: user\u{2019}s queue limit, 1 file pending"), "{}", jobs[0].state_text());
        assert_eq!(jobs[0].files[2].state_text(), "Waiting: user\u{2019}s queue limit");
        // Everything completes (events may arrive in any order).
        for id in [3, 1, 2] {
            apply_download(&mut jobs, &dl(id, 100, DownloadState::Completed), rb);
        }
        assert!(jobs.iter().all(|j| j.finished()));
        assert!(jobs[1].files[0].completed(), "the duplicate job got the completion too");
        assert_eq!(jobs[0].state_text(), "Completed: 3 files");
        assert_eq!(jobs[0].done_bytes(), jobs[0].total());
        assert_eq!(activity(&jobs), None);
        // Cancelled / failed are final too.
        let mut jobs = vec![job("B", &[7, 8])];
        apply_download(&mut jobs, &dl(7, 0, DownloadState::Cancelled), rb);
        assert!(activity(&jobs).is_some());
        apply_download(&mut jobs, &dl(8, 0, DownloadState::Failed { reason: "x".into() }), rb);
        assert_eq!(activity(&jobs), None);
        assert_eq!(jobs[0].state_text(), "0 of 2 files downloaded, 2 failed or cancelled");
        // Unknown ids are ignored.
        assert!(!apply_download(&mut jobs, &dl(99, 0, DownloadState::Completed), rb));
    }

    /// A job is only finished (and delivered) once its cover settled.
    #[test]
    fn job_waits_for_its_cover() {
        let rb = Duration::from_secs(10);
        let mut jobs = vec![job("Album", &[1])];
        let t = super::super::cover::CoverTask::new("u", "d", vec![], PathBuf::from("x"), PathBuf::from("q"), false);
        jobs[0].cover = Some(t);
        apply_download(&mut jobs, &dl(1, 100, DownloadState::Completed), rb);
        assert!(jobs[0].files_finished() && !jobs[0].finished());
        assert_eq!(jobs[0].state_text(), "1 of 1 files \u{b7} fetching the album cover");
        assert_eq!(jobs[0].cover_text().as_deref(), Some("cover: waiting for the album"));
        jobs[0].cover.as_mut().unwrap().phase = super::super::cover::Phase::Done(super::super::cover::Source::Embedded);
        assert!(jobs[0].finished());
        assert_eq!(jobs[0].cover_text().as_deref(), Some("cover: embedded"));
        assert_eq!(activity(&jobs), None);
    }

    #[test]
    fn files_view_filters_scores_sorts() {
        let good = flac_album("good", 3, true);
        let mut slow = flac_album("slow", 2, false);
        slow.avg_speed = 10;
        slow.queue_length = 50;
        let mp3 = cand("mp3", "M\\X", vec![file("M\\X\\01 Song 1.mp3", 9_000_000, &[(attr::BITRATE, 128)]), file("M\\X\\cover.jpg", 10, &[])], true, 9_000_000, 0);
        let all = vec![slow, mp3, good];
        let v = build_files(all.clone(), &FilterPrefs::default(), &[], Sort::Score, false);
        // Audio files only (no cover art), best first.
        assert_eq!(v.len(), 6);
        assert_eq!(v[0].user, "good");
        assert_eq!(v[0].format(), "FLAC 16/44.1");
        assert_eq!(v.last().unwrap().user, "slow");
        let v = build_files(all.clone(), &FilterPrefs { lossless: true, free_slot: true, ..Default::default() }, &[], Sort::Score, false);
        assert!(v.iter().all(|h| h.user == "good"));
        let v = build_files(all.clone(), &FilterPrefs { min_bitrate: 192, ..Default::default() }, &[], Sort::Size, false);
        assert!(v.iter().all(|h| h.user != "mp3"));
        // A wanted track floats to the top and is marked.
        let wanted = vec![WantedTrack { title: "Song 2".into(), duration_secs: Some(200) }];
        let v = build_files(all, &FilterPrefs::default(), &wanted, Sort::Score, false);
        assert!(v[0].wanted && v[0].file.path.contains("Song 2"));
        assert_eq!(v.iter().filter(|h| h.wanted).count(), 2);
    }

    /// Files view cover rows: only safe candidates, right after their
    /// folder's last song, kept there by re-sorting; never for folders
    /// whose songs are all filtered out; unsafe names never listed.
    #[test]
    fn files_view_cover_rows() {
        let mut good = flac_album("good", 3, true);
        for (n, size) in [("cover.jpg", 300_000u64), ("back.png", 200_000), ("cover.jpg.exe", 900), ("front.exe.jpg", 900), ("con.jpg", 900), ("cover\u{202E}gpj.exe", 900), ("scan.gif", 900), ("huge.jpg", 30 << 20)] {
            good.files.push(file(&format!("M\\A\\Album\\{n}"), size, &[]));
        }
        let mp3 = cand("mp3", "M\\X", vec![file("M\\X\\01 Song 1.mp3", 9_000_000, &[(attr::BITRATE, 128)]), file("M\\X\\folder.jpg", 10, &[])], true, 9_000_000, 0);
        let all = vec![mp3, good];
        let v = build_files(all.clone(), &FilterPrefs::default(), &[], Sort::Score, true);
        let rows: Vec<(&str, &str, bool)> = v.iter().map(|h| (h.user.as_str(), h.file.file_name(), h.cover)).collect();
        assert_eq!(
            rows,
            [
                ("good", "01 - Song 1.flac", false),
                ("good", "02 - Song 2.flac", false),
                ("good", "03 - Song 3.flac", false),
                ("good", "cover.jpg", true),
                ("good", "back.png", true),
                ("mp3", "01 Song 1.mp3", false),
                ("mp3", "folder.jpg", true),
            ]
        );
        for h in &v {
            assert!(!h.cover || lime_slsk::cover::is_cover_candidate(&h.file.path, h.file.size), "{}", h.file.path);
        }
        // Re-sorting keeps them attached.
        let mut v2 = v.clone();
        sort_files(&mut v2, Sort::Speed);
        assert_eq!(v2.iter().map(|h| (h.file.file_name(), h.cover)).collect::<Vec<_>>()[1], ("folder.jpg", true));
        assert_eq!(v2.len(), v.len());
        // No songs listed for a folder: no cover rows either.
        let v = build_files(all.clone(), &FilterPrefs { lossless: true, ..Default::default() }, &[], Sort::Score, true);
        assert!(v.iter().all(|h| h.user == "good"));
        // Covers off ("Never"): none.
        assert!(build_files(all, &FilterPrefs::default(), &[], Sort::Score, false).iter().all(|h| !h.cover));
    }
}
