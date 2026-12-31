//! The sidebar: LIBRARY (Recent, Music, Queue, Missing), NETWORK (Soulseek)
//! and PLAYLISTS (with folders), the same rows and icons as the Win32 build,
//! with the status dots and badges of `crate::status`. CD drives join with
//! CD import.

use crate::app::{self, Source};
use crate::popup::{self, Item};
use crate::skin::{self, COLORREF};
use crate::ui;
use lime_db::{PlaylistKind, PlaylistNode};
use lime_ui::{dt, px, Canvas, Fill, FontId, Rect};
use std::cell::RefCell;

#[derive(Clone, Debug, PartialEq)]
pub enum SideKind {
    Section,
    Source(Source),
}

#[derive(Clone, Debug)]
pub struct SideRow {
    pub label: String,
    pub kind: SideKind,
    pub icon: u8,
    pub depth: u8,
    /// Folder: Some(expanded).
    pub folder: Option<bool>,
    pub pl_kind: Option<PlaylistKind>,
    /// A built-in list (cannot be renamed or deleted).
    pub builtin: bool,
}

thread_local! {
    static ROWS: RefCell<Vec<SideRow>> = const { RefCell::new(Vec::new()) };
}

fn section(label: &str) -> SideRow {
    SideRow { label: label.into(), kind: SideKind::Section, icon: 0, depth: 0, folder: None, pl_kind: None, builtin: false }
}

fn item(label: String, src: Source, icon: u8) -> SideRow {
    SideRow { label, kind: SideKind::Source(src), icon, depth: 0, folder: None, pl_kind: None, builtin: false }
}

/// Rebuild the rows from the database and keep the current selection.
pub fn rebuild() {
    let rows = app::with(|a| {
        let tree = a.db.playlist_tree().unwrap_or_default();
        let (mut builtin, user): (Vec<PlaylistNode>, Vec<PlaylistNode>) = tree.into_iter().partition(|n| n.playlist.builtin.is_some());
        // "Recent" at the top of LIBRARY is the built-in Recently Added list.
        let recent = builtin.iter().position(|n| n.playlist.builtin.as_deref() == Some("recently_added")).map(|i| builtin.remove(i));
        let mut rows = vec![section("LIBRARY")];
        if let Some(r) = &recent {
            rows.push(SideRow { builtin: true, pl_kind: Some(r.playlist.kind), ..item("Recent".into(), Source::Playlist(r.playlist.id), 9) });
        }
        rows.push(item("Music".into(), Source::Library, 0));
        let queued = a.upnext.len();
        rows.push(item(if queued > 0 { format!("Queue ({queued})") } else { "Queue".into() }, Source::UpNext, 4));
        rows.push(item(crate::missing_view::label(), Source::Missing, 6));
        // NETWORK ▸ Soulseek (padlock badge until the agreement is accepted).
        rows.push(section("NETWORK"));
        rows.push(item(crate::slsk::label(), Source::Soulseek, crate::slsk::side_icon_index()));
        rows.push(section("PLAYLISTS"));
        let expanded = a.settings.expanded.clone();
        fn add(rows: &mut Vec<SideRow>, nodes: &[PlaylistNode], depth: u8, expanded: &[i64]) {
            for n in nodes {
                let p = &n.playlist;
                let icon = match p.kind {
                    PlaylistKind::Manual => 2,
                    PlaylistKind::Smart => 1,
                    PlaylistKind::Folder => 3,
                };
                let open = expanded.contains(&p.id);
                rows.push(SideRow {
                    label: p.name.clone(),
                    kind: SideKind::Source(Source::Playlist(p.id)),
                    icon,
                    depth,
                    folder: (p.kind == PlaylistKind::Folder).then_some(open),
                    pl_kind: Some(p.kind),
                    builtin: p.builtin.is_some(),
                });
                if p.kind == PlaylistKind::Folder && open {
                    add(rows, &n.children, depth + 1, expanded);
                }
            }
        }
        add(&mut rows, &builtin, 0, &expanded);
        add(&mut rows, &user, 0, &expanded);
        rows
    })
    .unwrap_or_default();
    let n = rows.len();
    ROWS.with(|r| *r.borrow_mut() = rows);
    crate::status::rebuild();
    ui::sidebar_set_count(n);
    select_source(&app::source());
}

/// The source of every row (None for section headers), for the status
/// indicators.
pub fn sources() -> Vec<Option<Source>> {
    ROWS.with(|r| {
        r.borrow()
            .iter()
            .map(|r| match &r.kind {
                SideKind::Source(s) => Some(s.clone()),
                SideKind::Section => None,
            })
            .collect()
    })
}

pub fn row_height(row: usize) -> i32 {
    let sec = ROWS.with(|r| r.borrow().get(row).map(|r| r.kind == SideKind::Section)).unwrap_or(false);
    if sec {
        px(30.0)
    } else {
        px(22.0)
    }
}

pub fn selectable(row: usize) -> bool {
    ROWS.with(|r| r.borrow().get(row).is_some_and(|r| r.kind != SideKind::Section))
}

pub fn select_source(src: &Source) {
    let row = ROWS.with(|r| r.borrow().iter().position(|r| r.kind == SideKind::Source(src.clone())));
    ui::sidebar_select(row);
}

/// A row was selected: show its source.
pub fn on_select(row: usize) {
    let src = ROWS.with(|r| r.borrow().get(row).and_then(|r| match &r.kind {
        SideKind::Source(s) => Some(s.clone()),
        SideKind::Section => None,
    }));
    if let Some(src) = src {
        if src != app::source() {
            app::set_source(src);
        }
    }
}

/// A click on an already selected row: the disclosure triangle opens or
/// closes a folder.
pub fn on_click(row: usize, x: i32) {
    let Some((depth, Some(open), SideKind::Source(Source::Playlist(id)))) = ROWS.with(|r| r.borrow().get(row).map(|r| (r.depth, r.folder, r.kind.clone()))) else {
        return;
    };
    let x0 = depth as i32 * px(14.0);
    if x < x0 + px(18.0) {
        app::update_settings(|s| {
            if open {
                s.expanded.retain(|e| *e != id);
            } else {
                s.expanded.push(id);
            }
        });
        rebuild();
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint_row(c: &mut Canvas, row: usize, rr: &Rect, is_sel: bool, ink: COLORREF, font: FontId, bold: FontId, small_caps: FontId) {
    let Some(r) = ROWS.with(|x| x.borrow().get(row).cloned()) else { return };
    let sk = skin::cur();
    let (y, rh) = (rr.top, rr.height());
    let pad = px(6.0);
    match r.kind {
        SideKind::Section => {
            let sr = Rect::new(px(10.0), y + rh / 3, rr.right - pad, rr.bottom);
            if let Some(sh) = sk.section_shadow {
                let mut shadow = sr.offset(0, 1);
                c.text(&r.label, &mut shadow, sh, small_caps, dt::LEFT | dt::VCENTER | dt::SINGLELINE);
            }
            let mut sr = sr;
            c.text(&r.label, &mut sr, sk.section_text, small_caps, dt::LEFT | dt::VCENTER | dt::SINGLELINE);
        }
        SideKind::Source(_) => {
            let icon_c = if is_sel { sk.sel_text } else { sk.side_icon };
            let x0 = r.depth as i32 * px(14.0);
            if let Some(open) = r.folder {
                let (cx, cy, k) = ((x0 + px(9.0)) as f32, (y + rh / 2) as f32, px(1.0) as f32);
                if open {
                    c.poly(&[(cx - 3.5 * k, cy - 2.0 * k), (cx + 3.5 * k, cy - 2.0 * k), (cx, cy + 2.5 * k)], icon_c);
                } else {
                    c.poly(&[(cx - 2.0 * k, cy - 3.5 * k), (cx - 2.0 * k, cy + 3.5 * k), (cx + 2.5 * k, cy)], icon_c);
                }
            }
            let (icx, icy) = ((x0 + px(24.0)) as f32, (y + rh / 2) as f32);
            match r.icon {
                7 | 8 => crate::slsk::draw_side_icon(c, r.icon, icx, icy, icon_c),
                _ => draw_side_icon(c, r.icon, icx, icy, icon_c),
            }
            // Status dot on the icon, badges / spinner at the right.
            let ind = crate::status::row(row);
            let mut right = rr.right - pad;
            let mut ink = ink;
            if let Some(ind) = &ind {
                crate::status::paint_dot(c, ind, icx, icy);
                right = crate::status::paint_right(c, ind, right, y, rh, is_sel);
                if ind.dim && !is_sel {
                    ink = skin::mix(ink, sk.list_bg, 0.45);
                }
            }
            let mut ir = Rect::new(x0 + px(36.0), y, right, y + rh);
            c.text(&r.label, &mut ir, ink, if is_sel { bold } else { font }, dt::LEFT | dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
        }
    }
}

/// Small source-list icons: note (library), cog (smart playlist), lines
/// (playlist), folder, queue, clock (recent), magnifier.
fn draw_side_icon(g: &mut Canvas, icon: u8, cx: f32, cy: f32, c: COLORREF) {
    let k = px(1.0) as f32;
    let solid = Fill::Solid(c);
    match icon {
        0 => {
            g.ellipse(cx - 6.0 * k, cy + 1.0 * k, 6.0 * k, 4.8 * k, solid, None);
            g.rrect(cx - 1.4 * k, cy - 7.0 * k, 1.6 * k, 10.5 * k, 0.3, solid, None);
            g.poly(&[(cx - 0.2 * k, cy - 7.0 * k), (cx + 4.6 * k, cy - 4.2 * k), (cx + 4.0 * k, cy - 2.0 * k), (cx - 0.2 * k, cy - 4.4 * k)], c);
        }
        1 => {
            // Cog: eight teeth around a ring.
            for t in 0..8 {
                let a = t as f32 * std::f32::consts::PI / 4.0;
                let (s_, c_) = a.sin_cos();
                let (x, y) = (cx + c_ * 5.0 * k, cy + s_ * 5.0 * k);
                g.ellipse(x - 1.6 * k, y - 1.6 * k, 3.2 * k, 3.2 * k, solid, None);
            }
            g.ring(cx - 3.6 * k, cy - 3.6 * k, 7.2 * k, 7.2 * k, 2.4 * k, c);
        }
        2 | 4 => {
            // Lines (playlist); queue adds a small play triangle.
            for i in 0..3 {
                let y = cy - 4.5 * k + i as f32 * 4.0 * k;
                g.rrect(cx - 6.0 * k, y, 12.0 * k, 2.0 * k, 0.5, solid, None);
            }
            if icon == 4 {
                g.poly(&[(cx + 2.0 * k, cy + 2.0 * k), (cx + 2.0 * k, cy + 8.0 * k), (cx + 7.0 * k, cy + 5.0 * k)], c);
            }
        }
        3 => {
            g.rrect(cx - 7.0 * k, cy - 5.0 * k, 6.0 * k, 3.0 * k, 1.0, solid, None);
            g.rrect(cx - 7.0 * k, cy - 3.5 * k, 14.0 * k, 9.5 * k, 1.5, solid, None);
        }
        6 => {
            // Missing tracks: a tracklist with a hollow (absent) middle row.
            g.rrect(cx - 6.0 * k, cy - 4.5 * k, 12.0 * k, 2.0 * k, 0.5, solid, None);
            g.rrect_line(cx - 6.0 * k, cy - 1.5 * k, 12.0 * k, 3.0 * k, 0.8 * k, lime_ui::argb(c), 1.0 * k);
            g.rrect(cx - 6.0 * k, cy + 3.5 * k, 12.0 * k, 2.0 * k, 0.5, solid, None);
        }
        9 => {
            // Recent: a clock face with two hands.
            g.ring(cx - 6.0 * k, cy - 6.0 * k, 12.0 * k, 12.0 * k, 1.8 * k, c);
            g.line(cx, cy, cx, cy - 3.8 * k, 1.6 * k, c);
            g.line(cx, cy, cx + 3.0 * k, cy + 1.2 * k, 1.6 * k, c);
        }
        _ => {
            g.ring(cx - 5.0 * k, cy - 5.0 * k, 7.5 * k, 7.5 * k, 1.8 * k, c);
            g.line(cx + 1.5 * k, cy + 1.5 * k, cx + 5.5 * k, cy + 5.5 * k, 2.2 * k, c);
        }
    }
}

// ------------------------------------------------------------- editing ---

fn row(r: usize) -> Option<SideRow> {
    ROWS.with(|x| x.borrow().get(r).cloned())
}

/// The normal playlist on sidebar row `r` (a drop target), if any.
pub fn manual_playlist_at(r: usize) -> Option<i64> {
    match row(r)? {
        SideRow { kind: SideKind::Source(Source::Playlist(id)), pl_kind: Some(PlaylistKind::Manual), builtin: false, .. } => Some(id),
        _ => None,
    }
}

fn selected_row() -> Option<SideRow> {
    row(ui::sidebar_selected()?)
}

fn row_of(src: &Source) -> Option<usize> {
    ROWS.with(|r| r.borrow().iter().position(|r| r.kind == SideKind::Source(src.clone())))
}

/// Folder a "New …" command creates into: the selected folder, or the
/// parent of the selected playlist.
fn target_parent() -> Option<i64> {
    let sr = selected_row()?;
    let SideKind::Source(Source::Playlist(id)) = sr.kind else { return None };
    if sr.builtin {
        return None;
    }
    if sr.folder.is_some() {
        return Some(id);
    }
    app::with(|a| a.db.playlist(id).ok().flatten().and_then(|p| p.parent_id)).flatten()
}

fn message(text: &str) {
    lime_ui::sys::message_box(ui::win(), text, true);
}

/// Show a new playlist / folder, select it and start naming it.
fn after_create(id: i64, parent: Option<i64>) {
    if let Some(p) = parent {
        app::update_settings(|s| {
            if !s.expanded.contains(&p) {
                s.expanded.push(p);
            }
        });
    }
    rebuild();
    app::set_source(Source::Playlist(id));
    rename(id);
}

/// A smart playlist was created (named in its editor): show it.
pub fn after_create_smart(id: i64, parent: Option<i64>) {
    if let Some(p) = parent {
        app::update_settings(|s| {
            if !s.expanded.contains(&p) {
                s.expanded.push(p);
            }
        });
    }
    rebuild();
    app::set_source(Source::Playlist(id));
}

pub fn new_smart_playlist() {
    crate::dlg::smart::create(target_parent());
}

/// Edit the selected smart playlist's rules.
pub fn edit_smart_selected() {
    let Some(sr) = selected_row() else { return };
    if let (SideKind::Source(Source::Playlist(id)), Some(PlaylistKind::Smart)) = (sr.kind, sr.pl_kind) {
        crate::dlg::smart::edit(id);
    }
}

pub fn new_playlist() {
    let parent = target_parent();
    match app::with(|a| a.db.create_playlist("untitled playlist", parent)) {
        Some(Ok(id)) => after_create(id, parent),
        Some(Err(e)) => message(&format!("Could not create the playlist:\n{e}")),
        None => {}
    }
}

pub fn new_folder() {
    let parent = target_parent();
    match app::with(|a| a.db.create_folder("untitled folder", parent)) {
        Some(Ok(id)) => {
            app::update_settings(|s| s.expanded.push(id));
            after_create(id, parent)
        }
        Some(Err(e)) => message(&format!("Could not create the folder:\n{e}")),
        None => {}
    }
}

/// Default name for a playlist made from tracks: common album / artist.
fn suggest_name(ids: &[i64]) -> String {
    app::with(|a| {
        let rows = app::rows_chunked(&a.db, &ids[..ids.len().min(500)]);
        let first = rows.first()?;
        if rows.iter().all(|r| r.album == first.album) && !first.album.is_empty() {
            Some(first.album.clone())
        } else if rows.iter().all(|r| r.artist == first.artist) && !first.artist.is_empty() {
            Some(first.artist.clone())
        } else {
            None
        }
    })
    .flatten()
    .unwrap_or_else(|| "untitled playlist".into())
}

/// New playlist holding `ids`, then name it.
pub fn new_playlist_from_ids(ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    let name = suggest_name(ids);
    let parent = target_parent();
    let res = app::with(|a| {
        let id = a.db.create_playlist(&name, parent)?;
        a.db.playlist_add(id, ids, None)?;
        Ok::<_, lime_db::Error>(id)
    });
    match res {
        Some(Ok(id)) => after_create(id, parent),
        Some(Err(e)) => message(&format!("Could not create the playlist:\n{e}")),
        None => {}
    }
}

/// Start renaming playlist `id` in place.
pub fn rename(id: i64) {
    let Some(r) = row_of(&Source::Playlist(id)) else { return };
    let Some(sr) = row(r) else { return };
    if sr.builtin {
        return;
    }
    let Some(rr) = ui::sidebar_row_rect(r) else { return };
    let x0 = rr.left + sr.depth as i32 * px(14.0) + px(32.0);
    let field = Rect::new(x0, rr.top + px(1.0), rr.right - px(6.0), rr.bottom - px(1.0));
    crate::rename::start(field, &sr.label, move |name| {
        if let Some(Err(e)) = app::with(|a| a.db.rename_playlist(id, &name)) {
            message(&format!("Could not rename:\n{e}"));
        }
        rebuild();
    });
}

pub fn rename_selected() {
    if let Some(SideRow { kind: SideKind::Source(Source::Playlist(id)), .. }) = selected_row() {
        rename(id);
    }
}

pub fn delete_selected() {
    let Some(sr) = selected_row() else { return };
    let SideKind::Source(Source::Playlist(id)) = sr.kind else { return };
    if sr.builtin {
        return;
    }
    let what = if sr.folder.is_some() { "folder and everything in it" } else { "playlist" };
    if !lime_ui::sys::confirm(ui::win(), &format!("Delete the {what} \u{201C}{}\u{201D}?\n\nThe songs stay in your library.", sr.label)) {
        return;
    }
    if let Some(Err(e)) = app::with(|a| a.db.delete_playlist(id)) {
        message(&format!("Could not delete:\n{e}"));
    }
    app::update_settings(|s| s.expanded.retain(|x| *x != id));
    if app::source() == Source::Playlist(id) {
        app::set_source(Source::Library);
    }
    rebuild();
}

/// The sidebar's context menu at (x, y) in window pixels.
pub fn context_menu(x: i32, y: i32) {
    let sr = selected_row();
    let mut items = Vec::new();
    if let Some(sr) = &sr {
        match &sr.kind {
            SideKind::Source(Source::Playlist(_)) => {
                if sr.folder.is_none() {
                    items.push(Item::new("Play", || app::play_view_from(0)));
                }
                if sr.pl_kind == Some(PlaylistKind::Smart) {
                    items.push(Item::new("Edit Smart Playlist\u{2026}", edit_smart_selected));
                }
                if !sr.builtin {
                    let key = if cfg!(target_os = "macos") { "\u{21A9}" } else { "F2" };
                    items.push(Item::new("Rename", rename_selected).accel(key));
                    items.push(Item::new("Delete\u{2026}", delete_selected).accel(if cfg!(target_os = "macos") { "\u{232B}" } else { "Del" }));
                }
                items.push(Item::sep());
            }
            SideKind::Source(Source::UpNext) => {
                items.push(Item::new("Play", || app::play_view_from(0)));
                items.push(Item::new("Clear Queue", app::up_next_clear));
                items.push(Item::sep());
            }
            SideKind::Source(Source::Library) => {
                items.push(Item::new("Play", || app::play_view_from(0)));
                items.push(Item::sep());
            }
            SideKind::Source(Source::Missing) => {
                items.push(Item::new("Check Library", || crate::missing_view::check(false)));
                items.push(Item::sep());
            }
            SideKind::Source(Source::Soulseek) => {
                items.push(Item::new("Soulseek Preferences\u{2026}", crate::slsk::open_prefs));
                items.push(Item::sep());
            }
            SideKind::Section => {}
        }
    }
    items.push(Item::new("New Playlist", new_playlist).accel(popup::cmd_key("N")));
    items.push(Item::new("New Smart Playlist\u{2026}", new_smart_playlist));
    items.push(Item::new("New Playlist Folder", new_folder));
    popup::popup(x, y, items);
}

/// Sidebar shortcuts: Return / F2 rename, Delete / Backspace delete.
pub fn on_key(k: u16, mods: lime_ui::Mods) -> bool {
    match k {
        lime_ui::vk::RETURN if cfg!(target_os = "macos") => rename_selected(),
        k if k == lime_ui::vk::F1 + 1 => rename_selected(),
        lime_ui::vk::DELETE | lime_ui::vk::BACK if !mods.cmd => delete_selected(),
        _ => return false,
    }
    true
}
