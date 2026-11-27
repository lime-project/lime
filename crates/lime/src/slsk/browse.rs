//! Browse view ("Browse User's Folder"): one user's folder fetched with
//! `Client::browse_folder` (the client falls back to the user's share list
//! when the peer ignores folder requests), shown as a folder tree (collapsed
//! below the first level, expanded on demand; "Up One Level" fetches the
//! parent folder) and a file list with name, format, length and size.
//! Files can be multi-selected (Ctrl / Shift) and downloaded, or whole
//! folders. Loading, offline, unreachable and no-response states are shown
//! in place, with Retry.

use super::draw::{self, Pill};
use super::model;
use super::view::{self, line, margin, Ctx, Hit};
use super::{conn, with, St, Tab};
use crate::gfx::{Fill, G};
use crate::skin::{self, Font};
use crate::win::{self, px};
use lime_slsk::client::{folder_key, folder_within};
use lime_slsk::{BrowseError, FileEntry, Folder};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

const TREE_H: f32 = 22.0;
const FILE_H: f32 = 24.0;
const COLS_H: f32 = 26.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Phase {
    Loading,
    Ready,
    Failed(String),
}

#[derive(Debug)]
pub(crate) struct Browse {
    pub user: String,
    /// Folder at the top of the tree, exactly as the peer reported it.
    pub root: String,
    pub phase: Phase,
    pub started: Instant,
    /// Requests in flight: token → folder.
    pub tokens: HashMap<u32, String>,
    /// Everything received so far (files sorted by name).
    pub folders: Vec<Folder>,
    /// Expanded tree nodes (folder keys).
    pub expanded: HashSet<String>,
    /// Folder whose files are listed.
    pub sel_dir: String,
    /// Selected rows of the file list.
    pub fsel: BTreeSet<usize>,
    pub anchor: Option<usize>,
    pub tree_scroll: i32,
    /// A failed "Up One Level" (the listing below stays usable).
    pub note: Option<String>,
    /// Debug/screenshots: select the first files when the listing arrives.
    pub demo_select: bool,
}

/// A visible row of the folder tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Node {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub kids: bool,
    pub open: bool,
    pub files: usize,
}

/// A picture-like file that is not a safe cover candidate, or a name with
/// bidi / zero-width characters: never listed.
fn hidden_for_safety(f: &FileEntry) -> bool {
    let name = f.file_name();
    name.chars().any(lime_slsk::cover::is_spoofing_char) || (lime_slsk::cover::looks_like_picture(name) && !lime_slsk::cover::is_cover_candidate(&f.path, f.size))
}

/// A safe picture of the listing (offered as a cover).
fn is_picture(f: &FileEntry) -> bool {
    lime_slsk::cover::is_cover_candidate(&f.path, f.size)
}

fn parent_of(p: &str) -> Option<&str> {
    p.trim_end_matches('\\').rfind('\\').map(|i| &p[..i]).filter(|s| !s.is_empty())
}

fn name_of(p: &str) -> &str {
    let t = p.trim_end_matches('\\');
    t.rsplit('\\').next().unwrap_or(t)
}

impl Browse {
    pub fn new(user: &str, root: &str) -> Self {
        Browse {
            user: user.into(),
            root: root.into(),
            phase: Phase::Loading,
            started: Instant::now(),
            tokens: HashMap::new(),
            folders: Vec::new(),
            expanded: HashSet::from([folder_key(root)]),
            sel_dir: root.into(),
            fsel: BTreeSet::new(),
            anchor: None,
            tree_scroll: 0,
            note: None,
            demo_select: false,
        }
    }

    /// Add a listing (a folder replaces an earlier copy of itself).
    pub fn merge(&mut self, folders: &[Folder]) {
        for f in folders {
            let mut f = f.clone();
            f.files.sort_by_key(|x| x.file_name().to_lowercase());
            let k = folder_key(&f.path);
            match self.folders.iter_mut().find(|o| folder_key(&o.path) == k) {
                Some(o) => *o = f,
                None => self.folders.push(f),
            }
        }
        // Show the peer's own spelling of the root and selected folder.
        let fix = |p: &mut String, fs: &[Folder]| {
            if let Some(f) = fs.iter().find(|f| folder_key(&f.path) == folder_key(p)) {
                *p = f.path.clone();
            }
        };
        fix(&mut self.root, &self.folders);
        fix(&mut self.sel_dir, &self.folders);
    }

    /// Every known folder at or below the root (with the folders between),
    /// keyed by folder key.
    fn dirs(&self) -> HashMap<String, String> {
        let mut out = HashMap::new();
        out.insert(folder_key(&self.root), self.root.clone());
        for f in self.folders.iter().filter(|f| folder_within(&f.path, &self.root)) {
            let mut p: &str = &f.path;
            loop {
                out.entry(folder_key(p)).or_insert_with(|| p.to_string());
                match parent_of(p) {
                    Some(q) if folder_within(q, &self.root) && folder_key(q) != folder_key(&self.root) => p = q,
                    _ => break,
                }
            }
        }
        out
    }

    pub fn folder(&self, path: &str) -> Option<&Folder> {
        let k = folder_key(path);
        self.folders.iter().find(|f| folder_key(&f.path) == k)
    }

    /// Files of the selected folder as listed: pictures Lime would never
    /// fetch (disguised / program-like names, other types, empty or
    /// oversized) and names hiding characters are left out.
    pub fn files(&self) -> Vec<&FileEntry> {
        self.folder(&self.sel_dir).map(|f| f.files.iter().filter(|x| !hidden_for_safety(x)).collect()).unwrap_or_default()
    }

    /// How many files of the selected folder [`Browse::files`] leaves out.
    pub fn hidden(&self) -> usize {
        self.folder(&self.sel_dir).map_or(0, |f| f.files.iter().filter(|x| hidden_for_safety(x)).count())
    }

    pub fn tree(&self) -> Vec<Node> {
        let dirs = self.dirs();
        let mut kids: HashMap<String, Vec<String>> = HashMap::new();
        for (k, p) in &dirs {
            if *k == folder_key(&self.root) {
                continue;
            }
            if let Some(par) = parent_of(p) {
                kids.entry(folder_key(par)).or_default().push(p.clone());
            }
        }
        for v in kids.values_mut() {
            v.sort_by_key(|p| name_of(p).to_lowercase());
        }
        let mut out = Vec::new();
        self.walk(&self.root, 0, &kids, &mut out);
        out
    }

    fn walk(&self, p: &str, depth: usize, kids: &HashMap<String, Vec<String>>, out: &mut Vec<Node>) {
        let k = folder_key(p);
        let children = kids.get(&k);
        let open = self.expanded.contains(&k);
        out.push(Node {
            path: p.to_string(),
            name: name_of(p).to_string(),
            depth,
            kids: children.is_some_and(|c| !c.is_empty()),
            open,
            files: self.folder(p).map_or(0, |f| f.files.len()),
        });
        if open {
            for c in children.into_iter().flatten() {
                self.walk(c, depth + 1, kids, out);
            }
        }
    }

    /// The selected folder and its subfolders (for "Download Folder").
    pub fn folder_with_subfolders(&self) -> Vec<&Folder> {
        let mut v: Vec<&Folder> = self.folders.iter().filter(|f| folder_within(&f.path, &self.sel_dir) && !f.files.is_empty()).collect();
        v.sort_by_key(|f| f.path.to_lowercase());
        v
    }

    pub fn select_dir(&mut self, path: &str) {
        if folder_key(path) != folder_key(&self.sel_dir) {
            self.sel_dir = path.to_string();
            self.fsel.clear();
            self.anchor = None;
        }
    }
}

/// User-facing text for a failed browse.
pub(crate) fn failure_text(user: &str, e: BrowseError) -> String {
    match e {
        BrowseError::Offline => format!("{user} is offline."),
        BrowseError::Unreachable => format!("Couldn\u{2019}t connect to {user}. Their client may be closed, or both direct and firewalled connections are blocked."),
        BrowseError::NoResponse => format!("No response from {user}. Their client didn\u{2019}t answer the folder request or send its share list."),
        BrowseError::NotShared => format!("{user} doesn\u{2019}t share this folder (any more), or doesn\u{2019}t let you browse it."),
        BrowseError::BadResponse => format!("{user} sent a folder listing Lime couldn\u{2019}t read."),
    }
}

// --------------------------------------------------------------- actions --

/// "Browse User's Folder": open the view and ask for the folder (sent
/// exactly as the peer reported it).
pub(crate) fn open(user: &str, folder: &str) {
    let mut b = Browse::new(user, folder);
    match conn::client() {
        Some(c) => {
            let t = c.browse_folder(user, folder);
            b.tokens.insert(t, folder.to_string());
        }
        None => b.phase = Phase::Failed("Not connected.".into()),
    }
    with(|s| {
        s.browse = Some(b);
        s.tab = Tab::Browse;
        s.scroll[Tab::Browse as usize] = 0;
    });
    view::sync_children();
    super::refresh();
}

/// Debug: open the view with the first files selected once it loads.
pub(crate) fn open_demo(user: &str, folder: &str) {
    open(user, folder);
    with(|s| {
        if let Some(b) = s.browse.as_mut() {
            b.demo_select = true;
        }
    });
}

pub(crate) fn retry() {
    let Some((user, root)) = with(|s| s.browse.as_ref().map(|b| (b.user.clone(), b.root.clone()))).flatten() else { return };
    let Some(c) = conn::client() else {
        with(|s| {
            if let Some(b) = s.browse.as_mut() {
                b.phase = Phase::Failed("Not connected.".into());
            }
        });
        return;
    };
    let t = c.browse_folder(&user, &root);
    with(|s| {
        if let Some(b) = s.browse.as_mut() {
            b.tokens.insert(t, root);
            b.phase = Phase::Loading;
            b.started = Instant::now();
            b.note = None;
        }
    });
}

/// "Up One Level": fetch the parent folder (keeps what we have).
pub(crate) fn up() {
    let Some((user, parent)) = with(|s| s.browse.as_ref().and_then(|b| parent_of(&b.root).map(|p| (b.user.clone(), p.to_string())))).flatten() else { return };
    let Some(c) = conn::client() else { return };
    let t = c.browse_folder(&user, &parent);
    with(|s| {
        if let Some(b) = s.browse.as_mut() {
            b.tokens.insert(t, parent.clone());
            b.root = parent.clone();
            b.expanded.insert(folder_key(&parent));
            b.phase = Phase::Loading;
            b.started = Instant::now();
            b.note = None;
            b.tree_scroll = 0;
        }
    });
}

pub(crate) fn back() {
    with(|s| s.tab = Tab::Search);
    view::sync_children();
}

/// Queue one job per folder for `picked` files. Selected pictures are
/// downloaded and checked too, and the best one becomes the folder's cover
/// pick. `whole_folder`: every picture comes along; a picture-only
/// subfolder ("Scans") goes with the album folder above it, not as a job
/// of its own; "Let me choose" opens the cover picker when needed.
fn download(user: &str, picked: Vec<(String, Vec<FileEntry>)>, whole_folder: bool) {
    let folders = with(|s| s.browse.as_ref().map(|b| b.folders.clone())).flatten().unwrap_or_default();
    let art: Vec<Vec<FileEntry>> = picked.iter().map(|(d, _)| if whole_folder { lime_slsk::cover::artwork_images(d, &folders) } else { Vec::new() }).collect();
    // Folders whose pictures already travel with another picked folder.
    let carried: std::collections::HashSet<String> = picked.iter().zip(&art).flat_map(|((d, _), a)| a.iter().map(|f| folder_key(f.dir())).filter(move |k| *k != folder_key(d))).collect();
    for ((dir, files), art) in picked.into_iter().zip(art) {
        if files.is_empty() || carried.contains(&folder_key(&dir)) {
            continue;
        }
        if !whole_folder {
            let pics: Vec<FileEntry> = files.iter().filter(|f| is_picture(f)).cloned().collect();
            if !pics.is_empty() {
                super::pick_from_selection(user, &dir, &pics);
            }
        }
        let key = (user.to_string(), dir);
        let c = super::folder_cand(&key, files);
        super::queue_job(&c, c.files.clone(), whole_folder, &art);
    }
}

/// Preview picture row `i` of the file list (cover picker).
pub(crate) fn preview(i: usize) {
    let Some((user, dir, f)) = with(|s| {
        let b = s.browse.as_ref()?;
        let fo = b.folder(&b.sel_dir)?;
        let f = b.files().get(i).map(|x| (*x).clone())?;
        Some((b.user.clone(), fo.path.clone(), FileEntry { path: fo.file_path(&f), ..f }))
    })
    .flatten() else {
        return;
    };
    if is_picture(&f) {
        super::open_picker(&user, &dir, Some((f.path, f.size)));
    }
}

fn full(f: &Folder, files: &[&FileEntry]) -> Vec<FileEntry> {
    files.iter().map(|x| FileEntry { path: f.file_path(x), ..(*x).clone() }).collect()
}

pub(crate) fn download_selected() {
    let Some((user, picked)) = with(|s| {
        let b = s.browse.as_ref()?;
        let f = b.folder(&b.sel_dir)?;
        let shown = b.files();
        let files: Vec<&FileEntry> = b.fsel.iter().filter_map(|&i| shown.get(i).copied()).collect();
        Some((b.user.clone(), vec![(f.path.clone(), full(f, &files))]))
    })
    .flatten() else {
        return;
    };
    download(&user, picked, false);
}

pub(crate) fn download_folder() {
    let Some((user, picked)) = with(|s| {
        let b = s.browse.as_ref()?;
        let v: Vec<(String, Vec<FileEntry>)> = b.folder_with_subfolders().into_iter().map(|f| (f.path.clone(), full(f, &f.files.iter().collect::<Vec<_>>()))).collect();
        Some((b.user.clone(), v))
    })
    .flatten() else {
        return;
    };
    if picked.is_empty() {
        with(|s| s.note = "Nothing to download in this folder.".into());
        return;
    }
    download(&user, picked, true);
}

fn copy_paths() {
    let t = with(|s| {
        let b = s.browse.as_ref()?;
        let f = b.folder(&b.sel_dir)?;
        let shown = b.files();
        let v: Vec<String> = if b.fsel.is_empty() { vec![format!("{}\\{}", b.user, f.path)] } else { b.fsel.iter().filter_map(|&i| shown.get(i)).map(|x| format!("{}\\{}", b.user, f.file_path(x))).collect() };
        Some(v.join("\r\n"))
    })
    .flatten()
    .unwrap_or_default();
    if !t.is_empty() {
        crate::missing_view::copy_text(&t);
        with(|s| s.note = "Copied.".into());
    }
}

// ---------------------------------------------------------------- events --

/// A folder listing arrived. True if it belonged to the browse view.
pub(crate) fn on_contents(user: &str, token: u32, folders: &[Folder]) -> bool {
    with(|s| {
        let Some(b) = s.browse.as_mut() else { return false };
        if b.user != user || b.tokens.remove(&token).is_none() {
            return false;
        }
        b.merge(folders);
        b.phase = Phase::Ready;
        b.note = None;
        if b.demo_select {
            b.demo_select = false;
            if b.files().is_empty() {
                // Open the first folder with files below the root.
                let mut v: Vec<String> = b.folders.iter().filter(|f| !f.files.is_empty() && folder_within(&f.path, &b.root)).map(|f| f.path.clone()).collect();
                v.sort();
                if let Some(p) = v.first().cloned() {
                    let mut q: &str = &p;
                    while let Some(par) = parent_of(q) {
                        b.expanded.insert(folder_key(par));
                        q = par;
                    }
                    b.select_dir(&p);
                }
            }
            let n = b.files().len().min(3);
            b.fsel = (0..n).collect();
        }
        let n: usize = folders.iter().map(|f| f.files.len()).sum();
        s.note = format!("{n} files from {user}");
        true
    })
    .unwrap_or(false)
}

/// A browse request failed. True if it belonged to the browse view.
pub(crate) fn on_failed(user: &str, token: u32, error: BrowseError) -> bool {
    with(|s| {
        let Some(b) = s.browse.as_mut() else { return false };
        if b.user != user || b.tokens.remove(&token).is_none() {
            return false;
        }
        let text = failure_text(user, error);
        if b.folders.is_empty() {
            b.phase = Phase::Failed(text);
        } else {
            // "Up One Level" failed: keep browsing what we have.
            b.phase = Phase::Ready;
            b.note = Some(text);
        }
        true
    })
    .unwrap_or(false)
}

// ---------------------------------------------------------------- layout --

fn tree_w(cw: i32) -> i32 {
    (cw as f32 * 0.3).clamp(px(200.0) as f32, px(340.0) as f32) as i32
}

fn body_top(s: &St) -> i32 {
    view::head_h(s) + px(4.0)
}

pub(crate) fn content_h(s: &St, n_files: usize) -> i32 {
    body_top(s) + px(COLS_H) + n_files as i32 * px(FILE_H) + px(24.0)
}

/// True if client x is over the tree pane.
pub(crate) fn over_tree(h: HWND, x: i32) -> bool {
    let mut cr: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(h, &mut cr) };
    x < tree_w(cr.right)
}

pub(crate) fn scroll_tree(delta: i32) {
    with(|s| {
        let rows = s.browse.as_ref().map(|b| b.tree().len()).unwrap_or(0) as i32;
        if let Some(b) = s.browse.as_mut() {
            b.tree_scroll = (b.tree_scroll + delta).clamp(0, (rows * px(TREE_H) - px(TREE_H)).max(0));
        }
    });
}

// ----------------------------------------------------------------- paint --

/// Header part below the tabs: buttons, user + path, status.
pub(crate) unsafe fn paint_head(dc: HDC, g: &G, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    // "Download Folder" turns into the folder's progress pill once queued.
    let dl = s.browse.as_ref().and_then(|b| super::model::folder_view(&s.jobs, &b.user, &b.sel_dir).map(|v| ((b.user.clone(), b.sel_dir.clone()), v)));
    let has_pill = dl.is_some();
    if let Some((key, v)) = dl {
        let w = draw::pill_w(dc, "Download Folder");
        // Left of "Download Selected (n)", where the button was.
        let nsel = s.browse.as_ref().map_or(0, |b| b.fsel.len());
        let sel_label = if nsel > 0 { format!("Download Selected ({nsel})") } else { "Download Selected".to_string() };
        let rx = cr.right - m - draw::pill_w(dc, &sel_label) - px(6.0) - w;
        super::view::dl_button(dc, g, s, cx, key, Some(v), rx, px(84.0), w, Hit::BrowseDlFolder, true, false);
        // dl_button registers the hit as scrolling content; the head is fixed.
        if let Some(last) = cx.take_last() {
            cx.fixed(last.0, last.1);
        }
    }
    let Some(b) = s.browse.as_ref() else { return };
    let y = px(84.0);
    let mut x = m;
    let r = draw::pill(dc, g, x, y, "\u{2039} Back to Results", Pill::Normal, cx.hot(Hit::BrowseBack));
    cx.fixed(r, Hit::BrowseBack);
    x = r.right + px(6.0);
    let up = parent_of(&b.root).is_some() && b.phase != Phase::Loading;
    let r = draw::pill(dc, g, x, y, "Up One Level", if up { Pill::Normal } else { Pill::Disabled }, cx.hot(Hit::BrowseUp));
    if up {
        cx.fixed(r, Hit::BrowseUp);
    }
    // Right: Download Selected / Download Folder.
    let ready = !b.folders.is_empty();
    let nsel = b.fsel.len();
    let sel_label = if nsel > 0 { format!("Download Selected ({nsel})") } else { "Download Selected".to_string() };
    let mut rx = cr.right - m;
    for (label, hit, on, primary) in [(sel_label.as_str(), Hit::BrowseDlSel, nsel > 0, true), ("Download Folder", Hit::BrowseDlFolder, ready && !b.folder_with_subfolders().is_empty(), false)] {
        rx -= draw::pill_w(dc, label);
        if has_pill && hit == Hit::BrowseDlFolder {
            rx -= px(6.0);
            continue;
        }
        let kind = if !on {
            Pill::Disabled
        } else if primary {
            Pill::Primary
        } else {
            Pill::Normal
        };
        let r = draw::pill(dc, g, rx, y, label, kind, cx.hot(hit));
        if on {
            cx.fixed(r, hit);
        }
        rx -= px(6.0);
    }
    // User + path.
    let ly = px(114.0);
    let uw = draw::measure(dc, &b.user, Font::Bold);
    line(dc, &b.user, m, ly, m + uw + px(2.0), ly + px(24.0), sk.accent, Font::Bold, DT_LEFT);
    let (status, col) = match &b.phase {
        Phase::Loading => (format!("Loading\u{2026} {} s", b.started.elapsed().as_secs()), draw::teal()),
        Phase::Failed(_) => ("Failed".to_string(), win::rgb(0xF0, 0x4A, 0x3A)),
        Phase::Ready => {
            let n: usize = b.folders.iter().filter(|f| folder_within(&f.path, &b.root)).map(|f| f.files.len()).sum();
            let d = b.folders.iter().filter(|f| folder_within(&f.path, &b.root)).count();
            let size: u64 = b.folders.iter().filter(|f| folder_within(&f.path, &b.root)).flat_map(|f| f.files.iter()).map(|f| f.size).sum();
            (format!("{n} files \u{b7} {d} folder{} \u{b7} {}", if d == 1 { "" } else { "s" }, model::fmt_size(size)), sk.dim)
        }
    };
    let sw = draw::measure(dc, &status, Font::Normal) + px(8.0);
    line(dc, &status, cr.right - m - sw, ly, cr.right - m, ly + px(24.0), col, Font::Normal, DT_RIGHT);
    line(dc, &format!("\u{b7}   {}", b.root), m + uw + px(10.0), ly, cr.right - m - sw - px(12.0), ly + px(24.0), skin::mix(sk.row_text, sk.list_bg, 0.2), Font::Normal, DT_LEFT);
}

/// Tree + file list (or the loading / failure state).
pub(crate) unsafe fn paint_body(dc: HDC, g: &G, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let top = body_top(s);
    let scroll = s.scroll[Tab::Browse as usize];
    let Some(b) = s.browse.as_ref() else { return };
    if b.folders.is_empty() {
        let (msg, col) = match &b.phase {
            Phase::Loading => (format!("Asking {} for \u{201C}{}\u{201D}\u{2026}", b.user, name_of(&b.root)), sk.dim),
            Phase::Failed(t) => (t.clone(), win::rgb(0xF0, 0x6A, 0x5A)),
            Phase::Ready => ("This folder is empty.".to_string(), sk.dim),
        };
        let mut r = RECT { left: m, top: top + px(50.0), right: cr.right - m, bottom: top + px(130.0) };
        win::text(dc, &msg, &mut r, col, skin::font(Font::Big), DT_CENTER | DT_WORDBREAK);
        if b.phase == Phase::Loading {
            let mut r = RECT { left: m, top: top + px(132.0), right: cr.right - m, bottom: top + px(170.0) };
            win::text(dc, "Users that don\u{2019}t answer folder requests are asked for their whole share list instead.", &mut r, sk.dim, skin::font(Font::Normal), DT_CENTER | DT_WORDBREAK);
        }
        if matches!(b.phase, Phase::Failed(_)) {
            let label = "Retry";
            let wd = draw::pill_w(dc, label);
            let r = draw::pill(dc, g, (cr.right - wd) / 2, top + px(140.0), label, Pill::Primary, cx.hot(Hit::BrowseRetry));
            cx.content(r, Hit::BrowseRetry);
        }
        s.content_h = 0;
        return;
    }
    let tw = tree_w(cr.right);
    // ---- tree
    g.rect(0.0, top as f32, tw as f32, (cr.bottom - top) as f32, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.22)));
    let rh = px(TREE_H);
    let sel_key = folder_key(&b.sel_dir);
    for (i, n) in b.tree().iter().enumerate() {
        let y = top + px(6.0) + i as i32 * rh - b.tree_scroll;
        if y + rh < top || y > cr.bottom {
            continue;
        }
        let ind = px(10.0) + n.depth as i32 * px(14.0);
        if folder_key(&n.path) == sel_key {
            g.rrect(px(4.0) as f32, y as f32, (tw - px(8.0)) as f32, rh as f32, px(4.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.32), skin::mix(sk.list_bg, sk.accent, 0.16)), None);
        }
        if n.kids {
            draw::disclosure(g, (ind + px(4.0)) as f32, (y + rh / 2) as f32, n.open, sk.dim);
        }
        // Folder glyph.
        let fx = (ind + px(14.0)) as f32;
        let fy = (y + px(6.0)) as f32;
        let k = px(1.0) as f32;
        g.rrect(fx, fy, 6.0 * k, 3.0 * k, 1.0 * k, Fill::Solid(skin::mix(sk.accent, sk.list_bg, 0.35)), None);
        g.rrect(fx, fy + 2.0 * k, 13.0 * k, 9.0 * k, 1.5 * k, Fill::Solid(skin::mix(sk.accent, sk.list_bg, 0.2)), None);
        let cnt = if n.files > 0 { n.files.to_string() } else { String::new() };
        let cw = draw::measure(dc, &cnt, Font::Normal) + px(6.0);
        let ink = if n.files > 0 { sk.row_text } else { sk.dim };
        line(dc, &n.name, ind + px(32.0), y, tw - px(10.0) - cw, y + rh, ink, if n.depth == 0 { Font::Bold } else { Font::Normal }, DT_LEFT);
        line(dc, &cnt, tw - px(10.0) - cw, y, tw - px(10.0), y + rh, sk.dim, Font::Normal, DT_RIGHT);
    }
    g.rect(tw as f32, top as f32, 1.0, (cr.bottom - top) as f32, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.6)));
    // ---- files
    let lx = tw + px(14.0);
    let rx = cr.right - m;
    let c_size = (rx - px(80.0), rx);
    let c_len = (c_size.0 - px(64.0), c_size.0 - px(10.0));
    let c_fmt = (c_len.0 - px(150.0), c_len.0 - px(10.0));
    let files = b.files();
    let covers = s.cfg.cover_mode() != super::config::CoverMode::Never;
    let fo_path = b.folder(&b.sel_dir).map(|f| f.path.clone()).unwrap_or_default();
    let fh = px(FILE_H);
    let ftop = top + px(COLS_H);
    for (i, f) in files.iter().enumerate() {
        let y = ftop + i as i32 * fh - scroll;
        if y + fh < ftop || y > cr.bottom {
            continue;
        }
        let sel = b.fsel.contains(&i);
        let hot = s.hover_row == Some(i);
        let base = if i % 2 == 0 { sk.stripe } else { sk.list_bg };
        let fill = if sel {
            Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.30), skin::mix(sk.list_bg, sk.accent, 0.14))
        } else {
            Fill::Solid(skin::mix(base, sk.row_text, if hot { 0.06 } else { 0.0 }))
        };
        g.rect((tw + 1) as f32, y as f32, (cr.right - tw - 1) as f32, fh as f32, fill);
        let audio = lime_slsk::search::is_audio_ext(&f.ext());
        let ink = if audio { sk.row_text } else { sk.dim };
        if covers && is_picture(f) {
            // A cover candidate: picture icon, "Cover" tag, Preview.
            let remote = format!("{fo_path}\\{}", f.path);
            draw::picture_icon(g, (lx - px(2.0)) as f32, (y + px(4.0)) as f32, px(16.0) as f32, draw::teal());
            let nw = draw::measure(dc, f.file_name(), Font::Normal).min(c_fmt.0 - lx - px(120.0));
            line(dc, f.file_name(), lx + px(20.0), y, lx + px(22.0) + nw, y + fh, sk.row_text, Font::Normal, DT_LEFT);
            let tw = draw::tag(dc, g, lx + px(28.0) + nw, y, fh, "Cover", draw::teal());
            let picked = s.cover_pick.get(&(b.user.clone(), fo_path.clone())).is_some_and(|(r, _)| *r == remote);
            let mark = if picked { Some(("Chosen".to_string(), sk.accent)) } else { super::preview_in(s, &b.user, &remote).map(|p| (p.status_text(), draw::teal())) };
            if let Some((t, col)) = mark {
                line(dc, &t, lx + px(36.0) + nw + tw, y, c_fmt.0 - px(8.0), y + fh, col, Font::Normal, DT_LEFT);
            }
            if hot || sel {
                let hit = Hit::BrowsePreview(i);
                let lw = draw::measure(dc, "Preview", Font::Bold);
                let r = RECT { left: c_fmt.0 - lw - px(14.0), top: y + px(3.0), right: c_fmt.0 - px(8.0), bottom: y + fh - px(3.0) };
                line(dc, "Preview", r.left, y, r.right, y + fh, if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, DT_LEFT);
                cx.content(r, hit);
            }
        } else {
            line(dc, f.file_name(), lx, y, c_fmt.0 - px(8.0), y + fh, ink, Font::Normal, DT_LEFT);
        }
        let q = match (f.bitrate(), f.bit_depth(), f.sample_rate()) {
            (_, Some(bd), Some(r)) => format!("{} {bd}/{}", f.ext().to_ascii_uppercase(), model::fmt_rate(r)),
            (Some(br), _, _) => format!("{} {br} kbps{}", f.ext().to_ascii_uppercase(), if f.vbr() == Some(true) { " VBR" } else { "" }),
            _ => f.ext().to_ascii_uppercase(),
        };
        let lossless = lime_slsk::search::is_lossless_ext(&f.ext());
        line(dc, &q, c_fmt.0, y, c_fmt.1, y + fh, if lossless { draw::teal() } else { sk.dim }, Font::Normal, DT_RIGHT);
        if let Some(d) = f.duration() {
            line(dc, &model::fmt_len(d), c_len.0, y, c_len.1, y + fh, sk.dim, Font::Normal, DT_RIGHT);
        }
        line(dc, &model::fmt_size(f.size), c_size.0, y, c_size.1, y + fh, sk.dim, Font::Normal, DT_RIGHT);
    }
    if files.is_empty() {
        let msg = if b.phase == Phase::Loading { "Loading\u{2026}" } else { "No files in this folder. Pick a subfolder on the left." };
        let mut r = RECT { left: lx, top: ftop + px(30.0), right: rx, bottom: ftop + px(90.0) };
        win::text(dc, msg, &mut r, sk.dim, skin::font(Font::Normal), DT_CENTER | DT_WORDBREAK);
    }
    // Column header (over scrolled rows).
    g.rect((tw + 1) as f32, top as f32, (cr.right - tw - 1) as f32, px(COLS_H) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.07), skin::mix(sk.list_bg, sk.row_text, 0.03)));
    g.rect((tw + 1) as f32, (ftop - 1) as f32, (cr.right - tw - 1) as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.5)));
    let label = format!("{}  ({} files)", name_of(&b.sel_dir), files.len());
    let lw = draw::measure(dc, &label, Font::Bold).min(c_fmt.0 - lx - px(8.0));
    line(dc, &label, lx, top, lx + lw + px(2.0), ftop, sk.row_text, Font::Bold, DT_LEFT);
    let hidden = b.hidden();
    if hidden > 0 {
        let t = format!("{hidden} hidden for safety");
        let tw = draw::measure(dc, &t, Font::Normal);
        let r = RECT { left: lx + lw + px(12.0), top: top + px(4.0), right: (lx + lw + px(16.0) + tw).min(c_fmt.0 - px(8.0)), bottom: ftop - px(4.0) };
        line(dc, &t, r.left, top, r.right, ftop, skin::mix(sk.dim, sk.list_bg, 0.2), Font::Normal, DT_LEFT);
        cx.content(r, Hit::PickerHidden);
    }
    for (t, c) in [("Format", c_fmt), ("Length", c_len), ("Size", c_size)] {
        line(dc, t, c.0, top, c.1, ftop, sk.dim, Font::Bold, DT_RIGHT);
    }
    if let Some(n) = &b.note {
        let nh = px(26.0);
        g.rect((tw + 1) as f32, (cr.bottom - nh) as f32, (cr.right - tw - 1) as f32, nh as f32, Fill::Solid(skin::mix(sk.list_bg, win::rgb(0xF0, 0x4A, 0x3A), 0.25)));
        line(dc, n, lx, cr.bottom - nh, rx, cr.bottom, sk.row_text, Font::Normal, DT_LEFT);
    }
    s.content_h = content_h(s, s.browse.as_ref().map_or(0, |b| b.files().len()));
}

// ----------------------------------------------------------------- input --

/// File row under client y (browse tab, file pane).
pub(crate) fn file_row_at(h: HWND, x: i32, y: i32) -> Option<usize> {
    if over_tree(h, x) {
        return None;
    }
    with(|s| {
        let b = s.browse.as_ref()?;
        let ftop = body_top(s) + px(COLS_H);
        if y < ftop || b.folders.is_empty() {
            return None;
        }
        let i = ((y - ftop + s.scroll[Tab::Browse as usize]) / px(FILE_H)) as usize;
        (i < b.files().len()).then_some(i)
    })
    .flatten()
}

/// Tree row under client (x, y).
fn tree_row_at(h: HWND, x: i32, y: i32) -> Option<Node> {
    if !over_tree(h, x) {
        return None;
    }
    with(|s| {
        let b = s.browse.as_ref()?;
        let top = body_top(s) + px(6.0);
        if y < top {
            return None;
        }
        let i = ((y - top + b.tree_scroll) / px(TREE_H)) as usize;
        b.tree().into_iter().nth(i)
    })
    .flatten()
}

/// Left click in the body (not on a button).
pub(crate) fn click(h: HWND, x: i32, y: i32, double: bool, ctrl: bool, shift: bool) {
    if let Some(n) = tree_row_at(h, x, y) {
        let ind = px(10.0) + n.depth as i32 * px(14.0);
        with(|s| {
            let Some(b) = s.browse.as_mut() else { return };
            let k = folder_key(&n.path);
            if n.kids && (x < ind + px(12.0) || double) {
                if !b.expanded.remove(&k) {
                    b.expanded.insert(k);
                }
            }
            if x >= ind + px(12.0) {
                b.select_dir(&n.path);
                if n.kids && !double {
                    b.expanded.insert(folder_key(&n.path));
                }
                s.scroll[Tab::Browse as usize] = 0;
            }
        });
        super::refresh();
        return;
    }
    let Some(i) = file_row_at(h, x, y) else { return };
    with(|s| {
        let Some(b) = s.browse.as_mut() else { return };
        match (shift, b.anchor) {
            (true, Some(a)) => {
                if !ctrl {
                    b.fsel.clear();
                }
                b.fsel.extend(a.min(i)..=a.max(i));
            }
            _ if ctrl => {
                if !b.fsel.remove(&i) {
                    b.fsel.insert(i);
                }
                b.anchor = Some(i);
            }
            _ => {
                if !(double && b.fsel.contains(&i)) {
                    b.fsel.clear();
                    b.fsel.insert(i);
                }
                b.anchor = Some(i);
            }
        }
    });
    if double {
        let pic = with(|s| s.browse.as_ref().and_then(|b| b.files().get(i).map(|f| is_picture(f)))).flatten().unwrap_or(false);
        if pic {
            preview(i);
        } else {
            download_selected();
        }
    }
    super::refresh();
}

/// Right click in the body.
pub(crate) fn menu(h: HWND, x: i32, y: i32) {
    if let Some(i) = file_row_at(h, x, y) {
        with(|s| {
            if let Some(b) = s.browse.as_mut() {
                if !b.fsel.contains(&i) {
                    b.fsel.clear();
                    b.fsel.insert(i);
                    b.anchor = Some(i);
                }
            }
        });
    } else if let Some(n) = tree_row_at(h, x, y) {
        with(|s| {
            if let Some(b) = s.browse.as_mut() {
                b.select_dir(&n.path);
            }
        });
    } else {
        return;
    }
    super::refresh();
    let connected = conn::client().is_some();
    let n = with(|s| s.browse.as_ref().map_or(0, |b| b.fsel.len())).unwrap_or(0);
    let row = file_row_at(h, x, y);
    let pic = row.is_some_and(|i| with(|s| s.cfg.cover_mode() != super::config::CoverMode::Never && s.browse.as_ref().and_then(|b| b.files().get(i).map(|f| is_picture(f))).unwrap_or(false)).unwrap_or(false));
    let mut items = vec![
        (1, if n == 1 { "&Download File".to_string() } else { format!("&Download {n} Files") }, connected && n > 0, false),
        (2, "Download &Folder".to_string(), connected, false),
        (0, String::new(), false, false),
        (3, if n > 1 { "&Copy Paths".to_string() } else { "&Copy Path".to_string() }, true, false),
    ];
    if pic {
        items.insert(0, (4, "&Preview Cover".to_string(), connected, false));
    }
    match view::popup(&items) {
        1 => download_selected(),
        2 => download_folder(),
        3 => copy_paths(),
        4 => preview(row.unwrap_or(0)),
        _ => {}
    }
    super::refresh();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fe(n: &str) -> FileEntry {
        FileEntry { path: n.into(), size: 1, extension: String::new(), attrs: vec![] }
    }

    fn sample() -> Browse {
        let mut b = Browse::new("u", "@@m\\artist\\album");
        b.merge(&[
            Folder { path: "@@m\\Artist\\Album".into(), files: vec![fe("02.flac"), fe("01.flac")] },
            Folder { path: "@@m\\Artist\\Album\\Disc 2\\Extras".into(), files: vec![fe("x.jpg")] },
            Folder { path: "@@m\\Artist\\Album\\CD1".into(), files: vec![fe("a.flac")] },
            Folder { path: "@@m\\Other".into(), files: vec![fe("o.flac")] },
        ]);
        b
    }

    #[test]
    fn tree_is_lazy_and_uses_peer_spelling() {
        let mut b = sample();
        assert_eq!(b.root, "@@m\\Artist\\Album");
        assert_eq!(b.files()[0].path, "01.flac");
        let t = b.tree();
        let names: Vec<(&str, usize, bool)> = t.iter().map(|n| (n.name.as_str(), n.depth, n.kids)).collect();
        // Root open, children collapsed; "Disc 2" exists only as a parent.
        assert_eq!(names, [("Album", 0, true), ("CD1", 1, false), ("Disc 2", 1, true)]);
        b.expanded.insert(folder_key("@@m\\Artist\\Album\\Disc 2"));
        let t = b.tree();
        assert_eq!(t.len(), 4);
        assert_eq!(t[3].name, "Extras");
        assert_eq!(t[3].depth, 2);
        assert_eq!(t[2].files, 0);
        // Download Folder = the folder and its subfolders with files.
        assert_eq!(b.folder_with_subfolders().len(), 3);
        b.select_dir("@@m\\Artist\\Album\\Disc 2");
        assert!(b.files().is_empty());
        assert_eq!(b.folder_with_subfolders().len(), 1);
    }

    #[test]
    fn merge_replaces_and_parents() {
        let mut b = sample();
        b.merge(&[Folder { path: "@@M\\ARTIST\\ALBUM".into(), files: vec![fe("z.flac")] }]);
        assert_eq!(b.folders.len(), 4);
        assert_eq!(b.files().len(), 1);
        assert_eq!(parent_of("@@m\\Artist\\Album"), Some("@@m\\Artist"));
        assert_eq!(parent_of("@@m"), None);
        assert_eq!(name_of("@@m\\Artist\\Album\\"), "Album");
        assert!(failure_text("bob", BrowseError::Offline).contains("offline"));
    }
}
