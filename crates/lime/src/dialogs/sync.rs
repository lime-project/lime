//! Sync dialog for an iPod or a folder: capacity bar (space by quality
//! tier, other data, free), fill preset, quality limits, reserve,
//! always-include / manual playlists, a live plan summary (re-planned off
//! the UI thread whenever an option changes), a song list with "why?"
//! explanations, and Sync with progress and Stop.
//!
//! Work runs on plain threads with their own database connection; results
//! come back through mutex slots polled by a timer.

use super::*;
use crate::app;
use lime_fit::{fmt_bytes, Action, Limit, Preset, Tier};
use lime_ops::fit::{self, FitPlan, FitProgress, FitReport, Library, Prepared, Removal, SyncSettings};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::System::SystemInformation::GetTickCount;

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

struct St {
    hwnd: HWND,
    target: Target,
    lib: Option<Arc<Library>>,
    prep: Option<Arc<Prepared>>,
    settings: SyncSettings,
    plan: Option<Arc<FitPlan>>,
    /// Files the plan would delete or replace ("Files to remove").
    removals: Vec<Removal>,
    plan_err: Option<String>,
    gen: u64,
    /// Re-plan due at this tick (debounced edits).
    replan_at: Option<u32>,
    building: bool,
    syncing: bool,
    cancel: Option<Arc<AtomicBool>>,
    aac: Vec<Tier>,
    // controls
    device: HWND,
    preset: HWND,
    min: HWND,
    max: HWND,
    reserve: HWND,
    checked_only: HWND,
    manual: HWND,
    format: HWND,
    pl_label: HWND,
    playlists: HWND,
    pl_ids: Vec<i64>,
    summary: HWND,
    filter: HWND,
    songs: HWND,
    song_ids: Vec<i64>,
    why: HWND,
    progress: HWND,
    status: HWND,
    sync_btn: HWND,
    stop_btn: HWND,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

const ID_PRESET: usize = 100;
const ID_MIN: usize = 101;
const ID_MAX: usize = 102;
const ID_RESERVE: usize = 103;
const ID_CHECKED: usize = 104;
const ID_MANUAL: usize = 105;
const ID_FORMAT: usize = 106;
const ID_PLAYLISTS: usize = 107;
const ID_FILTER: usize = 108;
const ID_SONGS: usize = 109;
const ID_SYNC: usize = 110;
const ID_STOP: usize = 111;
const ID_RESTORE: usize = 112;
const TIMER: usize = 1;

const W: i32 = 800;
const H: i32 = 640;
/// Capacity bar and legend area (96-dpi units).
const BAR: (i32, i32, i32, i32) = (14, 40, W - 28, 30);
const LEGEND_Y: i32 = 76;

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

pub fn open(target: Target) {
    let title = match &target {
        Target::Ipod(d) => format!("Sync {}", d.display_name()),
        Target::Folder(p) => format!("Sync to {}", p.display()),
    };
    let h = create("LimeSync", &title, W, H, proc_);
    let ipod = matches!(target, Target::Ipod(_));
    let device = label(h, "Reading the device\u{2026}", 14, 12, if ipod { W - 28 - 190 } else { W - 28 }, 20);
    if ipod {
        button(h, "Restore database\u{2026}", W - 14 - 180, 6, 180, ID_RESTORE);
    }
    // left column
    let x = 14;
    let mut y = 112;
    label(h, "Fill with:", x, y + 4, 110, 18);
    let presets: Vec<&str> = Preset::ALL.iter().map(|p| p.label()).collect();
    let preset = combo(h, &presets, x + 116, y, 240, ID_PRESET);
    y += 32;
    let aac: Vec<Tier> = Tier::AAC.into_iter().filter(|t| t.aac_kbps().is_some_and(|k| lime_encode::aac_bitrates().contains(&k))).collect();
    let mut mins = vec!["Preset default".to_string()];
    mins.extend(aac.iter().map(|t| t.label().to_string()));
    let mins: Vec<&str> = mins.iter().map(|s| s.as_str()).collect();
    label(h, "Lowest quality:", x, y + 4, 110, 18);
    let min = combo(h, &mins, x + 116, y, 240, ID_MIN);
    y += 32;
    let mut maxs = vec!["Lossless (no limit)".to_string()];
    maxs.extend(aac.iter().rev().map(|t| t.label().to_string()));
    let maxs: Vec<&str> = maxs.iter().map(|s| s.as_str()).collect();
    label(h, "Highest quality:", x, y + 4, 110, 18);
    let max = combo(h, &maxs, x + 116, y, 240, ID_MAX);
    y += 32;
    label(h, "Keep free (MB):", x, y + 4, 110, 18);
    let reserve = ctl(h, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32 | ES_NUMBER as u32, x + 116, y, 90, 22, ID_RESERVE);
    y += 32;
    let format = combo(h, &FORMATS.iter().map(|f| f.1).collect::<Vec<_>>(), x + 116, y, 240, ID_FORMAT);
    let fmt_label = label(h, "Player format:", x, y + 4, 110, 18);
    if matches!(target, Target::Ipod(_)) {
        unsafe {
            ShowWindow(format, SW_HIDE);
            ShowWindow(fmt_label, SW_HIDE);
        }
    } else {
        y += 32;
    }
    let checked_only = check(h, "Only songs that are checked", x, y, 340, ID_CHECKED);
    y += 24;
    let manual = check(h, "Manually: only the playlists below, no auto-fill", x, y, 356, ID_MANUAL);
    y += 28;
    let pl_label = label(h, "Always include these playlists:", x, y, 356, 18);
    y += 20;
    let playlists = ctl(h, "LISTBOX", "", WS_TABSTOP | WS_VSCROLL | WS_BORDER | (LBS_MULTIPLESEL | LBS_NOINTEGRALHEIGHT | LBS_NOTIFY) as u32, x, y, 356, H - 60 - y, ID_PLAYLISTS);
    // right column
    let rx = 390;
    let rw = W - rx - 14;
    let summary = ctl(h, "STATIC", "", 0, rx, 112, rw, 96, 0);
    label(h, "Songs:", rx, 216, 50, 18);
    let filter = combo(h, &FILTERS, rx + 54, 212, rw - 54, ID_FILTER);
    combo_set(filter, 0);
    let songs = ctl(h, "LISTBOX", "", WS_TABSTOP | WS_VSCROLL | WS_BORDER | (LBS_NOINTEGRALHEIGHT | LBS_NOTIFY) as u32, rx, 242, rw, 210, ID_SONGS);
    label(h, "Why?", rx, 458, 60, 18);
    let why = ctl(h, "EDIT", "Select a song to see why it gets its quality.", WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32, rx, 478, rw, H - 60 - 478, 0);
    // bottom
    let progress = ctl(h, "msctls_progress32", "", 0, 14, H - 44, 250, 18, 0);
    unsafe { SendMessageW(progress, WM_USER + 6, 0, 1000) };
    let status = label(h, "", 272, H - 44, W - 272 - 290, 36);
    let sync_btn = default_button(h, "Sync", W - 280, H - 46, 84, ID_SYNC);
    let stop_btn = button(h, "Stop", W - 190, H - 46, 84, ID_STOP);
    button(h, "Close", W - 100, H - 46, 84, IDCANCEL as usize);
    enable(sync_btn, false);
    enable(stop_btn, false);
    ST.with(|s| {
        *s.borrow_mut() = Some(St {
            hwnd: h,
            target: target.clone(),
            lib: None,
            prep: None,
            settings: SyncSettings::default(),
            plan: None,
            removals: Vec::new(),
            plan_err: None,
            gen: 0,
            replan_at: None,
            building: true,
            syncing: false,
            cancel: None,
            aac,
            device,
            preset,
            min,
            max,
            reserve,
            checked_only,
            manual,
            format,
            pl_label,
            playlists,
            pl_ids: Vec::new(),
            summary,
            filter,
            songs,
            song_ids: Vec::new(),
            why,
            progress,
            status,
            sync_btn,
            stop_btn,
        })
    });
    *PLANNED.lock().unwrap() = None;
    *DONE.lock().unwrap() = None;
    start_load(target);
    unsafe { SetTimer(h, TIMER, 100, None) };
    run_modal(h, Some(preset));
    ST.with(|s| s.borrow_mut().take());
}

/// Read the library, the device state and its stored settings (worker).
fn start_load(target: Target) {
    *LOADED.lock().unwrap() = None;
    let path = app::db_path();
    std::thread::Builder::new()
        .name("lime sync load".into())
        .spawn(move || {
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
            *LOADED.lock().unwrap() = Some(r);
        })
        .expect("spawn");
}

fn tier_index(list: &[Tier], t: Option<&str>) -> Option<usize> {
    let t = fit::tier_from_id(t?)?;
    list.iter().position(|x| *x == t).or_else(|| {
        // An AAC limit saved by alpha.1 at a bitrate no longer offered
        // (256 / 320): show the highest offered AAC tier below it, which is
        // what the planner uses (`SyncSettings::config_with_aac`).
        t.aac_kbps()?;
        let best = list.iter().copied().filter(|a| a.aac_kbps().is_some() && *a < t).max()?;
        list.iter().position(|x| *x == best)
    })
}

/// Put loaded data into the controls.
fn on_loaded(l: Loaded) {
    with(|s| {
        s.building = true;
        let st = l.prep.state();
        let kind = if l.prep.is_ipod() { "iPod" } else { "Folder" };
        let size = if st.total_bytes > 0 { format!(", {} total, {} free", fmt_bytes(st.total_bytes), fmt_bytes(st.free_bytes)) } else { String::new() };
        let cap = match l.settings.capacity_gb.filter(|g| *g > 0.0) {
            Some(gb) => format!(", planning for {} of music", fmt_bytes((gb * 1e9) as u64)),
            None => String::new(),
        };
        set_text(s.device, &format!("{kind}: {}{size}. {} songs from your library on it now ({}){cap}", st.name, st.managed.len(), fmt_bytes(st.managed_bytes())));
        let set = &l.settings;
        combo_set(s.preset, Preset::ALL.iter().position(|p| *p == set.preset()).unwrap_or(1));
        combo_set(s.min, tier_index(&s.aac, set.min_tier.as_deref()).map_or(0, |i| i + 1));
        let rev: Vec<Tier> = s.aac.iter().rev().copied().collect();
        combo_set(s.max, tier_index(&rev, set.max_tier.as_deref()).map_or(0, |i| i + 1));
        set_text(s.reserve, &set.reserve_mb.to_string());
        set_checked(s.checked_only, set.exclude_unchecked);
        set_checked(s.manual, set.manual);
        combo_set(s.format, FORMATS.iter().position(|f| f.0 == set.folder_format).unwrap_or(0));
        list_clear(s.playlists);
        s.pl_ids.clear();
        for p in &l.lib.playlists {
            let indent = "    ".repeat(p.depth);
            let n = if p.folder { String::new() } else { format!("  ({})", p.members.len()) };
            list_add(s.playlists, &format!("{indent}{}{n}", p.name));
            s.pl_ids.push(p.id);
        }
        s.settings = l.settings;
        select_playlists(s);
        s.lib = Some(l.lib);
        s.prep = Some(l.prep);
        s.building = false;
    });
    replan();
}

fn select_playlists(s: &St) {
    let chosen = if s.settings.manual { &s.settings.manual_playlists } else { &s.settings.always_playlists };
    list_select_all(s.playlists, false);
    for (i, id) in s.pl_ids.iter().enumerate() {
        if chosen.contains(id) {
            unsafe { SendMessageW(s.playlists, LB_SETSEL, 1, i as LPARAM) };
        }
    }
    set_text(s.pl_label, if s.settings.manual { "Sync only these playlists:" } else { "Always include these playlists:" });
}

/// Settings as shown in the controls.
fn read_settings(s: &St) -> SyncSettings {
    let mut n = s.settings.clone();
    n.preset = fit::preset_id(Preset::ALL[combo_sel(s.preset).unwrap_or(1).min(2)]).into();
    n.min_tier = combo_sel(s.min).filter(|&i| i > 0).and_then(|i| s.aac.get(i - 1)).map(|t| fit::tier_id(*t).to_string());
    let rev: Vec<Tier> = s.aac.iter().rev().copied().collect();
    n.max_tier = combo_sel(s.max).filter(|&i| i > 0).and_then(|i| rev.get(i - 1)).map(|t| fit::tier_id(*t).to_string());
    n.reserve_mb = text(s.reserve).trim().parse().unwrap_or(0);
    n.exclude_unchecked = checked(s.checked_only);
    n.folder_format = FORMATS[combo_sel(s.format).unwrap_or(0).min(2)].0.into();
    let manual = checked(s.manual);
    let sel: Vec<i64> = list_selection(s.playlists).into_iter().filter_map(|i| s.pl_ids.get(i).copied()).collect();
    if manual != n.manual {
        // Switching modes keeps each mode's own playlist choice.
        n.manual = manual;
    } else if manual {
        n.manual_playlists = sel;
    } else {
        n.always_playlists = sel;
    }
    n
}

/// Re-plan with the current options on a worker thread.
fn replan() {
    let Some((lib, prep, settings, gen)) = with(|s| {
        if s.building {
            return None;
        }
        let mode_switch = checked(s.manual) != s.settings.manual;
        s.settings = read_settings(s);
        if mode_switch {
            s.building = true;
            select_playlists(s);
            s.building = false;
        }
        s.gen += 1;
        s.replan_at = None;
        enable(s.sync_btn, false);
        set_text(s.status, "Planning\u{2026}");
        Some((s.lib.clone()?, s.prep.clone()?, s.settings.clone(), s.gen))
    })
    .flatten() else {
        return;
    };
    std::thread::Builder::new()
        .name("lime sync plan".into())
        .spawn(move || {
            let st = prep.state();
            let (_, enc, _) = st.setup(&settings);
            let mut model = fit::EncodeSizeModel::new(&lib, &enc);
            let r = fit::plan(&lib, st, &settings, &mut model).map_err(|e| e.to_string()).map(|fp| {
                let removals = fit::removal_preview(&prep, &fp);
                (fp, removals)
            });
            *PLANNED.lock().unwrap_or_else(|e| e.into_inner()) = Some((gen, r));
        })
        .expect("spawn");
}

fn hours(ms: u64) -> String {
    format!("{:.1} h", ms as f64 / 3.6e6)
}

fn on_planned(r: PlanResult) {
    with(|s| {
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
                        text.push_str(&format!(
                            ": {ask} need your OK (not confirmed as written by Lime, or their songs are gone); see \u{201c}Files to remove\u{201d}"
                        ));
                    }
                }
                set_text(s.summary, &text);
                s.removals = removals;
                set_text(s.status, "");
                s.plan = Some(Arc::new(fp));
                s.plan_err = None;
                enable(s.sync_btn, !s.syncing);
            }
            Err(e) => {
                set_text(s.summary, &format!("Cannot plan this sync:\n{e}"));
                set_text(s.status, "");
                s.plan = None;
                s.removals.clear();
                s.plan_err = Some(e);
                enable(s.sync_btn, false);
            }
        }
        invalidate_bar(s.hwnd);
    });
    fill_songs();
    // Screenshot/demo launches: show an explanation right away.
    if std::env::var_os("LIME_SYNC_DEMO").is_some() {
        with(|s| unsafe { SendMessageW(s.songs, LB_SETCURSEL, 2, 0) });
        on_song_selected();
    }
}

fn invalidate_bar(h: HWND) {
    let r = RECT { left: 0, top: px(BAR.1 as f32), right: px(W as f32), bottom: px((LEGEND_Y + 30) as f32) };
    unsafe { InvalidateRect(h, &r, 1) };
}

/// Song list for the chosen category.
fn fill_songs() {
    with(|s| {
        list_clear(s.songs);
        s.song_ids.clear();
        set_text(s.why, "Select a song to see why it gets its quality.");
        let (Some(fp), Some(lib)) = (s.plan.clone(), s.lib.clone()) else { return };
        let f = combo_sel(s.filter).unwrap_or(0);
        let mut n = 0usize;
        unsafe { SendMessageW(s.songs, WM_SETREDRAW, 0, 0) };
        if f == FILTER_FILES {
            set_text(s.why, "Files this sync would delete or replace on the target. Files marked \u{201c}ask\u{201d} are only removed if you agree when you click Sync; otherwise they are kept.");
            for r in s.removals.iter().take(MAX_ROWS) {
                let tag = if r.needs_confirmation { "ask" } else { "Lime's" };
                list_add(s.songs, &format!("{tag}  \u{b7}  {}  \u{b7}  {}", r.path, r.reason));
            }
            n = s.removals.len();
        }
        for it in fp.plan.items.iter().filter(|_| f != FILTER_FILES) {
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
            if s.song_ids.len() < MAX_ROWS {
                let label = lib.get(it.id).map(|t| t.label.as_str()).unwrap_or("?");
                let tier = match it.action {
                    Action::Replace { from } => format!("{from} \u{2192} {}", it.tier),
                    Action::Remove => "remove".into(),
                    _ => it.tier.label().to_string(),
                };
                list_add(s.songs, &format!("{tier}  \u{b7}  {label}"));
                s.song_ids.push(it.id);
            }
        }
        if n > MAX_ROWS {
            list_add(s.songs, &format!("\u{2026} and {} more", n - MAX_ROWS));
        }
        if n == 0 {
            list_add(s.songs, "(none)");
        }
        unsafe {
            SendMessageW(s.songs, WM_SETREDRAW, 1, 0);
            InvalidateRect(s.songs, null(), 1);
        }
    });
}

fn on_song_selected() {
    with(|s| {
        let i = unsafe { SendMessageW(s.songs, LB_GETCURSEL, 0, 0) };
        let (Some(id), Some(fp)) = (s.song_ids.get(i.max(0) as usize).copied().filter(|_| i >= 0), s.plan.as_ref()) else { return };
        let e = fp.plan.explain(id).unwrap_or_default();
        let name = s.lib.as_ref().and_then(|l| l.get(id).map(|t| t.label.clone())).unwrap_or_default();
        set_text(s.why, &format!("{name}\r\n\r\n{e}"));
    });
}

// ------------------------------------------------------------ capacity --

/// Tier colours (COLORREF 0x00BBGGRR).
fn tier_color(t: Tier) -> u32 {
    match t {
        Tier::Original => 0x0030_80E0,
        Tier::Alac => 0x0020_A0F0,
        Tier::Aac320 => 0x00B0_4090,
        Tier::Aac256 => 0x00D0_70A8,
        Tier::Aac192 => 0x00D0_8040,
        Tier::Aac160 => 0x00E0_A870,
        Tier::Aac128 => 0x0090_B040,
        Tier::Aac96 => 0x00A8_D088,
        Tier::Excluded => 0x00C0_C0C0,
    }
}
const OTHER: u32 = 0x0040_C8E8;
const ART: u32 = 0x0090_9090;
const FREE: u32 = 0x00E8_E8E8;
const CURRENT: u32 = 0x00C0_9060;

fn segments(s: &St) -> Vec<(String, u64, u32)> {
    let Some(prep) = s.prep.as_ref() else { return Vec::new() };
    let st = prep.state();
    let mut v = Vec::new();
    let mut music = 0u64;
    match &s.plan {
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
    let (other, total) = match s.settings.capacity_gb.filter(|g| *g > 0.0) {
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

unsafe fn paint(h: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(h, &mut ps);
    let segs = with(|s| segments(s)).unwrap_or_default();
    let total: u64 = segs.iter().map(|s| s.1).sum::<u64>().max(1);
    let (bx, by, bw, bh) = (px(BAR.0 as f32), px(BAR.1 as f32), px(BAR.2 as f32), px(BAR.3 as f32));
    let mut x = bx;
    let mut acc = 0u64;
    for (i, (_, bytes, color)) in segs.iter().enumerate() {
        acc += bytes;
        let x2 = if i + 1 == segs.len() { bx + bw } else { bx + (bw as f64 * acc as f64 / total as f64).round() as i32 };
        if x2 > x {
            let r = RECT { left: x, top: by, right: x2, bottom: by + bh };
            FillRect(dc, &r, crate::win::brush(*color));
        }
        x = x2;
    }
    let frame = RECT { left: bx - 1, top: by - 1, right: bx + bw + 1, bottom: by + bh + 1 };
    FrameRect(dc, &frame, crate::win::brush(0x0080_8080));
    // legend
    let old = SelectObject(dc, ui(|u| u.font) as _);
    SetBkMode(dc, TRANSPARENT as _);
    let sk = crate::skin::cur();
    SetTextColor(dc, sk.dialog_text);
    let mut lx = bx;
    let ly = px(LEGEND_Y as f32);
    let sq = px(10.0);
    for (name, bytes, color) in &segs {
        if *bytes == 0 {
            continue;
        }
        let r = RECT { left: lx, top: ly + px(3.0), right: lx + sq, bottom: ly + px(3.0) + sq };
        FillRect(dc, &r, crate::win::brush(*color));
        FrameRect(dc, &r, crate::win::brush(0x0080_8080));
        let t = w(&format!("{name} {}", fmt_bytes(*bytes)));
        let mut tr = RECT { left: lx + sq + px(4.0), top: ly, right: lx + px(400.0), bottom: ly + px(18.0) };
        DrawTextW(dc, t.as_ptr(), (t.len() - 1) as i32, &mut tr, DT_LEFT | DT_SINGLELINE | DT_CALCRECT);
        DrawTextW(dc, t.as_ptr(), (t.len() - 1) as i32, &mut tr, DT_LEFT | DT_SINGLELINE);
        lx = tr.right + px(14.0);
    }
    SelectObject(dc, old);
    EndPaint(h, &ps);
}

// ---------------------------------------------------------------- sync --

fn start_sync() {
    let Some((lib, prep, plan, settings)) = with(|s| {
        if s.syncing {
            return None;
        }
        Some((s.lib.clone()?, s.prep.clone()?, s.plan.clone()?, read_settings(s)))
    })
    .flatten() else {
        return;
    };
    let key = prep.state().key.clone();
    let _ = app::with(|a| fit::save_settings(&a.db, &key, &settings));
    let c = plan.plan.summary.changes;
    if c.remove > 0 && !crate::win::confirm(&format!("{} songs will be removed from the device to make room or because they are no longer selected.\n\nSync now?", c.remove)) {
        return;
    }
    // Files Lime cannot confirm it wrote (or whose songs left the library)
    // are only removed when the user agrees after seeing them.
    let ask: Vec<Removal> = with(|s| s.removals.iter().filter(|r| r.needs_confirmation).cloned().collect()).unwrap_or_default();
    let mut prep = prep;
    if !ask.is_empty() {
        let mut list: Vec<String> = ask.iter().take(15).map(|r| format!("  {} ({})", r.path, r.reason)).collect();
        if ask.len() > 15 {
            list.push(format!("  \u{2026} and {} more (see \u{201c}Files to remove\u{201d})", ask.len() - 15));
        }
        let yes = crate::win::confirm(&format!(
            "Lime cannot confirm that it wrote these {} files, or their songs are no longer in your library:\n\n{}\n\nRemove them too?\n\nChoose No to keep them (the sync still runs).",
            ask.len(),
            list.join("\n")
        ));
        if yes {
            let mut p = (*prep).clone();
            p.set_confirm_removals(true);
            prep = Arc::new(p);
        }
    }

    let cancel = Arc::new(AtomicBool::new(false));
    with(|s| {
        s.syncing = true;
        s.cancel = Some(cancel.clone());
        enable(s.sync_btn, false);
        enable(s.stop_btn, true);
        set_text(s.status, "Starting\u{2026}");
    });
    *PROGRESS.lock().unwrap() = None;
    *DONE.lock().unwrap() = None;
    let path = app::db_path();
    std::thread::Builder::new()
        .name("lime sync".into())
        .spawn(move || {
            let r = (|| -> Result<FitReport, String> {
                let mut db = lime_db::Db::open(&path).map_err(|e| e.to_string())?;
                let cache = fit::default_cache().map_err(|e| e.to_string())?;
                let mut progress = |p: &FitProgress| {
                    let frac = if p.total > 0 { p.done as f32 / p.total as f32 } else if p.phase == fit::FitPhase::Done { 1.0 } else { 0.0 };
                    let mut t = format!("{}: {} of {}", p.phase.label(), p.done, p.total);
                    if p.phase == fit::FitPhase::Transferring {
                        t = format!("{t} songs, {} written, {} converting\n{}", fmt_bytes(p.bytes_written), p.encoding, p.current);
                    } else if p.total == 0 {
                        t = p.phase.label().to_string();
                    }
                    *PROGRESS.lock().unwrap() = Some((t, frac));
                };
                let backups = lime_ops::ipod_backup::default_root().unwrap_or_default();
                let mut ctx = fit::ExecCtx { cache: &cache, workers: 0, cancel: &cancel, progress: &mut progress, backups: &backups };
                fit::execute(&mut db, (*prep).clone(), &lib, &plan, &settings, &mut ctx).map_err(|e| crate::tools::sync_error(&e))
            })();
            *DONE.lock().unwrap() = Some(r);
        })
        .expect("spawn");
}

/// "Restore database..." (iPod only): pick a backup, restore it, re-read
/// the device.
fn restore_db() {
    let Some((target, syncing)) = with(|s| (s.target.clone(), s.syncing)) else { return };
    if syncing {
        crate::win::message_box("A sync is running. Wait for it to finish first.");
        return;
    }
    let Target::Ipod(dev) = target else { return };
    if crate::tools::restore_ipod_db(&dev) {
        with(|s| {
            s.plan = None;
            s.building = true;
            set_text(s.summary, "Reading the device\u{2026}");
        });
        start_load(Target::Ipod(dev));
    }
}

fn on_sync_done(r: Result<FitReport, String>) {
    let (target, owner) = with(|s| {
        s.syncing = false;
        s.cancel = None;
        enable(s.stop_btn, false);
        unsafe { SendMessageW(s.progress, WM_USER + 2, 1000, 0) };
        set_text(s.status, "");
        (s.target.clone(), s.hwnd)
    })
    .unzip();
    let owner = owner.filter(|h| unsafe { IsWindow(*h) } != 0).unwrap_or_else(|| ui(|u| u.main));
    match r {
        Ok(rep) => {
            let mut m = if rep.wrote_db { format!("Sync finished.\n\n{}", rep.summary()) } else { "The device is already up to date.".to_string() };
            if rep.play_counts_merged > 0 {
                m.push_str(&format!("\n\n{} play counts and ratings from the device were added to your library.", rep.play_counts_merged));
            }
            if !rep.warnings.is_empty() {
                m.push_str(&format!("\n\nWarnings:\n{}", rep.warnings.iter().take(8).cloned().collect::<Vec<_>>().join("\n")));
            }
            crate::win::message_box_for(owner, &m, false);
        }
        Err(e) => crate::win::message_box_for(owner, &e, true),
    }
    crate::tools::refresh_all();
    // Show the device as it is now.
    if let Some(t) = target {
        with(|s| {
            s.plan = None;
            s.building = true;
            set_text(s.summary, "Reading the device\u{2026}");
        });
        start_load(t);
    }
}

fn on_timer() {
    if let Some(r) = LOADED.lock().unwrap().take() {
        match r {
            Ok(l) => on_loaded(l),
            Err(e) => {
                with(|s| set_text(s.device, &format!("Cannot read the device: {e}")));
            }
        }
    }
    let planned = PLANNED.lock().unwrap().take();
    if let Some((gen, r)) = planned {
        if with(|s| s.gen == gen).unwrap_or(false) {
            on_planned(r);
        }
    }
    if let Some((t, f)) = PROGRESS.lock().unwrap().take() {
        with(|s| {
            set_text(s.status, &t);
            unsafe { SendMessageW(s.progress, WM_USER + 2, (f * 1000.0) as usize, 0) };
        });
    }
    if let Some(r) = DONE.lock().unwrap().take() {
        on_sync_done(r);
    }
    let due = with(|s| s.replan_at.is_some_and(|t| unsafe { GetTickCount() }.wrapping_sub(t) < 0x8000_0000)).unwrap_or(false);
    if due {
        replan();
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (loword(wp), hiword(wp));
            match id {
                ID_PRESET | ID_MIN | ID_MAX | ID_FORMAT if code == CBN_SELCHANGE as usize => replan(),
                ID_CHECKED | ID_MANUAL if code == BN_CLICKED as usize => replan(),
                ID_PLAYLISTS if code == LBN_SELCHANGE as usize => replan(),
                ID_RESERVE if code == EN_CHANGE as usize => {
                    with(|s| {
                        if !s.building {
                            s.replan_at = Some(GetTickCount().wrapping_add(400));
                        }
                    });
                }
                ID_FILTER if code == CBN_SELCHANGE as usize => fill_songs(),
                ID_SONGS if code == LBN_SELCHANGE as usize => on_song_selected(),
                ID_SYNC => start_sync(),
                ID_RESTORE => restore_db(),
                ID_STOP => {
                    with(|s| {
                        if let Some(c) = &s.cancel {
                            c.store(true, Ordering::Relaxed);
                            set_text(s.status, "Stopping after the current song\u{2026}");
                        }
                    });
                }
                x if x == IDCANCEL as usize => {
                    if with(|s| s.syncing).unwrap_or(false) {
                        crate::win::message_box("A sync is running. Click Stop and wait for it to finish first.");
                    } else {
                        if let Some((key, set)) = with(|s| s.prep.as_ref().map(|p| (p.state().key.clone(), read_settings(s)))).flatten() {
                            let _ = app::with(|a| fit::save_settings(&a.db, &key, &set));
                        }
                        close(h);
                    }
                }
                _ => {}
            }
            0
        }
        WM_PAINT => {
            paint(h);
            0
        }
        WM_TIMER => {
            on_timer();
            0
        }
        WM_CLOSE => {
            SendMessageW(h, WM_COMMAND, IDCANCEL as usize, 0);
            0
        }
        WM_DESTROY => {
            KillTimer(h, TIMER);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// Open the dialog for a path: an iPod root (has `iPod_Control`, probed
/// from its files only) or a destination folder.
pub fn open_path(p: &std::path::Path) {
    let ipod = lime_ipod::device::CONTROL_DIR_NAMES.iter().any(|n| p.join(n).is_dir());
    match ipod.then(|| lime_ipod::device::probe_with(p, false)).flatten() {
        Some(d) => open(Target::Ipod(Box::new(d))),
        None => open(Target::Folder(p.to_path_buf())),
    }
}
