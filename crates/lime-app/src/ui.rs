//! The main window: panel registry, layout (as the Win32 build's
//! `win::layout`), the hooks the app logic calls (`songs_*`, `sidebar_*`,
//! `refresh_status`), keyboard shortcuts, the engine poll and messages
//! from background threads.

use crate::app::{self, Source};
use crate::chrome::{self, Backdrop, Search, Status, Transport, Volume};
use crate::lcd::Lcd;
use crate::list::{self, Kind, ListPanel, Shared};
use crate::sidebar;
use crate::skin;
use lime_ui::{px, vk, Event, Mods, Panel, PanelId, Rect, WinId, WindowDesc, WindowHandler};
use std::cell::RefCell;
use std::rc::Rc;

pub use crate::list::ColumnSpec;

/// Messages from background threads (posted through a `lime_ui::Proxy`).
pub enum Msg {
    ScanProgress,
    ScanDone,
    Rescan,
    /// A menu bar command (macOS), by id.
    Menu(String),
    /// A cover finished loading.
    Art,
    /// Album Flow art arrived.
    Flow,
    /// Album grid art arrived.
    Grid,
    /// Album Flow's theatre size changed: lay the window out again.
    FlowLayout,
    /// A background job's progress note changed.
    JobProgress,
    /// A background job finished: its completion.
    JobDone(crate::jobs::Done),
    /// Soulseek: client events / status (0), a missing-tracks request (1),
    /// download checks finished (2), a folder delivered (3).
    Slsk(usize),
    /// A watch-folder import finished.
    Imported,
    /// The Missing view's worker finished something.
    Missing,
    /// A command from the system's media controls (Now Playing, MPRIS).
    Media(souvlaki::MediaControlEvent),
    /// The cover for the media controls is ready: (track id, JPEG file).
    MediaCover(i64, std::path::PathBuf),
}

struct Ui {
    win: WinId,
    backdrop: PanelId,
    caption: PanelId,
    transport: PanelId,
    volume: PanelId,
    lcd: PanelId,
    search: PanelId,
    search_st: Rc<RefCell<Search>>,
    sidebar: PanelId,
    sidebar_st: Shared,
    songs: PanelId,
    songs_st: Shared,
    status: PanelId,
    ticker: PanelId,
    layer: PanelId,
    rename: PanelId,
    art: PanelId,
    flow: PanelId,
    grid: PanelId,
    /// The Soulseek and Missing views (in the song list's place).
    slsk: PanelId,
    missing: PanelId,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn ui<R>(f: impl FnOnce(&Ui) -> R) -> Option<R> {
    UI.with(|u| u.borrow().as_ref().map(f))
}

// --------------------------------------------------------------- layout ---

const SIDEBAR_W: f32 = 190.0;
const SEARCH_W: f32 = 210.0;
const SEARCH_H: f32 = 24.0;

/// Height of Lime's caption band (the window is Lime-drawn to the top).
/// macOS: the system's title bar height, so the traffic lights sit
/// centred in it; elsewhere the skin's caption / menu row.
pub fn menu_h() -> i32 {
    if cfg!(target_os = "macos") {
        px(28.0)
    } else {
        px(skin::cur().menu_h)
    }
}

/// The rounded search field (drawn by the backdrop; the text sits inside).
pub fn search_pill(cw: i32) -> Rect {
    let sk = skin::cur();
    let top = menu_h() + (px(sk.tool_h) - px(SEARCH_H)) / 2;
    let left = cw - px(SEARCH_W) - px(14.0);
    Rect::new(left, top, left + px(SEARCH_W), top + px(SEARCH_H))
}

fn layout(cw: i32, ch: i32) {
    let sk = skin::cur();
    let Some(u) = UI.with(|u| u.borrow().as_ref().map(|u| (u.backdrop, u.caption, u.transport, u.volume, u.lcd, u.search, u.sidebar, u.songs, u.status))) else { return };
    let (backdrop, caption, transport, volume, lcd, search, side, songs, status) = u;
    let mh = menu_h();
    lime_ui::set_rect(caption, Rect::new(0, 0, cw, mh));
    let top = mh;
    let th = px(sk.tool_h);
    let st = px(sk.status_h);
    let bot_top = ch - st;
    lime_ui::set_rect(backdrop, Rect::new(0, 0, cw, ch));
    let pill = search_pill(cw);
    let eh = px(17.0);
    lime_ui::set_rect(search, Rect::xywh(pill.left + px(24.0), (pill.top + pill.bottom - eh) / 2, pill.width() - px(24.0) - px(10.0), eh));
    let glow = chrome::glow();
    let face = px(50.0);
    let bh = face + glow * 2;
    let tw = chrome::transport_width(bh);
    lime_ui::set_rect(transport, Rect::xywh(px(14.0) - glow, top + (th - bh) / 2, tw, bh));
    let vx = px(14.0) - glow + tw + px(10.0);
    let vw = px(112.0);
    lime_ui::set_rect(volume, Rect::xywh(vx, top + (th - px(20.0)) / 2, vw, px(20.0)));
    let left = vx + vw + px(18.0);
    let right = pill.left - px(18.0);
    let dw = (right - left).clamp(px(240.0), px(640.0));
    let dx = left + ((right - left) - dw) / 2;
    let dy = px(5.0);
    let lcd_r = Rect::new(dx, top + dy, dx + dw, top + th - dy);
    lime_ui::set_rect(lcd, lcd_r);
    lime_ui::set_rect(status, Rect::new(0, bot_top, cw, ch));
    let body = top + th;
    let gap = px(sk.pane_gap);
    let y1 = bot_top.max(body);
    let sbw = px(SIDEBAR_W);
    // Sidebar, with the artwork panel under it when there is room.
    let art = ui(|u| u.art);
    let art_h = crate::art::height_for(sbw);
    let show_art = app::settings().art_panel && (y1 - body) - art_h >= px(150.0);
    if let Some(a) = art {
        lime_ui::show(a, show_art);
    }
    if show_art {
        lime_ui::set_rect(side, Rect::new(0, body, sbw, y1 - art_h));
        if let Some(a) = art {
            lime_ui::set_rect(a, Rect::new(0, y1 - art_h, sbw, y1));
        }
    } else {
        lime_ui::set_rect(side, Rect::new(0, body, sbw, y1));
    }
    // The Soulseek / Missing views take the whole right pane.
    let x = sbw + gap;
    let mut y = body;
    let src = app::source();
    if let Some((slsk, missing)) = ui(|u| (u.slsk, u.missing)) {
        for (id, me) in [(slsk, Source::Soulseek), (missing, Source::Missing)] {
            let on = src == me;
            lime_ui::show(id, on);
            if on {
                lime_ui::set_rect(id, Rect::new(x, body, cw.max(x + 10), y1));
            }
        }
        crate::slsk::refresh();
    }
    if src.is_view() {
        for id in [ui(|u| u.flow), ui(|u| u.grid)].into_iter().flatten() {
            lime_ui::show(id, false);
        }
        lime_ui::show(songs, false);
        skin::set_frame(skin::Frame { w: cw, h: ch, menu_h: mh, tool_bot: body, bot_top, lcd: lcd_r });
        crate::popup::relayout(cw, ch);
        crate::toast::relayout();
        lime_ui::invalidate(backdrop);
        return;
    }
    // Album Flow above the song list.
    if let Some(flow) = ui(|u| u.flow) {
        let on = app::settings().coverflow;
        let was = lime_ui::is_visible(flow);
        lime_ui::show(flow, on);
        if on {
            // Theatre: the strip grows over the song list.
            let h0 = px(crate::flow::STRIP_H).min((y1 - body) / 2);
            let h = h0 + ((y1 - body - h0) as f32 * crate::flow::theatre()).round() as i32;
            lime_ui::set_rect(flow, Rect::new(x, y, cw.max(x + 10), y + h));
            y = (y + h + gap).min(y1);
        } else if was {
            crate::flow::hidden();
        }
    }
    // The song list, or the album grid in its place.
    let grid = ui(|u| u.grid);
    let want_grid = crate::grid::wanted();
    if let Some(g) = grid {
        let was = lime_ui::is_visible(g);
        lime_ui::show(g, want_grid);
        lime_ui::show(songs, !want_grid);
        if want_grid {
            lime_ui::set_rect(g, Rect::new(x, y, cw.max(x + 10), y1));
            if !was {
                crate::grid::reload();
            }
        } else if was {
            crate::grid::hidden();
        }
    }
    lime_ui::set_rect(songs, Rect::new(x, y, cw.max(x + 10), y1));
    skin::set_frame(skin::Frame { w: cw, h: ch, menu_h: mh, tool_bot: body, bot_top, lcd: lcd_r });
    crate::popup::relayout(cw, ch);
    crate::toast::relayout();
    lime_ui::invalidate(backdrop);
}

/// Lay the window out again (a view came or went).
pub fn relayout() {
    let (w, h) = window_size();
    if w > 0 && h > 0 {
        layout(w, h);
    }
}

// ---------------------------------------------------------------- hooks ---

pub fn songs_set_columns(spec: Vec<ColumnSpec>) {
    if let Some((id, st)) = ui(|u| (u.songs, u.songs_st.clone())) {
        st.borrow_mut().cols = spec;
        lime_ui::invalidate(id);
    }
}

pub fn songs_set_sort_arrow(col: Option<usize>, desc: bool) {
    if let Some((id, st)) = ui(|u| (u.songs, u.songs_st.clone())) {
        st.borrow_mut().sort = col.map(|c| (c, desc));
        lime_ui::invalidate(id);
    }
}

pub fn songs_set_count(n: usize, keep_position: bool) {
    // The view may switch between the song list and the album grid (source
    // changed); the grid follows the list's contents.
    let grid_on = ui(|u| lime_ui::is_visible(u.grid)).unwrap_or(false);
    if grid_on != crate::grid::wanted() {
        let (w, h) = window_size();
        if w > 0 && h > 0 {
            layout(w, h);
        }
    }
    crate::grid::list_changed();
    if let Some((id, st)) = ui(|u| (u.songs, u.songs_st.clone())) {
        st.borrow_mut().set_count(n, keep_position);
        lime_ui::invalidate(id);
    }
    crate::flow::list_changed();
}

/// Scroll the song list so `row` shows.
pub fn songs_reveal(row: usize) {
    if let Some((id, st)) = ui(|u| (u.songs, u.songs_st.clone())) {
        st.borrow_mut().ensure_visible(row);
        lime_ui::invalidate(id);
    }
}

pub fn songs_refresh() {
    if let Some(id) = ui(|u| u.songs) {
        lime_ui::invalidate(id);
    }
}

pub fn songs_selection() -> Vec<usize> {
    ui(|u| u.songs_st.borrow().selection()).unwrap_or_default()
}

/// The focused (or first selected) song row.
pub fn songs_selected() -> Option<usize> {
    ui(|u| {
        let s = u.songs_st.borrow();
        s.focus.filter(|f| s.sel.get(*f).copied().unwrap_or(false)).or_else(|| s.selection().first().copied())
    })
    .flatten()
}

pub fn songs_select_rows(rows: &[usize]) {
    if let Some((id, st)) = ui(|u| (u.songs, u.songs_st.clone())) {
        let mut s = st.borrow_mut();
        s.sel.iter_mut().for_each(|x| *x = false);
        for &r in rows {
            if r < s.sel.len() {
                s.sel[r] = true;
            }
        }
        if let Some(&f) = rows.first() {
            s.focus = Some(f);
            s.anchor = Some(f);
        }
        drop(s);
        lime_ui::invalidate(id);
    }
    crate::flow::list_changed();
}

pub fn focus_songs() {
    if let Some(id) = ui(|u| u.songs) {
        lime_ui::set_focus(id);
    }
}

pub fn sidebar_set_count(n: usize) {
    if let Some((id, st)) = ui(|u| (u.sidebar, u.sidebar_st.clone())) {
        st.borrow_mut().set_count(n, true);
        lime_ui::invalidate(id);
    }
}

pub fn sidebar_select(row: Option<usize>) {
    if let Some((id, st)) = ui(|u| (u.sidebar, u.sidebar_st.clone())) {
        let mut s = st.borrow_mut();
        s.select_only(row);
        if let Some(r) = row {
            s.ensure_visible(r);
        }
        drop(s);
        lime_ui::invalidate(id);
    }
}

pub fn sidebar_rebuild() {
    sidebar::rebuild();
}

pub fn sidebar_refresh() {
    sidebar::rebuild();
}

pub fn sidebar_select_source(src: &Source) {
    sidebar::select_source(src);
}

pub fn refresh_status() {
    if let Some(id) = ui(|u| u.status) {
        lime_ui::invalidate(id);
    }
}

/// Covers changed (loaded, or another track shown): LCD and artwork panel.
pub fn art_changed() {
    if let Some((lcd, art)) = ui(|u| (u.lcd, u.art)) {
        lime_ui::invalidate(lcd);
        lime_ui::invalidate(art);
    }
    crate::missing_view::refresh();
}

/// Show or hide Album Flow.
pub fn toggle_flow() {
    app::update_settings(|s| s.coverflow = !s.coverflow);
    let (w, h) = window_size();
    layout(w, h);
    crate::flow::list_changed();
}

/// View > as Songs / as Album Grid (the grid shows the library).
pub fn set_grid(on: bool) {
    app::update_settings(|s| s.grid = on);
    if on && app::source() != app::Source::Library {
        app::set_source(app::Source::Library);
    }
    let (w, h) = window_size();
    layout(w, h);
    if on {
        crate::grid::reload();
        if let Some(g) = ui(|u| u.grid) {
            lime_ui::set_focus(g);
        }
    } else {
        focus_songs();
    }
    #[cfg(target_os = "macos")]
    crate::menu::refresh_checks();
}

/// Show or hide the sidebar artwork panel.
pub fn toggle_art_panel() {
    app::update_settings(|s| s.art_panel = !s.art_panel);
    let (w, h) = window_size();
    layout(w, h);
}

/// The playing song changed (or play / pause): LCD, buttons, list marker.
pub fn now_playing_changed() {
    if let Some((a, b, c)) = ui(|u| (u.lcd, u.transport, u.songs)) {
        lime_ui::invalidate(a);
        lime_ui::invalidate(b);
        lime_ui::invalidate(c);
    }
}

pub fn win() -> Option<WinId> {
    ui(|u| u.win)
}

/// The main window's client size in pixels.
pub fn window_size() -> (i32, i32) {
    win().map_or((0, 0), lime_ui::window_size)
}

/// Where dragged songs would go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drop {
    None,
    /// Add to this playlist (a sidebar row).
    Playlist(i64),
    /// Move within the shown playlist, before this row.
    Reorder(usize),
}

/// Dragged songs are over window point (x, y): find the target and light
/// up a sidebar row under it.
pub fn drag_over(x: i32, y: i32) -> Drop {
    let Some((side, side_st, songs, songs_st)) = ui(|u| (u.sidebar, u.sidebar_st.clone(), u.songs, u.songs_st.clone())) else { return Drop::None };
    let sr = lime_ui::rect(side);
    let mut target = Drop::None;
    let mut light = None;
    if sr.contains(x, y) {
        let row = side_st.borrow().row_at(y - sr.top);
        if let Some(r) = row {
            if let Some(pl) = sidebar::manual_playlist_at(r) {
                // Not onto the playlist being shown (that is a reorder).
                if app::source() != Source::Playlist(pl) {
                    target = Drop::Playlist(pl);
                    light = Some(r);
                }
            }
        }
    } else {
        let lr = lime_ui::rect(songs);
        if lr.contains(x, y) && crate::actions::manual_source().is_some() && crate::actions::natural_order() {
            target = Drop::Reorder(songs_st.borrow().boundary_at(y - lr.top));
        }
    }
    let changed = {
        let mut s = side_st.borrow_mut();
        std::mem::replace(&mut s.drop_row, light) != light
    };
    if changed {
        lime_ui::invalidate(side);
    }
    lime_ui::invalidate(songs);
    target
}

/// A song drag ended: clear the highlights.
pub fn drag_end() {
    if let Some((side, side_st, songs)) = ui(|u| (u.sidebar, u.sidebar_st.clone(), u.songs)) {
        side_st.borrow_mut().drop_row = None;
        lime_ui::invalidate(side);
        lime_ui::invalidate(songs);
    }
}

/// Drop the selected songs on `target`.
pub fn drop_songs(target: Drop) {
    match target {
        Drop::None => {}
        Drop::Playlist(pl) => crate::actions::add_to_playlist(pl, &app::selected_ids()),
        Drop::Reorder(to) => {
            if let Some(pl) = crate::actions::manual_source() {
                crate::actions::move_rows(pl, &songs_selection(), to);
            }
        }
    }
}

/// The selected sidebar row.
pub fn sidebar_selected() -> Option<usize> {
    ui(|u| u.sidebar_st.borrow().selection().first().copied()).flatten()
}

/// A sidebar row's rectangle in window pixels (None when scrolled away).
pub fn sidebar_row_rect(row: usize) -> Option<Rect> {
    let (id, st) = ui(|u| (u.sidebar, u.sidebar_st.clone()))?;
    let s = st.borrow();
    let top = s.header_h() + s.row_top(row) - s.scroll;
    let h = s.row_h(row);
    let at = lime_ui::rect(id);
    (top + h > 0 && top < at.height()).then(|| Rect::new(at.left, at.top + top, at.right, at.top + top + h))
}

/// Ask for a music folder and add it to the library.
pub fn add_folder() {
    if let Some(p) = lime_ui::sys::pick_folder(win(), "Add a music folder to your library") {
        app::add_folder(&p.to_string_lossy());
        lime_ui::invalidate_everything();
    }
}

/// Edit menu commands.
pub enum Edit {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// An Edit command for the focused panel: the search field edits its text;
/// the song list copies or selects songs.
pub fn edit_command(cmd: Edit) {
    let dc = match cmd {
        Edit::Cut => crate::dlg::EditCmd::Cut,
        Edit::Copy => crate::dlg::EditCmd::Copy,
        Edit::Paste => crate::dlg::EditCmd::Paste,
        Edit::SelectAll => crate::dlg::EditCmd::SelectAll,
    };
    if crate::dlg::edit_command(dc) || crate::slsk::view::edit_command(dc) {
        return;
    }
    let Some((search_id, search, songs_st, songs)) = ui(|u| (u.search, u.search_st.clone(), u.songs_st.clone(), u.songs)) else { return };
    if lime_ui::focus() == Some(search_id) {
        let mut sf = search.borrow_mut();
        let changed = match cmd {
            Edit::Cut => sf.edit.cut().map(|t| lime_ui::sys::set_clipboard_text(&t)).is_some(),
            Edit::Copy => {
                let t = sf.edit.selected_text().to_string();
                if !t.is_empty() {
                    lime_ui::sys::set_clipboard_text(&t);
                }
                false
            }
            Edit::Paste => match lime_ui::sys::clipboard_text() {
                Some(t) => {
                    sf.edit.insert(t.lines().next().unwrap_or_default());
                    true
                }
                None => false,
            },
            Edit::SelectAll => {
                sf.edit.select_all();
                false
            }
        };
        if changed {
            sf.changed();
        }
        drop(sf);
        lime_ui::invalidate(search_id);
        return;
    }
    match cmd {
        Edit::SelectAll => {
            songs_st.borrow_mut().sel.iter_mut().for_each(|x| *x = true);
            lime_ui::set_focus(songs);
            lime_ui::invalidate(songs);
        }
        Edit::Copy => {
            // The selected songs as "Artist - Title" lines.
            let ids = app::selected_ids();
            let text = app::with(|a| app::rows_chunked(&a.db, &ids).iter().map(|r| if r.artist.is_empty() { r.title.clone() } else { format!("{} - {}", r.artist, r.title) }).collect::<Vec<_>>().join("\n")).unwrap_or_default();
            if !text.is_empty() {
                lime_ui::sys::set_clipboard_text(&text);
            }
        }
        Edit::Cut | Edit::Paste => {}
    }
}

/// A message box over the frontmost Lime window (a dialog, else the main
/// window).
pub fn message(text: &str) {
    lime_ui::sys::message_box(crate::dlg::top().or_else(win), text, false);
}

/// Yes / No over the frontmost Lime window.
pub fn confirm(text: &str) -> bool {
    lime_ui::sys::confirm(crate::dlg::top().or_else(win), text)
}

pub fn focus_search() {
    if let Some(id) = ui(|u| u.search) {
        lime_ui::set_focus(id);
    }
}

pub fn nudge_volume(d: f32) {
    app::set_volume((app::volume() + d).clamp(0.0, 1.0));
    if let Some(id) = ui(|u| u.volume) {
        lime_ui::invalidate(id);
    }
}

/// Switch skins (saved with the settings) and repaint everything.
pub fn set_skin(k: skin::Kind) {
    skin::set_cur(k);
    app::update_settings(|s| s.skin = k.name().into());
    skin::broadcast();
}

/// Close the main window: Lime quits (settings are saved on the way out).
pub fn request_close() {
    lime_ui::quit();
}

// ------------------------------------------------------------ the poll ---

const TIMER_POLL: u32 = 1;
const TIMER_QUIT: u32 = 2;
const TIMER_CONTEXT: u32 = 3;
const TIMER_SCRIPT: u32 = 4;

/// An invisible panel that owns the engine poll timer.
struct Ticker;

impl Panel for Ticker {
    fn paint(&mut self, _c: &mut lime_ui::Canvas) {}

    fn event(&mut self, _id: PanelId, e: &Event) -> bool {
        if let Event::Timer(TIMER_QUIT) = e {
            lime_ui::quit();
            return true;
        }
        if let Event::Timer(TIMER_SCRIPT) = e {
            if let Some(w) = win() {
                crate::script::tick(w);
            }
            return true;
        }
        if let Event::Timer(TIMER_CONTEXT) = e {
            lime_ui::kill_timer(_id, TIMER_CONTEXT);
            debug_context();
            return true;
        }
        if let Event::Timer(TIMER_POLL) = e {
            // The loudness scan's progress note.
            thread_local!(static NOTE_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
            let g = crate::loudscan::note_gen();
            if NOTE_GEN.with(|n| n.replace(g)) != g {
                refresh_status();
            }
            let changed = app::poll();
            crate::art::poll();
            crate::flow::tick();
            crate::slsk::poll();
            crate::missing_view::poll();
            crate::status::tick();
            crate::media::tick();
            if changed {
                now_playing_changed();
            } else if app::is_playing() {
                // Position and seek bar.
                if let Some(id) = ui(|u| u.lcd) {
                    lime_ui::invalidate(id);
                }
            }
            return true;
        }
        false
    }
}

/// Debug: `--context songs|side|header` opens that context menu
/// (`--context-hot LABEL` also opens one of its submenus).
fn debug_context() {
    let Some(what) = crate::arg_value("--context") else { return };
    let Some((songs, side)) = ui(|u| (u.songs, u.sidebar)) else { return };
    match what.as_str() {
        "songs" => {
            songs_select_rows(&[2]);
            let r = lime_ui::rect(songs);
            crate::actions::song_menu(r.left + px(240.0), r.top + px(90.0));
        }
        "header" => {
            let r = lime_ui::rect(songs);
            crate::list::debug_column_menu(r.left + px(300.0), r.top + px(12.0));
        }
        _ => {
            let r = lime_ui::rect(side);
            crate::sidebar::context_menu(r.left + px(60.0), r.top + px(80.0));
        }
    }
    if let Some(l) = crate::arg_value("--context-hot") {
        crate::popup::hover(&l);
    }
}

/// A message from a background thread.
pub fn on_user(ev: lime_ui::UserEvent) {
    let Ok(m) = ev.downcast::<Msg>() else { return };
    match *m {
        Msg::ScanProgress => app::on_scan_progress(),
        Msg::ScanDone => {
            app::on_scan_done();
            // Debug: --play-row N plays a row once the library is in.
            if let Some(n) = crate::arg_value("--play-row").and_then(|v| v.parse::<usize>().ok()) {
                app::play_view_from(n);
                songs_select_rows(&[n]);
                now_playing_changed();
            }
        }
        Msg::Rescan => app::start_scan(),
        Msg::Art => crate::art::on_loaded(),
        Msg::Flow => crate::flow::on_mail(),
        Msg::Grid => crate::grid::on_mail(),
        Msg::FlowLayout => {
            crate::flow::layout_done();
            let (w, h) = window_size();
            if w > 0 && h > 0 {
                layout(w, h);
            }
        }
        Msg::JobProgress => refresh_status(),
        Msg::JobDone(done) => crate::jobs::finished(done),
        Msg::Menu(id) => crate::menu::command(&id),
        Msg::Slsk(wp) => crate::slsk::on_app(wp),
        Msg::Imported => crate::importer::on_done(),
        Msg::Missing => crate::missing_view::on_worker(),
        Msg::Media(ev) => crate::media::on_event(ev),
        Msg::MediaCover(id, p) => crate::media::on_cover(id, p),
    }
}

// --------------------------------------------------------------- window ---

struct Main;

impl WindowHandler for Main {
    fn layout(&mut self, _win: WinId, w: i32, h: i32) {
        layout(w, h);
        remember_size(w, h);
    }

    fn close_requested(&mut self, _win: WinId) -> bool {
        request_close();
        true
    }

    fn key(&mut self, _win: WinId, k: u16, mods: Mods) -> bool {
        // Menu shortcuts (macOS: the menu bar sees them first).
        if !cfg!(target_os = "macos") && crate::menu::shortcut(k, mods) {
            return true;
        }
        match k {
            vk::SPACE if !mods.cmd => app::play_pause(),
            vk::MEDIA_PLAY_PAUSE => app::play_pause(),
            vk::MEDIA_NEXT_TRACK => app::next(),
            vk::MEDIA_PREV_TRACK => app::prev(),
            vk::MEDIA_STOP => app::stop(),
            vk::RIGHT if mods.cmd => app::next(),
            vk::LEFT if mods.cmd => app::prev(),
            vk::UP if mods.cmd => nudge_volume(0.05),
            vk::DOWN if mods.cmd => nudge_volume(-0.05),
            0x46 if mods.cmd => focus_search(), // Cmd/Ctrl+F
            0x4F if mods.cmd => add_folder(), // Cmd/Ctrl+O
            0x4E if mods.cmd && mods.shift => crate::sidebar::new_playlist_from_ids(&app::selected_ids()),
            0x4E if mods.cmd => crate::sidebar::new_playlist(), // Cmd/Ctrl+N
            0x51 if mods.cmd => lime_ui::quit(), // Cmd/Ctrl+Q
            _ => return false,
        }
        now_playing_changed();
        true
    }
}

/// Make the main window and its panels (inside `lime_ui::run`).
pub fn build() {
    let s = app::settings();
    skin::set_cur(skin::Kind::from_setting(&s.skin));
    let sk = skin::cur();
    // [x, y, w, h]; the size is in logical pixels here.
    let (w, h) = s.window.map_or((1180.0, 720.0), |r| (r[2].clamp(760, 4000) as f64, r[3].clamp(420, 3000) as f64));
    let win = lime_ui::create_window(WindowDesc { title: "Lime".into(), width: w, height: h, min_width: 760.0, min_height: 420.0, background: sk.bg, custom_frame: true, ..Default::default() });
    lime_ui::set_flat(skin::is_flat());
    let backdrop = lime_ui::add_panel(win, Rc::new(RefCell::new(Backdrop)));
    let caption = lime_ui::add_panel(win, Rc::new(RefCell::new(crate::caption::Caption::new(win))));
    let transport = lime_ui::add_panel(win, Rc::new(RefCell::new(Transport::default())));
    let volume = lime_ui::add_panel(win, Rc::new(RefCell::new(Volume::default())));
    let lcd = lime_ui::add_panel(win, Rc::new(RefCell::new(Lcd::default())));
    let search_st = Rc::new(RefCell::new(Search::default()));
    let search = lime_ui::add_panel(win, search_st.clone());
    let sidebar_st = list::new_state(Kind::Sidebar);
    let sidebar = lime_ui::add_panel(win, Rc::new(RefCell::new(ListPanel { st: sidebar_st.clone() })));
    let songs_st = list::new_state(Kind::Songs);
    let songs = lime_ui::add_panel(win, Rc::new(RefCell::new(ListPanel { st: songs_st.clone() })));
    let status = lime_ui::add_panel(win, Rc::new(RefCell::new(Status::default())));
    crate::art::init();
    let art = lime_ui::add_panel(win, Rc::new(RefCell::new(crate::art::ArtPanel)));
    let flow = lime_ui::add_panel(win, Rc::new(RefCell::new(crate::flow::FlowPanel)));
    crate::flow::init(flow);
    let grid = lime_ui::add_panel(win, Rc::new(RefCell::new(crate::grid::GridPanel)));
    lime_ui::show(grid, false);
    crate::grid::init(grid);
    let slsk = crate::slsk::create(win);
    let missing = crate::missing_view::create(win);
    let ticker = lime_ui::add_panel(win, Rc::new(RefCell::new(Ticker)));
    lime_ui::show(ticker, false);
    crate::toast::create(win);
    // Top of the stack: inline renaming, then the menu layer.
    let rename = lime_ui::add_panel(win, Rc::new(RefCell::new(crate::rename::RenameField)));
    crate::rename::set_panel(rename);
    let layer = lime_ui::add_panel(win, Rc::new(RefCell::new(crate::popup::Layer)));
    crate::popup::set_layer(layer);
    sidebar_st.borrow_mut().id = Some(sidebar);
    songs_st.borrow_mut().id = Some(songs);
    UI.with(|u| *u.borrow_mut() = Some(Ui { win, backdrop, caption, transport, volume, lcd, search, search_st, sidebar, sidebar_st, songs, songs_st, status, ticker, layer, rename, art, flow, grid, slsk, missing }));
    lime_ui::set_handler(win, Rc::new(RefCell::new(Main)));
    #[cfg(target_os = "macos")]
    crate::menu::install();
    lime_ui::set_timer(ticker, TIMER_POLL, 100);
    if crate::arg_value("--script").is_some_and(|f| crate::script::load(&f)) {
        lime_ui::set_timer(ticker, TIMER_SCRIPT, 60);
    }
    if crate::arg_value("--context").is_some() {
        lime_ui::set_timer(ticker, TIMER_CONTEXT, 400);
    }
    if let Some(secs) = crate::arg_value("--quit-after").and_then(|v| v.parse::<f32>().ok()) {
        lime_ui::set_timer(ticker, TIMER_QUIT, (secs * 1000.0) as u32);
    }
    app::start();
    crate::importer::start();
    crate::media::init();
    lime_ui::set_focus(songs);
    // Debug: --slsk NAME runs a Soulseek debug step (slsk::debug).
    for (i, a) in std::env::args().enumerate() {
        if a == "--slsk" {
            if let Some(n) = std::env::args().nth(i + 1) {
                crate::slsk::debug(&n);
            }
        }
    }
    if crate::arg_value("--missing").is_some() || std::env::args().any(|a| a == "--missing") {
        app::set_source(Source::Missing);
    }
    // Debug: --menu ID runs a menu command (through the same message path).
    if let (Some(id), Some(p)) = (crate::arg_value("--menu"), lime_ui::proxy()) {
        p.post(Box::new(Msg::Menu(id)));
    }
    // Debug: --sync PATH opens the sync dialog for an iPod root or folder.
    if let Some(p) = crate::arg_value("--sync") {
        crate::dlg::sync::open_path(std::path::Path::new(&p));
    }
    // Debug: --mini opens the mini player at start-up.
    if crate::arg_value("--mini").is_some() || std::env::args().any(|a| a == "--mini") {
        crate::mini::toggle();
    }
    // Debug: --search TEXT types into the search field.
    if let Some(q) = crate::arg_value("--search") {
        UI.with(|u| {
            if let Some(u) = u.borrow().as_ref() {
                u.search_st.borrow_mut().edit.set_text(&q);
            }
        });
        app::set_search(q);
    }
}

/// Remember the window size for next time (logical pixels; saved with
/// the settings on quit).
fn remember_size(w: i32, h: i32) {
    let scale = lime_ui::scale();
    if w > 0 && h > 0 {
        app::update_settings(|s| {
            let r = s.window.unwrap_or_default();
            s.window = Some([r[0], r[1], (w as f64 / scale).round() as i32, (h as f64 / scale).round() as i32]);
        });
    }
}
