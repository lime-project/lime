//! Downloads and uploads: queue bookkeeping, `F` connection handling,
//! partial-file resume, completion verification, retry/back-off and the
//! upload rate limiter.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::engine::{Inner, Purpose};
use super::{DownloadInfo, DownloadState, Event, UploadInfo, UploadState};
use crate::model::{base_name, ConnType, Direction};
use crate::proto::peer::{encode_file_offset, encode_file_transfer_init, reason};
use crate::proto::server::md5_hex;
use crate::proto::{PeerMessage, ToServer};

const PROGRESS_EVERY: Duration = Duration::from_millis(250);
const AWAIT_FILE_CONN: Duration = Duration::from_secs(60);
const REQUEST_GRACE: Duration = Duration::from_secs(60);
const UPLOAD_ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(600);
/// Socket reads of a download (bulk data: big reads, few syscalls).
const RECV_CHUNK: usize = 256 * 1024;
/// File writes of a download are batched to this size (no per-chunk flush).
const WRITE_BUF: usize = 1024 * 1024;
/// A user's request window grows up to this while they never limit us.
const WINDOW_MAX_FILES: usize = 24;
const WINDOW_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub(crate) struct Download {
    pub info: DownloadInfo,
    pub dest_dir: PathBuf,
    pub transfer_token: Option<u32>,
    pub next_attempt: Option<Instant>,
    pub since: Instant,
    pub last_queue_poll: Instant,
    pub abort: Option<TcpStream>,
    pub delete_part: bool,
}

/// How much we have requested from one user at once. Like other
/// well-behaved clients we keep our own queue per user and only ask for a
/// few files at a time; a "Too many files" / "Too many megabytes" answer
/// shrinks the window for the rest of the session instead of failing.
#[derive(Debug, Clone)]
pub(crate) struct UserWindow {
    pub max_files: usize,
    pub max_bytes: u64,
    /// The user rejected a request for queue size this session.
    pub limited: bool,
    /// Don't request anything from this user before this instant (set when
    /// even a single outstanding file was rejected).
    pub hold_until: Option<Instant>,
    /// Consecutive rejections with nothing else outstanding (back-off).
    pub holds: u32,
    /// Last sign of progress from this user (accepted, transferring,
    /// completed, queue place).
    pub last_progress: Instant,
}

impl UserWindow {
    pub fn new(files: usize, bytes: u64) -> Self {
        Self {
            max_files: files.max(1),
            max_bytes: bytes.max(1),
            limited: false,
            hold_until: None,
            holds: 0,
            last_progress: Instant::now(),
        }
    }

    /// The user accepted / started / finished a file: while they have never
    /// limited us, ask for more at once (the uploader decides how many run
    /// in parallel; having the next files already queued there avoids a
    /// round trip between files).
    pub fn grow(&mut self) {
        if self.limited {
            return;
        }
        self.max_files = (self.max_files + 2).min(WINDOW_MAX_FILES).max(self.max_files);
        self.max_bytes = self
            .max_bytes
            .saturating_add(200 * 1024 * 1024)
            .min(WINDOW_MAX_BYTES)
            .max(self.max_bytes);
    }

    /// May a file of `size` bytes be requested with `files`/`bytes` already
    /// outstanding? One file is always allowed (unless on hold).
    pub fn admits(&self, files: usize, bytes: u64, size: u64, now: Instant) -> bool {
        if self.hold_until.is_some_and(|t| t > now) {
            return false;
        }
        files == 0 || (files < self.max_files && bytes.saturating_add(size) <= self.max_bytes)
    }

    /// Shrink after a queue-size rejection. `files`/`bytes` = what the user
    /// still has outstanding from us besides the rejected file.
    pub fn shrink(&mut self, too_many_files: bool, files: usize, bytes: u64, base: Duration) {
        self.limited = true;
        if files == 0 {
            // Even one file is too much right now (the user may still count
            // files that just finished): wait a while, growing.
            let exp = 1u32 << self.holds.min(6);
            let delay = base.saturating_mul(exp).min(MAX_BACKOFF);
            self.hold_until = Some(Instant::now() + delay);
            self.holds += 1;
            self.max_files = 1;
            return;
        }
        self.holds = 0;
        if too_many_files {
            self.max_files = self.max_files.min(files).max(1);
        } else {
            self.max_bytes = self.max_bytes.min(bytes).max(1);
        }
    }
}

pub(crate) struct Upload {
    pub info: UploadInfo,
    pub transfer_token: Option<u32>,
    pub since: Instant,
    pub abort: Option<TcpStream>,
}

/// Token-bucket limiter shared by all uploads.
pub(crate) struct RateLimiter {
    state: Mutex<(Instant, f64)>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            state: Mutex::new((Instant::now(), 0.0)),
        }
    }

    pub fn reset(&self) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = (Instant::now(), 0.0);
    }

    /// Block until `n` bytes may be sent at `rate` bytes/s (0 = unlimited).
    pub fn acquire(&self, n: usize, rate: u64) {
        if rate == 0 {
            return;
        }
        let wait = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let elapsed = now.duration_since(s.0).as_secs_f64();
            s.0 = now;
            s.1 = (s.1 + elapsed * rate as f64).min(rate as f64);
            s.1 -= n as f64;
            if s.1 < 0.0 {
                Duration::from_secs_f64(-s.1 / rate as f64)
            } else {
                Duration::ZERO
            }
        };
        if !wait.is_zero() {
            thread::sleep(wait);
        }
    }
}

pub use crate::cover::sanitize_component;

/// Largest size we accept for a file of this name, whatever the listing or
/// the uploader says: pictures (at most 50 MiB) and text sidecars are bounded by rule
/// (see [`crate::cover`]); audio and anything else is bounded only by the
/// listing and free disk space.
pub fn max_size_for(remote_path: &str) -> Option<u64> {
    let name = base_name(remote_path);
    let ext = name
        .rfind('.')
        .map(|i| name[i + 1..].to_ascii_lowercase())
        .unwrap_or_default();
    if crate::cover::FOLDER_IMAGE_EXTS.contains(&ext.as_str()) {
        Some(crate::cover::MAX_IMAGE_BYTES)
    } else if crate::cover::SIDECAR_EXTS.contains(&ext.as_str()) {
        Some(crate::cover::MAX_SIDECAR_BYTES)
    } else {
        None
    }
}

/// Decide the size of an incoming upload. `expected` comes from the search
/// result / folder listing we queued; `announced` from the uploader's
/// `TransferRequest`. The uploader never gets to raise the size: a
/// different announced size is refused, and per-type caps always apply.
pub(crate) fn transfer_size(
    remote_path: &str,
    expected: Option<u64>,
    announced: Option<u64>,
) -> Result<u64, String> {
    let size = match (expected, announced) {
        (Some(e), Some(a)) if a != e => {
            return Err(format!(
                "peer announced {a} bytes, listing said {e}"
            ))
        }
        (Some(e), _) => e,
        (None, Some(a)) => a,
        (None, None) => return Err("unknown file size".into()),
    };
    if let Some(cap) = max_size_for(remote_path) {
        if size > cap {
            return Err(format!("{size} bytes exceeds the {cap}-byte limit for this file type"));
        }
    }
    Ok(size)
}

/// Free bytes on the volume holding `dir` (`None` if unknown).
#[cfg(windows)]
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut avail = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call; the out
    // pointers are valid or null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut())
    };
    (ok != 0).then_some(avail)
}

#[cfg(not(windows))]
pub(crate) fn free_space(_dir: &Path) -> Option<u64> {
    None
}

/// Space kept free on the download volume.
const DISK_RESERVE: u64 = 256 * 1024 * 1024;
/// Re-check free space this often while writing.
const DISK_CHECK_EVERY: u64 = 256 * 1024 * 1024;

fn ensure_space(dir: &Path, need: u64) -> io::Result<()> {
    if let Some(free) = free_space(dir) {
        if free < need.saturating_add(DISK_RESERVE) {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                format!("not enough disk space ({free} bytes free, {need} needed)"),
            ));
        }
    }
    Ok(())
}

/// `p`, or `stem (n).ext` if `p` exists.
pub fn unique_path(p: &Path) -> PathBuf {
    if !p.exists() {
        return p.to_path_buf();
    }
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = p.extension().map(|s| s.to_string_lossy().into_owned());
    for n in 1.. {
        let name = match &ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let cand = p.with_file_name(name);
        if !cand.exists() {
            return cand;
        }
    }
    unreachable!()
}

/// Deterministic `.part` file name so downloads resume across sessions.
pub(crate) fn part_path(incomplete: &Path, user: &str, remote: &str) -> PathBuf {
    let h = md5_hex(format!("{user}\0{remote}").as_bytes());
    incomplete.join(format!(
        "{}.{}.part",
        sanitize_component(base_name(remote)),
        &h[..10]
    ))
}

fn retryable(reason_str: &str) -> bool {
    matches!(
        reason_str,
        reason::PENDING_SHUTDOWN | reason::FILE_READ_ERROR
    )
}

/// The user's per-user queue limit, not an error.
fn queue_limit(reason_str: &str) -> bool {
    reason_str.eq_ignore_ascii_case(reason::TOO_MANY_FILES)
        || reason_str.eq_ignore_ascii_case(reason::TOO_MANY_MEGABYTES)
}

/// Requested from the user and not finished: counts against its window.
fn outstanding(st: &DownloadState) -> bool {
    st.is_active()
}

fn shutdown_stream(s: Option<TcpStream>) {
    if let Some(s) = s {
        let _ = s.shutdown(Shutdown::Both);
    }
}

impl Inner {
    // ----------------------------------------------------------- downloads

    fn schedule_retry(&self, d: &mut Download, why: String) {
        d.info.attempts += 1;
        d.transfer_token = None;
        d.since = Instant::now();
        if d.info.attempts > self.cfg.max_retries {
            d.info.state = DownloadState::Failed { reason: why };
            d.next_attempt = None;
        } else {
            let exp = 1u32 << (d.info.attempts - 1).min(16);
            let delay = self.cfg.retry_base.saturating_mul(exp).min(MAX_BACKOFF);
            d.next_attempt = Some(Instant::now() + delay);
            d.info.state = DownloadState::Retrying { reason: why };
        }
    }

    fn user_progress(st: &mut super::engine::State, user: &str) {
        if let Some(w) = st.user_windows.get_mut(user) {
            w.last_progress = Instant::now();
            w.holds = 0;
            w.hold_until = None;
            w.grow();
        }
    }

    fn emit_downloads(&self, infos: Vec<DownloadInfo>) {
        for i in infos {
            self.emit(Event::Download(i));
        }
    }

    pub fn add_download(
        &self,
        user: &str,
        remote_path: &str,
        size: Option<u64>,
        dest_dir: Option<PathBuf>,
    ) -> u64 {
        let info = {
            let mut st = self.lock();
            if let Some(d) = st.downloads.values().find(|d| {
                d.info.user == user
                    && d.info.remote_path == remote_path
                    && !d.info.state.is_terminal()
            }) {
                return d.info.id;
            }
            let id = self.new_id();
            let d = Download {
                info: DownloadInfo {
                    id,
                    user: user.to_string(),
                    remote_path: remote_path.to_string(),
                    size,
                    bytes_done: 0,
                    local_path: None,
                    state: DownloadState::Queued,
                    attempts: 0,
                },
                dest_dir: dest_dir.unwrap_or_else(|| self.cfg.download_dir.clone()),
                transfer_token: None,
                next_attempt: None,
                since: Instant::now(),
                last_queue_poll: Instant::now(),
                abort: None,
                delete_part: false,
            };
            let info = d.info.clone();
            st.downloads.insert(id, d);
            info
        };
        let id = info.id;
        self.emit(Event::Download(info));
        id
    }

    pub fn cancel_download(&self, id: u64, delete_partial: bool) {
        let (info, abort, part) = {
            let mut st = self.lock();
            let Some(d) = st.downloads.get_mut(&id) else {
                return;
            };
            if d.info.state.is_terminal() {
                return;
            }
            let transferring = d.info.state == DownloadState::Transferring;
            d.info.state = DownloadState::Cancelled;
            d.delete_part = delete_partial && transferring;
            let part = (delete_partial && !transferring)
                .then(|| part_path(&self.cfg.incomplete_dir, &d.info.user, &d.info.remote_path));
            (d.info.clone(), d.abort.take(), part)
        };
        shutdown_stream(abort);
        if let Some(p) = part {
            let _ = fs::remove_file(p);
        }
        self.emit(Event::Download(info));
    }

    pub fn retry_download(&self, id: u64) {
        let info = {
            let mut st = self.lock();
            let Some(d) = st.downloads.get_mut(&id) else {
                return;
            };
            if !matches!(
                d.info.state,
                DownloadState::Failed { .. }
                    | DownloadState::Cancelled
                    | DownloadState::Retrying { .. }
            ) {
                return;
            }
            d.info.attempts = 0;
            d.info.state = DownloadState::Queued;
            d.next_attempt = None;
            let (user, info) = (d.info.user.clone(), d.info.clone());
            // A manual retry restarts the "no progress" clock.
            Self::user_progress(&mut st, &user);
            info
        };
        self.emit(Event::Download(info));
    }

    pub fn clear_finished_downloads(&self) {
        self.lock()
            .downloads
            .retain(|_, d| !d.info.state.is_terminal());
    }

    pub fn downloads(&self) -> Vec<DownloadInfo> {
        self.lock()
            .downloads
            .values()
            .map(|d| d.info.clone())
            .collect()
    }

    fn find_download<'a>(
        downloads: &'a mut std::collections::BTreeMap<u64, Download>,
        user: &str,
        path: &str,
        ok: impl Fn(&DownloadState) -> bool,
    ) -> Option<&'a mut Download> {
        downloads
            .values_mut()
            .find(|d| d.info.user == user && d.info.remote_path == path && ok(&d.info.state))
    }

    pub fn downloads_peer_unreachable(&self, user: &str) {
        let infos: Vec<DownloadInfo> = {
            let mut st = self.lock();
            let mut v = Vec::new();
            let ids: Vec<u64> = st
                .downloads
                .values()
                .filter(|d| {
                    d.info.user == user
                        && matches!(
                            d.info.state,
                            DownloadState::Requested | DownloadState::RemoteQueued { .. }
                        )
                })
                .map(|d| d.info.id)
                .collect();
            for id in ids {
                if let Some(d) = st.downloads.get_mut(&id) {
                    self.schedule_retry(d, "peer unreachable".into());
                    v.push(d.info.clone());
                }
            }
            v
        };
        self.emit_downloads(infos);
    }

    /// The peer is about to upload `path` to us. Accept only a file we
    /// actually asked this (verified) user for: requested, queued remotely,
    /// waiting for a retry of such a request, or a repeated announcement of
    /// one we already accepted. Never one only sitting in our local queue.
    /// The size stays the one from the search result / listing.
    pub fn accept_incoming_transfer(
        &self,
        user: &str,
        path: &str,
        token: u32,
        size: Option<u64>,
    ) -> bool {
        let info = {
            let mut st = self.lock();
            let Some(d) = Self::find_download(&mut st.downloads, user, path, |s| {
                matches!(
                    s,
                    DownloadState::Requested
                        | DownloadState::RemoteQueued { .. }
                        | DownloadState::Retrying { .. }
                        | DownloadState::Connecting
                )
            }) else {
                return false;
            };
            match transfer_size(path, d.info.size, size) {
                Ok(sz) => d.info.size = Some(sz),
                Err(why) => {
                    d.info.state = DownloadState::Failed { reason: why };
                    d.transfer_token = None;
                    let info = d.info.clone();
                    drop(st);
                    self.emit(Event::Download(info));
                    return false;
                }
            }
            d.transfer_token = Some(token);
            d.info.state = DownloadState::Connecting;
            d.since = Instant::now();
            let info = d.info.clone();
            Self::user_progress(&mut st, user);
            info
        };
        self.emit(Event::Download(info));
        true
    }

    pub fn download_place(&self, user: &str, path: &str, place: u32) {
        let info = {
            let mut st = self.lock();
            let Some(d) = Self::find_download(&mut st.downloads, user, path, |s| {
                matches!(
                    s,
                    DownloadState::Requested | DownloadState::RemoteQueued { .. }
                )
            }) else {
                return;
            };
            d.info.state = DownloadState::RemoteQueued { place: Some(place) };
            let info = d.info.clone();
            Self::user_progress(&mut st, user);
            info
        };
        self.emit(Event::Download(info));
    }

    pub fn download_remote_failed(&self, user: &str, path: &str, why: String) {
        let info = {
            let mut st = self.lock();
            let Some(d) = Self::find_download(&mut st.downloads, user, path, |s| {
                matches!(
                    s,
                    DownloadState::Requested
                        | DownloadState::RemoteQueued { .. }
                        | DownloadState::Connecting
                        | DownloadState::Transferring
                )
            }) else {
                return;
            };
            let abort = d.abort.take();
            self.schedule_retry(d, why);
            shutdown_stream(abort);
            d.info.clone()
        };
        self.emit(Event::Download(info));
    }

    pub fn download_denied(&self, user: &str, path: &str, why: String) {
        let info = {
            let mut st = self.lock();
            let Some(id) = Self::find_download(&mut st.downloads, user, path, |s| {
                matches!(
                    s,
                    DownloadState::Queued
                        | DownloadState::Requested
                        | DownloadState::RemoteQueued { .. }
                        | DownloadState::Connecting
                )
            })
            .map(|d| d.info.id) else {
                return;
            };
            if queue_limit(&why) {
                // The user's per-user queue limit: keep the file in our
                // own queue and ask for fewer files at once from now on.
                let (files, bytes) = st
                    .downloads
                    .values()
                    .filter(|o| {
                        o.info.id != id && o.info.user == user && outstanding(&o.info.state)
                    })
                    .fold((0usize, 0u64), |(n, b), o| {
                        (n + 1, b.saturating_add(o.info.size.unwrap_or(0)))
                    });
                let (wf, wb, base) = (
                    self.cfg.user_window_files,
                    self.cfg.user_window_bytes,
                    self.cfg.retry_base,
                );
                st.user_windows
                    .entry(user.to_string())
                    .or_insert_with(|| UserWindow::new(wf, wb))
                    .shrink(
                        why.eq_ignore_ascii_case(reason::TOO_MANY_FILES),
                        files,
                        bytes,
                        base,
                    );
                let Some(d) = st.downloads.get_mut(&id) else {
                    return;
                };
                d.info.state = DownloadState::QueueLimited;
                d.transfer_token = None;
                d.next_attempt = None;
                d.since = Instant::now();
                let info = d.info.clone();
                drop(st);
                self.emit(Event::Download(info));
                return;
            }
            let Some(d) = st.downloads.get_mut(&id) else {
                return;
            };
            if why == reason::QUEUED {
                d.info.state = DownloadState::RemoteQueued { place: None };
            } else if retryable(&why) {
                self.schedule_retry(d, why);
            } else {
                d.info.state = DownloadState::Failed { reason: why };
            }
            d.info.clone()
        };
        self.emit(Event::Download(info));
    }

    pub fn tick_downloads(&self) {
        let now = Instant::now();
        let mut infos = Vec::new();
        let mut requests = Vec::new();
        let mut polls = Vec::new();
        {
            let mut st = self.lock();
            let ids: Vec<u64> = st.downloads.keys().copied().collect();
            for id in &ids {
                let Some(d) = st.downloads.get_mut(id) else {
                    continue;
                };
                match &d.info.state {
                    DownloadState::Retrying { .. } if d.next_attempt.is_some_and(|t| t <= now) => {
                        d.info.state = DownloadState::Queued;
                        d.next_attempt = None;
                        infos.push(d.info.clone());
                    }
                    DownloadState::Connecting if d.since.elapsed() > AWAIT_FILE_CONN => {
                        self.schedule_retry(d, "peer did not open the file connection".into());
                        infos.push(d.info.clone());
                    }
                    DownloadState::Requested if d.since.elapsed() > REQUEST_GRACE => {
                        d.info.state = DownloadState::RemoteQueued { place: None };
                        d.last_queue_poll = now;
                        polls.push((d.info.user.clone(), d.info.remote_path.clone()));
                        infos.push(d.info.clone());
                    }
                    DownloadState::RemoteQueued { .. }
                        if d.last_queue_poll.elapsed() > self.cfg.queue_poll_interval =>
                    {
                        d.last_queue_poll = now;
                        polls.push((d.info.user.clone(), d.info.remote_path.clone()));
                    }
                    _ => {}
                }
            }
            // Start queued downloads within the concurrency limits and each
            // user's request window.
            let mut global = 0usize;
            let mut per_user: std::collections::HashMap<String, (usize, u64)> =
                Default::default();
            for d in st.downloads.values() {
                if outstanding(&d.info.state) {
                    global += 1;
                    let e = per_user.entry(d.info.user.clone()).or_default();
                    e.0 += 1;
                    e.1 = e.1.saturating_add(d.info.size.unwrap_or(0));
                }
            }
            // Users whose queue limit held files back for too long with
            // nothing moving: give up on those files.
            let timeout = self.cfg.queue_limit_timeout;
            let stalled: std::collections::HashSet<String> = st
                .user_windows
                .iter()
                .filter(|(u, w)| {
                    w.limited
                        && w.last_progress.elapsed() > timeout
                        && per_user.get(*u).is_none_or(|p| p.0 == 0)
                })
                .map(|(u, _)| u.clone())
                .collect();
            let (wf, wb) = (self.cfg.user_window_files, self.cfg.user_window_bytes);
            let st = &mut *st;
            for id in ids {
                let Some(d) = st.downloads.get_mut(&id) else {
                    continue;
                };
                if !matches!(
                    d.info.state,
                    DownloadState::Queued | DownloadState::QueueLimited
                ) {
                    continue;
                }
                let limited = d.info.state == DownloadState::QueueLimited;
                if limited && stalled.contains(&d.info.user) {
                    d.info.state = DownloadState::Failed {
                        reason: format!(
                            "user's queue limit, no progress for {} min",
                            timeout.as_secs() / 60
                        ),
                    };
                    infos.push(d.info.clone());
                    continue;
                }
                let w = st
                    .user_windows
                    .entry(d.info.user.clone())
                    .or_insert_with(|| UserWindow::new(wf, wb));
                let n = per_user.entry(d.info.user.clone()).or_default();
                let size = d.info.size.unwrap_or(0);
                let fits = global < self.cfg.max_active_downloads
                    && n.0 < self.cfg.max_active_downloads_per_user
                    && w.admits(n.0, n.1, size, now);
                if !fits {
                    // Held back by the user's limit: say so (neutral state).
                    if w.limited && !limited {
                        d.info.state = DownloadState::QueueLimited;
                        infos.push(d.info.clone());
                    }
                    continue;
                }
                n.0 += 1;
                n.1 = n.1.saturating_add(size);
                global += 1;
                d.info.state = DownloadState::Requested;
                d.since = now;
                d.last_queue_poll = now;
                requests.push((d.info.user.clone(), d.info.remote_path.clone()));
                infos.push(d.info.clone());
            }
        }
        self.emit_downloads(infos);
        for (user, filename) in requests {
            self.send_peer(&user, PeerMessage::QueueUpload { filename });
        }
        for (user, filename) in polls {
            self.send_peer(&user, PeerMessage::PlaceInQueueRequest { filename });
        }
    }

    /// An `F` connection where we are the downloader.
    /// `verified`: the user name is server-vouched (pierce); a direct
    /// inbound `F` connection must come from the address the server reports
    /// for the user it claims to be.
    pub fn run_download_file(self: &Arc<Self>, mut stream: TcpStream, user: String, verified: bool) {
        let Some(_guard) = self.register(&stream) else {
            return;
        };
        if !verified {
            let ok = stream
                .peer_addr()
                .is_ok_and(|a| self.verify_identity(&user, a.ip()));
            if !ok {
                return;
            }
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
        let mut tok = [0u8; 4];
        if stream.read_exact(&mut tok).is_err() {
            return;
        }
        let token = u32::from_le_bytes(tok);
        let (id, part, size, info) = {
            let mut st = self.lock();
            let Some(d) = st.downloads.values_mut().find(|d| {
                d.transfer_token == Some(token)
                    && d.info.user == user
                    && d.info.state == DownloadState::Connecting
            }) else {
                return;
            };
            let Ok(size) = transfer_size(&d.info.remote_path, d.info.size, None) else {
                return;
            };
            d.info.state = DownloadState::Transferring;
            d.abort = stream.try_clone().ok();
            d.since = Instant::now();
            let part = part_path(&self.cfg.incomplete_dir, &d.info.user, &d.info.remote_path);
            let r = (d.info.id, part, size, d.info.clone());
            Self::user_progress(&mut st, &user);
            r
        };
        self.emit(Event::Download(info));
        let res = self.receive_file(&mut stream, id, &part, size);
        let _ = stream.shutdown(Shutdown::Both);
        let res = res.and_then(|_| self.finish_download_file(id, &part));
        let info = {
            let mut st = self.lock();
            let Some(d) = st.downloads.get_mut(&id) else {
                return;
            };
            d.abort = None;
            let completed = res.is_ok();
            match res {
                Ok(path) => {
                    d.info.state = DownloadState::Completed;
                    d.info.local_path = Some(path);
                    d.info.bytes_done = size;
                }
                Err(e) => {
                    if d.info.state == DownloadState::Transferring {
                        self.schedule_retry(d, format!("transfer interrupted: {e}"));
                    } else if d.info.state == DownloadState::Cancelled && d.delete_part {
                        let _ = fs::remove_file(&part);
                    }
                }
            }
            let info = d.info.clone();
            if completed {
                Self::user_progress(&mut st, &info.user);
            }
            info
        };
        self.emit(Event::Download(info));
    }

    fn receive_file(
        &self,
        stream: &mut TcpStream,
        id: u64,
        part: &Path,
        size: u64,
    ) -> io::Result<()> {
        fs::create_dir_all(&self.cfg.incomplete_dir)?;
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(part)?;
        let mut offset = f.metadata()?.len();
        if offset > size {
            f.set_len(0)?;
            offset = 0;
        }
        ensure_space(&self.cfg.incomplete_dir, size - offset)?;
        f.seek(SeekFrom::Start(offset))?;
        stream.write_all(&encode_file_offset(offset))?;
        stream.flush()?;
        let mut done = offset;
        self.set_progress(id, done)?;
        let mut f = io::BufWriter::with_capacity(WRITE_BUF, f);
        let mut buf = vec![0u8; RECV_CHUNK];
        let mut last = Instant::now();
        let mut next_check = done.saturating_add(DISK_CHECK_EVERY);
        // Never more than `size` bytes: the read is bounded by what is left.
        while done < size {
            let want = (buf.len() as u64).min(size - done) as usize;
            let n = stream.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            f.write_all(&buf[..n])?;
            done += n as u64;
            if done >= next_check {
                next_check = done.saturating_add(DISK_CHECK_EVERY);
                ensure_space(&self.cfg.incomplete_dir, size - done)?;
            }
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                self.set_progress(id, done)?;
            }
        }
        f.flush()?;
        let len = f.get_ref().metadata()?.len();
        if len != size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("size mismatch: have {len}, expected {size}"),
            ));
        }
        Ok(())
    }

    /// Update progress; errors if the download was cancelled meanwhile.
    fn set_progress(&self, id: u64, done: u64) -> io::Result<()> {
        let info = {
            let mut st = self.lock();
            let Some(d) = st.downloads.get_mut(&id) else {
                return Err(io::ErrorKind::Interrupted.into());
            };
            if d.info.state != DownloadState::Transferring {
                return Err(io::ErrorKind::Interrupted.into());
            }
            d.info.bytes_done = done;
            d.info.clone()
        };
        self.emit(Event::Download(info));
        Ok(())
    }

    fn finish_download_file(&self, id: u64, part: &Path) -> io::Result<PathBuf> {
        let (dest_dir, name) = {
            let st = self.lock();
            let d = st.downloads.get(&id).ok_or(io::ErrorKind::NotFound)?;
            (
                d.dest_dir.clone(),
                sanitize_component(base_name(&d.info.remote_path)),
            )
        };
        fs::create_dir_all(&dest_dir)?;
        let target = unique_path(&dest_dir.join(name));
        if fs::rename(part, &target).is_err() {
            fs::copy(part, &target)?;
            fs::remove_file(part)?;
        }
        Ok(target)
    }

    // ------------------------------------------------------------- uploads

    pub fn uploads(&self) -> Vec<UploadInfo> {
        self.lock()
            .uploads
            .values()
            .map(|u| u.info.clone())
            .collect()
    }

    /// (queued, active) upload counts.
    pub fn upload_counts(&self) -> (usize, usize) {
        let st = self.lock();
        let mut q = 0;
        let mut a = 0;
        for u in st.uploads.values() {
            match u.info.state {
                UploadState::Queued => q += 1,
                UploadState::Requested | UploadState::Transferring => a += 1,
                _ => {}
            }
        }
        (q, a)
    }

    /// A peer asked to download `path` from us.
    pub fn queue_upload(&self, user: &str, path: &str) -> Result<(), String> {
        let (enabled, banned, max_per_user) = match self.share_cfg.read() {
            Ok(c) => (c.enabled, c.is_banned(user), c.max_queued_per_user as usize),
            Err(_) => (false, false, 0),
        };
        if !enabled {
            return Err(reason::FILE_NOT_SHARED.into());
        }
        if banned {
            return Err(reason::BANNED.into());
        }
        let Some((_, size)) = self.share_index().resolve(path) else {
            return Err(reason::FILE_NOT_SHARED.into());
        };
        let info = {
            let mut st = self.lock();
            if st.uploads.values().any(|u| {
                u.info.user == user && u.info.remote_path == path && !u.info.state.is_terminal()
            }) {
                return Ok(());
            }
            let queued = st
                .uploads
                .values()
                .filter(|u| u.info.user == user && !u.info.state.is_terminal())
                .count();
            if queued >= max_per_user {
                return Err(reason::TOO_MANY_FILES.into());
            }
            let id = self.new_id();
            let u = Upload {
                info: UploadInfo {
                    id,
                    user: user.to_string(),
                    remote_path: path.to_string(),
                    size,
                    bytes_done: 0,
                    state: UploadState::Queued,
                },
                transfer_token: None,
                since: Instant::now(),
                abort: None,
            };
            let info = u.info.clone();
            st.uploads.insert(id, u);
            info
        };
        self.emit(Event::Upload(info));
        Ok(())
    }

    pub fn upload_place(&self, user: &str, path: &str) -> Option<u32> {
        let st = self.lock();
        let mut place = 0u32;
        for u in st.uploads.values() {
            if u.info.state == UploadState::Queued {
                place += 1;
                if u.info.user == user && u.info.remote_path == path {
                    return Some(place);
                }
            } else if u.info.user == user
                && u.info.remote_path == path
                && !u.info.state.is_terminal()
            {
                return Some(0);
            }
        }
        None
    }

    pub fn finish_upload(&self, id: u64, state: UploadState) {
        let info = {
            let mut st = self.lock();
            let Some(u) = st.uploads.get_mut(&id) else {
                return;
            };
            if u.info.state.is_terminal() {
                return;
            }
            u.info.state = state;
            shutdown_stream(u.abort.take());
            u.info.clone()
        };
        self.emit(Event::Upload(info));
    }

    pub fn cancel_upload(&self, id: u64) {
        self.finish_upload(id, UploadState::Cancelled);
    }

    pub fn upload_transfer_response(
        &self,
        user: &str,
        token: u32,
        allowed: bool,
        why: Option<String>,
    ) {
        let id = {
            let st = self.lock();
            st.uploads
                .values()
                .find(|u| {
                    u.transfer_token == Some(token)
                        && u.info.user == user
                        && u.info.state == UploadState::Requested
                })
                .map(|u| u.info.id)
        };
        let Some(id) = id else { return };
        if !allowed {
            let reason = why.unwrap_or_else(|| reason::CANCELLED.into());
            let state = if reason == reason::CANCELLED {
                UploadState::Cancelled
            } else {
                UploadState::Failed { reason }
            };
            self.finish_upload(id, state);
            return;
        }
        let info = {
            let mut st = self.lock();
            let Some(u) = st.uploads.get_mut(&id) else {
                return;
            };
            u.info.state = UploadState::Transferring;
            u.since = Instant::now();
            u.info.clone()
        };
        self.emit(Event::Upload(info));
        self.initiate_connect(user, ConnType::File, Purpose::UploadFile { upload_id: id });
    }

    pub fn tick_uploads(&self) {
        let (enabled, slots) = self
            .share_cfg
            .read()
            .map(|c| (c.enabled, c.upload_slots as usize))
            .unwrap_or((false, 0));
        let mut infos = Vec::new();
        let mut sends = Vec::new();
        {
            let mut st = self.lock();
            let mut active = 0;
            for u in st.uploads.values_mut() {
                match u.info.state {
                    UploadState::Requested if u.since.elapsed() > UPLOAD_ANSWER_TIMEOUT => {
                        u.info.state = UploadState::Failed {
                            reason: "peer did not answer".into(),
                        };
                        infos.push(u.info.clone());
                    }
                    UploadState::Transferring
                        if u.abort.is_none() && u.since.elapsed() > UPLOAD_ANSWER_TIMEOUT * 2 =>
                    {
                        u.info.state = UploadState::Failed {
                            reason: "could not open file connection".into(),
                        };
                        infos.push(u.info.clone());
                    }
                    UploadState::Queued if !enabled => {
                        u.info.state = UploadState::Failed {
                            reason: "sharing disabled".into(),
                        };
                        infos.push(u.info.clone());
                    }
                    UploadState::Requested | UploadState::Transferring => active += 1,
                    _ => {}
                }
            }
            if enabled {
                for u in st.uploads.values_mut() {
                    if active >= slots {
                        break;
                    }
                    if u.info.state != UploadState::Queued {
                        continue;
                    }
                    let token = self.token();
                    u.transfer_token = Some(token);
                    u.info.state = UploadState::Requested;
                    u.since = Instant::now();
                    active += 1;
                    infos.push(u.info.clone());
                    sends.push((
                        u.info.user.clone(),
                        token,
                        u.info.remote_path.clone(),
                        u.info.size,
                    ));
                }
            }
        }
        for i in infos {
            self.emit(Event::Upload(i));
        }
        for (user, token, filename, size) in sends {
            self.send_peer(
                &user,
                PeerMessage::TransferRequest {
                    direction: Direction::Upload,
                    token,
                    filename,
                    size: Some(size),
                },
            );
        }
    }

    /// An `F` connection where we are the uploader.
    pub fn run_upload_file(self: &Arc<Self>, mut stream: TcpStream, id: u64) {
        let Some(_guard) = self.register(&stream) else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
        let found = {
            let mut st = self.lock();
            match st.uploads.get_mut(&id) {
                Some(u) if u.info.state == UploadState::Transferring => {
                    u.abort = stream.try_clone().ok();
                    u.transfer_token
                        .map(|t| (t, u.info.user.clone(), u.info.remote_path.clone()))
                }
                _ => None,
            }
        };
        let Some((token, user, path)) = found else {
            return;
        };
        let started = Instant::now();
        match self.send_file(&mut stream, id, token, &path) {
            Ok(sent) => {
                let secs = started.elapsed().as_secs_f64().max(0.001);
                let speed = (sent as f64 / secs) as u32;
                {
                    let mut st = self.lock();
                    st.avg_upload_speed = if st.avg_upload_speed == 0 {
                        speed
                    } else {
                        (st.avg_upload_speed + speed) / 2
                    };
                }
                if sent > 0 {
                    self.send_server(&ToServer::SendUploadSpeed(speed));
                }
                self.finish_upload(id, UploadState::Completed);
            }
            Err(e) => {
                let cancelled = self
                    .lock()
                    .uploads
                    .get(&id)
                    .is_some_and(|u| u.info.state == UploadState::Cancelled);
                if !cancelled {
                    self.finish_upload(
                        id,
                        UploadState::Failed {
                            reason: e.to_string(),
                        },
                    );
                    self.send_peer(&user, PeerMessage::UploadFailed { filename: path });
                }
            }
        }
    }

    fn send_file(
        &self,
        stream: &mut TcpStream,
        id: u64,
        token: u32,
        path: &str,
    ) -> io::Result<u64> {
        let Some((real, size)) = self.share_index().resolve(path) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "file no longer shared",
            ));
        };
        stream.write_all(&encode_file_transfer_init(token))?;
        stream.flush()?;
        let mut off = [0u8; 8];
        stream.read_exact(&mut off)?;
        let offset = u64::from_le_bytes(off);
        if offset > size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "offset beyond end of file",
            ));
        }
        let mut f = fs::File::open(&real)?;
        f.seek(SeekFrom::Start(offset))?;
        let mut done = offset;
        let mut last = Instant::now();
        let mut buf = vec![0u8; 64 * 1024];
        while done < size {
            let limit = self
                .share_cfg
                .read()
                .map(|c| c.speed_limit_kib as u64 * 1024)
                .unwrap_or(0);
            let chunk = if limit > 0 {
                buf.len().min((limit / 4).max(1024) as usize)
            } else {
                buf.len()
            };
            let want = chunk.min((size - done) as usize);
            let n = f.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "file shrank"));
            }
            self.limiter.acquire(n, limit);
            stream.write_all(&buf[..n])?;
            done += n as u64;
            if last.elapsed() >= PROGRESS_EVERY || done == size {
                last = Instant::now();
                let info = {
                    let mut st = self.lock();
                    let Some(u) = st.uploads.get_mut(&id) else {
                        return Err(io::ErrorKind::Interrupted.into());
                    };
                    if u.info.state != UploadState::Transferring {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    u.info.bytes_done = done;
                    u.info.clone()
                };
                self.emit(Event::Upload(info));
            }
        }
        stream.flush()?;
        // The downloader closes the connection once it has everything.
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let mut sink = [0u8; 64];
        loop {
            match stream.read(&mut sink) {
                Ok(0) | Err(_) => break,
                Ok(_) => continue,
            }
        }
        Ok(done - offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_component("a/b:c?.flac"), "a_b_c_.flac");
        assert_eq!(sanitize_component("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_component("dots..."), "dots");
        assert_eq!(sanitize_component(".."), "_");
        assert_eq!(sanitize_component(""), "_");
        // N-7: shared with the folder sanitizer.
        assert_eq!(sanitize_component("CONIN$"), "_CONIN$");
        assert_eq!(sanitize_component("COM\u{b9}.flac"), "_COM\u{b9}.flac");
        assert_eq!(sanitize_component("CON .flac"), "_CON .flac");
        assert_eq!(sanitize_component("\u{202e}cfl.exe"), "cfl.exe");
    }

    /// N-3: the uploader can't raise the size; per-type caps apply.
    #[test]
    fn transfer_size_rules() {
        use crate::cover::{MAX_IMAGE_BYTES, MAX_SIDECAR_BYTES};
        let audio = "M\\A\\01.flac";
        assert_eq!(transfer_size(audio, Some(1000), Some(1000)), Ok(1000));
        assert_eq!(transfer_size(audio, Some(1000), None), Ok(1000));
        assert!(transfer_size(audio, Some(1000), Some(1001)).is_err());
        assert!(transfer_size(audio, Some(1000), Some(u64::MAX)).is_err());
        assert!(transfer_size(audio, Some(1000), Some(999)).is_err());
        assert_eq!(transfer_size(audio, None, Some(5)), Ok(5));
        assert!(transfer_size(audio, None, None).is_err());
        let cover = "M\\A\\cover.jpg";
        assert_eq!(transfer_size(cover, None, Some(MAX_IMAGE_BYTES)), Ok(MAX_IMAGE_BYTES));
        assert!(transfer_size(cover, None, Some(MAX_IMAGE_BYTES + 1)).is_err());
        assert!(transfer_size(cover, Some(MAX_IMAGE_BYTES + 1), None).is_err());
        let cue = "M\\A\\album.CUE";
        assert!(transfer_size(cue, Some(MAX_SIDECAR_BYTES + 1), Some(MAX_SIDECAR_BYTES + 1)).is_err());
        assert_eq!(max_size_for("x.webp"), Some(MAX_IMAGE_BYTES));
        assert_eq!(max_size_for("x.flac"), None);
    }

    #[test]
    fn free_space_check() {
        let d = tempfile::tempdir().unwrap();
        assert!(ensure_space(d.path(), 1).is_ok());
        if free_space(d.path()).is_some() {
            assert!(ensure_space(d.path(), u64::MAX - DISK_RESERVE).is_err());
            assert!(ensure_space(d.path(), u64::MAX).is_err());
        }
    }

    #[test]
    fn unique_and_part_paths() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.flac");
        assert_eq!(unique_path(&p), p);
        fs::write(&p, b"1").unwrap();
        assert_eq!(unique_path(&p), d.path().join("x (1).flac"));
        let a = part_path(d.path(), "u", "A\\B\\01.flac");
        let b = part_path(d.path(), "v", "A\\B\\01.flac");
        assert_ne!(a, b);
        assert!(a
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("01.flac."));
        assert!(a.to_string_lossy().ends_with(".part"));
        assert_eq!(a, part_path(d.path(), "u", "A\\B\\01.flac"));
    }

    #[test]
    fn user_window_shrinks_and_holds() {
        let now = Instant::now();
        let mut w = UserWindow::new(3, 100);
        assert!(w.admits(0, 0, 500, now), "one file always fits");
        assert!(w.admits(2, 60, 40, now));
        assert!(!w.admits(3, 0, 1, now));
        assert!(!w.admits(1, 60, 41, now));
        // "Too many megabytes" with 50 bytes still outstanding.
        w.shrink(false, 1, 50, Duration::from_secs(1));
        assert!(w.limited);
        assert!(!w.admits(1, 50, 10, now));
        assert!(w.admits(0, 0, 10, now));
        // "Too many files" with two outstanding -> window of two.
        w.shrink(true, 2, 50, Duration::from_secs(1));
        assert_eq!(w.max_files, 2);
        // Rejected with nothing outstanding: hold off for a while.
        w.shrink(true, 0, 0, Duration::from_secs(1));
        assert!(!w.admits(0, 0, 1, Instant::now()));
        assert!(w.admits(0, 0, 1, Instant::now() + Duration::from_secs(2)));
        // A limited window never grows back by itself.
        let before = (w.max_files, w.max_bytes);
        w.grow();
        assert_eq!((w.max_files, w.max_bytes), before);
    }

    #[test]
    fn user_window_grows_until_limited() {
        let mut w = UserWindow::new(6, 300 << 20);
        for _ in 0..100 {
            w.grow();
        }
        assert_eq!((w.max_files, w.max_bytes), (WINDOW_MAX_FILES, WINDOW_MAX_BYTES));
        w.shrink(true, 4, 0, Duration::from_secs(1));
        assert_eq!(w.max_files, 4);
        w.grow();
        assert_eq!(w.max_files, 4);
    }

    #[test]
    fn rate_limiter_paces() {
        let l = RateLimiter::new();
        let t = Instant::now();
        l.acquire(100_000, 0);
        assert!(t.elapsed() < Duration::from_millis(50));
        let t = Instant::now();
        // 2 x 50 KB at 200 KB/s with an empty bucket -> ~0.5 s total.
        l.acquire(50_000, 200_000);
        l.acquire(50_000, 200_000);
        let e = t.elapsed();
        assert!(e >= Duration::from_millis(350), "{e:?}");
        assert!(e < Duration::from_secs(2), "{e:?}");
    }
}
