//! Application state and logic: the current view on the database, playback,
//! play/skip statistics (driven by engine events), background scanning.
//!
//! Ported from the Win32 build's `app.rs` (same behaviour, same settings);
//! the calls into Win32 window code became calls into [`crate::ui`]. This
//! module never holds a borrow of its state while calling into the UI.

use crate::columns::Col;
use crate::settings::Settings;
use crate::ui;
use lime_audio::{Crossfade, EndReason, Engine, EqSettings, Event, PlayItem, PlaybackOrder, QueueEntry, RgInfo, RgMode, RgProcessing, RgSettings, State, TrackSource};
use lime_db::{stats, Db, SortBy, Totals, TrackDetail, TrackRow, View};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

// ------------------------------------------------------------ list cells --

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CellStyle {
    Normal,
    Playing,
    Paused,
    Stars(u8),
}

pub struct Cell {
    pub text: String,
    pub style: CellStyle,
}

impl Cell {
    pub fn new(text: impl Into<String>, style: CellStyle) -> Self {
        Self { text: text.into(), style }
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
    /// Missing-tracks view (`missing_view`), not a song list.
    Missing,
    /// Soulseek screen (`slsk`), not a song list.
    Soulseek,
}

impl Source {
    pub fn key(&self) -> String {
        match self {
            Source::Library => "library".into(),
            Source::Playlist(id) => format!("pl:{id}"),
            Source::UpNext => "upnext".into(),
            Source::Missing => "missing".into(),
            Source::Soulseek => "soulseek".into(),
        }
    }

    /// A view of its own instead of the song list.
    pub fn is_view(&self) -> bool {
        matches!(self, Source::Missing | Source::Soulseek)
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
    /// Queue entry ids parallel to `ids` while showing the queue.
    pub upnext_rows: Vec<u64>,
    pub cache: HashMap<i64, TrackRow>,
    pub details: HashMap<i64, TrackDetail>,
    pub totals: Totals,
    pub cols: Vec<Col>,
    pub engine: Option<Engine>,
    /// Track ids of the play list given to the engine.
    pub queue: Vec<i64>,
    /// Queue entry id → track id.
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
    /// Scans wait (an undo or import is moving files); see [`resume_scans`].
    pub suspend_scan: bool,
    pub rescan_pending: bool,
    pub scan_note: String,
    pub watcher: Option<lime_scan::watch::FolderWatcher>,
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
    if v <= 0.0 {
        -100.0
    } else {
        40.0 * v.log10()
    }
}

/// Open the library and the audio output. Err = a message for the user.
pub fn init() -> Result<(), String> {
    let db_path = db_path();
    if let Some(dir) = db_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let db = Db::open(&db_path).map_err(|e| format!("Could not open the library database:\n{}\n\n{e}", db_path.display()))?;
    let settings = Settings::load();
    let engine = Engine::with_device(Vec::new(), engine_settings(&settings), settings.device.as_deref()).or_else(|_| Engine::new(Vec::new(), engine_settings(&settings))).ok();
    let cols: Vec<Col> = settings.columns.iter().filter_map(|k| Col::from_key(k)).collect();
    let cols = if cols.is_empty() { crate::columns::DEFAULT_COLUMNS.iter().filter_map(|k| Col::from_key(k)).collect() } else { cols };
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
            suspend_scan: false,
            rescan_pending: false,
            scan_note: String::new(),
            watcher: None,
            settings,
        })
    });
    Ok(())
}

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

/// After the window exists: first view, then scanning.
pub fn start() {
    apply_columns();
    ui::sidebar_rebuild();
    let last = with(|a| a.settings.last_view.clone()).unwrap_or_default();
    let src = match last.as_str() {
        "upnext" => Source::UpNext,
        s if s.starts_with("pl:") => s[3..].parse().ok().filter(|id| with(|a| a.db.playlist(*id).ok().flatten().is_some()).unwrap_or(false)).map(Source::Playlist).unwrap_or(Source::Library),
        _ => Source::Library,
    };
    set_source(src);
    if !std::env::args().any(|a| a == "--no-scan") {
        start_watcher();
        start_scan();
        crate::loudscan::set_enabled(with(|a| a.settings.rg_auto_analyze).unwrap_or(false));
    }
}

/// Persist settings.
pub fn save_settings() {
    with(|a| {
        a.settings.columns = a.cols.iter().map(|c| c.key().to_string()).collect();
        a.settings.last_view = a.source.key();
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

pub fn row_count() -> usize {
    with(|a| a.ids.len()).unwrap_or(0)
}

/// Text and style of a song list cell.
pub fn song_cell(row: usize, col: usize) -> Cell {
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

/// Track id of a row.
pub fn row_id(row: usize) -> Option<i64> {
    with(|a| a.ids.get(row).copied()).flatten()
}

/// The row of the playing song in the current view.
pub fn is_playing_row(row: usize) -> bool {
    with(|a| a.cur_id.is_some() && a.ids.get(row).copied() == a.cur_id).unwrap_or(false)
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
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// -------------------------------------------------------------- columns --

/// Push the column set to the song list header.
pub fn apply_columns() {
    let Some((cols, widths)) = with(|a| (a.cols.clone(), a.settings.widths.clone())) else { return };
    let spec: Vec<ui::ColumnSpec> = cols
        .iter()
        .map(|c| ui::ColumnSpec {
            title: c.title().to_string(),
            width: widths.get(c.key()).copied().unwrap_or(c.width()),
            right: c.right(),
            flex: match c {
                Col::Name => 0.4,
                Col::Artist | Col::Album => 0.3,
                _ => 0.0,
            },
        })
        .collect();
    ui::songs_set_columns(spec);
    update_sort_arrow();
}

/// Show or hide a column (the Name column always stays).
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

/// Column widths changed in the header (96-dpi units).
pub fn on_columns_resized(widths: &[i32]) {
    with(|a| {
        for (c, w) in a.cols.iter().zip(widths) {
            a.settings.widths.insert(c.key().to_string(), *w);
        }
    });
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
    ui::songs_set_sort_arrow(col, desc);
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
            Source::UpNext | Source::Missing | Source::Soulseek => {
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
    ui::sidebar_select_source(&src);
    reload_view(false);
    match src {
        Source::Missing => crate::missing_view::on_show(),
        Source::Soulseek => crate::slsk::on_show(),
        _ => {}
    }
    // The views take the song list's place.
    ui::relayout();
}

pub fn source() -> Source {
    with(|a| a.source.clone()).unwrap_or(Source::Library)
}

/// Re-query the current view. `keep_position` keeps scroll / selection
/// (used after background rescans and edits).
pub fn reload_view(keep_position: bool) {
    let res = with(|a| {
        let search = (!a.search.trim().is_empty()).then(|| a.search.clone());
        let search = search.as_deref();
        a.upnext_rows.clear();
        a.ids = match a.source.clone() {
            Source::Library => a.db.view_ids(View::Music, search, a.sort.unwrap_or(SortBy::Album), a.desc).unwrap_or_default(),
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
            Source::Missing | Source::Soulseek => Vec::new(),
        };
        a.cache.clear();
        a.details.clear();
        a.totals = if (a.source == Source::Library || a.source.is_view()) && search.is_none() { a.db.totals(None).unwrap_or_default() } else { a.db.totals(Some(&a.ids)).unwrap_or_default() };
        a.ids.len()
    });
    let Some(n) = res else { return };
    ui::songs_set_count(n, keep_position);
    update_sort_arrow();
    ui::refresh_status();
}

/// Reload keeping the selection on the same track ids where possible.
pub fn reload_keep_selection() {
    let sel = selected_ids();
    reload_view(true);
    let rows: Vec<usize> = with(|a| {
        let want: std::collections::HashSet<i64> = sel.iter().copied().collect();
        a.ids.iter().enumerate().filter(|(_, id)| want.contains(id)).map(|(i, _)| i).collect()
    })
    .unwrap_or_default();
    ui::songs_select_rows(&rows);
}

/// A click on column `col`'s header: sort by it (again: reverse).
pub fn on_sort(col: usize) {
    let Some(c) = with(|a| a.cols.get(col).copied()).flatten() else { return };
    let changed = with(|a| {
        if a.source == Source::UpNext {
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
            Source::UpNext | Source::Missing | Source::Soulseek => {}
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
        reload_view(false);
    }
}

/// Track ids of the selected song rows.
pub fn selected_ids() -> Vec<i64> {
    let rows = ui::songs_selection();
    with(|a| rows.iter().filter_map(|r| a.ids.get(*r).copied()).collect()).unwrap_or_default()
}

/// Rate songs (0..5 stars).
pub fn set_rating(ids: &[i64], stars: u8) {
    with(|a| {
        for &id in ids {
            let _ = a.db.set_rating(id, stars.min(5) * 20);
            a.cache.remove(&id);
        }
    });
    ui::songs_refresh();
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
        out.push(QueueEntry { source: TrackSource { path: PathBuf::from(path), replaygain }, album_key: keys.get(id).cloned(), gapless_album: false, gapless: None });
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
        let (entries, kept) = entries_for(a, ids);
        let missing_before = {
            let have: std::collections::HashSet<i64> = kept.iter().copied().collect();
            ids[..start].iter().filter(|i| !have.contains(i)).count()
        };
        let idx = (start - missing_before).min(kept.len().saturating_sub(1));
        a.queue = kept;
        if let Some(e) = &a.engine {
            e.set_queue_entries(entries);
            e.play(idx);
        }
    });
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
    ui::sidebar_refresh();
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
    ui::sidebar_refresh();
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
    ui::sidebar_refresh();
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
        let row = ui::songs_selected().unwrap_or(0);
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

pub fn volume() -> f32 {
    with(|a| a.settings.volume).unwrap_or(1.0)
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

pub fn stop_after_current() -> bool {
    with(|a| a.stop_after_current).unwrap_or(false)
}

/// Switch the audio output (None = the system default). Err = a message.
pub fn select_device(name: Option<String>) -> Result<(), String> {
    let res = with(|a| {
        a.settings.device = name.clone();
        a.engine.as_ref().map(|e| e.select_device(name.as_deref()))
    })
    .flatten();
    match res {
        Some(Err(e)) => Err(format!("Could not switch the output device:\n{e}")),
        _ => Ok(()),
    }
}

pub fn current_device() -> Option<String> {
    with(|a| a.settings.device.clone()).flatten()
}

pub fn now_playing() -> Option<NowPlaying> {
    with(|a| a.cur_row.as_ref().map(|r| NowPlaying { row: r.clone(), position_s: a.position_s, length_s: a.length_s })).flatten()
}

/// Nothing is playing or paused.
pub fn is_stopped() -> bool {
    with(|a| a.cur_item.is_none()).unwrap_or(true)
}

pub fn is_playing() -> bool {
    with(|a| a.cur_row.is_some() && !a.paused).unwrap_or(false)
}

pub fn has_audio() -> bool {
    with(|a| a.engine.is_some()).unwrap_or(false)
}

impl App {
    /// Track id of a play item (list index or queue id).
    fn item_track(&self, item: PlayItem) -> Option<i64> {
        match item {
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
/// queue bookkeeping. Returns true when the now-playing track changed.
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
    if upnext_changed && source() == Source::UpNext {
        reload_view(true);
    }
    if upnext_changed {
        ui::sidebar_refresh();
    }
    if changed {
        ui::songs_refresh();
        ui::refresh_status();
    }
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
    let roots: Vec<PathBuf> = with(|a| a.db.folders().unwrap_or_default()).unwrap_or_default().into_iter().map(PathBuf::from).collect();
    if roots.is_empty() {
        return;
    }
    let Some(proxy) = lime_ui::proxy() else { return };
    let watcher = lime_scan::watch::FolderWatcher::start(&roots, move || {
        proxy.post(Box::new(ui::Msg::Rescan));
    })
    .ok();
    with(|a| a.watcher = watcher);
}

pub fn is_scanning() -> bool {
    with(|a| a.scanning.load(Ordering::SeqCst)).unwrap_or(false)
}

static PROGRESS: AtomicU64 = AtomicU64::new(0);

/// Start a background scan (or queue one if a scan is running).
pub fn start_scan() {
    let Some((scanning, roots)) = with(|a| {
        if a.scanning.load(Ordering::SeqCst) || a.suspend_scan {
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
    let Some(proxy) = lime_ui::proxy() else { return };
    scanning.store(true, Ordering::SeqCst);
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
                        proxy.post(Box::new(ui::Msg::ScanProgress));
                    }
                });
            }
            scanning.store(false, Ordering::SeqCst);
            proxy.post(Box::new(ui::Msg::ScanDone));
        })
        .expect("spawn scan thread");
}

/// Scans may run again (after an undo / import); a queued one starts.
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

pub fn on_scan_progress() {
    let p = PROGRESS.load(Ordering::Relaxed);
    let (read, total) = (p >> 32, p & 0xFFFF_FFFF);
    if total > 0 {
        with(|a| a.scan_note = format!("Updating library\u{2026} {read} of {total}"));
        ui::refresh_status();
    }
}

pub fn on_scan_done() {
    let again = with(|a| {
        a.scan_note.clear();
        std::mem::take(&mut a.rescan_pending)
    })
    .unwrap_or(false);
    reload_view(true);
    ui::sidebar_rebuild();
    if again {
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
        if !a.scan_note.is_empty() {
            s = format!("{s}   \u{b7}   {}", a.scan_note);
        } else if let Some(n) = crate::jobs::note() {
            s = format!("{s}   \u{b7}   {n}");
        } else if let Some(n) = crate::loudscan::note() {
            s = format!("{s}   \u{b7}   {n}");
        }
        s
    })
    .unwrap_or_default()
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

/// Save and drop the engine (and its audio thread) before the window goes.
pub fn shutdown() {
    save_settings();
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
    }

    #[test]
    fn measured_loudness_overrides_unreliable_tags() {
        let tags = [Some(-13.54), Some(1.0), None, None];
        let meas = Some([Some(-9.11), Some(1.13), Some(-9.0), Some(1.2)]);
        assert_eq!(pick_rg(tags, meas, true).track_gain, Some(-9.11));
        assert_eq!(pick_rg(tags, meas, false).track_gain, Some(-13.54));
        assert_eq!(pick_rg([None; 4], meas, false).track_gain, Some(-9.11));
        assert_eq!(pick_rg([None; 4], None, true), RgInfo::default());
    }

    #[test]
    fn order_index_roundtrip() {
        for i in 0..5 {
            assert_eq!(order_index(order_from_index(i)), i);
        }
    }

    #[test]
    fn settings_keep_keys_this_build_does_not_use() {
        let s = Settings::from_json(r#"{"volume":0.5,"rip":{"offset":6},"update":{"channel":"alpha"}}"#);
        assert_eq!(s.volume, 0.5);
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(back["rip"]["offset"], 6);
        assert_eq!(back["update"]["channel"], "alpha");
    }
}
