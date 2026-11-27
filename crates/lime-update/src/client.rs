//! HTTPS update client: fetch + verify the feed, download + verify the
//! setup, hand over to the installer. Blocking; callers run it on a worker
//! thread. Every step is logged to `%LOCALAPPDATA%\Lime\logs\update.log`.
//!
//! The only data sent is the request itself; the User-Agent carries the
//! Lime version ("Lime/0.1.0-alpha.1").

use crate::manifest::{self, Decision, Manifest};
use crate::version::Version;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Feed documents are small; refuse anything bigger.
const MAX_FEED: u64 = 256 * 1024;
/// Whole feed request (all redirect hops + body).
const FEED_DEADLINE: Duration = Duration::from_secs(60);
/// Redirect hops followed (each one checked against [`manifest::url_allowed`]).
const MAX_REDIRECTS: u32 = 5;

/// Overall time limit for downloading a setup of `size` bytes: 10 minutes
/// plus 64 KiB/s, at most 4 hours. A server trickling bytes just fast
/// enough to dodge the per-read timeout still gets cut off.
pub fn download_deadline(size: u64) -> Duration {
    Duration::from_secs((600 + size / (64 * 1024)).min(4 * 3600))
}

/// Network policy of one operation.
#[derive(Debug, Clone, Copy)]
struct Net {
    /// Accept `http://` loopback URLs (dev builds and tests only).
    loopback: bool,
    /// Overall deadline (connect, every redirect hop, the whole body).
    deadline: Duration,
}

impl Net {
    fn release(deadline: Duration) -> Net {
        Net { loopback: crate::DEV_MODE, deadline }
    }
}

#[derive(Debug)]
pub enum Error {
    Url(String),
    Net(String),
    Feed(manifest::Error),
    Io(std::io::Error),
    Size { expected: u64, got: u64 },
    Hash { expected: String, got: String },
    Cancelled,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Url(u) => write!(f, "refusing to use {u:?}: only https:// addresses are allowed"),
            Error::Net(e) => write!(f, "could not reach the update server: {e}"),
            Error::Feed(e) => write!(f, "{e}"),
            Error::Io(e) => write!(f, "{e}"),
            Error::Size { expected, got } => write!(f, "the download has the wrong size ({got} bytes, expected {expected}); it was deleted"),
            Error::Hash { .. } => write!(f, "the download does not match the signed checksum; it was deleted"),
            Error::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<manifest::Error> for Error {
    fn from(e: manifest::Error) -> Self {
        Error::Feed(e)
    }
}

/// Result of a feed check.
#[derive(Debug, Clone)]
pub struct Check {
    pub manifest: Manifest,
    pub decision: Decision,
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .user_agent(&format!("Lime/{}", crate::VERSION))
        // Redirects are followed by hand so every hop is checked.
        .redirects(0)
        .build()
}

/// Resolve a `Location` header against the URL that sent it.
pub(crate) fn resolve_location(base: &str, loc: &str) -> Option<String> {
    let loc = loc.trim();
    if loc.is_empty() {
        return None;
    }
    let scheme_end = base.find("://")?;
    if let Some(i) = loc.find("://") {
        // Absolute (any scheme; the caller checks it).
        if loc[..i].chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
            return Some(loc.to_string());
        }
    }
    if let Some(rest) = loc.strip_prefix("//") {
        return Some(format!("{}://{rest}", &base[..scheme_end]));
    }
    let after = scheme_end + 3;
    let origin_end = base[after..].find(['/', '?', '#']).map_or(base.len(), |i| after + i);
    let origin = &base[..origin_end];
    if loc.starts_with('/') {
        return Some(format!("{origin}{loc}"));
    }
    let path = &base[origin_end..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    let dir = if dir.is_empty() { "/" } else { dir };
    Some(format!("{origin}{dir}{loc}"))
}

/// GET `url`, following up to [`MAX_REDIRECTS`] redirects. Every hop (not
/// only the first and the last) must pass [`manifest::url_allowed_with`],
/// and the whole exchange (including reading the body, which the returned
/// response's reader inherits) must finish within `net.deadline`.
fn get(url: &str, net: Net) -> Result<ureq::Response, Error> {
    let started = Instant::now();
    let agent = agent();
    let mut cur = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        if !manifest::url_allowed_with(&cur, net.loopback) {
            return Err(Error::Url(cur));
        }
        let left = net.deadline.checked_sub(started.elapsed()).filter(|d| !d.is_zero()).ok_or_else(|| Error::Net("timed out".into()))?;
        match agent.get(&cur).timeout(left).call() {
            Ok(r) if (300..400).contains(&r.status()) => {
                let loc = r.header("location").ok_or_else(|| Error::Net(format!("HTTP {} without a Location from {cur}", r.status())))?;
                cur = resolve_location(&cur, loc).ok_or_else(|| Error::Url(loc.to_string()))?;
            }
            Ok(r) => return Ok(r),
            Err(ureq::Error::Status(code, _)) => return Err(Error::Net(format!("HTTP {code} from {cur}"))),
            Err(e) => return Err(Error::Net(e.to_string())),
        }
    }
    Err(Error::Net(format!("too many redirects from {url}")))
}

/// Download and parse the feed (no verification).
pub fn fetch_manifest(url: &str) -> Result<Manifest, Error> {
    fetch_manifest_with(url, Net::release(FEED_DEADLINE))
}

fn fetch_manifest_with(url: &str, net: Net) -> Result<Manifest, Error> {
    let r = get(url, net)?;
    let mut body = String::new();
    r.into_reader().take(MAX_FEED).read_to_string(&mut body).map_err(|e| Error::Net(e.to_string()))?;
    Ok(Manifest::parse(&body)?)
}

/// Check the channel's feed against this build.
pub fn check(channel: &str) -> Result<Check, Error> {
    check_with(&crate::feed_url(channel), &crate::version(), channel, &crate::trusted_keys())
}

pub fn check_with(url: &str, current: &Version, channel: &str, keys: &[ed25519_dalek::VerifyingKey]) -> Result<Check, Error> {
    crate::log(&format!("check: {url} (current {current}, channel {channel})"));
    let r = fetch_manifest(url).and_then(|m| {
        let d = manifest::decide(&m, current, channel, keys)?;
        Ok(Check { manifest: m, decision: d })
    });
    match &r {
        Ok(c) => crate::log(&format!("check: feed {} -> {:?}", c.manifest.version, c.decision)),
        Err(e) => crate::log(&format!("check failed: {e}")),
    }
    r
}

/// File name of a verified download.
pub fn setup_file_name(m: &Manifest) -> String {
    let v: String = m.version.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')).collect();
    format!("LimeSetup-{v}.exe")
}

/// Hash + size of a file.
pub fn file_digest(p: &Path) -> std::io::Result<(u64, String)> {
    digest_reader(std::fs::File::open(p)?)
}

fn digest_reader(mut f: impl Read) -> std::io::Result<(u64, String)> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        n += k as u64;
        h.update(&buf[..k]);
    }
    Ok((n, h.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}

/// Download the setup of a verified manifest into `dir`, checking size and
/// SHA-256. Reuses an earlier complete download. `progress(done, total)`.
/// The whole download must finish within [`download_deadline`].
pub fn download(m: &Manifest, dir: &Path, cancel: &AtomicBool, progress: impl FnMut(u64, u64)) -> Result<PathBuf, Error> {
    download_with(m, dir, cancel, Net::release(download_deadline(m.setup.size)), progress)
}

fn download_with(m: &Manifest, dir: &Path, cancel: &AtomicBool, net: Net, mut progress: impl FnMut(u64, u64)) -> Result<PathBuf, Error> {
    std::fs::create_dir_all(dir)?;
    let dest = dir.join(setup_file_name(m));
    let total = m.setup.size;
    if let Ok((n, h)) = file_digest(&dest) {
        if n == total && h == m.setup.sha256 {
            crate::log(&format!("download: reusing {}", dest.display()));
            progress(total, total);
            return Ok(dest);
        }
        let _ = std::fs::remove_file(&dest);
    }
    crate::log(&format!("download: {} ({total} bytes)", m.setup.url));
    let part = dest.with_extension("exe.part");
    let r = (|| -> Result<(), Error> {
        let started = Instant::now();
        let resp = get(&m.setup.url, net)?;
        let mut rd = resp.into_reader().take(total + 1);
        let mut f = std::fs::File::create(&part)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut done = 0u64;
        progress(0, total);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if started.elapsed() > net.deadline {
                return Err(Error::Net("the download took too long".into()));
            }
            let k = rd.read(&mut buf).map_err(|e| if started.elapsed() > net.deadline { Error::Net("the download took too long".into()) } else { Error::Net(e.to_string()) })?;
            if k == 0 {
                break;
            }
            done += k as u64;
            if done > total {
                return Err(Error::Size { expected: total, got: done });
            }
            h.update(&buf[..k]);
            f.write_all(&buf[..k])?;
            progress(done, total);
        }
        f.flush()?;
        f.sync_all()?;
        drop(f);
        if done != total {
            return Err(Error::Size { expected: total, got: done });
        }
        let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != m.setup.sha256 {
            return Err(Error::Hash { expected: m.setup.sha256.clone(), got });
        }
        Ok(())
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_file(&part);
        crate::log(&format!("download failed: {e}"));
        return Err(e);
    }
    std::fs::rename(&part, &dest)?;
    crate::log(&format!("download: verified {}", dest.display()));
    // Older downloads are no longer needed.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p != dest && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("LimeSetup-")) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(dest)
}

/// Re-check a downloaded setup right before running it (it sat on disk).
pub fn verify_file(m: &Manifest, p: &Path) -> Result<(), Error> {
    open_verified(m, p).map(drop)
}

fn check_digest(m: &Manifest, (n, h): (u64, String)) -> Result<(), Error> {
    if n != m.setup.size {
        return Err(Error::Size { expected: m.setup.size, got: n });
    }
    if h != m.setup.sha256 {
        return Err(Error::Hash { expected: m.setup.sha256.clone(), got: h });
    }
    Ok(())
}

/// Open `p` for reading with sharing limited to other readers (Windows:
/// `FILE_SHARE_READ` only, so nobody can write, rename or delete it while
/// the handle is open), then hash it through that handle. Keep the returned
/// handle until the setup process has been created: the bytes that run are
/// the bytes that were checked.
pub fn open_verified(m: &Manifest, p: &Path) -> Result<std::fs::File, Error> {
    let mut f = open_read_locked(p)?;
    check_digest(m, digest_reader(&mut f)?)?;
    Ok(f)
}

#[cfg(windows)]
fn open_read_locked(p: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(p)
}

#[cfg(not(windows))]
fn open_read_locked(p: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(p)
}

/// Start the verified setup in silent update mode: it waits for process
/// `wait_pid` to exit, installs into `install_dir` (keeping the previous
/// files until the new ones are in place) and, with `relaunch`, starts Lime.
pub fn launch_setup(m: &Manifest, setup: &Path, install_dir: &Path, wait_pid: u32, relaunch: bool) -> Result<(), Error> {
    // Held (deny write/delete) from the hash check until the process exists.
    let lock = open_verified(m, setup)?;
    let mut c = std::process::Command::new(setup);
    c.arg("/S").arg("/update").arg(format!("/waitpid={wait_pid}"));
    if relaunch {
        c.arg("/relaunch");
    }
    // NSIS convention: /D= comes last and may contain spaces.
    c.arg(format!("/D={}", install_dir.display()));
    crate::log(&format!("apply: {} -> {} (wait for pid {wait_pid})", setup.display(), install_dir.display()));
    c.spawn()?;
    drop(lock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::SetupFile;
    use std::net::{TcpListener, TcpStream};

    type Handler = Box<dyn FnOnce(TcpStream) + Send>;

    /// Loopback HTTP server: the n-th connection is answered by the n-th handler.
    fn serve(handlers: Vec<Handler>) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for h in handlers {
                let Ok((mut s, _)) = l.accept() else { return };
                let mut req = Vec::new();
                let mut b = [0u8; 1];
                while !req.ends_with(b"\r\n\r\n") && s.read(&mut b).map(|n| n == 1).unwrap_or(false) {
                    req.push(b[0]);
                }
                h(s);
            }
        });
        port
    }

    fn reply(text: String) -> Handler {
        Box::new(move |mut s: TcpStream| {
            let _ = s.write_all(text.as_bytes());
        })
    }

    fn redirect(to: &str) -> Handler {
        reply(format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"))
    }

    fn dev(deadline_ms: u64) -> Net {
        Net { loopback: true, deadline: Duration::from_millis(deadline_ms) }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lime-update-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn manifest_for(url: String, size: u64, sha256: String) -> Manifest {
        Manifest {
            format: manifest::FORMAT,
            product: manifest::PRODUCT.into(),
            channel: "alpha".into(),
            version: "0.1.0-alpha.9".into(),
            release_date: "2026-11-25".into(),
            min_supported_version: "0.1.0-alpha.1".into(),
            notes: String::new(),
            page_url: String::new(),
            setup: SetupFile { url, size, sha256 },
            expires: crate::unix_now() + manifest::DEFAULT_VALIDITY,
            key_id: String::new(),
            signature: String::new(),
        }
    }

    #[test]
    fn location_resolution() {
        let b = "https://h.example:8443/a/b/feed.json?x=1";
        assert_eq!(resolve_location(b, "/c").as_deref(), Some("https://h.example:8443/c"));
        assert_eq!(resolve_location(b, "c.json").as_deref(), Some("https://h.example:8443/a/b/c.json"));
        assert_eq!(resolve_location(b, "//cdn.example/x").as_deref(), Some("https://cdn.example/x"));
        assert_eq!(resolve_location(b, "http://evil.example/x").as_deref(), Some("http://evil.example/x"));
        assert_eq!(resolve_location("https://h", "x").as_deref(), Some("https://h/x"));
        assert_eq!(resolve_location(b, "  "), None);
    }

    #[test]
    fn redirect_hop_to_plain_http_is_refused() {
        // Even with loopback allowed (dev), a hop to a non-loopback http URL
        // is refused before it is requested.
        let port = serve(vec![redirect("http://example.invalid/alpha.json")]);
        match fetch_manifest_with(&format!("http://127.0.0.1:{port}/alpha.json"), dev(10_000)) {
            Err(Error::Url(u)) => assert_eq!(u, "http://example.invalid/alpha.json"),
            other => panic!("expected a refused redirect, got {other:?}"),
        }
        // An intermediate hop is checked too: loopback -> loopback (relative)
        // -> http elsewhere -> (never reached).
        let port = serve(vec![redirect("/hop2"), redirect("http://example.invalid/final.json")]);
        assert!(matches!(fetch_manifest_with(&format!("http://127.0.0.1:{port}/a"), dev(10_000)), Err(Error::Url(_))));
        // Allowed hops are followed.
        let body = "{";
        let port = serve(vec![redirect("/next"), reply(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()))]);
        assert!(matches!(fetch_manifest_with(&format!("http://127.0.0.1:{port}/a"), dev(10_000)), Err(Error::Feed(manifest::Error::Json(_)))));
        // Release policy: no plain-http loopback at all.
        let rel = Net { loopback: false, deadline: Duration::from_secs(5) };
        assert!(matches!(fetch_manifest_with("http://127.0.0.1:9/alpha.json", rel), Err(Error::Url(_))));
    }

    #[test]
    fn download_deadline_cuts_off_a_trickling_server() {
        let size = 100_000u64;
        let trickle: Handler = Box::new(move |mut s: TcpStream| {
            if s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n").as_bytes()).is_err() {
                return;
            }
            // One byte every 50 ms: never idle long enough for a read timeout.
            for _ in 0..size {
                if s.write_all(b"x").and_then(|_| s.flush()).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let port = serve(vec![trickle]);
        let m = manifest_for(format!("http://127.0.0.1:{port}/LimeSetup.exe"), size, "ab".repeat(32));
        let dir = temp_dir("deadline");
        let t = Instant::now();
        let r = download_with(&m, &dir, &AtomicBool::new(false), dev(1_000), |_, _| {});
        assert!(matches!(r, Err(Error::Net(_))), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert!(!dir.join(setup_file_name(&m)).exists());
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none(), "partial download removed");
        let _ = std::fs::remove_dir_all(&dir);
        // The production deadline scales with the size, within bounds.
        assert_eq!(download_deadline(0), Duration::from_secs(600));
        assert!(download_deadline(15 << 20) < Duration::from_secs(900));
        assert_eq!(download_deadline(u64::MAX), Duration::from_secs(4 * 3600));
    }

    #[cfg(windows)]
    #[test]
    fn verified_setup_is_locked_until_the_process_starts() {
        let dir = temp_dir("lock");
        let exe = dir.join("LimeSetup-test.exe");
        let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        std::fs::copy(sys.join(r"System32\whoami.exe"), &exe).unwrap();
        let (size, sha) = file_digest(&exe).unwrap();
        let m = manifest_for("https://example.invalid/LimeSetup.exe".into(), size, sha);

        let held = open_verified(&m, &exe).unwrap();
        // While held: no writing, deleting or renaming the verified file.
        assert!(std::fs::OpenOptions::new().write(true).open(&exe).is_err(), "write open must fail");
        assert!(std::fs::remove_file(&exe).is_err(), "delete must fail");
        assert!(std::fs::rename(&exe, dir.join("other.exe")).is_err(), "rename must fail");
        // ...but the process can still be created from it.
        let out = std::process::Command::new(&exe).output().unwrap();
        assert!(out.status.success());
        drop(held);

        // A modified file is refused.
        std::fs::OpenOptions::new().append(true).open(&exe).unwrap().write_all(b"!").unwrap();
        assert!(matches!(open_verified(&m, &exe), Err(Error::Size { .. })));
        let mut m2 = m.clone();
        m2.setup.size += 1;
        m2.setup.sha256 = "00".repeat(32);
        assert!(matches!(verify_file(&m2, &exe), Err(Error::Hash { .. })));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
