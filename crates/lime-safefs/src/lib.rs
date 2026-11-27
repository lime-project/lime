//! Safe file operations confined to a root directory (a sync destination,
//! an iPod volume).
//!
//! Everything a sync does on a target — create folders, write, rename,
//! delete — goes through a [`SafeRoot`]:
//!
//! * relative paths from on-target metadata (manifests, device database) are
//!   validated strictly ([`validate_rel`]): `/`-separated, no empty / `.` /
//!   `..` components, no `\ : * ? " < > |` or control characters, no
//!   reserved device names, no trailing dots or spaces;
//! * every existing component below the root is checked with
//!   `symlink_metadata` and reparse points (junctions, symlinks, mount
//!   points) are refused, so nothing is followed out of the root;
//! * deletes open the object itself (`FILE_FLAG_OPEN_REPARSE_POINT`), check
//!   on the handle that it is a plain file (or an empty folder) whose final
//!   path is inside the canonical root, and delete through that handle —
//!   the check and the delete apply to the same object.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// Longest accepted path component (characters).
pub const MAX_COMPONENT_LEN: usize = 255;

/// Device names Windows maps regardless of extension (`NUL.txt` is `NUL`).
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "COM\u{b9}", "COM\u{b2}", "COM\u{b3}", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    "LPT\u{b9}", "LPT\u{b2}", "LPT\u{b3}",
];

/// Whether `name` (one path component) is a Windows device name such as
/// `CON`, `nul.txt` or `COM1 .mp3`.
pub fn is_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    RESERVED.contains(&stem.as_str())
}

/// Why a relative path was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelError {
    Empty,
    EmptyComponent,
    DotComponent,
    BadChar(char),
    Reserved(String),
    TrailingDotOrSpace,
    TooLong,
}

impl std::fmt::Display for RelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RelError::Empty => write!(f, "empty path"),
            RelError::EmptyComponent => write!(f, "empty path component (absolute path or '//')"),
            RelError::DotComponent => write!(f, "'.' or '..' component"),
            RelError::BadChar(c) => write!(f, "forbidden character {c:?}"),
            RelError::Reserved(n) => write!(f, "reserved device name {n:?}"),
            RelError::TrailingDotOrSpace => write!(f, "component ends with a dot or space"),
            RelError::TooLong => write!(f, "component longer than {MAX_COMPONENT_LEN} characters"),
        }
    }
}

impl std::error::Error for RelError {}

/// Check one path component (a file or folder name).
pub fn check_component(c: &str) -> Result<(), RelError> {
    if c.is_empty() {
        return Err(RelError::EmptyComponent);
    }
    if c == "." || c == ".." {
        return Err(RelError::DotComponent);
    }
    if let Some(ch) = c.chars().find(|&ch| ch.is_control() || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return Err(RelError::BadChar(ch));
    }
    if c.ends_with(['.', ' ']) {
        return Err(RelError::TrailingDotOrSpace);
    }
    if is_reserved_name(c) {
        return Err(RelError::Reserved(c.to_string()));
    }
    if c.chars().count() > MAX_COMPONENT_LEN {
        return Err(RelError::TooLong);
    }
    Ok(())
}

/// Validate a `/`-separated relative path and return its components.
pub fn validate_rel(rel: &str) -> Result<Vec<&str>, RelError> {
    if rel.is_empty() {
        return Err(RelError::Empty);
    }
    let parts: Vec<&str> = rel.split('/').collect();
    for c in &parts {
        check_component(c)?;
    }
    Ok(parts)
}

fn denied(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, msg)
}

/// Whether metadata (from `symlink_metadata`) describes a reparse point
/// (junction, symlink, mount point, cloud placeholder…).
pub fn is_reparse(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0 || m.file_type().is_symlink()
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}

/// A directory all operations are confined to.
#[derive(Debug, Clone)]
pub struct SafeRoot {
    /// The root as given (made absolute).
    given: PathBuf,
    /// The root with links resolved.
    canon: PathBuf,
}

impl SafeRoot {
    /// Open an existing directory as a root. The root itself may be reached
    /// through a link (a mounted volume); nothing below it may be.
    pub fn open(root: &Path) -> io::Result<SafeRoot> {
        let given = std::path::absolute(root)?;
        let canon = std::fs::canonicalize(&given)?;
        if !std::fs::metadata(&canon)?.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} is not a folder", root.display())));
        }
        Ok(SafeRoot { given, canon })
    }

    /// The canonical root.
    pub fn path(&self) -> &Path {
        &self.canon
    }

    /// Components of `p` below the root (all [`Component::Normal`]).
    fn relative(&self, p: &Path) -> io::Result<PathBuf> {
        let abs = if p.is_absolute() { p.to_path_buf() } else { std::path::absolute(p)? };
        let rel = abs
            .strip_prefix(&self.canon)
            .or_else(|_| abs.strip_prefix(&self.given))
            .map_err(|_| denied(format!("{} is outside {}", p.display(), self.given.display())))?;
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(denied(format!("{}: not a plain path below {}", p.display(), self.given.display())));
        }
        Ok(rel.to_path_buf())
    }

    /// Validate a `/`-separated relative path ([`validate_rel`]) and
    /// [`check`](Self::check) it.
    pub fn join_rel(&self, rel: &str) -> io::Result<PathBuf> {
        let parts = validate_rel(rel).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{rel:?}: {e}")))?;
        let mut p = self.canon.clone();
        for c in parts {
            p.push(c);
        }
        self.check(&p)
    }

    /// Check that `p` lies below the root and that none of its existing
    /// components (including `p` itself) is a reparse point, and that every
    /// existing parent is a folder. Returns the path rebased on the
    /// canonical root.
    pub fn check(&self, p: &Path) -> io::Result<PathBuf> {
        let rel = self.relative(p)?;
        let comps: Vec<_> = rel.components().collect();
        let mut cur = self.canon.clone();
        let mut exists = true;
        for (i, c) in comps.iter().enumerate() {
            cur.push(c);
            if !exists {
                continue;
            }
            match std::fs::symlink_metadata(&cur) {
                Ok(m) => {
                    if is_reparse(&m) {
                        return Err(denied(format!("{} is a link (junction / symlink); refusing to follow it", cur.display())));
                    }
                    if i + 1 < comps.len() && !m.is_dir() {
                        return Err(denied(format!("{} is not a folder", cur.display())));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => exists = false,
                Err(e) => return Err(e),
            }
        }
        Ok(cur)
    }

    /// Like [`check`](Self::check), for a path that must exist and be a
    /// plain folder (or the root itself).
    pub fn check_dir(&self, p: &Path) -> io::Result<PathBuf> {
        let full = self.check(p)?;
        if !std::fs::symlink_metadata(&full)?.is_dir() {
            return Err(denied(format!("{} is not a folder", full.display())));
        }
        Ok(full)
    }

    /// Delete the plain file `p` (never a link, never outside the root).
    pub fn remove_file(&self, p: &Path) -> io::Result<()> {
        let full = self.check(p)?;
        if full == self.canon {
            return Err(denied("refusing to delete the root".into()));
        }
        imp::delete(&full, &self.canon, false)
    }

    /// Delete the empty folder `p` (never a link, never the root).
    pub fn remove_empty_dir(&self, p: &Path) -> io::Result<()> {
        let full = self.check(p)?;
        if full == self.canon {
            return Err(denied("refusing to delete the root".into()));
        }
        imp::delete(&full, &self.canon, true)
    }

    /// Create `dir` and its missing parents below the root, refusing links
    /// on the way. Returns the folders that were created (outermost first).
    pub fn create_dir_all(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let rel = self.relative(dir)?;
        let mut cur = self.canon.clone();
        let mut created = Vec::new();
        for c in rel.components() {
            cur.push(c);
            match std::fs::symlink_metadata(&cur) {
                Ok(m) if is_reparse(&m) => return Err(denied(format!("{} is a link (junction / symlink); refusing to follow it", cur.display()))),
                Ok(m) if !m.is_dir() => return Err(denied(format!("{} is not a folder", cur.display()))),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => match std::fs::create_dir(&cur) {
                    Ok(()) => created.push(cur.clone()),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        let m = std::fs::symlink_metadata(&cur)?;
                        if is_reparse(&m) || !m.is_dir() {
                            return Err(denied(format!("{} is not a plain folder", cur.display())));
                        }
                    }
                    Err(e) => return Err(e),
                },
                Err(e) => return Err(e),
            }
        }
        Ok(created)
    }

    /// Create a new file (fails if anything, a link included, is there).
    pub fn create_new(&self, p: &Path) -> io::Result<std::fs::File> {
        let full = self.check(p)?;
        std::fs::OpenOptions::new().write(true).create_new(true).open(full)
    }

    /// Rename `from` to `to` (both below the root, no links). With
    /// `replace`, an existing plain file at `to` is replaced; otherwise an
    /// existing `to` is an error.
    pub fn rename(&self, from: &Path, to: &Path, replace: bool) -> io::Result<()> {
        let a = self.check(from)?;
        let b = self.check(to)?;
        match std::fs::symlink_metadata(&b) {
            Ok(_) if !replace => return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} already exists", b.display()))),
            Ok(m) if m.is_dir() => return Err(denied(format!("{} is a folder", b.display()))),
            _ => {}
        }
        std::fs::rename(a, b)
    }

    /// A fresh temporary name next to `dest` (`.name.tag-…`).
    pub fn temp_path(&self, dest: &Path, tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        dest.with_file_name(format!(".{name}.{tag}-{:x}{nanos:x}{n:x}", std::process::id()))
    }

    /// Write `data` to `dest` atomically (new temp file, sync, rename over
    /// `dest`), creating missing parent folders.
    pub fn write_atomic(&self, dest: &Path, data: &[u8]) -> io::Result<()> {
        use std::io::Write;
        if let Some(d) = dest.parent() {
            self.create_dir_all(d)?;
        }
        let tmp = self.temp_path(dest, "lime-tmp");
        let r = (|| {
            let mut f = self.create_new(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
            drop(f);
            self.rename(&tmp, dest, true)
        })();
        if r.is_err() {
            let _ = self.remove_file(&tmp);
        }
        r
    }

    /// Copy `src` (anywhere) to `dst` below the root through a temp file,
    /// with progress and cancel. Replaces an existing plain file at `dst`.
    /// `Ok(false)` = cancelled (nothing left behind).
    pub fn copy_into(
        &self,
        src: &Path,
        dst: &Path,
        on_bytes: &mut dyn FnMut(u64),
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<bool> {
        use std::io::{Read, Write};
        if let Some(d) = dst.parent() {
            self.create_dir_all(d)?;
        }
        let tmp = self.temp_path(dst, "lime-part");
        let res = (|| {
            let mut r = std::fs::File::open(src)?;
            let mut w = self.create_new(&tmp)?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Ok(false);
                }
                let n = r.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                w.write_all(&buf[..n])?;
                on_bytes(n as u64);
            }
            w.flush()?;
            drop(w);
            self.rename(&tmp, dst, true)?;
            Ok(true)
        })();
        if !matches!(res, Ok(true)) {
            let _ = self.remove_file(&tmp);
        }
        res
    }
}

/// A stable id for the folder `root`: volume serial number + the path on
/// that volume (lower case), so a USB stick keeps its id under another
/// drive letter.
pub fn target_id(root: &Path) -> io::Result<String> {
    imp::target_id(root)
}

/// 64-bit FNV-1a of `s` as 16 hex digits (file names for per-target records).
pub fn fnv_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

#[cfg(windows)]
mod imp {
    use super::denied;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileDispositionInfo, GetFileInformationByHandle, GetFinalPathNameByHandleW, SetFileInformationByHandle,
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, VOLUME_NAME_DOS,
    };

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a handle we opened and own.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(p: &Path, access: u32) -> io::Result<Handle> {
        let wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: NUL-terminated wide path; no security attributes or template.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Handle(h))
    }

    fn info(h: &Handle) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        // SAFETY: zeroed POD out-struct, valid handle.
        let mut fi: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(h.0, &mut fi) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fi)
    }

    fn final_path(h: &Handle) -> io::Result<String> {
        let mut buf = vec![0u16; 1024];
        loop {
            // SAFETY: buffer of buf.len() u16s.
            let n = unsafe { GetFinalPathNameByHandleW(h.0, buf.as_mut_ptr(), buf.len() as u32, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS) } as usize;
            if n == 0 {
                return Err(io::Error::last_os_error());
            }
            if n < buf.len() {
                return Ok(String::from_utf16_lossy(&buf[..n]));
            }
            buf.resize(n + 1, 0);
        }
    }

    /// Whether `p` (a final path) is strictly below `root` (canonical).
    fn inside(p: &str, root: &Path) -> bool {
        let r = root.to_string_lossy().to_lowercase();
        let r = r.trim_end_matches('\\');
        let p = p.to_lowercase();
        p.len() > r.len() + 1 && p.starts_with(r) && p.as_bytes()[r.len()] == b'\\'
    }

    pub(super) fn delete(p: &Path, root: &Path, dir: bool) -> io::Result<()> {
        let h = open(p, DELETE | FILE_READ_ATTRIBUTES)?;
        let fi = info(&h)?;
        if fi.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(denied(format!("{} is a link (junction / symlink); not deleting it", p.display())));
        }
        if (fi.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != dir {
            return Err(denied(format!("{} is not a {}", p.display(), if dir { "folder" } else { "file" })));
        }
        let fp = final_path(&h)?;
        if !inside(&fp, root) {
            return Err(denied(format!("{} resolves to {fp}, outside {}; not deleting it", p.display(), root.display())));
        }
        let d = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        // SAFETY: valid handle opened with DELETE access; correctly sized info struct.
        let ok = unsafe {
            SetFileInformationByHandle(h.0, FileDispositionInfo, &d as *const _ as *const core::ffi::c_void, std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn target_id(root: &Path) -> io::Result<String> {
        let h = open(root, FILE_READ_ATTRIBUTES)?;
        let fi = info(&h)?;
        let fp = final_path(&h)?.to_lowercase();
        // `\\?\d:\music` → `\music`; UNC paths are kept whole.
        let rest = match fp.strip_prefix(r"\\?\") {
            Some(s) if s.len() >= 2 && s.as_bytes()[1] == b':' => s[2..].to_string(),
            _ => fp.clone(),
        };
        let rest = rest.trim_end_matches('\\');
        Ok(format!("{:08x}|{}", fi.dwVolumeSerialNumber, if rest.is_empty() { "\\" } else { rest }))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::denied;
    use std::io;
    use std::path::Path;

    pub(super) fn delete(p: &Path, root: &Path, dir: bool) -> io::Result<()> {
        let m = std::fs::symlink_metadata(p)?;
        if super::is_reparse(&m) || m.is_dir() != dir {
            return Err(denied(format!("{}: not a plain {}", p.display(), if dir { "folder" } else { "file" })));
        }
        let parent = std::fs::canonicalize(p.parent().unwrap_or(p))?;
        if !parent.starts_with(root) {
            return Err(denied(format!("{} is outside {}", p.display(), root.display())));
        }
        if dir {
            std::fs::remove_dir(p)
        } else {
            std::fs::remove_file(p)
        }
    }

    pub(super) fn target_id(root: &Path) -> io::Result<String> {
        Ok(std::fs::canonicalize(root)?.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests;
