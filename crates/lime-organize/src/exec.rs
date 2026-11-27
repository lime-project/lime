//! Executing plans, the undo journal, and undo.

use crate::{inside, lower, Move, Op, Plan};
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// One completed operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub id: i64,
    pub op: Op,
    pub from: PathBuf,
    pub to: PathBuf,
    /// Size of `to` right after the operation (absent in old journals).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Modification time of `to` (ns since the Unix epoch) right after the
    /// operation (absent in old journals).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_ns: Option<u64>,
}

impl JournalEntry {
    /// An entry for a completed operation, fingerprinting `to` (size + mtime)
    /// so undo can tell whether the file is still the one Lime wrote.
    pub fn new(id: i64, op: Op, from: PathBuf, to: PathBuf) -> Self {
        let (size, mtime_ns) = fingerprint(&to).map_or((None, None), |(s, m)| (Some(s), m));
        JournalEntry { id, op, from, to, size, mtime_ns }
    }
}

fn fingerprint(p: &Path) -> Option<(u64, Option<u64>)> {
    let md = std::fs::symlink_metadata(p).ok().filter(|m| m.is_file())?;
    let mt = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_nanos()).ok());
    Some((md.len(), mt))
}

impl Journal {
    /// Lime itself changed the file now at `path` (e.g. wrote tags into a
    /// copy it made): re-fingerprint the entry that produced it and, through
    /// any chain of moves, the copy it came from, so undo still recognises
    /// the file as Lime's.
    pub fn refresh(&mut self, path: &Path) {
        let Some((size, mtime)) = fingerprint(path) else { return };
        let mut cur = lower(path);
        for e in self.entries.iter_mut().rev() {
            if lower(&e.to) != cur {
                continue;
            }
            e.size = Some(size);
            e.mtime_ns = mtime;
            match e.op {
                Op::Move => cur = lower(&e.from),
                Op::Copy => break,
            }
        }
    }
}

/// Is the file at `e.to` still the copy this entry recorded? With a recorded
/// fingerprint: size (and mtime, when recorded) must match. Old journals
/// without one: the copy must still be byte-identical to its source (and
/// not be the source itself); otherwise it is left alone.
fn still_our_copy(e: &JournalEntry) -> io::Result<bool> {
    let Some((size, mtime)) = fingerprint(&e.to) else { return Ok(false) };
    match e.size {
        Some(want) => Ok(size == want && (e.mtime_ns.is_none() || mtime == e.mtime_ns)),
        None => Ok(lower(&e.from) != lower(&e.to) && e.from.is_file() && same_contents(&e.from, &e.to)?),
    }
}

/// Record of an [`execute`] run; enough to [`undo`] it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    pub version: u32,
    /// Seconds since the Unix epoch.
    pub created: u64,
    pub root: PathBuf,
    /// Completed operations, in execution order.
    pub entries: Vec<JournalEntry>,
    /// Folders created for targets, parents before children.
    pub created_dirs: Vec<PathBuf>,
    /// Emptied source folders that were removed.
    pub removed_dirs: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub struct ExecReport {
    /// Completed operations (update the library's paths from these).
    pub done: Vec<Move>,
    pub failed: Vec<(Move, String)>,
    pub journal: Journal,
    /// Error writing the journal file, if any (the moves still happened).
    pub journal_error: Option<String>,
}

#[derive(Debug, Default)]
pub struct UndoReport {
    /// Entries reversed (for `Move`: file is back at `from`; for `Copy`:
    /// the copy at `to` was deleted).
    pub restored: Vec<JournalEntry>,
    pub failed: Vec<(JournalEntry, String)>,
}

pub fn save_journal(j: &Journal, path: &Path) -> io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(j).map_err(io::Error::other)?)?;
    std::fs::rename(&tmp, path)
}

pub fn load_journal(path: &Path) -> io::Result<Journal> {
    serde_json::from_slice(&std::fs::read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Perform `plan`. If `journal_path` is given the journal is written there
/// (and refreshed every 50 operations, so a crash mid-run is still
/// undoable). Existing files are never overwritten.
pub fn execute(plan: &Plan, journal_path: Option<&Path>) -> ExecReport {
    execute_inner(plan, journal_path, false)
}

pub(crate) fn execute_inner(plan: &Plan, journal_path: Option<&Path>, force_copy: bool) -> ExecReport {
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut r = ExecReport {
        journal: Journal { version: 1, created, root: plan.root.clone(), ..Default::default() },
        ..Default::default()
    };
    let save = |r: &mut ExecReport| {
        if let Some(p) = journal_path {
            if let Err(e) = save_journal(&r.journal, p) {
                r.journal_error = Some(e.to_string());
            }
        }
    };
    for (i, m) in plan.moves.iter().enumerate() {
        match do_one(m, &mut r.journal.created_dirs, force_copy) {
            Ok(()) => {
                r.journal.entries.push(JournalEntry::new(m.id, m.op, m.from.clone(), m.to.clone()));
                r.done.push(m.clone());
            }
            Err(e) => r.failed.push((m.clone(), e.to_string())),
        }
        if i % 50 == 49 {
            save(&mut r);
        }
    }
    // Remove source folders the moves emptied, never the root or above.
    let mut dirs: Vec<PathBuf> =
        r.done.iter().filter(|m| m.op == Op::Move).filter_map(|m| m.from.parent().map(Path::to_path_buf)).collect();
    dirs.sort();
    dirs.dedup();
    for d in dirs {
        let mut cur = Some(d.as_path());
        while let Some(dir) = cur.filter(|c| inside(&plan.root, c)) {
            if std::fs::remove_dir(dir).is_err() {
                break; // not empty (or in use)
            }
            r.journal.removed_dirs.push(dir.to_path_buf());
            cur = dir.parent();
        }
    }
    save(&mut r);
    r
}

fn do_one(m: &Move, created_dirs: &mut Vec<PathBuf>, force_copy: bool) -> io::Result<()> {
    if !m.from.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "source missing"));
    }
    let case_only = lower(&m.from) == lower(&m.to);
    if !case_only && m.to.exists() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "target exists"));
    }
    if let Some(parent) = m.to.parent() {
        create_dirs(parent, created_dirs)?;
    }
    match m.op {
        Op::Copy => copy_verified(&m.from, &m.to),
        Op::Move => move_file(&m.from, &m.to, force_copy),
    }
}

/// `create_dir_all`, recording each folder it had to create.
fn create_dirs(dir: &Path, created: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut cur = Some(dir);
    while let Some(d) = cur.filter(|d| !d.as_os_str().is_empty() && !d.exists()) {
        missing.push(d.to_path_buf());
        cur = d.parent();
    }
    for d in missing.into_iter().rev() {
        std::fs::create_dir(&d).or_else(|e| if d.is_dir() { Ok(()) } else { Err(e) })?;
        created.push(d);
    }
    Ok(())
}

fn is_cross_device(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::CrossesDevices
        || e.raw_os_error() == Some(if cfg!(windows) { 17 } else { 18 }) // ERROR_NOT_SAME_DEVICE / EXDEV
}

/// Rename; across volumes fall back to copy + verify + delete.
pub(crate) fn move_file(from: &Path, to: &Path, force_copy: bool) -> io::Result<()> {
    if !force_copy {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if !is_cross_device(&e) => return Err(e),
            Err(_) => {}
        }
    }
    copy_verified(from, to)?;
    if let Err(e) = std::fs::remove_file(from) {
        // Can't delete the source (in use / read-only): undo the copy so
        // the file exists exactly once.
        let _ = std::fs::remove_file(to);
        return Err(e);
    }
    Ok(())
}

/// Copy to a temporary name beside the target, compare byte-for-byte, then
/// rename into place.
pub(crate) fn copy_verified(from: &Path, to: &Path) -> io::Result<()> {
    let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = to.with_file_name(format!(".{name}.lime-part"));
    let res = (|| {
        std::fs::copy(from, &tmp)?;
        if !same_contents(from, &tmp)? {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "copy verification failed"));
        }
        if to.exists() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "target exists"));
        }
        std::fs::rename(&tmp, to)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let (fa, fb) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ra, mut rb) = (io::BufReader::with_capacity(1 << 20, fa), io::BufReader::with_capacity(1 << 20, fb));
    let (mut ba, mut bb) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = read_full(&mut ra, &mut ba)?;
        let m = read_full(&mut rb, &mut bb)?;
        if n != m || ba[..n] != bb[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Reverse a journal: moved files go back (re-creating their folders),
/// copies are deleted, folders the run created are removed if empty.
/// Entries whose files have since changed place are reported as failed.
pub fn undo(j: &Journal) -> UndoReport {
    let mut r = UndoReport::default();
    let mut scratch = Vec::new();
    for e in j.entries.iter().rev() {
        let res = (|| -> io::Result<()> {
            match e.op {
                Op::Move => {
                    let case_only = lower(&e.from) == lower(&e.to);
                    if !e.to.is_file() {
                        return Err(io::Error::new(io::ErrorKind::NotFound, "moved file is gone"));
                    }
                    if !case_only && e.from.exists() {
                        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "original location is occupied"));
                    }
                    if let Some(p) = e.from.parent() {
                        create_dirs(p, &mut scratch)?;
                    }
                    move_file(&e.to, &e.from, false)
                }
                Op::Copy => {
                    if std::fs::symlink_metadata(&e.to).is_err() {
                        return Ok(()); // already gone
                    }
                    if !still_our_copy(e)? {
                        return Err(io::Error::other("file changed since Lime wrote it; left in place"));
                    }
                    match std::fs::remove_file(&e.to) {
                        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
                        _ => Ok(()),
                    }
                }
            }
        })();
        match res {
            Ok(()) => r.restored.push(e.clone()),
            Err(err) => r.failed.push((e.clone(), err.to_string())),
        }
    }
    for d in j.created_dirs.iter().rev() {
        let _ = std::fs::remove_dir(d); // only succeeds when empty
    }
    r
}
