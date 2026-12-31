//! Sync an iPod or a folder (File > Sync iPod or Folder): a capacity bar
//! (space by quality tier, other data, free), the fill preset, quality
//! limits, space to keep free, always-include / manual playlists, a live
//! plan summary (planned again off the UI thread whenever an option
//! changes), the song list with "why?" explanations, and Sync with
//! progress and Stop. Ported from the Win32 build's dialogs/sync.rs.
//!
//! Work runs on plain threads with their own database connection; results
//! come back through mutex slots the dialog's tick polls.

use super::{Dialog, ListState, Ui};
use crate::app;
use crate::edit::TextEdit;
use lime_fit::{fmt_bytes, Action, Limit, Preset, Tier};
use lime_ops::fit::{self, FitPlan, FitProgress, FitReport, Library, Prepared, Removal, SyncSettings};
use lime_ui::{dt, rgb, Fill, Rect};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What to sync to.
#[derive(Clone)]
pub enum Target {
    Ipod(Box<lime_ipod::DeviceInfo>),
    Folder(PathBuf),
}

struct Loaded {
    lib: Arc<Library>,
    prep: Arc<Prepared>,
    settings: SyncSettings,
}

/// A plan and the files it would delete or replace.
type PlanResult = Result<(FitPlan, Vec<Removal>), String>;

static LOADED: Mutex<Option<Result<Loaded, String>>> = Mutex::new(None);
static PLANNED: Mutex<Option<(u64, PlanResult)>> = Mutex::new(None);
static PROGRESS: Mutex<Option<(String, f32)>> = Mutex::new(None);
static DONE: Mutex<Option<Result<FitReport, String>>> = Mutex::new(None);
/// The device's database was restored: read it again.
static RELOAD: AtomicBool = AtomicBool::new(false);

const FILTERS: [&str; 7] = [
    "Will be added",
    "Will be re-encoded",
    "Will be removed",
    "Left off (no room)",
    "Kept as they are",
    "Everything on the device after syncing",
    "Files to remove",
];
/// Index of "Files to remove" in [`FILTERS`].
const FILTER_FILES: usize = 6;
const FORMATS: [(&str, &str); 3] = [
    ("ipod", "iPod-compatible (AAC, Apple Lossless, MP3)"),
    ("universal", "Plays FLAC and Ogg too (copy as is)"),
    ("lossy", "Lossy only (AAC, MP3)"),
];
const MAX_ROWS: usize = 3000;

/// One line of the song list.
struct SongRow {
    text: String,
    id: Option<i64>,
}

pub struct Sync {
    title: String,
    target: Target,
    device_line: String,
    lib: Option<Arc<Library>>,
    prep: Option<Arc<Prepared>>,
    settings: SyncSettings,
    plan: Option<Arc<FitPlan>>,
    removals: Vec<Removal>,
    summary: String,
    gen: u64,
    replan_at: Option<Instant>,
    syncing: bool,
    cancel: Option<Arc<AtomicBool>>,
    aac: Vec<Tier>,
    // control state
    preset: usize,
    min: usize,
    max: usize,
    reserve: TextEdit,
    format: usize,
    playlists: ListState,
    filter: usize,
    songs: Vec<SongRow>,
    song_list: ListState,
    why: String,
    status: String,
    progress: f32,
}

const WHY_HINT: &str = "Select a song to see why it gets its quality.";

/// Open the dialog for a path: an iPod root (has `iPod_Control`, probed
/// from its files only) or a destination folder.
pub fn open_path(p: &std::path::Path) {
    let ipod = lime_ipod::device::CONTROL_DIR_NAMES.iter().any(|n| p.join(n).is_dir());
    match ipod.then(|| lime_ipod::device::probe_with(p, false)).flatten() {
        Some(d) => open(Target::Ipod(Box::new(d))),
        None => open(Target::Folder(p.to_path_buf())),
    }
}

/// File > Sync iPod or Folder: choose the iPod (its drive) or a folder.
pub fn choose() {
    if let Some(p) = lime_ui::sys::pick_folder(crate::ui::win(), "Choose an iPod or a folder to sync to") {
        open_path(&p);
    }
}

pub fn open(target: Target) {
    let title = match &target {
        Target::Ipod(d) => format!("Sync {}", d.display_name()),
        Target::Folder(p) => format!("Sync to {}", p.display()),
    };
    let aac: Vec<Tier> = Tier::AAC.into_iter().filter(|t| t.aac_kbps().is_some_and(|k| lime_encode::aac_bitrates().contains(&k))).collect();
    *PLANNED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *DONE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    RELOAD.store(false, Ordering::Relaxed);
    start_load(target.clone());
    let d = Sync {
        title,
        target,
        device_line: "Reading the device\u{2026}".into(),
        lib: None,
        prep: None,
        settings: SyncSettings::default(),
        plan: None,
        removals: Vec::new(),
        summary: String::new(),
        gen: 0,
        replan_at: None,
        syncing: false,
        cancel: None,
        aac,
        preset: 1,
        min: 0,
        max: 0,
        reserve: TextEdit::new(""),
        format: 0,
        playlists: ListState::default(),
        filter: 0,
        songs: Vec::new(),
        song_list: ListState::default(),
        why: WHY_HINT.into(),
        status: String::new(),
        progress: 0.0,
    };
    super::open("sync", d, true);
}

/// Read the library, the device state and its stored settings (worker).
fn start_load(target: Target) {
    *LOADED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let path = app::db_path();
    let _ = std::thread::Builder::new().name("lime sync load".into()).spawn(move || {
        let r = (|| -> Result<Loaded, String> {
            let db = lime_db::Db::open(&path).map_err(|e| e.to_string())?;
            let prep = match &target {
                Target::Ipod(d) => fit::prepare_ipod(&db, d),
                Target::Folder(p) => lime_ops::folder_sync::prepare_fit(&db, p).map(Prepared::Folder),
            }
            .map_err(|e| e.to_string())?;
            let lib = fit::load_library(&db).map_err(|e| e.to_string())?;
            let settings = fit::load_settings(&db, &prep.state().key);
            Ok(Loaded { lib: Arc::new(lib), prep: Arc::new(prep), settings })
        })();
        *LOADED.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    });
}

fn tier_index(list: &[Tier], t: Option<&str>) -> Option<usize> {
    let t = fit::tier_from_id(t?)?;
    list.iter().position(|x| *x == t).or_else(|| {
        // An AAC limit saved at a bitrate no longer offered: the highest
        // offered AAC tier below it, which is what the planner uses.
        t.aac_kbps()?;
        let best = list.iter().copied().filter(|a| a.aac_kbps().is_some() && *a < t).max()?;
        list.iter().position(|x| *x == best)
    })
}

fn hours(ms: u64) -> String {
    format!("{:.1} h", ms as f64 / 3.6e6)
}

/// Tier colours.
fn tier_color(t: Tier) -> u32 {
    match t {
        Tier::Original => rgb(0xE0, 0x80, 0x30),
        Tier::Alac => rgb(0xF0, 0xA0, 0x20),
        Tier::Aac320 => rgb(0x90, 0x40, 0xB0),
        Tier::Aac256 => rgb(0xA8, 0x70, 0xD0),
        Tier::Aac192 => rgb(0x40, 0x80, 0xD0),
        Tier::Aac160 => rgb(0x70, 0xA8, 0xE0),
        Tier::Aac128 => rgb(0x40, 0xB0, 0x90),
        Tier::Aac96 => rgb(0x88, 0xD0, 0xA8),
        Tier::Excluded => rgb(0xC0, 0xC0, 0xC0),
    }
}
const OTHER: u32 = rgb(0xE8, 0xC8, 0x40);
const ART: u32 = rgb(0x90, 0x90, 0x90);
const FREE: u32 = rgb(0x3A, 0x40, 0x3E);
const CURRENT: u32 = rgb(0x60, 0x90, 0xC0);

impl Sync {
    fn on_loaded(&mut self, l: Loaded) {
        let st = l.prep.state();
        let kind = if l.prep.is_ipod() { "iPod" } else { "Folder" };
        let size = if st.total_bytes > 0 { format!(", {} total, {} free", fmt_bytes(st.total_bytes), fmt_bytes(st.free_bytes)) } else { String::new() };
        let cap = match l.settings.capacity_gb.filter(|g| *g > 0.0) {
            Some(gb) => format!(", planning for {} of music", fmt_bytes((gb * 1e9) as u64)),
            None => String::new(),
        };
        self.device_line = format!("{kind}: {}{size}. {} songs from your library on it now ({}){cap}", st.name, st.managed.len(), fmt_bytes(st.managed_bytes()));
        let set = &l.settings;
        self.preset = Preset::ALL.iter().position(|p| *p == set.preset()).unwrap_or(1);
        self.min = tier_index(&self.aac, set.min_tier.as_deref()).map_or(0, |i| i + 1);
        let rev: Vec<Tier> = self.aac.iter().rev().copied().collect();
        self.max = tier_index(&rev, set.max_tier.as_deref()).map_or(0, |i| i + 1);
        self.reserve = TextEdit::new(&set.reserve_mb.to_string());
        self.format = FORMATS.iter().position(|f| f.0 == set.folder_format).unwrap_or(0);
        self.settings = l.settings;
        self.lib = Some(l.lib);
        self.prep = Some(l.prep);
        self.replan();
    }

    /// Settings as the controls show them.
    fn read_settings(&self) -> SyncSettings {
        let mut n = self.settings.clone();
        n.preset = fit::preset_id(Preset::ALL[self.preset.min(Preset::ALL.len() - 1)]).into();
        n.min_tier = (self.min > 0).then(|| self.aac.get(self.min - 1)).flatten().map(|t| fit::tier_id(*t).to_string());
        let rev: Vec<Tier> = self.aac.iter().rev().copied().collect();
        n.max_tier = (self.max > 0).then(|| rev.get(self.max - 1)).flatten().map(|t| fit::tier_id(*t).to_string());
        n.reserve_mb = self.reserve.text.trim().parse().unwrap_or(0);
        n.folder_format = FORMATS[self.format.min(2)].0.into();
        n
    }

    /// Plan again with the current options on a worker thread.
    fn replan(&mut self) {
        self.settings = self.read_settings();
        self.gen += 1;
        self.replan_at = None;
        let (Some(lib), Some(prep)) = (self.lib.clone(), self.prep.clone()) else { return };
        self.status = "Planning\u{2026}".into();
        let (settings, gen) = (self.settings.clone(), self.gen);
        let _ = std::thread::Builder::new().name("lime sync plan".into()).spawn(move || {
            let st = prep.state();
            let (_, enc, _) = st.setup(&settings);
            let mut model = fit::EncodeSizeModel::new(&lib, &enc);
            let r = fit::plan(&lib, st, &settings, &mut model).map_err(|e| e.to_string()).map(|fp| {
                let removals = fit::removal_preview(&prep, &fp);
                (fp, removals)
            });
            *PLANNED.lock().unwrap_or_else(|e| e.into_inner()) = Some((gen, r));
        });
    }

    fn on_planned(&mut self, r: PlanResult) {
        match r {
            Ok((fp, removals)) => {
                let sm = &fp.plan.summary;
                let c = &sm.changes;
                let pct = if sm.library_songs > 0 { 100.0 * sm.songs as f64 / sm.library_songs as f64 } else { 0.0 };
                let tiers: Vec<String> = sm.tiers.iter().filter(|t| t.tracks > 0).map(|t| format!("{} {}", t.tier.label(), t.tracks)).collect();
                let mut text = format!(
                    "{} of {} songs ({pct:.0}%), {} of music, {} complete albums, {} partial\nQuality: {}\nChanges: {} to add, {} to re-encode, {} to remove, {} unchanged ({} to write)\n",
                    sm.songs,
                    sm.library_songs,
                    hours(sm.duration_ms),
                    sm.albums_complete,
                    sm.albums_partial,
                    if tiers.is_empty() { "-".into() } else { tiers.join(" \u{b7} ") },
                    c.copy + c.encode,
                    c.replace,
                    c.remove,
                    c.unchanged,
                    fmt_bytes(c.transfer_bytes),
                );
                text.push_str(&format!("{} don't fit", sm.dropped));
                if sm.user_excluded > 0 {
                    text.push_str(&format!(" \u{b7} {} excluded by your options", sm.user_excluded));
                }
                if sm.unsupported > 0 {
                    text.push_str(&format!(" \u{b7} {} can't be converted", sm.unsupported));
                }
                text.push_str(&format!(" \u{b7} about {} free afterwards", fmt_bytes(sm.expected_free_bytes)));
                let ask = removals.iter().filter(|r| r.needs_confirmation).count();
                if !removals.is_empty() {
                    text.push_str(&format!("\n{} files to remove", removals.len()));
                    if ask > 0 {
                        text.push_str(&format!(": {ask} need your OK (not confirmed as written by Lime, or their songs are gone); see \u{201c}Files to remove\u{201d}"));
                    }
                }
                self.summary = text;
                self.removals = removals;
                self.status.clear();
                self.plan = Some(Arc::new(fp));
            }
            Err(e) => {
                self.summary = format!("Cannot plan this sync:\n{e}");
                self.status.clear();
                self.plan = None;
                self.removals.clear();
            }
        }
        self.fill_songs();
    }

    /// The song list for the chosen category.
    fn fill_songs(&mut self) {
        self.songs.clear();
        self.song_list = ListState::default();
        self.why = WHY_HINT.into();
        let (Some(fp), Some(lib)) = (self.plan.clone(), self.lib.clone()) else { return };
        let f = self.filter;
        let mut n = 0usize;
        if f == FILTER_FILES {
            self.why = "Files this sync would delete or replace on the target. Files marked \u{201c}ask\u{201d} are only removed if you agree when you click Sync; otherwise they are kept.".into();
            for r in self.removals.iter().take(MAX_ROWS) {
                let tag = if r.needs_confirmation { "ask" } else { "Lime's" };
                self.songs.push(SongRow { text: format!("{tag}  \u{b7}  {}  \u{b7}  {}", r.path, r.reason), id: None });
            }
            n = self.removals.len();
        } else {
            for it in fp.plan.items.iter() {
                let keep = match f {
                    0 => matches!(it.action, Action::Copy | Action::Encode),
                    1 => matches!(it.action, Action::Replace { .. }),
                    2 => it.action == Action::Remove,
                    3 => matches!(it.reason.limit, Limit::NoRoom { .. }),
                    4 => it.action == Action::Unchanged,
                    _ => it.tier != Tier::Excluded,
                };
                if !keep {
                    continue;
                }
                n += 1;
                if self.songs.len() < MAX_ROWS {
                    let label = lib.get(it.id).map(|t| t.label.as_str()).unwrap_or("?");
                    let tier = match it.action {
                        Action::Replace { from } => format!("{from} \u{2192} {}", it.tier),
                        Action::Remove => "remove".into(),
                        _ => it.tier.label().to_string(),
                    };
                    self.songs.push(SongRow { text: format!("{tier}  \u{b7}  {label}"), id: Some(it.id) });
                }
            }
        }
        if n > MAX_ROWS {
            self.songs.push(SongRow { text: format!("\u{2026} and {} more", n - MAX_ROWS), id: None });
        }
        if n == 0 {
            self.songs.push(SongRow { text: "(none)".into(), id: None });
        }
    }

    fn on_song_selected(&mut self) {
        let Some(id) = self.song_list.sel.and_then(|i| self.songs.get(i)).and_then(|r| r.id) else { return };
        let Some(fp) = self.plan.as_ref() else { return };
        let e = fp.plan.explain(id).unwrap_or_default();
        let name = self.lib.as_ref().and_then(|l| l.get(id).map(|t| t.label.clone())).unwrap_or_default();
        self.why = format!("{name}\n\n{e}");
    }

    /// The capacity bar's parts: (label, bytes, colour).
    fn segments(&self) -> Vec<(String, u64, u32)> {
        let Some(prep) = self.prep.as_ref() else { return Vec::new() };
        let st = prep.state();
        let mut v = Vec::new();
        let mut music = 0u64;
        match &self.plan {
            Some(fp) => {
                for t in &fp.plan.summary.tiers {
                    if t.tracks > 0 {
                        v.push((t.tier.label().to_string(), t.bytes, tier_color(t.tier)));
                        music += t.bytes;
                    }
                }
                if fp.art_reserve > 0 {
                    v.push(("Artwork".into(), fp.art_reserve, ART));
                    music += fp.art_reserve;
                }
            }
            None => {
                music = st.managed_bytes();
                v.push(("Music now".into(), music, CURRENT));
            }
        }
        // With a capacity override the bar shows that space only.
        let (other, total) = match self.settings.capacity_gb.filter(|g| *g > 0.0) {
            Some(gb) => (0, (gb * 1e9) as u64),
            None => {
                let other = st.other_bytes();
                (other, if st.total_bytes > 0 { st.total_bytes } else { music + other + st.free_bytes })
            }
        };
        if other > 0 {
            v.push(("Other".into(), other, OTHER));
        }
        v.push(("Free".into(), total.saturating_sub(music + other), FREE));
        v
    }

    fn start_sync(&mut self) {
        if self.syncing {
            return;
        }
        let (Some(lib), Some(prep), Some(plan)) = (self.lib.clone(), self.prep.clone(), self.plan.clone()) else { return };
        let settings = self.read_settings();
        let key = prep.state().key.clone();
        let _ = app::with(|a| fit::save_settings(&a.db, &key, &settings));
        let owner = super::top();
        let c = plan.plan.summary.changes;
        if c.remove > 0 && !lime_ui::sys::confirm(owner, &format!("{} songs will be removed from the device to make room or because they are no longer selected.\n\nSync now?", c.remove)) {
            return;
        }
        // Files Lime cannot confirm it wrote (or whose songs left the
        // library) are only removed when the user agrees after seeing them.
        let ask: Vec<&Removal> = self.removals.iter().filter(|r| r.needs_confirmation).collect();
        let mut prep = prep;
        if !ask.is_empty() {
            let mut list: Vec<String> = ask.iter().take(15).map(|r| format!("  {} ({})", r.path, r.reason)).collect();
            if ask.len() > 15 {
                list.push(format!("  \u{2026} and {} more (see \u{201c}Files to remove\u{201d})", ask.len() - 15));
            }
            let yes = lime_ui::sys::confirm(
                owner,
                &format!("Lime cannot confirm that it wrote these {} files, or their songs are no longer in your library:\n\n{}\n\nRemove them too?\n\nChoose No to keep them (the sync still runs).", ask.len(), list.join("\n")),
            );
            if yes {
                let mut p = (*prep).clone();
                p.set_confirm_removals(true);
                prep = Arc::new(p);
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.syncing = true;
        self.cancel = Some(cancel.clone());
        self.status = "Starting\u{2026}".into();
        self.progress = 0.0;
        *PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *DONE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let path = app::db_path();
        let _ = std::thread::Builder::new().name("lime sync".into()).spawn(move || {
            let r = (|| -> Result<FitReport, String> {
                let mut db = lime_db::Db::open(&path).map_err(|e| e.to_string())?;
                let cache = fit::default_cache().map_err(|e| e.to_string())?;
                let mut progress = |p: &FitProgress| {
                    let frac = if p.total > 0 {
                        p.done as f32 / p.total as f32
                    } else if p.phase == fit::FitPhase::Done {
                        1.0
                    } else {
                        0.0
                    };
                    let mut t = format!("{}: {} of {}", p.phase.label(), p.done, p.total);
                    if p.phase == fit::FitPhase::Transferring {
                        t = format!("{t} songs, {} written, {} converting\n{}", fmt_bytes(p.bytes_written), p.encoding, p.current);
                    } else if p.total == 0 {
                        t = p.phase.label().to_string();
                    }
                    *PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = Some((t, frac));
                };
                let backups = lime_ops::ipod_backup::default_root().unwrap_or_default();
                let mut ctx = fit::ExecCtx { cache: &cache, workers: 0, cancel: &cancel, progress: &mut progress, backups: &backups };
                fit::execute(&mut db, (*prep).clone(), &lib, &plan, &settings, &mut ctx).map_err(|e| sync_error(&e))
            })();
            *DONE.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        });
    }

    fn on_sync_done(&mut self, r: Result<FitReport, String>) {
        self.syncing = false;
        self.cancel = None;
        self.progress = 1.0;
        self.status.clear();
        let owner = super::top();
        match r {
            Ok(rep) => {
                let mut m = if rep.wrote_db { format!("Sync finished.\n\n{}", rep.summary()) } else { "The device is already up to date.".to_string() };
                if rep.play_counts_merged > 0 {
                    m.push_str(&format!("\n\n{} play counts and ratings from the device were added to your library.", rep.play_counts_merged));
                }
                if !rep.warnings.is_empty() {
                    m.push_str(&format!("\n\nWarnings:\n{}", rep.warnings.iter().take(8).cloned().collect::<Vec<_>>().join("\n")));
                }
                lime_ui::sys::message_box(owner, &m, false);
            }
            Err(e) => lime_ui::sys::message_box(owner, &e, true),
        }
        crate::jobs::refresh_all();
        self.reload();
    }

    /// Show the device as it is now.
    fn reload(&mut self) {
        self.plan = None;
        self.summary = "Reading the device\u{2026}".into();
        start_load(self.target.clone());
    }

    fn save_settings(&self) {
        if let Some(p) = &self.prep {
            let key = p.state().key.clone();
            let set = self.read_settings();
            let _ = app::with(|a| fit::save_settings(&a.db, &key, &set));
        }
    }

    fn capacity(&mut self, u: &mut Ui, r: super::R) {
        let segs = self.segments();
        u.paint(r, |c, rr| {
            let sk = crate::skin::cur();
            let k = lime_ui::px(1.0).max(1) as f32;
            let total: u64 = segs.iter().map(|s| s.1).sum::<u64>().max(1);
            let (x0, y, w) = (rr.left as f32, rr.top as f32, rr.width() as f32);
            let bh = 22.0 * k;
            c.clip_rrect(x0, y, w, bh, 5.0 * k);
            let mut x = x0;
            let mut acc = 0u64;
            for (i, (_, bytes, color)) in segs.iter().enumerate() {
                acc += bytes;
                let x2 = if i + 1 == segs.len() { x0 + w } else { x0 + (w as f64 * acc as f64 / total as f64) as f32 };
                if x2 > x {
                    c.rect(x, y, x2 - x, bh, Fill::Vertical(crate::skin::mix(*color, 0xFFFFFF, 0.18), *color));
                }
                x = x2;
            }
            c.rect(x0, y, w, bh * 0.45, Fill::VA(lime_ui::wa(40), lime_ui::wa(8)));
            c.unclip();
            c.rrect_line(x0, y, w, bh, 5.0 * k, lime_ui::ka(160), 1.0);
            // The legend.
            let font = crate::skin::font(crate::skin::Font::Normal);
            let mut lx = x0;
            let ly = y + bh + 8.0 * k;
            let sq = 10.0 * k;
            for (name, bytes, color) in &segs {
                if *bytes == 0 {
                    continue;
                }
                c.rrect(lx, ly + 3.0 * k, sq, sq, 2.0 * k, Fill::Solid(*color), None);
                let t = format!("{name} {}", fmt_bytes(*bytes));
                let tw = lime_ui::measure(&t, font).0;
                let mut tr = Rect::new((lx + sq + 5.0 * k) as i32, ly as i32, (lx + sq + 5.0 * k) as i32 + tw + 4, (ly + 16.0 * k) as i32);
                c.text(&t, &mut tr, sk.dialog_text, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX);
                lx += sq + 5.0 * k + tw as f32 + 16.0 * k;
            }
        });
    }
}

const W: f32 = 840.0;
const H: f32 = 640.0;
/// Columns.
const LX: f32 = 18.0;
const LW: f32 = 370.0;
const RX: f32 = 406.0;
const RW: f32 = W - RX - 18.0;

impl Dialog for Sync {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn tick_ms(&self) -> u32 {
        100
    }

    fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some(r) = LOADED.lock().unwrap_or_else(|e| e.into_inner()).take() {
            match r {
                Ok(l) => self.on_loaded(l),
                Err(e) => self.device_line = format!("Cannot read the device: {e}"),
            }
            changed = true;
        }
        let planned = PLANNED.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((gen, r)) = planned {
            if gen == self.gen {
                self.on_planned(r);
                changed = true;
            }
        }
        if let Some((t, f)) = PROGRESS.lock().unwrap_or_else(|e| e.into_inner()).take() {
            self.status = t;
            self.progress = f;
            changed = true;
        }
        if let Some(r) = DONE.lock().unwrap_or_else(|e| e.into_inner()).take() {
            self.on_sync_done(r);
            changed = true;
        }
        if RELOAD.swap(false, Ordering::Relaxed) {
            self.reload();
            changed = true;
        }
        if self.replan_at.is_some_and(|t| Instant::now() >= t) {
            self.replan();
            changed = true;
        }
        changed || self.syncing
    }

    fn cancel(&mut self) -> bool {
        if self.syncing {
            lime_ui::sys::message_box(super::top(), "A sync is running. Click Stop and wait for it to finish first.", false);
            return false;
        }
        self.save_settings();
        true
    }

    fn ui(&mut self, u: &mut Ui) {
        let font = crate::skin::font(crate::skin::Font::Normal);
        let ipod = matches!(self.target, Target::Ipod(_));
        let ink = u.ink();
        u.text((LX, 12.0, if ipod { W - 36.0 - 190.0 } else { W - 36.0 }, 36.0), &self.device_line.clone(), ink, font, dt::WORDBREAK);
        u.set_enabled(!self.syncing);
        if ipod && u.button((W - 18.0 - 180.0, 10.0, 180.0, 26.0), "Restore Database\u{2026}") {
            if let Target::Ipod(dev) = &self.target {
                restore_open(dev);
            }
        }
        u.set_enabled(true);
        self.capacity(u, (LX, 50.0, W - 36.0, 50.0));

        // Options (left).
        let mut replan = false;
        let mut y = 112.0;
        let row = |u: &mut Ui, y: f32, label: &str| u.label((LX, y, 116.0, 26.0), label);
        u.set_enabled(!self.syncing && self.prep.is_some());
        row(u, y, "Fill with");
        let presets: Vec<&str> = Preset::ALL.iter().map(|p| p.label()).collect();
        replan |= u.combo((LX + 120.0, y, LW - 120.0, 26.0), &presets, &mut self.preset);
        y += 32.0;
        let mut mins = vec!["Preset default".to_string()];
        mins.extend(self.aac.iter().map(|t| t.label().to_string()));
        row(u, y, "Lowest quality");
        replan |= u.combo((LX + 120.0, y, LW - 120.0, 26.0), &mins, &mut self.min);
        y += 32.0;
        let mut maxs = vec!["Lossless (no limit)".to_string()];
        maxs.extend(self.aac.iter().rev().map(|t| t.label().to_string()));
        row(u, y, "Highest quality");
        replan |= u.combo((LX + 120.0, y, LW - 120.0, 26.0), &maxs, &mut self.max);
        y += 32.0;
        row(u, y, "Keep free (MB)");
        if u.edit((LX + 120.0, y, 90.0, 26.0), &mut self.reserve) {
            self.replan_at = Some(Instant::now() + Duration::from_millis(400));
        }
        y += 32.0;
        if !ipod {
            row(u, y, "Player format");
            let fl: Vec<&str> = FORMATS.iter().map(|f| f.1).collect();
            replan |= u.combo((LX + 120.0, y, LW - 120.0, 26.0), &fl, &mut self.format);
            y += 32.0;
        }
        replan |= u.check((LX, y, LW, 22.0), "Only songs that are checked", &mut self.settings.exclude_unchecked);
        y += 26.0;
        replan |= u.check((LX, y, LW, 22.0), "Manually: only the playlists below, no auto-fill", &mut self.settings.manual);
        y += 30.0;
        u.label((LX, y, LW, 20.0), if self.settings.manual { "Sync only these playlists:" } else { "Always include these playlists:" });
        y += 22.0;
        // The playlists, with check boxes.
        let pls: Vec<(i64, String, bool)> = self.lib.as_ref().map(|l| l.playlists.iter().map(|p| (p.id, format!("{}{}{}", "    ".repeat(p.depth), p.name, if p.folder { String::new() } else { format!("  ({})", p.members.len()) }), p.folder)).collect()).unwrap_or_default();
        let chosen: Vec<i64> = if self.settings.manual { self.settings.manual_playlists.clone() } else { self.settings.always_playlists.clone() };
        let sk = u.sk;
        let resp = u.list((LX, y, LW, H - 56.0 - y), pls.len(), 22.0, &mut self.playlists, |c, rr, i, _| {
            let k = lime_ui::px(1.0).max(1) as f32;
            let on = chosen.contains(&pls[i].0);
            let b = 12.0 * k;
            let bx = rr.left as f32 + 6.0 * k;
            let by = (rr.top + rr.bottom) as f32 / 2.0 - b / 2.0;
            if on {
                c.rrect(bx, by, b, b, 2.5 * k, Fill::Solid(sk.accent), None);
                c.line(bx + b * 0.24, by + b * 0.52, bx + b * 0.43, by + b * 0.72, 1.6 * k, rgb(0x10, 0x18, 0x10));
                c.line(bx + b * 0.43, by + b * 0.72, bx + b * 0.78, by + b * 0.3, 1.6 * k, rgb(0x10, 0x18, 0x10));
            } else {
                c.rrect(bx, by, b, b, 2.5 * k, Fill::Solid(sk.field_bg), Some(crate::skin::mix(sk.field_bg, sk.field_text, 0.35)));
            }
            let mut t = Rect::new((bx + b + 8.0 * k) as i32, rr.top, rr.right - (4.0 * k) as i32, rr.bottom);
            c.text(&pls[i].1, &mut t, sk.field_text, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
        });
        if let Some((i, _)) = resp.clicked {
            if let Some((id, _, _)) = pls.get(i) {
                let list = if self.settings.manual { &mut self.settings.manual_playlists } else { &mut self.settings.always_playlists };
                if let Some(p) = list.iter().position(|x| x == id) {
                    list.remove(p);
                } else {
                    list.push(*id);
                }
                replan = true;
            }
        }
        u.set_enabled(true);
        if replan {
            self.replan();
            u.changed();
        }

        // The plan (right).
        u.text((RX, 112.0, RW, 104.0), &self.summary.clone(), ink, font, dt::WORDBREAK);
        u.label((RX, 222.0, 54.0, 26.0), "Songs");
        if u.combo((RX + 56.0, 222.0, RW - 56.0, 26.0), &FILTERS, &mut self.filter) {
            self.fill_songs();
        }
        let rows: Vec<String> = self.songs.iter().map(|r| r.text.clone()).collect();
        let fi = self.song_list.clone();
        let mut sl = fi;
        let resp = u.list((RX, 254.0, RW, 210.0), rows.len(), 20.0, &mut sl, |c, rr, i, _| {
            let k = lime_ui::px(1.0).max(1) as f32;
            let mut t = Rect::new(rr.left + (8.0 * k) as i32, rr.top, rr.right - (6.0 * k) as i32, rr.bottom);
            c.text(&rows[i], &mut t, sk.field_text, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
        });
        self.song_list = sl;
        if resp.changed {
            self.on_song_selected();
        }
        u.bold((RX, 472.0, 100.0, 20.0), "Why?");
        let dim = u.dim();
        u.text((RX, 494.0, RW, H - 56.0 - 494.0), &self.why.clone(), dim, font, dt::WORDBREAK);

        // Bottom: progress, status, buttons.
        let by = H - 44.0;
        if self.syncing || self.progress > 0.0 {
            u.progress((LX, by + 10.0, 220.0, 8.0), Some(self.progress));
        }
        let status = self.status.clone();
        u.text((LX + 232.0, by - 4.0, W - 18.0 - 300.0 - (LX + 232.0), 36.0), &status, dim, font, dt::WORDBREAK);
        u.set_enabled(!self.syncing && self.plan.is_some());
        if u.default_button((W - 300.0, by, 88.0, 28.0), "Sync") {
            self.start_sync();
        }
        u.set_enabled(self.syncing);
        if u.button((W - 204.0, by, 88.0, 28.0), "Stop") {
            if let Some(c) = &self.cancel {
                c.store(true, Ordering::Relaxed);
                self.status = "Stopping after the current song\u{2026}".into();
            }
        }
        u.set_enabled(true);
        if u.button((W - 108.0, by, 88.0, 28.0), "Close") && self.cancel() {
            u.close();
        }
    }
}

/// A sync error for the user.
pub fn sync_error(e: &lime_ops::Error) -> String {
    match e {
        lime_ops::Error::NeedsHash58Key(name) => format!(
            "{name} protects its music database with a device-specific signature (hash58), and the device's FireWire GUID needed to sign it could not be read (no SysInfoExtended file, no FirewireGuid in SysInfo, and the device did not answer the identification query).\n\nNothing was written to the iPod. Reconnecting it in disk mode usually lets Lime read the GUID."
        ),
        e => format!("Sync failed:\n{e}"),
    }
}

// ------------------------------------------------------------- restore --

/// "Restore Database": pick one of the device's database backups.
struct Restore {
    dev: Box<lime_ipod::DeviceInfo>,
    list: Vec<lime_ops::ipod_backup::BackupInfo>,
    names: Vec<String>,
    sel: ListState,
}

fn describe(b: &lime_ops::ipod_backup::BackupInfo) -> String {
    let songs = match b.song_count {
        Some(1) => "1 song".to_string(),
        Some(n) => format!("{n} songs"),
        None => "song count unknown".to_string(),
    };
    let why = if b.reason == "before restore" { ", taken before a restore" } else { "" };
    format!("{} ({songs}{why})", crate::columns::fmt_date(Some(b.created_unix)))
}

fn restore_open(dev: &lime_ipod::DeviceInfo) {
    let owner = super::top();
    let Some(root) = lime_ops::ipod_backup::default_root() else {
        lime_ui::sys::message_box(owner, "Lime cannot find its iPod backup folder.", true);
        return;
    };
    let list = lime_ops::ipod_backup::list_backups(&root, dev);
    if list.is_empty() {
        lime_ui::sys::message_box(owner, &format!("There are no database backups of {} yet.\n\nLime backs up the iPod's database automatically before every sync.", dev.display_name()), false);
        return;
    }
    let names = list.iter().map(describe).collect();
    super::open("ipod_restore", Restore { dev: Box::new(dev.clone()), list, names, sel: ListState { sel: Some(0), top: 0.0 } }, true);
}

impl Dialog for Restore {
    fn title(&self) -> String {
        "Restore iPod Database".into()
    }

    fn size(&self) -> (f32, f32) {
        (480.0, 330.0)
    }

    fn ui(&mut self, u: &mut Ui) {
        u.wrap((18.0, 14.0, 444.0, 36.0), &format!("Choose a backup of {}'s database. Lime makes one before every sync.", self.dev.display_name()));
        let names = self.names.clone();
        let sk = u.sk;
        let font = crate::skin::font(crate::skin::Font::Normal);
        let resp = u.list((18.0, 56.0, 444.0, 200.0), names.len(), 24.0, &mut self.sel, |c, rr, i, _| {
            let mut t = Rect::new(rr.left + 8, rr.top, rr.right - 6, rr.bottom);
            c.text(&names[i], &mut t, sk.field_text, font, dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
        });
        let by = 330.0 - 44.0;
        u.set_enabled(self.sel.sel.is_some());
        let go = u.default_button((480.0 - 202.0, by, 88.0, 28.0), "Restore") || resp.activated.is_some();
        u.set_enabled(true);
        if u.button((480.0 - 106.0, by, 88.0, 28.0), "Cancel") {
            u.close();
        }
        if !go {
            return;
        }
        let Some(b) = self.sel.sel.and_then(|i| self.list.get(i)) else { return };
        let owner = super::top();
        if !lime_ui::sys::confirm(
            owner,
            &format!(
                "Restore the database of {} from the backup of {}?\n\nThe iPod's song list, playlists, play counts and artwork database go back to how they were then. No music files are deleted: songs copied to the iPod after that backup stay on it but are not listed until you sync again.\n\nThe current database is backed up first, so this can be undone.",
                self.dev.display_name(),
                describe(b)
            ),
        ) {
            return;
        }
        let Some(root) = lime_ops::ipod_backup::default_root() else { return };
        match lime_ops::ipod_backup::restore(&root, &self.dev, b) {
            Ok(rep) => {
                lime_ui::sys::message_box(owner, &format!("The iPod database was restored ({} files).\n\nEject the iPod before unplugging it.", rep.restored.len()), false);
                RELOAD.store(true, Ordering::Relaxed);
                u.close();
            }
            Err(e) => lime_ui::sys::message_box(owner, &format!("The iPod database was not restored.\n\n{e}"), true),
        }
    }
}
