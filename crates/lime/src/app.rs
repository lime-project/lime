//! Application state and logic: the current view on the database, playback,
//! play/skip statistics (driven by engine events), background scanning. The
//! window code (`win`) and the list control (`list`) call into this module;
//! it never holds a borrow of its state while calling back into Win32.
//!
//! Sidebar, column browser, song actions, library tools, album grid and
//! dialogs live in their own modules and share the state via [`with`].

use crate::columns::Col;
use crate::list::{self, ListKind};
use crate::settings::Settings;
use crate::win::{self, px, ui};
use crate::{actions, browser, sidebar};
use lime_audio::{Crossfade, EndReason, Engine, EqSettings, Event, PlayItem, PlaybackOrder, QueueEntry, RgInfo, RgMode, RgProcessing, RgSettings, State, TrackSource};
use lime_db::{stats, Db, SortBy, Totals, TrackDetail, TrackRow, View};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const WM_APP_SCAN_DONE: u32 = 0x8000 + 1; // WM_APP + 1
pub const WM_APP_RESCAN: u32 = 0x8000 + 2;
pub const WM_APP_SCAN_PROGRESS: u32 = 0x8000 + 3;
/// Background job finished (tools, tag writing); `wparam` = job kind.
pub const WM_APP_JOB: u32 = 0x8000 + 4;
pub const WM_APP_ART: u32 = 0x8000 + 5;
pub const WM_APP_OPEN_DIALOG: u32 = 0x8000 + 6;

// ------------------------------------------------------------ list cells --

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)] // Strong is for upcoming views.
pub enum CellStyle {
    Normal,
    Dim,
    Strong,
    Section,
    Playing,
    Paused,
    Stars(u8),
    /// Sidebar item with an icon (0 note, 1 cog, 2 playlist, 3 folder,
    /// 4 queue, 5 temporary list).
    Icon(u8),
}

pub struct Cell {
    pub text: String,
    pub style: CellStyle,
    /// Indentation level (sidebar nesting).
    pub indent: u8,
    /// Folder disclosure triangle: Some(expanded).
    pub disclosure: Option<bool>,
}

impl Cell {
    pub fn new(text: impl Into<String>, style: CellStyle) -> Self {
        Self { text: text.into(), style, indent: 0, disclosure: None }
    }
    pub fn empty() -> Self {
        Self::new("", CellStyle::Normal)
    }
}

// ---------------------------------------------------------------- state --

/// What the song list shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Library,
    Playlist(i64),
    UpNext,
    /// Temporary list (duplicates, dead tracks) by index into `App::temps`.
    Temp(usize),
    /// Missing-tracks view (`missing_view`), not a song list.
    Missing,
    /// slsk: Soulseek screen (`slsk`), not a song list.
    Soulseek,
    /// ripview: CD import view for an optical drive (`ripview`), by drive id.
    Device(String),
}

impl Source {
    pub fn key(&self) -> String {
        match self {
            Source::Library => "library".into(),
            Source::Playlist(id) => format!("pl:{id}"),
            Source::UpNext => "upnext".into(),
            Source::Temp(i) => format!("temp:{i}"),
            Source::Missing => "missing".into(),
            Source::Soulseek => "soulseek".into(), // slsk:
            Source::Device(id) => format!("device:{id}"), // ripview:
        }
    }
}

pub struct NowPlaying {
    pub row: TrackRow,
    pub position_s: f64,
    pub length_s: f64,
}

pub struct App {
    pub db: Db,
    pub settings: Settings,
    pub source: Source,
    /// Sort of the current view; `None` = natural order (playlists).
    pub sort: Option<SortBy>,
    pub desc: bool,
    pub search: String,
    pub ids: Vec<i64>,
    /// queue entry ids parallel to `ids` while showing the queue.
    pub upnext_rows: Vec<u64>,
    pub cache: HashMap<i64, TrackRow>,
    pub details: HashMap<i64, TrackDetail>,
    pub totals: Totals,
    pub cols: Vec<Col>,
    pub engine: Option<Engine>,
    /// Track ids of the play list given to the engine.
    pub queue: Vec<i64>,
    /// queue entry id → track id.
    pub upnext: HashMap<u64, i64>,
    pub order: PlaybackOrder,
    pub stop_after_current: bool,
    // playback tracking (from engine events)
    pub cur_item: Option<PlayItem>,
    pub cur_id: Option<i64>,
    pub cur_row: Option<TrackRow>,
    pub paused: bool,
    pub position_s: f64,
    pub length_s: f64,
    // scanning
    pub scanning: Arc<AtomicBool>,
    pub rescan_pending: bool,
    /// Ignore watcher-triggered rescans (organize in progress).
    pub suspend_scan: bool,
    pub scan_note: String,
    pub _watcher: Option<lime_scan::watch::FolderWatcher>,
    // sidebar & views
    pub side: Vec<sidebar::SideRow>,
    pub temps: Vec<(String, Vec<i64>)>,
    pub browser: browser::Browser,
    /// Background tool running (status bar text).
    pub busy: Option<String>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Run `f` on the app state (None if not initialised or already borrowed).
pub fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

const PAGE: usize = 200;
const CACHE_MAX: usize = 6000;

pub fn db_path() -> PathBuf {
    Db::default_path().unwrap_or_else(|| PathBuf::from("library.db"))
}

// ----------------------------------------------------------------- init --

pub fn order_from_index(i: u8) -> PlaybackOrder {
    [PlaybackOrder::Default, PlaybackOrder::RepeatPlaylist, PlaybackOrder::RepeatTrack, PlaybackOrder::Random, PlaybackOrder::ShuffleTracks]
        .get(i as usize)
        .copied()
        .unwrap_or_default()
}

pub fn order_index(o: PlaybackOrder) -> u8 {
    (0..5u8).find(|i| order_from_index(*i) == o).unwrap_or(0)
}

pub fn rg_mode(s: &str) -> RgMode {
    match s {
        "none" => RgMode::None,
        "album" => RgMode::Album,
        "auto" => RgMode::ByPlaybackOrder,
        _ => RgMode::Track,
    }
}

pub fn rg_processing(s: &str) -> RgProcessing {
    match s {
        "apply" => RgProcessing::ApplyGain,
        "clip" => RgProcessing::PreventClippingOnly,
        _ => RgProcessing::ApplyGainPreventClipping,
    }
}

/// Volume leveling settings: source mode, processing and the two preamps
/// (songs with / without ReplayGain values).
pub fn rg_settings(s: &Settings) -> RgSettings {
    RgSettings {
        mode: rg_mode(&s.sound_check),
        processing: rg_processing(&s.rg_processing),
        preamp_with_rg: s.rg_preamp.clamp(-6.0, 12.0),
        preamp_without_rg: s.rg_preamp_norg.clamp(-12.0, 12.0),
    }
}

/// The ReplayGain values to play a song with: Lime's own measurement when
/// preferred (or when the file has no tags), else the tags.
pub fn pick_rg(tags: [Option<f32>; 4], measured: Option<[Option<f32>; 4]>, prefer_measured: bool) -> RgInfo {
    let rg = match measured {
        Some(m) if m[0].is_some() && (prefer_measured || tags[0].is_none()) => m,
        _ => tags,
    };
    RgInfo { track_gain: rg[0], track_peak: rg[1], album_gain: rg[2], album_peak: rg[3] }
}

pub fn eq_of(s: &Settings) -> EqSettings {
    EqSettings { enabled: s.eq_enabled, preamp_db: s.eq_preamp, gains_db: s.eq_gains }.clamped()
}

pub fn crossfade_of(s: &Settings) -> Crossfade {
    Crossfade { seconds: if s.crossfade_on { s.crossfade.clamp(0.0, 12.0) } else { 0.0 }, skip_same_album: s.skip_same_album }
}

fn engine_settings(s: &Settings) -> lime_audio::Settings {
    lime_audio::Settings {
        replaygain: rg_settings(s),
        order: order_from_index(s.order),
        volume_db: volume_db(s.volume),
        crossfade: crossfade_of(s),
        eq: eq_of(s),
        limiter: s.limiter,
        ..lime_audio::Settings::default()
    }
}

fn volume_db(v: f32) -> f32 {
    if v <= 0.0 { -100.0 } else { 40.0 * v.log10() }
}

pub fn init() {
    let db_path = db_path();
    let db = match Db::open(&db_path) {
        Ok(db) => db,
        Err(e) => {
            win::message_box(&format!("Could not open the library database:\n{}\n\n{e}", db_path.display()));
            std::process::exit(1);
        }
    };
    let settings = Settings::load();
    let engine = Engine::with_device(Vec::new(), engine_settings(&settings), settings.device.as_deref())
        .or_else(|_| Engine::new(Vec::new(), engine_settings(&settings)))
        .ok();
    let cols: Vec<Col> = settings.columns.iter().filter_map(|k| Col::from_key(k)).collect();
    let cols = if cols.is_empty() { crate::columns::DEFAULT_COLUMNS.iter().filter_map(|k| Col::from_key(k)).collect() } else { cols };
    win::set_volume_ui(settings.volume);
    let order = order_from_index(settings.order);
    APP.with(|a| {
        *a.borrow_mut() = Some(App {
            db,
            source: Source::Library,
            sort: Some(SortBy::Album),
            desc: false,
            search: String::new(),
            ids: Vec::new(),
            upnext_rows: Vec::new(),
            cache: HashMap::new(),
            details: HashMap::new(),
            totals: Totals::default(),
            cols,
            engine,
            queue: Vec::new(),
            upnext: HashMap::new(),
            order,
            stop_after_current: false,
            cur_item: None,
            cur_id: None,
            cur_row: None,
            paused: false,
            position_s: 0.0,
            length_s: 0.0,
            scanning: Arc::new(AtomicBool::new(false)),
            rescan_pending: false,
            suspend_scan: false,
            scan_note: String::new(),
            _watcher: None,
            side: Vec::new(),
            temps: Vec::new(),
            browser: browser::Browser::default(),
            busy: None,
            settings,
        })
    });
    apply_columns();
    sidebar::rebuild();
    let last = with(|a| a.settings.last_view.clone()).unwrap_or_default();
    let src = match last.as_str() {
        "upnext" => Source::UpNext,
        "missing" => Source::Missing,
        s if s.starts_with("pl:") => s[3..].parse().ok().filter(|id| with(|a| a.db.playlist(*id).ok().flatten().is_some()).unwrap_or(false)).map(Source::Playlist).unwrap_or(Source::Library),
        _ => Source::Library,
    };
    let (browser_on, grid_on) = with(|a| (a.settings.browser, a.settings.grid)).unwrap_or((false, false));
    win::set_browser_visible(browser_on);
    win::set_grid_visible(grid_on);
    set_source(src);
    // Debug/screenshot launches leave the library alone (no scan, no watcher).
    let quiet = std::env::args().any(|a| a == "--open-dialog" || a == "--no-scan");
    if !quiet {
        start_watcher();
        start_scan();
    }
    // Watch-folder auto-import (`--watch` enables it in debug runs too).
    if !quiet || std::env::args().any(|a| a == "--watch") {
        crate::importer::start();
    }
    if !quiet {
        crate::loudscan::set_enabled(with(|a| a.settings.rg_auto_analyze).unwrap_or(false));
    }
}

/// Persist settings (window placement is filled in by `win`).
pub fn save_settings() {
    with(|a| {
        a.settings.columns = a.cols.iter().map(|c| c.key().to_string()).collect();
        a.settings.last_view = match &a.source {
            Source::Temp(_) => "library".into(),
            s => s.key(),
        };
        a.settings.order = order_index(a.order);
        a.settings.save();
    });
}

pub fn settings() -> Settings {
    with(|a| a.settings.clone()).unwrap_or_default()
}

pub fn update_settings(f: impl FnOnce(&mut Settings)) {
    with(|a| f(&mut a.settings));
}

// ------------------------------------------------------------ list data --

pub fn list_bg(kind: ListKind) -> u32 {
    let sk = crate::skin::cur();
    match kind {
        ListKind::Songs | ListKind::Browser(_) => sk.list_bg,
        ListKind::Sidebar => sk.sidebar_bg,
    }
}

pub fn row_height(kind: ListKind, row: usize) -> i32 {
    match kind {
        ListKind::Sidebar => sidebar::row_height(row),
        _ => px(19.0),
    }
}

pub fn selectable(kind: ListKind, row: usize) -> bool {
    match kind {
        ListKind::Sidebar => sidebar::selectable(row),
        _ => true,
    }
}

pub fn cell(kind: ListKind, row: usize, col: usize) -> Cell {
    match kind {
        ListKind::Sidebar => sidebar::cell(row),
        ListKind::Browser(p) => browser::cell(p, row),
        ListKind::Songs => song_cell(row, col),
    }
}

fn song_cell(row: usize, col: usize) -> Cell {
    with(|a| {
        let Some(&id) = a.ids.get(row) else { return Cell::empty() };
        let Some(&c) = a.cols.get(col) else { return Cell::empty() };
        if !a.cache.contains_key(&id) {
            fetch_page(a, row);
        }
        if c.needs_detail() && !a.details.contains_key(&id) {
            if a.details.len() > CACHE_MAX {
                a.details.clear();
            }
            if let Ok(Some(d)) = a.db.track(id) {
                a.details.insert(id, d);
            }
        }
        let Some(r) = a.cache.get(&id) else { return Cell::empty() };
        match c {
            Col::Playing => {
                if a.cur_id == Some(id) {
                    Cell::new("", if a.paused { CellStyle::Paused } else { CellStyle::Playing })
                } else {
                    Cell::empty()
                }
            }
            Col::Rating => Cell::new("", CellStyle::Stars(((r.rating as u32 + 10) / 20) as u8)),
            c => Cell::new(c.text(r, a.details.get(&id)), CellStyle::Normal),
        }
    })
    .unwrap_or_else(Cell::empty)
}

fn fetch_page(a: &mut App, row: usize) {
    if a.cache.len() > CACHE_MAX {
        a.cache.clear();
    }
    let start = row / PAGE * PAGE;
    let end = (start + PAGE).min(a.ids.len());
    if let Ok(rows) = a.db.rows(&a.ids[start..end]) {
        for r in rows {
            a.cache.insert(r.id, r);
        }
    }
}

/// `Db::rows` for any number of ids (chunked under SQLite's variable limit).
pub fn rows_chunked(db: &Db, ids: &[i64]) -> Vec<TrackRow> {
    let mut out = Vec::with_capacity(ids.len());
    for c in ids.chunks(900) {
        out.extend(db.rows(c).unwrap_or_default());
    }
    out
}

pub fn fmt_time(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

// -------------------------------------------------------------- columns --

/// Push the column set to the song list header.
pub fn apply_columns() {
    let Some((cols, widths)) = with(|a| (a.cols.clone(), a.settings.widths.clone())) else { return };
    let songs = ui(|u| u.songs);
    let spec: Vec<(&str, i32, bool)> = cols.iter().map(|c| (c.title(), widths.get(c.key()).copied().unwrap_or(c.width()), c.right())).collect();
    list::set_columns(songs, &spec);
    let flex: Vec<(usize, f32)> = cols
        .iter()
        .enumerate()
        .filter_map(|(i, c)| match c {
            Col::Name => Some((i, 0.4)),
            Col::Artist => Some((i, 0.3)),
            Col::Album => Some((i, 0.3)),
            _ => None,
        })
        .collect();
    let (f, wts): (Vec<usize>, Vec<f32>) = flex.into_iter().unzip();
    list::fit_columns(songs, &f, &wts);
    update_sort_arrow();
}

pub fn on_columns_resized(kind: ListKind) {
    if kind != ListKind::Songs {
        return;
    }
    let widths = list::column_widths(ui(|u| u.songs));
    with(|a| {
        for (c, w) in a.cols.iter().zip(widths) {
            a.settings.widths.insert(c.key().to_string(), w);
        }
    });
}

pub fn toggle_column(c: Col) {
    with(|a| {
        if let Some(i) = a.cols.iter().position(|x| *x == c) {
            if a.cols.len() > 2 {
                a.cols.remove(i);
            }
        } else {
            // Insert in canonical order.
            let rank = |x: &Col| Col::ALL.iter().position(|y| y == x).unwrap_or(0);
            let at = a.cols.iter().position(|x| rank(x) > rank(&c)).unwrap_or(a.cols.len());
            a.cols.insert(at, c);
        }
        a.details.clear();
    });
    apply_columns();
    save_settings();
}

pub fn has_column(c: Col) -> bool {
    with(|a| a.cols.contains(&c)).unwrap_or(false)
}

// ---------------------------------------------------------------- views --

fn update_sort_arrow() {
    let Some((col, desc)) = with(|a| {
        let col = a.sort.and_then(|s| {
            // Prefer the primary column for the sort.
            let pref = match s {
                SortBy::Album => Col::Album,
                SortBy::Artist => Col::Artist,
                SortBy::Title => Col::Name,
                SortBy::Genre => Col::Genre,
                SortBy::DateAdded => Col::DateAdded,
                SortBy::Rating => Col::Rating,
                SortBy::PlayCount => Col::Plays,
                SortBy::LastPlayed => Col::LastPlayed,
                SortBy::Duration => Col::Time,
                SortBy::Year => Col::Year,
            };
            a.cols.iter().position(|c| *c == pref)
        });
        (col, a.desc)
    }) else {
        return;
    };
    list::set_sort_arrow(ui(|u| u.songs), col, desc);
}

/// Switch the song list to another source.
pub fn set_source(src: Source) {
    with(|a| {
        a.source = src.clone();
        // Sort: playlists remember theirs in the database; others in settings.
        match &src {
            Source::Playlist(id) => {
                let vs = a.db.playlist(*id).ok().flatten().and_then(|p| p.view_sort);
                a.sort = vs.map(|v| v.0);
                a.desc = vs.is_some_and(|v| v.1);
            }
            Source::UpNext | Source::Temp(_) | Source::Missing | Source::Soulseek | Source::Device(_) => {
                a.sort = None;
                a.desc = false;
            }
            Source::Library => {
                let s = a.settings.sorts.get("library").cloned();
                a.sort = Some(s.as_ref().and_then(|s| SortBy::from_name(&s.0)).unwrap_or(SortBy::Album));
                a.desc = s.is_some_and(|s| s.1);
            }
        }
    });
    sidebar::select_source(&src);
    win::relayout_body();
    browser::reload_panes();
    reload_view(false);
    crate::grid::reload();
    if src == Source::Missing {
        crate::missing_view::on_show();
    }
    if src == Source::Soulseek {
        crate::slsk::on_show(); // slsk:
    }
    if matches!(src, Source::Device(_)) {
        crate::ripview::on_show(); // ripview:
    }
}

pub fn source() -> Source {
    with(|a| a.source.clone()).unwrap_or(Source::Library)
}

/// Re-query the current view. `keep_position` keeps scroll/selection
/// (used after background rescans and edits).
pub fn reload_view(keep_position: bool) {
    let browser_on = win::browser_visible();
    let res = with(|a| {
        let search = (!a.search.trim().is_empty()).then(|| a.search.clone());
        let search = search.as_deref();
        a.upnext_rows.clear();
        a.ids = match a.source.clone() {
            Source::Library => {
                let sort = a.sort.unwrap_or(SortBy::Album);
                if browser_on && !a.browser.is_all() {
                    let f = a.browser.filter(search);
                    a.db.browse_ids(&f, sort, a.desc).unwrap_or_default()
                } else {
                    a.db.view_ids(View::Music, search, sort, a.desc).unwrap_or_default()
                }
            }
            Source::Playlist(id) => a.db.playlist_ids(id, search, a.sort, a.desc).unwrap_or_default(),
            Source::UpNext => {
                let entries = a.engine.as_ref().map(|e| e.up_next()).unwrap_or_default();
                let mut ids = Vec::new();
                for e in entries {
                    if let Some(&t) = a.upnext.get(&e.id) {
                        ids.push(t);
                        a.upnext_rows.push(e.id);
                    }
                }
                ids
            }
            Source::Temp(i) => {
                let ids = a.temps.get(i).map(|t| t.1.clone()).unwrap_or_default();
                match search {
                    Some(q) => {
                        let hits: std::collections::HashSet<i64> = a.db.query_ids(Some(q), SortBy::Album, false).unwrap_or_default().into_iter().collect();
                        ids.into_iter().filter(|i| hits.contains(i)).collect()
                    }
                    None => ids,
                }
            }
            Source::Missing | Source::Soulseek | Source::Device(_) => Vec::new(), // slsk: ripview:
        };
        a.cache.clear();
        a.details.clear();
        a.totals = if a.source == Source::Library && search.is_none() && !(browser_on && !a.browser.is_all()) {
            a.db.totals(None).unwrap_or_default()
        } else {
            a.db.totals(Some(&a.ids)).unwrap_or_default()
        };
        a.ids.len()
    });
    let Some(n) = res else { return };
    let songs = ui(|u| u.songs);
    list::set_count(songs, n, keep_position);
    update_sort_arrow();
    win::refresh_status();
}

/// Reload keeping the selection on the same track ids where possible.
pub fn reload_keep_selection() {
    let songs = ui(|u| u.songs);
    let sel = selected_ids();
    reload_view(true);
    let rows: Vec<usize> = with(|a| {
        let want: std::collections::HashSet<i64> = sel.iter().copied().collect();
        a.ids.iter().enumerate().filter(|(_, id)| want.contains(id)).map(|(i, _)| i).collect()
    })
    .unwrap_or_default();
    list::select_rows(songs, &rows);
}

pub fn on_sort(kind: ListKind, col: usize) {
    match kind {
        ListKind::Songs => {}
        ListKind::Browser(_) => return,
        ListKind::Sidebar => return,
    }
    let Some(c) = with(|a| a.cols.get(col).copied()).flatten() else { return };
    let changed = with(|a| {
        if matches!(a.source, Source::UpNext | Source::Temp(_)) {
            return false;
        }
        let Some(sort) = c.sort() else {
            // The playing-mark column restores a playlist's own order.
            if c == Col::Playing && matches!(a.source, Source::Playlist(_)) {
                a.sort = None;
                a.desc = false;
                if let Source::Playlist(id) = a.source {
                    let _ = a.db.set_playlist_sort(id, None);
                }
                return true;
            }
            return false;
        };
        if a.sort == Some(sort) {
            a.desc = !a.desc;
        } else {
            a.sort = Some(sort);
            a.desc = matches!(sort, SortBy::Rating | SortBy::PlayCount | SortBy::DateAdded | SortBy::LastPlayed);
        }
        match a.source {
            Source::Playlist(id) => {
                let _ = a.db.set_playlist_sort(id, Some((sort, a.desc)));
            }
            Source::Library => {
                a.settings.sorts.insert("library".into(), (sort.as_str().into(), a.desc));
            }
            _ => {}
        }
        true
    })
    .unwrap_or(false);
    if changed {
        reload_view(false);
    }
}

pub fn set_search(text: String) {
    if with(|a| std::mem::replace(&mut a.search, text.clone()) != text) == Some(true) {
        browser::reload_panes();
        reload_view(false);
        crate::grid::reload();
    }
}

pub fn on_select(kind: ListKind, row: usize) {
    match kind {
        ListKind::Sidebar => sidebar::on_select(row),
        ListKind::Browser(p) => browser::on_select(p, row),
        ListKind::Songs => {}
    }
}

pub fn on_activate(kind: ListKind, row: usize) {
    match kind {
        ListKind::Songs => play_view_from(row),
        ListKind::Sidebar => sidebar::on_activate(row),
        ListKind::Browser(_) => play_view_from(0),
    }
}

/// Mouse click inside a cell; true = handled (no further selection logic).
pub fn on_click(kind: ListKind, row: usize, col: usize, x: i32) -> bool {
    match kind {
        ListKind::Songs => {
            if with(|a| a.cols.get(col).copied()).flatten() != Some(Col::Rating) {
                return false;
            }
            let pad = px(6.0);
            let stars = if x < pad { 0 } else { ((x - pad) / list::star_w() + 1).clamp(0, 5) as u8 };
            let Some(id) = with(|a| a.ids.get(row).copied()).flatten() else { return false };
            // Clicking the current rating's last star clears it.
            let cur = with(|a| a.cache.get(&id).map(|r| ((r.rating as u32 + 10) / 20) as u8)).flatten().unwrap_or(0);
            let stars = if stars == cur && x >= pad { 0 } else { stars };
            actions::set_rating(&[id], stars);
            true
        }
        ListKind::Sidebar => sidebar::on_click(row, x),
        ListKind::Browser(_) => false,
    }
}

pub fn on_context(kind: ListKind, x: i32, y: i32) {
    match kind {
        ListKind::Songs => actions::song_menu(x, y),
        ListKind::Sidebar => sidebar::context_menu(x, y),
        ListKind::Browser(_) => {}
    }
}

pub fn on_header_context(kind: ListKind) {
    if kind == ListKind::Songs {
        actions::column_menu();
    }
}

/// Keyboard shortcut in a list; true = handled.
pub fn on_key(kind: ListKind, vk: u16, ctrl: bool, shift: bool) -> bool {
    match kind {
        ListKind::Songs => actions::on_key(vk, ctrl, shift),
        ListKind::Sidebar => sidebar::on_key(vk),
        ListKind::Browser(_) => false,
    }
}

pub fn on_drag_move(src: windows_sys::Win32::Foundation::HWND, x: i32, y: i32) {
    actions::drag_move(src, x, y);
}

pub fn on_drag_end(src: windows_sys::Win32::Foundation::HWND, x: i32, y: i32, drop: bool) {
    actions::drag_end(src, x, y, drop);
}

/// Track ids of the selected song rows.
pub fn selected_ids() -> Vec<i64> {
    let rows = list::selection(ui(|u| u.songs));
    with(|a| rows.iter().filter_map(|r| a.ids.get(*r).copied()).collect()).unwrap_or_default()
}

// ------------------------------------------------------------- playback --

fn album_key(r: &TrackRow) -> String {
    let artist = if r.album_artist.is_empty() { &r.artist } else { &r.album_artist };
    format!("{}\u{1f}{}", artist.to_lowercase(), r.album.to_lowercase())
}

/// Queue entries for track ids (duplicates kept; missing ids skipped).
/// Returns (entries, track ids kept).
pub fn entries_for(a: &App, ids: &[i64]) -> (Vec<QueueEntry>, Vec<i64>) {
    let mut uniq: Vec<i64> = ids.to_vec();
    uniq.sort_unstable();
    uniq.dedup();
    let mut src: HashMap<i64, (String, [Option<f32>; 4])> = HashMap::new();
    for c in uniq.chunks(900) {
        for (id, p, rg) in a.db.sources(c).unwrap_or_default() {
            src.insert(id, (p, rg));
        }
    }
    let measured = a.db.loudness(&uniq).unwrap_or_default();
    let keys: HashMap<i64, String> = rows_chunked(&a.db, &uniq).iter().map(|r| (r.id, album_key(r))).collect();
    let mut out = Vec::with_capacity(ids.len());
    let mut kept = Vec::with_capacity(ids.len());
    for id in ids {
        let Some((path, rg)) = src.get(id) else { continue };
        let replaygain = pick_rg(*rg, measured.get(id).copied(), a.settings.rg_use_measured);
        out.push(QueueEntry {
            source: TrackSource { path: PathBuf::from(path), replaygain },
            album_key: keys.get(id).cloned(),
            gapless_album: false,
            gapless: None,
        });
        kept.push(*id);
    }
    (out, kept)
}

/// Load `ids` into the player and start at `start`.
pub fn play_ids(ids: &[i64], start: usize) {
    with(|a| {
        if ids.is_empty() {
            return;
        }
        let start = start.min(ids.len() - 1);
        let kept_before = {
            // Index in the kept list of the start row (missing ids dropped).
            let (entries, kept) = entries_for(a, ids);
            let missing_before = {
                let have: std::collections::HashSet<i64> = kept.iter().copied().collect();
                ids[..start].iter().filter(|i| !have.contains(i)).count()
            };
            let idx = (start - missing_before).min(kept.len().saturating_sub(1));
            a.queue = kept;
            if let Some(e) = &a.engine {
                e.set_queue_entries(entries);
            }
            idx
        };
        if let Some(e) = &a.engine {
            e.play(kept_before);
        }
    });
}

/// open-with: play files straight from their paths, in order, without
/// waiting for them to be in the library. `ids[i]` is the library id of
/// `paths[i]` when known; unknown ones play without tags (queue id 0) until
/// [`fill_queue_ids`] learns their ids. False when there is no audio output.
pub fn play_paths(paths: &[PathBuf], ids: &[Option<i64>]) -> bool {
    with(|a| {
        if a.engine.is_none() || paths.is_empty() || paths.len() != ids.len() {
            return false;
        }
        let known: Vec<i64> = ids.iter().flatten().copied().collect();
        let (entries, kept) = entries_for(a, &known);
        let by_id: HashMap<i64, QueueEntry> = kept.into_iter().zip(entries).collect();
        let mut queue = Vec::with_capacity(paths.len());
        let mut list = Vec::with_capacity(paths.len());
        for (p, id) in paths.iter().zip(ids) {
            match id.and_then(|i| by_id.get(&i).map(|e| (i, e.clone()))) {
                Some((i, e)) => {
                    queue.push(i);
                    list.push(e);
                }
                None => {
                    queue.push(0);
                    list.push(QueueEntry::from(TrackSource { path: p.clone(), replaygain: RgInfo::default() }));
                }
            }
        }
        a.queue = queue;
        let Some(e) = &a.engine else { return false };
        e.set_queue_entries(list);
        e.play(0);
        true
    })
    .unwrap_or(false)
}

/// Set by [`fill_queue_ids`] when the playing song just got its library row.
static NOW_PLAYING_DIRTY: AtomicBool = AtomicBool::new(false);

/// open-with: the files started by [`play_paths`] are in the library now;
/// fill in their queue ids (only if that queue is still the one playing)
/// and the now-playing row. Returns the library ids found, in order.
pub fn fill_queue_ids(paths: &[PathBuf]) -> Vec<i64> {
    with(|a| {
        let ids: Vec<Option<i64>> = paths.iter().map(|p| a.db.id_for_path(&p.to_string_lossy()).ok().flatten()).collect();
        let same_queue = a.queue.len() == ids.len() && a.queue.iter().zip(&ids).all(|(q, id)| *q == 0 || Some(*q) == *id);
        if same_queue && a.queue.contains(&0) {
            for (q, id) in a.queue.iter_mut().zip(&ids) {
                if *q == 0 {
                    *q = id.unwrap_or(0);
                }
            }
            if let (Some(PlayItem::List(i)), None) = (a.cur_item, a.cur_row.as_ref()) {
                if let Some(&id) = a.queue.get(i).filter(|id| **id > 0) {
                    a.cur_id = Some(id);
                    a.cur_row = a.db.rows(&[id]).ok().and_then(|mut v| v.pop());
                    if a.length_s <= 0.0 {
                        a.length_s = a.cur_row.as_ref().map_or(0.0, |r| r.duration_ms as f64 / 1000.0);
                    }
                    NOW_PLAYING_DIRTY.store(true, Ordering::Relaxed);
                }
            }
        }
        ids.into_iter().flatten().collect()
    })
    .unwrap_or_default()
}

/// Load the current view into the player and start at `row`.
pub fn play_view_from(row: usize) {
    if source() == Source::UpNext {
        // Queue rows: move that entry to the front and skip to it.
        let Some(Some(uid)) = with(|a| a.upnext_rows.get(row).copied()) else { return };
        with(|a| {
            if let Some(e) = &a.engine {
                e.up_next_move(uid, 0);
                if e.status().state == State::Stopped {
                    if let Some(&t) = a.upnext.get(&uid) {
                        let t = vec![t];
                        let (entries, kept) = entries_for(a, &t);
                        e.up_next_remove(uid);
                        a.queue = kept;
                        e.set_queue_entries(entries);
                        e.play(0);
                    }
                } else {
                    e.next();
                }
            }
        });
        return;
    }
    let ids = with(|a| a.ids.clone()).unwrap_or_default();
    play_ids(&ids, row);
}

/// Add tracks to the queue: `next` = play right after the current track.
pub fn up_next_add(ids: &[i64], next: bool) {
    with(|a| {
        let (entries, kept) = entries_for(a, ids);
        let Some(e) = &a.engine else { return };
        for (i, (entry, id)) in entries.into_iter().zip(kept).enumerate() {
            let uid = if next { e.up_next_insert_at(i, entry) } else { e.up_next_append(entry) };
            a.upnext.insert(uid, id);
        }
    });
    if source() == Source::UpNext {
        reload_view(true);
    }
    sidebar::refresh();
}

pub fn up_next_remove_rows(rows: &[usize]) {
    with(|a| {
        let Some(e) = &a.engine else { return };
        for r in rows {
            if let Some(&uid) = a.upnext_rows.get(*r) {
                e.up_next_remove(uid);
                a.upnext.remove(&uid);
            }
        }
    });
    reload_view(false);
}

pub fn up_next_clear() {
    with(|a| {
        if let Some(e) = &a.engine {
            e.up_next_clear();
        }
        a.upnext.clear();
    });
    if source() == Source::UpNext {
        reload_view(false);
    }
}

pub fn play_pause() {
    let started = with(|a| {
        let Some(e) = &a.engine else { return true };
        if e.status().state == State::Stopped {
            false
        } else {
            e.toggle_pause();
            true
        }
    })
    .unwrap_or(true);
    if !started {
        let row = list::selected(ui(|u| u.songs)).unwrap_or(0);
        play_view_from(row);
    }
}

pub fn stop() {
    with(|a| a.engine.as_ref().map(|e| e.stop()));
}

pub fn next() {
    with(|a| a.engine.as_ref().map(|e| e.next()));
}

pub fn prev() {
    with(|a| a.engine.as_ref().map(|e| e.prev()));
}

pub fn seek_fraction(f: f64) {
    with(|a| {
        if a.length_s > 0.0 {
            a.engine.as_ref().map(|e| e.seek(f.clamp(0.0, 1.0) * a.length_s));
        }
    });
}

pub fn set_volume(v: f32) {
    with(|a| {
        a.settings.volume = v;
        a.engine.as_ref().map(|e| e.set_volume_db(volume_db(v)))
    });
}

pub fn set_order(o: PlaybackOrder) {
    with(|a| {
        a.order = o;
        a.engine.as_ref().map(|e| e.set_order(o));
    });
}

pub fn order() -> PlaybackOrder {
    with(|a| a.order).unwrap_or_default()
}

pub fn toggle_stop_after_current() -> bool {
    with(|a| {
        a.stop_after_current = !a.stop_after_current;
        let on = a.stop_after_current;
        a.engine.as_ref().map(|e| e.set_stop_after_current(on));
        on
    })
    .unwrap_or(false)
}

/// The ReplayGain values `ids` play with now ([`pick_rg`] with the current
/// "use Lime's measurement" preference), by file path.
fn replaygain_by_path(a: &App, ids: &[i64]) -> Vec<(PathBuf, RgInfo)> {
    let measured = a.db.loudness(ids).unwrap_or_default();
    a.db.sources(ids)
        .unwrap_or_default()
        .into_iter()
        .map(|(id, path, rg)| (PathBuf::from(path), pick_rg(rg, measured.get(&id).copied(), a.settings.rg_use_measured)))
        .collect()
}

/// Re-pick the ReplayGain values of the play list and the queue (the "use
/// Lime's measurement" preference changed): the engine applies them to the
/// playing song right away and to the queued ones.
pub fn refresh_queue_replaygain() {
    with(|a| {
        let Some(e) = &a.engine else { return };
        let mut ids: Vec<i64> = a.queue.iter().chain(a.upnext.values()).copied().collect();
        ids.sort_unstable();
        ids.dedup();
        if !ids.is_empty() {
            e.set_track_replaygain(replaygain_by_path(a, &ids));
        }
    });
}

/// Push EQ / crossfade / volume leveling / limiter settings to the engine.
pub fn apply_audio_settings() {
    with(|a| {
        let Some(e) = &a.engine else { return };
        e.set_eq(eq_of(&a.settings));
        e.set_crossfade(crossfade_of(&a.settings));
        e.set_replaygain(rg_settings(&a.settings));
        e.set_limiter(a.settings.limiter);
    });
}

pub fn select_device(name: Option<String>) {
    let res = with(|a| {
        a.settings.device = name.clone();
        a.engine.as_ref().map(|e| e.select_device(name.as_deref()))
    })
    .flatten();
    if let Some(Err(e)) = res {
        win::message_box(&format!("Could not switch the output device:\n{e}"));
    }
}

pub fn current_device() -> Option<String> {
    with(|a| a.settings.device.clone()).flatten()
}

pub fn now_playing() -> Option<NowPlaying> {
    with(|a| a.cur_row.as_ref().map(|r| NowPlaying { row: r.clone(), position_s: a.position_s, length_s: a.length_s })).flatten()
}

/// Debug/screenshots: show row `row` of the current view as now playing
/// (display and list marker only; no audio is started).
pub fn demo_now_playing(row: usize) {
    with(|a| {
        let Some(&id) = a.ids.get(row) else { return };
        a.cur_row = a.db.rows(&[id]).ok().and_then(|mut v| v.pop());
        a.cur_id = Some(id);
        a.length_s = a.cur_row.as_ref().map_or(0.0, |r| r.duration_ms as f64 / 1000.0);
        a.position_s = (a.length_s * 0.37).floor();
    });
}

/// Nothing is playing or paused.
pub fn is_stopped() -> bool {
    with(|a| a.cur_item.is_none()).unwrap_or(true)
}

pub fn is_playing() -> bool {
    with(|a| a.cur_row.is_some() && !a.paused).unwrap_or(false)
}

impl App {
    /// Track id of a play item (list index or queue id).
    fn item_track(&self, item: PlayItem) -> Option<i64> {
        match item {
            // 0: an opened file not in the library (yet).
            PlayItem::List(i) => self.queue.get(i).copied().filter(|id| *id > 0),
            PlayItem::UpNext(u) => self.upnext.get(&u).copied(),
        }
    }
}

/// Play/skip statistics for a track that stopped being audible.
pub fn playback_end(duration_ms: u64, position_s: f64, reason: EndReason) -> Option<stats::PlaybackEnd> {
    if reason == EndReason::Error {
        return None;
    }
    let stop_ms = duration_ms.max(1);
    // A natural end reached the end of the stream even if the reported
    // position lags slightly behind the tagged duration.
    let pos_ms = if reason == EndReason::Natural { ((position_s * 1000.0) as u64).max(stop_ms) } else { (position_s.max(0.0) * 1000.0) as u64 };
    Some(stats::PlaybackEnd { start_ms: 0, stop_ms, pos_ms, is_video: false, user_initiated: reason == EndReason::Skipped })
}

/// Poll the engine (100 ms timer): events → now playing, statistics,
/// Queue bookkeeping. Returns true when the now-playing track changed.
pub fn poll() -> bool {
    let res = with(|a| {
        let Some(e) = &a.engine else { return (false, false) };
        let events = e.take_events();
        let st = e.status();
        let mut changed = false;
        let mut upnext_changed = false;
        for ev in events {
            match ev {
                Event::TrackStarted { item, length } => {
                    let id = a.item_track(item);
                    a.cur_item = Some(item);
                    a.cur_id = id;
                    a.cur_row = id.and_then(|id| a.db.rows(&[id]).ok()).and_then(|mut v| v.pop());
                    a.position_s = 0.0;
                    a.length_s = length.unwrap_or_else(|| a.cur_row.as_ref().map_or(0.0, |r| r.duration_ms as f64 / 1000.0));
                    if matches!(item, PlayItem::UpNext(_)) {
                        upnext_changed = true;
                    }
                    changed = true;
                }
                Event::TrackFinished { item, position, length, reason } => {
                    let current = a.cur_item == Some(item);
                    let id = if current { a.cur_id } else { a.item_track(item) };
                    if let Some(id) = id {
                        let dur = length
                            .map(|l| (l * 1000.0) as u64)
                            .or_else(|| a.cur_row.as_ref().filter(|r| r.id == id).map(|r| r.duration_ms))
                            .or_else(|| a.cache.get(&id).map(|r| r.duration_ms))
                            .unwrap_or(0);
                        if let Some(end) = playback_end(dur, position, reason) {
                            if a.db.record_playback_end(id, end).is_ok() {
                                a.cache.remove(&id);
                                a.details.remove(&id);
                            }
                        }
                    }
                    if let PlayItem::UpNext(u) = item {
                        a.upnext.remove(&u);
                        upnext_changed = true;
                    }
                    if current {
                        a.cur_item = None;
                        a.cur_id = None;
                        a.cur_row = None;
                        changed = true;
                    }
                }
                Event::Position { item, position } => {
                    if a.cur_item == Some(item) {
                        a.position_s = position;
                    }
                }
                Event::TrackError { message, .. } => {
                    a.scan_note = message.lines().next().unwrap_or_default().to_string();
                }
                Event::QueueEnded => {
                    if a.cur_item.is_some() {
                        a.cur_item = None;
                        a.cur_id = None;
                        a.cur_row = None;
                        changed = true;
                    }
                }
                Event::DeviceChanged { name, fallback } => {
                    a.scan_note = if fallback { format!("Output moved to {name}") } else { format!("Output: {name}") };
                }
            }
        }
        a.paused = st.state == State::Paused;
        if a.cur_item.is_some() && st.item == a.cur_item {
            a.position_s = st.position;
            if let Some(l) = st.length {
                a.length_s = l;
            }
        }
        if st.state == State::Stopped && a.cur_item.is_some() && st.item.is_none() {
            // Safety net if an end event was missed.
            a.cur_item = None;
            a.cur_id = None;
            a.cur_row = None;
            changed = true;
        }
        for err in e.take_errors() {
            a.scan_note = err.message.lines().next().unwrap_or_default().to_string();
        }
        (changed, upnext_changed)
    })
    .unwrap_or((false, false));
    let (changed, upnext_changed) = res;
    let changed = changed | NOW_PLAYING_DIRTY.swap(false, Ordering::Relaxed);
    if upnext_changed && source() == Source::UpNext {
        reload_view(true);
    }
    if upnext_changed {
        sidebar::refresh();
    }
    if changed {
        list::refresh(ui(|u| u.songs));
    }
    crate::tools::poll();
    changed
}

// ------------------------------------------------------------- scanning --

pub fn add_folder(path: &str) {
    with(|a| {
        let _ = a.db.add_folder(path);
    });
    start_watcher();
    start_scan();
}

pub fn has_folders() -> bool {
    with(|a| a.db.folders().map(|f| !f.is_empty()).unwrap_or(false)).unwrap_or(false)
}

fn start_watcher() {
    let main = ui(|u| u.main) as isize;
    let roots: Vec<PathBuf> = with(|a| a.db.folders().unwrap_or_default()).unwrap_or_default().into_iter().map(PathBuf::from).collect();
    if roots.is_empty() {
        return;
    }
    let watcher = lime_scan::watch::FolderWatcher::start(&roots, move || win::post(main, WM_APP_RESCAN)).ok();
    with(|a| a._watcher = watcher);
}

pub fn is_scanning() -> bool {
    with(|a| a.scanning.load(Ordering::SeqCst)).unwrap_or(false)
}

/// Start a background scan (or queue one if a scan is running).
pub fn start_scan() {
    let Some((scanning, roots)) = with(|a| {
        if a.suspend_scan {
            a.rescan_pending = true;
            return None;
        }
        if a.scanning.load(Ordering::SeqCst) {
            a.rescan_pending = true;
            return None;
        }
        let roots: Vec<PathBuf> = a.db.folders().unwrap_or_default().into_iter().map(PathBuf::from).collect();
        Some((a.scanning.clone(), roots))
    })
    .flatten() else {
        return;
    };
    if roots.is_empty() {
        return;
    }
    scanning.store(true, Ordering::SeqCst);
    let main = ui(|u| u.main) as isize;
    let db_path = db_path();
    std::thread::Builder::new()
        .name("lime scan".into())
        .spawn(move || {
            if let Ok(mut db) = Db::open(&db_path) {
                let mut last = std::time::Instant::now();
                let opts = lime_scan::ScanOptions { artwork: true, import_rating: false };
                let _ = lime_scan::scan_with(&mut db, &roots, &opts, |p| {
                    if last.elapsed().as_millis() > 250 {
                        last = std::time::Instant::now();
                        PROGRESS.store(((p.read as u64) << 32) | p.to_read as u64, Ordering::Relaxed);
                        win::post(main, WM_APP_SCAN_PROGRESS);
                    }
                });
            }
            scanning.store(false, Ordering::SeqCst);
            win::post(main, WM_APP_SCAN_DONE);
        })
        .expect("spawn scan thread");
}

static PROGRESS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn on_scan_progress() {
    let p = PROGRESS.load(Ordering::Relaxed);
    let (read, total) = (p >> 32, p & 0xFFFF_FFFF);
    if total > 0 {
        with(|a| a.scan_note = format!("Updating library… {read} of {total}"));
        win::refresh_status();
    }
}

pub fn on_scan_done() {
    let again = with(|a| {
        a.scan_note.clear();
        std::mem::take(&mut a.rescan_pending)
    })
    .unwrap_or(false);
    browser::reload_panes();
    reload_view(true);
    crate::grid::reload();
    if again {
        start_scan();
    }
}

/// Allow rescans again (after organize) and run a pending one.
pub fn resume_scans() {
    let pending = with(|a| {
        a.suspend_scan = false;
        std::mem::take(&mut a.rescan_pending)
    })
    .unwrap_or(false);
    if pending {
        start_scan();
    }
}

// --------------------------------------------------------------- status --

pub fn status_text() -> String {
    with(|a| {
        let t = a.totals;
        let mut s = format!("{} {}", group_digits(t.count), if t.count == 1 { "song" } else { "songs" });
        if t.count > 0 {
            let hours = t.duration_ms as f64 / 3_600_000.0;
            if hours >= 24.0 {
                s.push_str(&format!(", {:.1} days", hours / 24.0));
            } else {
                s.push_str(&format!(", {:.1} hours", hours));
            }
            let gb = t.size as f64 / 1_073_741_824.0;
            if gb >= 1.0 {
                s.push_str(&format!(", {gb:.2} GB"));
            } else {
                s.push_str(&format!(", {:.1} MB", t.size as f64 / 1_048_576.0));
            }
        }
        if let Some(b) = &a.busy {
            s = format!("{s}   \u{b7}   {b}");
        } else if !a.scan_note.is_empty() {
            s = format!("{s}   \u{b7}   {}", a.scan_note);
        } else if let Some(n) = crate::loudscan::note() {
            s = format!("{s}   \u{b7}   {n}");
        }
        s
    })
    .unwrap_or_default()
}

pub fn set_busy(note: Option<String>) {
    with(|a| a.busy = note);
    win::refresh_status();
}

fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Drop the engine (and its audio thread) before the window goes away.
pub fn shutdown() {
    save_settings();
    crate::grid::shutdown();
    APP.with(|a| a.borrow_mut().take());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_end_mapping() {
        // Natural end counts as a play even if the position lags.
        let e = playback_end(200_000, 199.0, EndReason::Natural).unwrap();
        assert_eq!(stats::classify(e), stats::Outcome::Play);
        // Skip early in the track.
        let e = playback_end(200_000, 5.0, EndReason::Skipped).unwrap();
        assert_eq!(stats::classify(e), stats::Outcome::Skip);
        // Stop early: nothing.
        let e = playback_end(200_000, 5.0, EndReason::Stopped).unwrap();
        assert_eq!(stats::classify(e), stats::Outcome::Nothing);
        // Skip near the end counts as a play.
        let e = playback_end(200_000, 195.0, EndReason::Skipped).unwrap();
        assert_eq!(stats::classify(e), stats::Outcome::Play);
        assert!(playback_end(200_000, 50.0, EndReason::Error).is_none());
    }

    #[test]
    fn rg_settings_reach_the_engine() {
        // A settings.json without the newer keys gets every default.
        let s = Settings::from_json(r#"{"volume":1.0}"#);
        let rg = rg_settings(&s);
        assert_eq!(rg.mode, RgMode::Track);
        assert_eq!(rg.processing, RgProcessing::ApplyGainPreventClipping);
        assert_eq!(rg.preamp_with_rg, 7.5);
        assert_eq!(rg.preamp_without_rg, 0.0);
        assert!(s.rg_use_measured && s.rg_auto_analyze);
        assert_eq!(engine_settings(&s).replaygain, rg);
        assert_eq!(volume_db(1.0), 0.0, "100% volume is unity gain");
        let s = Settings::from_json(r#"{"sound_check":"album","rg_processing":"apply","rg_preamp":12,"rg_preamp_norg":-6}"#);
        let rg = rg_settings(&s);
        assert_eq!((rg.mode, rg.processing, rg.preamp_with_rg, rg.preamp_without_rg), (RgMode::Album, RgProcessing::ApplyGain, 12.0, -6.0));
    }

    #[test]
    fn measured_loudness_overrides_unreliable_tags() {
        // A streaming-service tag (-13.54 dB on a -8.9 LUFS master) vs
        // Lime's measurement (-9.11 dB).
        let tags = [Some(-13.54), Some(1.0), None, None];
        let meas = Some([Some(-9.11), Some(1.13), Some(-9.0), Some(1.2)]);
        assert_eq!(pick_rg(tags, meas, true).track_gain, Some(-9.11));
        assert_eq!(pick_rg(tags, meas, true).album_gain, Some(-9.0));
        assert_eq!(pick_rg(tags, meas, false).track_gain, Some(-13.54));
        // Untagged songs use the measurement either way; failed measurement → tags.
        assert_eq!(pick_rg([None; 4], meas, false).track_gain, Some(-9.11));
        assert_eq!(pick_rg(tags, Some([None; 4]), true).track_gain, Some(-13.54));
        assert_eq!(pick_rg([None; 4], None, true), RgInfo::default());
    }

    #[test]
    fn order_index_roundtrip() {
        for i in 0..5 {
            assert_eq!(order_index(order_from_index(i)), i);
        }
    }
}
