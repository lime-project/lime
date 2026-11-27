//! Library-folder organisation ("keep media folder organised" and
//! "consolidate").
//!
//! 1. [`target_path`] — where one track belongs.
//! 2. [`plan`] — a preview: a list of [`Move`]s with collision suffixes
//!    resolved, plus the tracks that were skipped and why.
//! 3. [`execute`] — performs the plan (same-volume rename, cross-volume
//!    copy + verify + delete), creates folders, removes emptied folders and
//!    writes an undo [`Journal`] (JSON).
//! 4. [`undo`] — reverses a journal.
#![forbid(unsafe_code)]

mod exec;
mod naming;

pub use exec::{execute, load_journal, save_journal, undo, ExecReport, Journal, JournalEntry, UndoReport};
pub use naming::{sanitize_component, track_prefix};

use lime_tags::TrackMeta;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Default per-component limit (the spec's "legacy short names" is 40).
pub const DEFAULT_COMPONENT_MAX: usize = 120;
/// Default budget for the whole path, root included.
pub const DEFAULT_PATH_MAX: usize = 240;
/// Component limit of the "legacy short names" option.
pub const LEGACY_COMPONENT_MAX: usize = 40;

/// A track to place: caller-defined id (e.g. the database row id), current
/// file and its metadata.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: i64,
    pub path: PathBuf,
    pub meta: TrackMeta,
}

impl Item {
    /// Read the metadata from the file's tags.
    pub fn from_file(id: i64, path: &Path) -> Result<Item, lime_tags::Error> {
        Ok(Item { id, path: path.to_path_buf(), meta: lime_tags::read(path)? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Template {
    /// The built-in classic layout:
    /// `<Album Artist|Artist|Unknown Artist>` (or `Compilations`) `\`
    /// `<Album|Unknown Album>` `\` `[D-]TT Title.ext`.
    Default,
    /// A title-format script; `/` or `\` in its output separate folders, the
    /// last component is the file name (extension added from the source).
    /// Besides the usual fields it can use `%tracknumberprefix%` (the
    /// default layout's `D-TT ` prefix), `%compilation%` (`1` when set) and
    /// the `*sort` fields.
    Custom(String),
}

/// Whether the plan moves files into place or copies them (consolidate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Move,
    Copy,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// The folder the layout starts in (e.g. `…\Lime Media\Music`).
    pub root: PathBuf,
    pub template: Template,
    /// `Move` = organise files already in the library folder (files outside
    /// it are skipped); `Copy` = consolidate: copy files from outside the
    /// library folder into it (files already inside are skipped).
    pub op: Op,
    /// Max characters per folder/file name (file name includes prefix,
    /// collision suffix and extension).
    pub component_max: usize,
    /// Max UTF-16 units for the whole path, root included.
    pub path_max: usize,
    /// Try Sort Album Artist / Sort Artist / Sort Album / Sort Name first
    /// (the default layout only).
    pub use_sort_fields: bool,
    pub compilations_folder: String,
    pub unknown_artist: String,
    pub unknown_album: String,
    /// Plan moves for files outside `root` too (Move mode only).
    pub include_outside_root: bool,
}

impl Options {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Options {
            root: root.into(),
            template: Template::Default,
            op: Op::Move,
            component_max: DEFAULT_COMPONENT_MAX,
            path_max: DEFAULT_PATH_MAX,
            use_sort_fields: false,
            compilations_folder: "Compilations".into(),
            unknown_artist: "Unknown Artist".into(),
            unknown_album: "Unknown Album".into(),
            include_outside_root: false,
        }
    }

    /// Consolidate: copy outside files into the library folder.
    pub fn consolidate(root: impl Into<PathBuf>) -> Self {
        Options { op: Op::Copy, ..Options::new(root) }
    }

    /// 40-character components, as the original program used.
    pub fn legacy_short_names(mut self) -> Self {
        self.component_max = LEGACY_COMPONENT_MAX;
        self
    }
}

/// One planned file operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Move {
    pub id: i64,
    pub from: PathBuf,
    pub to: PathBuf,
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// The file is already where it belongs.
    InPlace,
    /// Move mode: file is outside the library folder.
    OutsideRoot,
    /// Copy mode: file is already inside the library folder.
    InsideRoot,
    SourceMissing,
    /// The same source appeared twice in the input.
    Duplicate,
    /// No name fits the path budget.
    PathTooLong,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    pub id: i64,
    pub path: PathBuf,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub root: PathBuf,
    pub moves: Vec<Move>,
    pub skipped: Vec<Skip>,
}

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default()
}

fn lower(p: &Path) -> String {
    p.to_string_lossy().to_lowercase().replace('/', "\\")
}

fn compile_template(o: &Options) -> Option<lime_titleformat::Script> {
    match &o.template {
        Template::Custom(s) => Some(lime_titleformat::compile(s)),
        Template::Default => None,
    }
}

/// Where a track belongs (before collision handling). `None` if no name
/// fits within `path_max`.
pub fn target_path(meta: &TrackMeta, src: &Path, o: &Options) -> Option<PathBuf> {
    let script = compile_template(o);
    let parts = naming::parts_for(meta, src, o, script.as_ref());
    let comps = naming::build(&parts, &ext_of(src), o, naming::wlen(&o.root.to_string_lossy()), 0)?;
    Some(comps.iter().fold(o.root.clone(), |p, c| p.join(c)))
}

/// Case-insensitive view of the file system plus the plan's own claims, so
/// folders that differ only in case are reused and names don't collide.
struct Space {
    listing: HashMap<String, Vec<String>>,
    /// lower-case dir path → spelling chosen for it.
    dir_case: HashMap<String, PathBuf>,
    claimed: HashSet<String>,
}

impl Space {
    fn names_in(&mut self, dir: &Path) -> &Vec<String> {
        self.listing.entry(lower(dir)).or_insert_with(|| {
            std::fs::read_dir(dir)
                .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default()
        })
    }

    /// Resolve `dirs` under `root`, reusing existing/planned spellings.
    fn resolve_dirs(&mut self, root: &Path, dirs: &[String]) -> PathBuf {
        let mut cur = root.to_path_buf();
        for d in dirs {
            let key = lower(&cur.join(d));
            let next = if let Some(p) = self.dir_case.get(&key) {
                p.clone()
            } else {
                let existing = self.names_in(&cur).iter().find(|n| n.to_lowercase() == d.to_lowercase()).cloned();
                let p = cur.join(existing.unwrap_or_else(|| d.clone()));
                self.dir_case.insert(key, p.clone());
                p
            };
            cur = next;
        }
        cur
    }

    fn occupied(&mut self, dir: &Path, name: &str, src: &Path) -> bool {
        let full = dir.join(name);
        if lower(&full) == lower(src) {
            return false;
        }
        self.claimed.contains(&lower(&full)) || self.names_in(dir).iter().any(|n| n.to_lowercase() == name.to_lowercase())
    }
}

fn inside(root: &Path, p: &Path) -> bool {
    let (r, p) = (lower(root), lower(p));
    let r = r.trim_end_matches('\\');
    p.len() > r.len() && p.starts_with(r) && p.as_bytes()[r.len()] == b'\\'
}

/// Build a preview of the moves/copies needed to organise `items`.
/// Nothing is touched on disk.
pub fn plan(items: &[Item], o: &Options) -> Plan {
    let script = compile_template(o);
    let root_len = naming::wlen(&o.root.to_string_lossy());
    let mut space = Space { listing: HashMap::new(), dir_case: HashMap::new(), claimed: HashSet::new() };
    let mut seen = HashSet::new();
    let mut out = Plan { root: o.root.clone(), ..Default::default() };
    let skip = |out: &mut Plan, it: &Item, reason| out.skipped.push(Skip { id: it.id, path: it.path.clone(), reason });

    for it in items {
        if !seen.insert(lower(&it.path)) {
            skip(&mut out, it, SkipReason::Duplicate);
            continue;
        }
        if !it.path.is_file() {
            skip(&mut out, it, SkipReason::SourceMissing);
            continue;
        }
        let is_inside = inside(&o.root, &it.path);
        match o.op {
            Op::Move if !is_inside && !o.include_outside_root => {
                skip(&mut out, it, SkipReason::OutsideRoot);
                continue;
            }
            Op::Copy if is_inside => {
                skip(&mut out, it, SkipReason::InsideRoot);
                continue;
            }
            _ => {}
        }
        let parts = naming::parts_for(&it.meta, &it.path, o, script.as_ref());
        let ext = ext_of(&it.path);
        let mut placed = None;
        for n in 0..10_000u32 {
            let Some(mut comps) = naming::build(&parts, &ext, o, root_len, n) else { break };
            let name = comps.pop().expect("file name");
            let dir = space.resolve_dirs(&o.root, &comps);
            if !space.occupied(&dir, &name, &it.path) {
                placed = Some(dir.join(name));
                break;
            }
        }
        let Some(to) = placed else {
            skip(&mut out, it, SkipReason::PathTooLong);
            continue;
        };
        space.claimed.insert(lower(&to));
        if to == it.path {
            skip(&mut out, it, SkipReason::InPlace);
            continue;
        }
        out.moves.push(Move { id: it.id, from: it.path.clone(), to, op: o.op });
    }
    out
}

#[cfg(test)]
mod tests;
