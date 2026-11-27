//! Source list: LIBRARY (Music, Queue, temporary lists) and PLAYLISTS
//! (built-in smart lists, then the user's playlists and folders from the
//! database tree). Playlist commands (new, rename, delete, edit smart).

use crate::app::{self, Cell, CellStyle, Source};
use crate::dialogs;
use crate::list;
use crate::win::{self, px, ui, w};
use lime_db::{PlaylistKind, PlaylistNode};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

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
    pub builtin: bool,
}

fn section(label: &str) -> SideRow {
    SideRow { label: label.into(), kind: SideKind::Section, icon: 0, depth: 0, folder: None, pl_kind: None, builtin: false }
}

fn item(label: String, src: Source, icon: u8) -> SideRow {
    SideRow { label, kind: SideKind::Source(src), icon, depth: 0, folder: None, pl_kind: None, builtin: false }
}

/// Rebuild the rows from the database and keep the current selection.
pub fn rebuild() {
    let n = app::with(|a| {
        let tree = a.db.playlist_tree().unwrap_or_default();
        let (mut builtin, user): (Vec<PlaylistNode>, Vec<PlaylistNode>) = tree.into_iter().partition(|n| n.playlist.builtin.is_some());
        // "Recent" at the top of LIBRARY is the built-in Recently Added list
        // (moved out of PLAYLISTS so it isn't listed twice).
        let recent = builtin.iter().position(|n| n.playlist.builtin.as_deref() == Some("recently_added")).map(|i| builtin.remove(i));
        let mut rows = vec![section("LIBRARY")];
        if let Some(r) = &recent {
            rows.push(SideRow { builtin: true, pl_kind: Some(r.playlist.kind), ..item("Recent".into(), Source::Playlist(r.playlist.id), 9) });
        }
        rows.push(item("Music".into(), Source::Library, 0));
        // status: the count shows as a badge (see crate::status).
        rows.push(item("Queue".into(), Source::UpNext, 4));
        rows.push(item(crate::missing_view::label(), Source::Missing, 6));
        for (i, (name, _)) in a.temps.iter().enumerate() {
            rows.push(item(name.clone(), Source::Temp(i), 5));
        }
        // ripview: DEVICES ▸ optical drives (album name when known).
        let devs = crate::ripview::devices();
        if !devs.is_empty() {
            rows.push(section("DEVICES"));
            for (label, src, icon) in devs {
                rows.push(item(label, src, icon));
            }
        }
        // slsk: NETWORK ▸ Soulseek (padlock badge until the agreement is accepted).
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
        a.side = rows;
        a.side.len()
    })
    .unwrap_or(0);
    crate::status::rebuild(); // status: indicators for the new rows
    let side = ui(|u| u.sidebar);
    list::set_count(side, n, true);
    select_source(&app::source());
}

/// Labels only (e.g. queue count) — cheap enough to rebuild.
pub fn refresh() {
    rebuild();
}

pub fn select_source(src: &Source) {
    let row = app::with(|a| a.side.iter().position(|r| r.kind == SideKind::Source(src.clone()))).flatten();
    list::select(ui(|u| u.sidebar), row);
}

pub fn row_height(row: usize) -> i32 {
    let sec = app::with(|a| a.side.get(row).map(|r| r.kind == SideKind::Section)).flatten().unwrap_or(false);
    if sec { px(30.0) } else { px(22.0) }
}

pub fn selectable(row: usize) -> bool {
    app::with(|a| a.side.get(row).is_some_and(|r| r.kind != SideKind::Section)).unwrap_or(false)
}

pub fn cell(row: usize) -> Cell {
    app::with(|a| {
        let Some(r) = a.side.get(row) else { return Cell::empty() };
        match r.kind {
            SideKind::Section => Cell::new(r.label.clone(), CellStyle::Section),
            SideKind::Source(_) => {
                let mut c = Cell::new(r.label.clone(), CellStyle::Icon(r.icon));
                c.indent = r.depth;
                c.disclosure = r.folder;
                c
            }
        }
    })
    .unwrap_or_else(Cell::empty)
}

fn row(r: usize) -> Option<SideRow> {
    app::with(|a| a.side.get(r).cloned()).flatten()
}

pub fn on_select(r: usize) {
    if let Some(SideRow { kind: SideKind::Source(src), .. }) = row(r) {
        if src != app::source() {
            app::set_source(src);
        }
    }
}

pub fn on_activate(r: usize) {
    let Some(sr) = row(r) else { return };
    if let (Some(_), SideKind::Source(Source::Playlist(id))) = (sr.folder, &sr.kind) {
        toggle_folder(*id);
        return;
    }
    on_select(r);
    app::play_view_from(0);
}

pub fn on_click(r: usize, x: i32) -> bool {
    let Some(sr) = row(r) else { return false };
    if let (Some(_), SideKind::Source(Source::Playlist(id))) = (sr.folder, &sr.kind) {
        let x0 = sr.depth as i32 * px(14.0);
        if x >= x0 && x < x0 + px(16.0) {
            toggle_folder(*id);
            return true;
        }
    }
    false
}

fn toggle_folder(id: i64) {
    app::with(|a| {
        let e = &mut a.settings.expanded;
        if let Some(i) = e.iter().position(|x| *x == id) {
            e.remove(i);
        } else {
            e.push(id);
        }
    });
    rebuild();
}

/// Manual playlist under a sidebar row (drop target), if any.
pub fn manual_playlist_at(r: usize) -> Option<i64> {
    match row(r)? {
        SideRow { kind: SideKind::Source(Source::Playlist(id)), pl_kind: Some(PlaylistKind::Manual), .. } => Some(id),
        _ => None,
    }
}

/// Folder a "New …" command should create into: the selected folder, or the
/// parent of the selected playlist.
fn target_parent() -> Option<i64> {
    let side = ui(|u| u.sidebar);
    let r = list::selected(side)?;
    let sr = row(r)?;
    let SideKind::Source(Source::Playlist(id)) = sr.kind else { return None };
    if sr.builtin {
        return None;
    }
    if sr.folder.is_some() {
        return Some(id);
    }
    app::with(|a| a.db.playlist(id).ok().flatten().and_then(|p| p.parent_id)).flatten()
}

fn after_create(id: i64, parent: Option<i64>) {
    if let Some(p) = parent {
        app::with(|a| {
            if !a.settings.expanded.contains(&p) {
                a.settings.expanded.push(p);
            }
        });
    }
    rebuild();
    app::set_source(Source::Playlist(id));
}

pub fn new_playlist() {
    let Some(name) = dialogs::prompt::ask("New Playlist", "Name:", "untitled playlist") else { return };
    let parent = target_parent();
    match app::with(|a| a.db.create_playlist(&name, parent)) {
        Some(Ok(id)) => after_create(id, parent),
        Some(Err(e)) => win::message_box(&format!("Could not create the playlist:\n{e}")),
        None => {}
    }
}

pub fn new_folder() {
    let Some(name) = dialogs::prompt::ask("New Playlist Folder", "Name:", "untitled folder") else { return };
    let parent = target_parent();
    match app::with(|a| a.db.create_folder(&name, parent)) {
        Some(Ok(id)) => {
            app::with(|a| a.settings.expanded.push(id));
            after_create(id, parent)
        }
        Some(Err(e)) => win::message_box(&format!("Could not create the folder:\n{e}")),
        None => {}
    }
}

pub fn new_smart_playlist() {
    let parent = target_parent();
    if let Some(id) = dialogs::smart::create_playlist(parent) {
        after_create(id, parent);
    }
}

/// Default name for a playlist made from tracks: common artist/album.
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

pub fn new_playlist_from_selection() {
    new_playlist_from_ids(&app::selected_ids());
}

/// New playlist holding `ids` (song list or album grid selection).
pub fn new_playlist_from_ids(ids: &[i64]) {
    let ids = ids.to_vec();
    if ids.is_empty() {
        win::message_box("Select some songs first.");
        return;
    }
    let Some(name) = dialogs::prompt::ask("New Playlist from Selection", "Name:", &suggest_name(&ids)) else { return };
    let parent = target_parent();
    let res = app::with(|a| {
        let id = a.db.create_playlist(&name, parent)?;
        a.db.playlist_add(id, &ids, None)?;
        Ok::<_, lime_db::Error>(id)
    });
    match res {
        Some(Ok(id)) => after_create(id, parent),
        Some(Err(e)) => win::message_box(&format!("Could not create the playlist:\n{e}")),
        None => {}
    }
}

fn selected_row() -> Option<SideRow> {
    row(list::selected(ui(|u| u.sidebar))?)
}

pub fn rename_selected() {
    let Some(sr) = selected_row() else { return };
    let SideKind::Source(Source::Playlist(id)) = sr.kind else { return };
    let Some(name) = dialogs::prompt::ask("Rename", "Name:", &sr.label) else { return };
    if let Some(Err(e)) = app::with(|a| a.db.rename_playlist(id, &name)) {
        win::message_box(&format!("Could not rename:\n{e}"));
    }
    rebuild();
}

pub fn delete_selected() {
    let Some(sr) = selected_row() else { return };
    match sr.kind {
        SideKind::Source(Source::Playlist(id)) => {
            let what = if sr.folder.is_some() { "folder and everything in it" } else { "playlist" };
            if !win::confirm(&format!("Delete the {what} \"{}\"?\n\nThe songs stay in your library.", sr.label)) {
                return;
            }
            if let Some(Err(e)) = app::with(|a| a.db.delete_playlist(id)) {
                win::message_box(&format!("Could not delete:\n{e}"));
            }
            app::with(|a| a.settings.expanded.retain(|x| *x != id));
            rebuild();
            if app::source() == Source::Playlist(id) {
                app::set_source(Source::Library);
            }
        }
        SideKind::Source(Source::Temp(i)) => close_temp(i),
        _ => {}
    }
}

pub fn close_temp(i: usize) {
    app::with(|a| {
        if i < a.temps.len() {
            a.temps.remove(i);
        }
    });
    let cur = app::source();
    let next = match cur {
        Source::Temp(j) if j == i => Some(Source::Library),
        Source::Temp(j) if j > i => Some(Source::Temp(j - 1)),
        _ => None,
    };
    if let Some(n) = next {
        app::with(|a| a.source = n.clone());
        rebuild();
        app::set_source(n);
    } else {
        rebuild();
    }
}

/// Show a temporary list (duplicates, dead tracks) and select it.
pub fn show_temp(name: &str, ids: Vec<i64>) {
    let i = app::with(|a| {
        if let Some(i) = a.temps.iter().position(|t| t.0 == name) {
            a.temps[i].1 = ids;
            i
        } else {
            a.temps.push((name.into(), ids));
            a.temps.len() - 1
        }
    })
    .unwrap_or(0);
    rebuild();
    app::set_source(Source::Temp(i));
}

pub fn edit_smart_selected() {
    let Some(sr) = selected_row() else { return };
    if let (SideKind::Source(Source::Playlist(id)), Some(PlaylistKind::Smart)) = (sr.kind, sr.pl_kind) {
        if dialogs::smart::edit_playlist(id) {
            rebuild();
            app::reload_view(false);
        }
    }
}

const C_PLAY: usize = 1;
const C_RENAME: usize = 2;
const C_DELETE: usize = 3;
const C_EDIT_SMART: usize = 4;
const C_NEW: usize = 5;
const C_NEW_SMART: usize = 6;
const C_NEW_FOLDER: usize = 7;
const C_CLEAR_UPNEXT: usize = 8;
const C_CLOSE: usize = 9;
const C_CHECK_MISSING: usize = 10;
const C_SLSK_PREFS: usize = 11; // slsk:
const C_DEV_EJECT: usize = 12; // ripview:

pub fn context_menu(x: i32, y: i32) {
    let sr = selected_row();
    let main = ui(|u| u.main);
    unsafe {
        let m = CreatePopupMenu();
        let add = |id: usize, t: &str| {
            let s = w(t);
            AppendMenuW(m, MF_STRING, id, s.as_ptr());
        };
        let sep = || {
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        };
        if let Some(sr) = &sr {
            match &sr.kind {
                SideKind::Source(Source::Playlist(_)) => {
                    if sr.folder.is_none() {
                        add(C_PLAY, "&Play");
                    }
                    if sr.pl_kind == Some(PlaylistKind::Smart) {
                        add(C_EDIT_SMART, "&Edit Smart Playlist…");
                    }
                    if !sr.builtin {
                        add(C_RENAME, "&Rename…\tF2");
                        add(C_DELETE, "&Delete\tDel");
                    }
                    sep();
                }
                SideKind::Source(Source::UpNext) => {
                    add(C_PLAY, "&Play");
                    add(C_CLEAR_UPNEXT, "&Clear Queue");
                    sep();
                }
                SideKind::Source(Source::Temp(_)) => {
                    add(C_CLOSE, "&Close List");
                    sep();
                }
                SideKind::Source(Source::Library) => {
                    add(C_PLAY, "&Play");
                    sep();
                }
                SideKind::Source(Source::Missing) => {
                    add(C_CHECK_MISSING, "&Check Library");
                    sep();
                }
                SideKind::Source(Source::Soulseek) => {
                    add(C_SLSK_PREFS, "Soulseek &Preferences\u{2026}"); // slsk:
                    sep();
                }
                SideKind::Source(Source::Device(_)) => {
                    add(C_DEV_EJECT, "&Eject"); // ripview:
                    sep();
                }
                SideKind::Section => {}
            }
        }
        add(C_NEW, "New Play&list…");
        add(C_NEW_SMART, "New &Smart Playlist…");
        add(C_NEW_FOLDER, "New Playlist &Folder…");
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, 0, main, std::ptr::null()) as usize;
        DestroyMenu(m);
        match cmd {
            C_PLAY => app::play_view_from(0),
            C_RENAME => rename_selected(),
            C_DELETE => delete_selected(),
            C_EDIT_SMART => edit_smart_selected(),
            C_NEW => new_playlist(),
            C_NEW_SMART => new_smart_playlist(),
            C_NEW_FOLDER => new_folder(),
            C_CHECK_MISSING => crate::missing_view::check(false),
            C_SLSK_PREFS => crate::slsk::open_prefs(), // slsk:
            C_DEV_EJECT => {
                if let Some(SideRow { kind: SideKind::Source(Source::Device(id)), .. }) = &sr {
                    crate::ripview::eject_id(id); // ripview:
                }
            }
            C_CLEAR_UPNEXT => {
                app::up_next_clear();
                rebuild();
            }
            C_CLOSE => {
                if let Some(SideRow { kind: SideKind::Source(Source::Temp(i)), .. }) = sr {
                    close_temp(i);
                }
            }
            _ => {}
        }
    }
}

pub fn on_key(vk: u16) -> bool {
    match vk {
        0x71 /* F2 */ => {
            rename_selected();
            true
        }
        0x2E /* Delete */ => {
            delete_selected();
            true
        }
        _ => false,
    }
}
