//! "Open with Lime": files passed on the command line (Explorer's double
//! click / Open with / the installer's file associations) play right away.
//!
//! * Audio files play straight from their paths, in order; the ones not in
//!   the library yet are added on a worker thread (no waiting for a scan)
//!   and get their library rows once that is done. Several files become a
//!   temporary "Opened files" list in the sidebar.
//! * `.cue` sheets play the audio files they reference; `.m3u`, `.m3u8` and
//!   `.pls` playlists play their entries (relative paths resolve against
//!   the playlist's folder). Missing or unsupported entries are skipped and
//!   named in a toast.
//!
//! * `--enqueue` (the "Add to Lime Queue" verb) adds them to Up Next
//!   instead; with nothing playing they simply play.
//!
//! Single instance per data folder: the first Lime creates a named mutex
//! and a message-only window; a second Lime started *with files* allows
//! the running one to take the foreground, forwards the paths with
//! `WM_COPYDATA` and exits. Explorer starts one Lime per selected file, so
//! requests arriving close together are merged into one, in arrival order. A plain second start behaves as before. The
//! payload is validated strictly on both sides: UTF-16 absolute paths,
//! NUL-separated, size-limited; only files with known extensions are read.

use crate::win::w;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// At most this many paths per request (and tracks per opened playlist).
pub const MAX_FILES: usize = 256;
/// At most this many tracks from playlists in one request.
const MAX_TRACKS: usize = 5000;
/// Largest playlist / cue sheet read.
const MAX_LIST_BYTES: u64 = 4 << 20;
/// Largest accepted WM_COPYDATA payload (bytes).
pub const MAX_PAYLOAD: usize = 256 * 1024;
/// `COPYDATASTRUCT::dwData` tag of an open request ("LIME").
const COPYDATA_TAG: usize = 0x4C49_4D45;
/// Tag of an "Add to Lime Queue" request ("LIMQ").
const COPYDATA_TAG_ENQUEUE: usize = 0x4C49_4D51;
/// Requests arriving within this time are merged (ms).
const MERGE_MS: u32 = 300;
const CLASS: &str = "LimeOpenWith";
/// A worker finished adding opened files to the library.
const WM_OPEN_ADDED: u32 = WM_APP + 0x71;
/// Merge timer: fires [`MERGE_MS`] after the last request (and keeps
/// firing while the app is still starting up).
const TIMER_MERGE: usize = 1;
/// Name of the temporary sidebar list for several opened files.
const TEMP_NAME: &str = "Opened files";

/// Paths received (to play, to enqueue), waiting for the UI thread.
static PENDING: Mutex<(Vec<PathBuf>, Vec<PathBuf>)> = Mutex::new((Vec::new(), Vec::new()));
/// Track lists whose unknown files a worker has added to the library
/// (true: enqueue them).
static ADDED: Mutex<Vec<(Vec<PathBuf>, bool)>> = Mutex::new(Vec::new());
/// The message-only window (0 before [`listen`]).
static LISTENER: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Audio,
    Cue,
    M3u,
    Pls,
}

fn kind(p: &Path) -> Option<Kind> {
    if lime_tags::is_audio_path(p) {
        return Some(Kind::Audio);
    }
    let e = p.extension()?.to_str()?.to_ascii_lowercase();
    match e.as_str() {
        "cue" => Some(Kind::Cue),
        "m3u" | "m3u8" => Some(Kind::M3u),
        "pls" => Some(Kind::Pls),
        _ => None,
    }
}

fn is_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// File paths among the command-line arguments, made absolute (flags and
/// their values are ignored), and whether `--enqueue` was given.
/// Unsupported and missing ones are kept: the receiving Lime names them in
/// a toast.
pub fn files_from_args(args: &[String]) -> (Vec<PathBuf>, bool) {
    let enqueue = args.iter().skip(1).any(|a| a == "--enqueue");
    let mut out = Vec::new();
    let mut skip_next = false;
    for a in args.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if a.starts_with("--") {
            skip_next = matches!(a.as_str(), "--skin" | "--open-dialog");
            continue;
        }
        if a.trim().is_empty() || out.len() >= MAX_FILES {
            continue;
        }
        if let Ok(p) = std::path::absolute(a.trim_matches('"')) {
            out.push(p);
        }
    }
    (out, enqueue)
}

/// UTF-16, NUL-separated.
pub fn encode(files: &[PathBuf]) -> Vec<u16> {
    let mut v = Vec::new();
    for f in files.iter().take(MAX_FILES) {
        v.extend(f.as_os_str().to_string_lossy().encode_utf16());
        v.push(0);
    }
    v
}

/// Inverse of [`encode`] for untrusted bytes: only well-formed absolute
/// paths survive (whether they exist is checked when opening).
pub fn decode(bytes: &[u8]) -> Vec<PathBuf> {
    if bytes.len() > MAX_PAYLOAD || bytes.len() % 2 != 0 {
        return Vec::new();
    }
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    units
        .split(|u| *u == 0)
        .filter(|s| !s.is_empty() && s.len() < 32_768)
        .filter_map(|s| String::from_utf16(s).ok())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .take(MAX_FILES)
        .collect()
}

// ------------------------------------------------------------ playlists --

/// Text of a playlist / cue sheet: UTF-8 (BOM optional), UTF-16 LE with
/// BOM, otherwise Windows-1252-ish (bytes as Latin-1).
fn decode_text(b: &[u8]) -> String {
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        let u: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&u);
    }
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

/// `%XX` escapes of a `file:` URI.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A playlist entry as a local path (relative ones against `base`); None
/// for web streams and other URLs.
fn resolve(entry: &str, base: &Path) -> Option<PathBuf> {
    let e = entry.trim().trim_matches('"');
    if e.is_empty() {
        return None;
    }
    let lower = e.to_ascii_lowercase();
    let local = if let Some(rest) = lower.strip_prefix("file:") {
        // file:///C:/x, file://server/share/x, file:C:/x
        let rest = &e[e.len() - rest.len()..];
        let rest = rest.trim_start_matches('/');
        let p = percent_decode(rest);
        if p.len() >= 2 && p.as_bytes()[1] == b':' {
            p
        } else {
            format!("\\\\{p}")
        }
    } else if lower.contains("://") {
        return None;
    } else {
        e.to_string()
    };
    let p = PathBuf::from(local.replace('/', "\\"));
    Some(if p.is_absolute() { p } else { base.join(p) })
}

/// Entries of an M3U / M3U8 playlist (comment and `#EXT` lines skipped).
fn parse_m3u(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect()
}

/// `FileN=` entries of a PLS playlist, in N order.
fn parse_pls(text: &str) -> Vec<String> {
    let mut v: Vec<(u32, String)> = text
        .lines()
        .filter_map(|l| {
            let (k, val) = l.trim().split_once('=')?;
            let n = k.trim().to_ascii_lowercase().strip_prefix("file")?.parse().ok()?;
            Some((n, val.trim().to_string()))
        })
        .collect();
    v.sort_by_key(|e| e.0);
    v.into_iter().map(|e| e.1).collect()
}

/// `FILE "name" TYPE` lines of a cue sheet, in order (repeats removed).
fn parse_cue(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in text.lines() {
        let l = l.trim();
        if l.len() < 5 || !l[..5].eq_ignore_ascii_case("FILE ") {
            continue;
        }
        let rest = l[5..].trim();
        let name = if let Some(r) = rest.strip_prefix('"') {
            r.split('"').next().unwrap_or("").to_string()
        } else {
            // Unquoted: everything before the trailing type word.
            rest.rsplit_once(' ').map_or(rest, |(n, _)| n).trim().to_string()
        };
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Cue sheets often name a `.wav` that was later converted: try the same
/// name with another audio extension.
fn cue_fallback(p: &Path) -> Option<PathBuf> {
    ["flac", "wv", "ape", "wav", "m4a", "mp3", "ogg", "opus", "aiff", "aif", "tta"]
        .iter()
        .map(|e| p.with_extension(e))
        .find(|c| is_file(c) && kind(c) == Some(Kind::Audio))
}

/// What a request turned into: tracks to play and factual notes.
#[derive(Debug, Default, PartialEq)]
pub struct Expanded {
    pub tracks: Vec<PathBuf>,
    /// Opened files that do not exist.
    pub missing: Vec<String>,
    /// Opened files Lime does not play.
    pub unsupported: Vec<String>,
    /// Playlist / cue entries skipped (missing, a stream URL or not audio).
    pub skipped_entries: usize,
    /// Playlists / cue sheets that could not be read.
    pub unreadable: Vec<String>,
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// Turn opened paths into the tracks to play.
pub fn expand(inputs: &[PathBuf]) -> Expanded {
    let mut ex = Expanded::default();
    for p in inputs {
        if ex.tracks.len() >= MAX_TRACKS {
            break;
        }
        let k = kind(p);
        if !is_file(p) {
            if k.is_some() || !p.exists() {
                ex.missing.push(name_of(p));
            } else {
                ex.unsupported.push(name_of(p));
            }
            continue;
        }
        let Some(k) = k else {
            ex.unsupported.push(name_of(p));
            continue;
        };
        if k == Kind::Audio {
            ex.tracks.push(p.clone());
            continue;
        }
        let text = match std::fs::metadata(p) {
            Ok(m) if m.len() <= MAX_LIST_BYTES => std::fs::read(p).map(|b| decode_text(&b)).ok(),
            _ => None,
        };
        let Some(text) = text else {
            ex.unreadable.push(name_of(p));
            continue;
        };
        let base = p.parent().unwrap_or(Path::new(""));
        let entries = match k {
            Kind::Cue => parse_cue(&text),
            Kind::M3u => parse_m3u(&text),
            _ => parse_pls(&text),
        };
        let before = ex.tracks.len();
        for e in entries.iter().take(MAX_TRACKS) {
            let found = resolve(e, base).and_then(|t| {
                if is_file(&t) && kind(&t) == Some(Kind::Audio) {
                    Some(t)
                } else if k == Kind::Cue {
                    cue_fallback(&t)
                } else {
                    None
                }
            });
            match found {
                Some(t) if ex.tracks.len() < MAX_TRACKS => ex.tracks.push(t),
                Some(_) => {}
                None => ex.skipped_entries += 1,
            }
        }
        // A cue sheet without usable FILE lines: the audio file next to it.
        if k == Kind::Cue && ex.tracks.len() == before {
            if let Some(t) = cue_fallback(p) {
                ex.tracks.push(t);
                ex.skipped_entries = ex.skipped_entries.saturating_sub(entries.len());
            }
        }
    }
    ex
}

/// Toast line for what could not be opened (None: nothing to say).
fn note(ex: &Expanded) -> Option<String> {
    let mut parts = Vec::new();
    let list = |v: &[String]| {
        let mut s = v.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        if v.len() > 3 {
            s.push_str(&format!(" and {} more", v.len() - 3));
        }
        s
    };
    if !ex.missing.is_empty() {
        parts.push(format!("Not found: {}", list(&ex.missing)));
    }
    if !ex.unsupported.is_empty() {
        parts.push(format!("Not a file type Lime plays: {}", list(&ex.unsupported)));
    }
    if !ex.unreadable.is_empty() {
        parts.push(format!("Could not read: {}", list(&ex.unreadable)));
    }
    if ex.skipped_entries > 0 {
        let n = ex.skipped_entries;
        parts.push(format!("{n} playlist {} skipped (missing file or not audio)", if n == 1 { "entry" } else { "entries" }));
    }
    (!parts.is_empty()).then(|| parts.join(". "))
}

fn songs(n: usize) -> String {
    format!("{n} {}", if n == 1 { "song" } else { "songs" })
}

// ------------------------------------------------------- single instance --

/// Per-data-folder instance name (a test Lime with its own %APPDATA% never
/// talks to the user's real one).
fn instance_id() -> String {
    use std::hash::{Hash, Hasher};
    let d = lime_db::paths::roaming_dir().unwrap_or_default().display().to_string().to_lowercase();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    d.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// When another Lime (same data folder) runs and `files` is not empty,
/// hand them over and return true (this process should exit). Otherwise
/// become the instance that receives files.
pub fn forward_or_listen(files: &[PathBuf], enqueue: bool) -> bool {
    let id = instance_id();
    let name = w(&format!("Local\\Lime.Instance.{id}"));
    // The mutex lives as long as the process (never closed).
    let m = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    let first = !m.is_null() && unsafe { GetLastError() } != ERROR_ALREADY_EXISTS;
    if !first && !files.is_empty() && forward(&id, files, enqueue) {
        return true;
    }
    // First instance, no files, or the other one did not answer: run.
    listen(&id);
    false
}

fn forward(id: &str, files: &[PathBuf], enqueue: bool) -> bool {
    let cls = w(CLASS);
    let title = w(id);
    // The other Lime may have been started a moment ago (Explorer starts
    // one per selected file) and not have its window yet.
    let mut target = null_mut();
    for _ in 0..60 {
        target = unsafe { FindWindowExW(HWND_MESSAGE, null_mut(), cls.as_ptr(), title.as_ptr()) };
        if !target.is_null() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if target.is_null() {
        return false;
    }
    let data = encode(files);
    let bytes = data.len() * 2;
    if bytes > MAX_PAYLOAD {
        return false;
    }
    let tag = if enqueue { COPYDATA_TAG_ENQUEUE } else { COPYDATA_TAG };
    let cds = COPYDATASTRUCT { dwData: tag, cbData: bytes as u32, lpData: data.as_ptr() as *mut _ };
    let mut res = 0usize;
    // This process was started by the user's click and may take the
    // foreground; pass that right on to the running Lime before it acts.
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(target, &mut pid);
        if pid == 0 || AllowSetForegroundWindow(pid) == 0 {
            AllowSetForegroundWindow(ASFW_ANY);
        }
    }
    let ok = unsafe { SendMessageTimeoutW(target, WM_COPYDATA, 0, &cds as *const _ as LPARAM, SMTO_ABORTIFHUNG, 5000, &mut res) };
    ok != 0 && res == 1
}

fn listen(id: &str) {
    if LISTENER.load(Ordering::Relaxed) != 0 {
        return;
    }
    let hinst = unsafe { GetModuleHandleW(null()) };
    let cls = w(CLASS);
    let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: hinst, lpszClassName: cls.as_ptr(), ..unsafe { std::mem::zeroed() } };
    unsafe { RegisterClassW(&wc) };
    let title = w(id);
    let h = unsafe { CreateWindowExW(0, cls.as_ptr(), title.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), hinst, null()) };
    LISTENER.store(h as isize, Ordering::Relaxed);
}

/// The main window exists and the library is open.
fn app_ready() -> bool {
    crate::app::with(|_| ()).is_some()
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA if lp != 0 => {
            let cds = &*(lp as *const COPYDATASTRUCT);
            let enqueue = cds.dwData == COPYDATA_TAG_ENQUEUE;
            if !(enqueue || cds.dwData == COPYDATA_TAG) || cds.cbData as usize > MAX_PAYLOAD || cds.lpData.is_null() {
                return 0;
            }
            let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
            let files = decode(bytes);
            if files.is_empty() {
                return 0;
            }
            // Do the work after the sender has been answered, once requests
            // stop arriving.
            add_pending(files, enqueue);
            SetTimer(hwnd, TIMER_MERGE, MERGE_MS, None);
            1
        }
        WM_TIMER if wp == TIMER_MERGE => {
            if !app_ready() {
                // Still starting up (or inside a modal loop): try again.
                return 0;
            }
            KillTimer(hwnd, TIMER_MERGE);
            let (play, enq) = PENDING.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
            if play.is_empty() && enq.is_empty() {
                return 0;
            }
            crate::win::bring_to_front();
            if !play.is_empty() {
                open(&play, false);
            }
            if !enq.is_empty() {
                open(&enq, !play.is_empty() || !crate::app::is_stopped());
            }
            0
        }
        WM_OPEN_ADDED => {
            let done = ADDED.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
            for (tracks, enqueue) in done {
                finish(&tracks, enqueue);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ------------------------------------------------------------------ open --

fn add_pending(files: Vec<PathBuf>, enqueue: bool) {
    if let Ok(mut p) = PENDING.lock() {
        let v = if enqueue { &mut p.1 } else { &mut p.0 };
        let room = MAX_FILES.saturating_sub(v.len());
        v.extend(files.into_iter().take(room));
    }
}

/// Startup: the files on this Lime's own command line, opened as soon as
/// the window and library are ready (merged with forwarded ones).
pub fn open_at_startup(files: Vec<PathBuf>, enqueue: bool) {
    if files.is_empty() {
        return;
    }
    add_pending(files, enqueue);
    let h = LISTENER.load(Ordering::Relaxed);
    if h != 0 {
        unsafe { SetTimer(h as HWND, TIMER_MERGE, 1, None) };
    }
}

/// Play `inputs` (audio files, cue sheets, playlists) in order right away,
/// or with `enqueue` add them to Up Next; files not in the library yet are
/// added in the background.
fn open(inputs: &[PathBuf], enqueue: bool) {
    let ex = expand(inputs);
    let sub = note(&ex).unwrap_or_default();
    if ex.tracks.is_empty() {
        crate::toast::show_problem(if enqueue { "Nothing to add" } else { "Nothing to play" }, &sub);
        return;
    }
    if !sub.is_empty() {
        let n = songs(ex.tracks.len());
        crate::toast::show(&if enqueue { format!("Adding {n} to Up Next") } else { format!("Playing {n}") }, &sub, None, false);
    }
    let tracks = ex.tracks;
    let ids: Vec<Option<i64>> =
        crate::app::with(|a| tracks.iter().map(|t| a.db.id_for_path(&t.to_string_lossy()).ok().flatten()).collect()).unwrap_or_default();
    if !enqueue && !crate::app::play_paths(&tracks, &ids) {
        crate::toast::show_problem("Lime could not start playback", "No audio output device is available.");
    }
    let mut unknown: Vec<PathBuf> = tracks.iter().zip(&ids).filter(|(_, id)| id.is_none()).map(|(t, _)| t.clone()).collect();
    unknown.sort();
    unknown.dedup();
    if unknown.is_empty() {
        finish(&tracks, enqueue);
        return;
    }
    let listener = LISTENER.load(Ordering::Relaxed);
    let db_path = crate::app::db_path();
    let spawned = std::thread::Builder::new().name("lime open-with".into()).spawn(move || {
        if let Ok(mut db) = lime_db::Db::open(&db_path) {
            let opts = lime_scan::ScanOptions { artwork: true, import_rating: true };
            let _ = lime_scan::refresh_files(&mut db, &unknown, &opts);
        }
        if let Ok(mut v) = ADDED.lock() {
            v.push((tracks, enqueue));
        }
        if listener != 0 {
            unsafe { PostMessageW(listener as HWND, WM_OPEN_ADDED, 0, 0) };
        }
    });
    if spawned.is_err() {
        crate::toast::show_problem("Lime could not add the opened files to the library", "");
    }
}

/// The opened tracks are in the library: show them (several files as the
/// "Opened files" list) and give the playing song its library row; or add
/// them to Up Next.
fn finish(tracks: &[PathBuf], enqueue: bool) {
    if enqueue {
        let ids: Vec<i64> =
            crate::app::with(|a| tracks.iter().filter_map(|t| a.db.id_for_path(&t.to_string_lossy()).ok().flatten()).collect()).unwrap_or_default();
        if ids.is_empty() {
            crate::toast::show_problem("Nothing to add", "Lime could not read these files.");
            return;
        }
        crate::app::up_next_add(&ids, false);
        crate::toast::show(&format!("Added {} to Up Next", songs(ids.len())), "", None, false);
        crate::app::reload_view(true);
        return;
    }
    let ids = crate::app::fill_queue_ids(tracks);
    if tracks.len() > 1 && !ids.is_empty() {
        crate::sidebar::show_temp(TEMP_NAME, ids);
    } else {
        crate::app::reload_view(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-openwith-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn payload_validation() {
        let d = tmp("payload");
        let song = d.join("a song.flac");
        std::fs::write(&song, b"fLaC").unwrap();
        let files = vec![song.clone(), d.join("missing.mp3"), PathBuf::from("relative.flac")];
        let enc = encode(&files);
        let bytes: Vec<u8> = enc.iter().flat_map(|u| u.to_le_bytes()).collect();
        // Absolute paths survive (existence is checked when opening).
        assert_eq!(decode(&bytes), vec![song.clone(), d.join("missing.mp3")]);
        // Odd length, oversize, garbage: nothing.
        assert!(decode(&bytes[..bytes.len() - 1]).is_empty());
        assert!(decode(&vec![0x41u8; MAX_PAYLOAD + 2]).is_empty());
        assert!(decode(&[0xD8, 0x00, 0x00, 0x00]).is_empty(), "lone surrogate");
        // Command line: flags and their values skipped, relative made absolute.
        let args: Vec<String> = ["Lime.exe", "--skin", "x", song.to_str().unwrap(), "rel.mp3"].iter().map(|s| s.to_string()).collect();
        let (got, enq) = files_from_args(&args);
        assert!(!enq);
        assert_eq!(got[0], song);
        assert!(got[1].is_absolute() && got[1].ends_with("rel.mp3"));
        assert_eq!(got.len(), 2);
        let many = vec![song.clone(); MAX_FILES + 10];
        let bytes: Vec<u8> = encode(&many).iter().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode(&bytes).len(), MAX_FILES);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn playlists_and_cue_expand() {
        let d = tmp("lists");
        let sub = d.join("Album");
        std::fs::create_dir_all(&sub).unwrap();
        let a = sub.join("01 One.flac");
        let b = sub.join("02 Two.mp3");
        let img = d.join("image.flac");
        for f in [&a, &b, &img] {
            std::fs::write(f, b"x").unwrap();
        }
        // M3U8: comments, relative, absolute, URL, missing.
        let m3u = d.join("list.m3u8");
        std::fs::write(
            &m3u,
            format!("\u{feff}#EXTM3U\r\n#EXTINF:1,One\r\nAlbum/01 One.flac\r\n{}\r\nhttp://radio.example/stream\r\nAlbum\\gone.flac\r\n", b.display()),
        )
        .unwrap();
        // PLS in N order, file: URI.
        let pls = d.join("list.pls");
        let uri = format!("file:///{}", a.display().to_string().replace('\\', "/").replace(' ', "%20"));
        std::fs::write(&pls, format!("[playlist]\nFile2={uri}\nFile1=Album\\02 Two.mp3\nNumberOfEntries=2\n")).unwrap();
        // Cue naming a .wav that is now .flac.
        let cue = d.join("image.cue");
        std::fs::write(&cue, "REM x\nFILE \"image.wav\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n").unwrap();
        let txt = d.join("notes.txt");
        std::fs::write(&txt, b"x").unwrap();
        let ex = expand(&[m3u, pls, cue, txt, d.join("nothing.flac")]);
        assert_eq!(ex.tracks, vec![a.clone(), b.clone(), b.clone(), a.clone(), img.clone()]);
        assert_eq!(ex.skipped_entries, 2, "stream URL + missing entry");
        assert_eq!(ex.unsupported, vec!["notes.txt".to_string()]);
        assert_eq!(ex.missing, vec!["nothing.flac".to_string()]);
        let sub_ = note(&ex).unwrap();
        assert!(sub_.contains("Not found: nothing.flac") && sub_.contains("2 playlist entries skipped"));
        assert!(!sub_.contains('\u{2014}') && !sub_.contains('\u{2013}'));
        // Nothing playable.
        let ex = expand(&[d.join("x.txt")]);
        assert!(ex.tracks.is_empty() && note(&ex).unwrap().starts_with("Not found: x.txt"));
        let args: Vec<String> = ["Lime.exe", "--enqueue", "C:\\a.flac"].iter().map(|s| s.to_string()).collect();
        assert!(files_from_args(&args).1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parsers() {
        assert_eq!(parse_cue("FILE track.flac WAVE\nfile \"b c.wv\" WAVE\nFILE \"b c.wv\" WAVE"), vec!["track.flac", "b c.wv"]);
        assert_eq!(parse_pls("File10=b\nfile2=a\nTitle1=x"), vec!["a", "b"]);
        assert_eq!(decode_text(&[0x41, 0xE9]), "A\u{e9}");
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x41, 0x00]), "A");
        assert_eq!(percent_decode("a%20b%C3%A9%2"), "a b\u{e9}%2");
        assert_eq!(resolve("file:///C:/Music/a%20b.flac", Path::new("D:\\x")), Some(PathBuf::from("C:\\Music\\a b.flac")));
        assert_eq!(resolve("file://server/share/a.mp3", Path::new("D:\\x")), Some(PathBuf::from("\\\\server\\share\\a.mp3")));
        assert_eq!(resolve("https://x/y.mp3", Path::new("D:\\x")), None);
        assert_eq!(resolve("sub/a.mp3", Path::new("D:\\x")), Some(PathBuf::from("D:\\x\\sub\\a.mp3")));
    }
}
