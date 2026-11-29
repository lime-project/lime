//! Song-list actions: context menu, ratings, keyboard shortcuts, drag and
//! drop (to sidebar playlists, and reordering inside a manual playlist),
//! the column chooser, Show in Explorer, remove/delete. The album grid's
//! tracklist (Gatefold panel) shares all of it through the `*_ids` /
//! `grid` variants: the same menu, ratings, shortcuts and drops.

use crate::app::{self, Source};
use crate::columns::{Col, CHOOSABLE};
use crate::list;
use crate::sidebar;
use crate::win::{self, ui, w};
use lime_db::PlaylistKind;
use std::ptr::null;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Set the star rating (0..5) of tracks.
pub fn set_rating(ids: &[i64], stars: u8) {
    app::with(|a| {
        for id in ids {
            let _ = a.db.set_rating(*id, stars.min(5) * 20);
            a.cache.remove(id);
        }
    });
    list::refresh(ui(|u| u.songs));
    crate::grid::tracks_changed();
}

/// Manual playlist currently shown (for remove / reorder).
fn manual_source() -> Option<i64> {
    match app::source() {
        Source::Playlist(id) => app::with(|a| a.db.playlist(id).ok().flatten().filter(|p| p.kind == PlaylistKind::Manual).map(|p| p.id)).flatten(),
        _ => None,
    }
}

/// Rows are playlist positions only in natural order without a search.
fn natural_order() -> bool {
    app::with(|a| a.sort.is_none() && a.search.trim().is_empty()).unwrap_or(false)
}

pub fn remove_from_playlist() {
    let Some(pl) = manual_source() else { return };
    let rows = list::selection(ui(|u| u.songs));
    if rows.is_empty() {
        return;
    }
    let natural = natural_order();
    let ids = app::selected_ids();
    app::with(|a| {
        if natural {
            let _ = a.db.playlist_remove_at(pl, &rows);
        } else {
            let _ = a.db.playlist_remove_tracks(pl, &ids);
        }
    });
    app::reload_view(true);
    list::select_rows(ui(|u| u.songs), &[]);
}

pub fn delete_from_library() {
    delete_ids(&app::selected_ids());
}

/// Remove tracks from the library (after confirming).
pub fn delete_ids(ids: &[i64]) {
    let ids = ids.to_vec();
    if ids.is_empty() {
        return;
    }
    let msg = if ids.len() == 1 {
        "Remove the selected song from your library?\n\nThe file is not deleted; it may come back on the next scan if it is still in a library folder.".to_string()
    } else {
        format!("Remove the {} selected songs from your library?\n\nThe files are not deleted; they may come back on the next scan if they are still in a library folder.", ids.len())
    };
    if !win::confirm(&msg) {
        return;
    }
    if let Some(Err(e)) = app::with(|a| a.db.delete_tracks(&ids)) {
        win::message_box(&format!("Could not remove:\n{e}"));
    }
    app::with(|a| {
        let gone: std::collections::HashSet<i64> = ids.iter().copied().collect();
        for t in a.temps.iter_mut() {
            t.1.retain(|i| !gone.contains(i));
        }
    });
    crate::browser::reload_panes();
    app::reload_view(true);
    list::select_rows(ui(|u| u.songs), &[]);
    crate::grid::reload();
}

pub fn show_in_explorer_id(id: i64) {
    let Some(path) = app::with(|a| a.db.path_of(id).ok().flatten()).flatten() else { return };
    reveal_in_explorer(std::path::PathBuf::from(path.replace('/', "\\")));
}

/// Open an Explorer window on the file's folder with the file selected.
/// Uses the shell API (handles spaces, commas, non-ASCII and long paths,
/// which `explorer /select,` with Rust's argument quoting does not). Falls
/// back to opening the folder if the file itself is gone.
pub fn reveal_in_explorer(path: std::path::PathBuf) {
    std::thread::spawn(move || unsafe {
        use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
        let wide = |p: &std::path::Path| -> Vec<u16> {
            use std::os::windows::ffi::OsStrExt;
            p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
        };
        let hr_init = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let target = if path.exists() { path.clone() } else { path.parent().map(|p| p.to_path_buf()).unwrap_or_default() };
        let w = wide(&target);
        let pidl = ILCreateFromPathW(w.as_ptr());
        let mut ok = false;
        if !pidl.is_null() {
            ok = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0) >= 0;
            ILFree(pidl);
        }
        if !ok {
            // Last resort: open the folder.
            if let Some(dir) = target.parent().or(Some(target.as_path())) {
                let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
            }
        }
        if hr_init >= 0 {
            CoUninitialize();
        }
    });
}

/// Open a file with its default app, or a folder in Explorer. `.nfo` goes
/// to Notepad: Windows maps it to System Information, which cannot read a
/// rip's text file.
pub fn open_in_shell(p: &std::path::Path) {
    let nfo = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("nfo"));
    let (file, params) = if nfo && p.is_file() { (w("notepad.exe"), w(&format!("\"{}\"", p.display()))) } else { (w(&p.to_string_lossy()), vec![0u16]) };
    let op = w("open");
    unsafe { windows_sys::Win32::UI::Shell::ShellExecuteW(ui(|u| u.main), op.as_ptr(), file.as_ptr(), params.as_ptr(), null(), SW_SHOWNORMAL) };
}

/// Move the selected rows of a manual playlist up (-1) or down (+1).
pub fn move_selection(delta: i32) {
    let Some(pl) = manual_source() else { return };
    if !natural_order() {
        win::message_box("Sort the playlist by its own order (click the first column header) to rearrange it.");
        return;
    }
    let songs = ui(|u| u.songs);
    let rows = list::selection(songs);
    let (Some(&first), Some(&last)) = (rows.first(), rows.last()) else { return };
    let n = app::with(|a| a.ids.len()).unwrap_or(0);
    let to = if delta < 0 {
        if first == 0 {
            return;
        }
        first - 1
    } else {
        if last + 1 >= n {
            return;
        }
        last + 2
    };
    move_rows(pl, &rows, to);
}

fn move_rows(pl: i64, rows: &[usize], to: usize) {
    if app::with(|a| a.db.playlist_move(pl, rows, to)).is_none() {
        return;
    }
    app::reload_view(true);
    let before = rows.iter().filter(|r| **r < to).count();
    let start = to - before;
    let sel: Vec<usize> = (start..start + rows.len()).collect();
    list::select_rows(ui(|u| u.songs), &sel);
}

// ------------------------------------------------------------- context --

const C_PLAY: usize = 1;
const C_PLAY_NEXT: usize = 2;
const C_ADD_UPNEXT: usize = 3;
const C_INFO: usize = 4;
const C_EXPLORER: usize = 5;
const C_REMOVE_PL: usize = 6;
const C_DELETE: usize = 7;
const C_NEW_PL: usize = 8;
const C_UP: usize = 9;
const C_DOWN: usize = 10;
const C_REMOVE_UPNEXT: usize = 11;
const C_RATING0: usize = 20; // ..=25
const C_PL0: usize = 1000;

pub fn song_menu(x: i32, y: i32) {
    song_menu_for(&app::selected_ids(), x, y, false);
}

/// The song context menu for tracks `ids`: of the song list's selection, or
/// (`grid`) of the album grid's tracklist, where the playlist-only items
/// (move, remove from playlist / queue) do not apply.
pub fn song_menu_for(ids: &[i64], x: i32, y: i32, grid: bool) {
    let ids = ids.to_vec();
    if ids.is_empty() {
        return;
    }
    let src = if grid { Source::Library } else { app::source() };
    let manual = if grid { None } else { manual_source() };
    let playlists: Vec<(usize, lime_db::Playlist)> = app::with(|a| a.db.playlists().unwrap_or_default()).unwrap_or_default();
    let main = ui(|u| u.main);
    unsafe {
        let m = CreatePopupMenu();
        let add = |m: HMENU, id: usize, t: &str| {
            let s = w(t);
            AppendMenuW(m, MF_STRING, id, s.as_ptr());
        };
        let sep = |m: HMENU| {
            AppendMenuW(m, MF_SEPARATOR, 0, null());
        };
        add(m, C_PLAY, "&Play");
        add(m, C_PLAY_NEXT, "Play &Next");
        add(m, C_ADD_UPNEXT, "Add to &Queue");
        sep(m);
        // Add to Playlist ▸
        let plm = CreatePopupMenu();
        add(plm, C_NEW_PL, "&New Playlist from Selection…");
        let manual_lists: Vec<_> = playlists.iter().filter(|(_, p)| p.kind == PlaylistKind::Manual || p.kind == PlaylistKind::Folder).collect();
        if !manual_lists.is_empty() {
            sep(plm);
        }
        for (k, (depth, p)) in manual_lists.iter().enumerate() {
            let label = format!("{}{}", "    ".repeat(*depth), p.name);
            if p.kind == PlaylistKind::Folder {
                let s = w(&label);
                AppendMenuW(plm, MF_STRING | MF_GRAYED, 0, s.as_ptr());
            } else {
                add(plm, C_PL0 + k, &label);
            }
        }
        let t = w("Add to Play&list");
        AppendMenuW(m, MF_POPUP, plm as usize, t.as_ptr());
        // Rating ▸
        let rm = CreatePopupMenu();
        add(rm, C_RATING0, "&None");
        for s in 1..=5 {
            add(rm, C_RATING0 + s, &"\u{2605}".repeat(s));
        }
        let t = w("&Rating");
        AppendMenuW(m, MF_POPUP, rm as usize, t.as_ptr());
        sep(m);
        add(m, C_INFO, "Song &Info\u{2026}\tCtrl+I");
        add(m, C_EXPLORER, "Show in &Explorer");
        sep(m);
        if manual.is_some() {
            add(m, C_UP, "Move &Up\tAlt+Up");
            add(m, C_DOWN, "Move &Down\tAlt+Down");
            add(m, C_REMOVE_PL, "&Remove from Playlist\tDel");
        }
        if src == Source::UpNext {
            add(m, C_REMOVE_UPNEXT, "&Remove from Queue\tDel");
        }
        add(m, C_DELETE, "&Delete from Library…");
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, 0, main, null()) as usize;
        DestroyMenu(m);
        match cmd {
            C_PLAY if grid => crate::grid::play_selection(),
            C_PLAY => {
                if let Some(r) = list::selected(ui(|u| u.songs)) {
                    app::play_view_from(r);
                }
            }
            C_PLAY_NEXT => app::up_next_add(&ids, true),
            C_ADD_UPNEXT => app::up_next_add(&ids, false),
            C_INFO => crate::dialogs::info::open(&ids),
            C_EXPLORER => show_in_explorer_id(ids[0]),
            C_REMOVE_PL => remove_from_playlist(),
            C_REMOVE_UPNEXT => app::up_next_remove_rows(&list::selection(ui(|u| u.songs))),
            C_DELETE => delete_ids(&ids),
            C_NEW_PL => sidebar::new_playlist_from_ids(&ids),
            C_UP => move_selection(-1),
            C_DOWN => move_selection(1),
            c if (C_RATING0..=C_RATING0 + 5).contains(&c) => set_rating(&ids, (c - C_RATING0) as u8),
            c if c >= C_PL0 => {
                if let Some((_, p)) = manual_lists.get(c - C_PL0) {
                    add_to_playlist(p.id, &ids);
                }
            }
            _ => {}
        }
    }
}

pub fn add_to_playlist(pl: i64, ids: &[i64]) {
    if let Some(Err(e)) = app::with(|a| a.db.playlist_add(pl, ids, None)) {
        win::message_box(&format!("Could not add to the playlist:\n{e}"));
        return;
    }
    if app::source() == Source::Playlist(pl) {
        app::reload_view(true);
    }
}

/// Song-list shortcuts; true = handled.
pub fn on_key(vk: u16, ctrl: bool, _shift: bool) -> bool {
    let alt = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x12) < 0 };
    match vk {
        0x2E /* Delete */ if !ctrl => {
            match app::source() {
                Source::UpNext => app::up_next_remove_rows(&list::selection(ui(|u| u.songs))),
                Source::Playlist(_) if manual_source().is_some() => remove_from_playlist(),
                _ => delete_from_library(),
            }
            true
        }
        0x26 /* Up */ if alt => {
            move_selection(-1);
            true
        }
        0x28 /* Down */ if alt => {
            move_selection(1);
            true
        }
        _ => on_key_ids(vk, ctrl, &app::selected_ids()),
    }
}

/// Shortcuts acting on tracks `ids` (song list and album grid): Ctrl+0..5
/// rating, Ctrl+I info, Delete (remove from the library); true = handled.
pub fn on_key_ids(vk: u16, ctrl: bool, ids: &[i64]) -> bool {
    match vk {
        v if ctrl && (b'0' as u16..=b'5' as u16).contains(&v) => {
            set_rating(ids, (v - b'0' as u16) as u8);
            true
        }
        v if ctrl && v == b'I' as u16 => {
            if !ids.is_empty() {
                crate::dialogs::info::open(ids);
            }
            true
        }
        0x2E /* Delete */ => {
            delete_ids(ids);
            true
        }
        _ => false,
    }
}

// --------------------------------------------------------------- columns --

const C_COL0: usize = 100;

pub fn column_menu() {
    let main = ui(|u| u.main);
    unsafe {
        let m = CreatePopupMenu();
        for (i, c) in CHOOSABLE.iter().enumerate() {
            let t = w(c.title());
            let flags = MF_STRING | if app::has_column(*c) { MF_CHECKED } else { MF_UNCHECKED };
            AppendMenuW(m, flags, C_COL0 + i, t.as_ptr());
        }
        let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, main, null()) as usize;
        DestroyMenu(m);
        if let Some(c) = cmd.checked_sub(C_COL0).and_then(|i| CHOOSABLE.get(i)) {
            app::toggle_column(*c);
        }
    }
}

#[allow(dead_code)]
pub fn is_choosable(c: Col) -> bool {
    CHOOSABLE.contains(&c)
}

// ------------------------------------------------------------ drag/drop --

enum Target {
    Playlist(i64, usize),
    Reorder(i64, usize),
    None,
}

fn target_at(src: HWND, x: i32, y: i32) -> Target {
    let (side, songs) = ui(|u| (u.sidebar, u.songs));
    let h = unsafe { WindowFromPoint(windows_sys::Win32::Foundation::POINT { x, y }) };
    if h == side {
        if let Some(r) = list::row_at_screen(side, x, y) {
            if let Some(pl) = sidebar::manual_playlist_at(r) {
                return Target::Playlist(pl, r);
            }
        }
    } else if h == songs && src == songs {
        if let (Some(pl), true) = (manual_source(), natural_order()) {
            let n = app::with(|a| a.ids.len()).unwrap_or(0);
            let r = list::row_at_screen(songs, x, y).unwrap_or(n);
            return Target::Reorder(pl, r);
        }
    }
    Target::None
}

/// Sources of song drags: the song list and the album grid's tracklist.
fn drag_source(src: HWND) -> bool {
    ui(|u| src == u.songs || src == u.grid)
}

pub fn drag_move(src: HWND, x: i32, y: i32) {
    if !drag_source(src) {
        return;
    }
    let side = ui(|u| u.sidebar);
    let t = target_at(src, x, y);
    list::set_drop_row(side, if let Target::Playlist(_, r) = t { Some(r) } else { None });
    unsafe {
        let cur = match t {
            Target::None => IDC_NO,
            _ => IDC_ARROW,
        };
        SetCursor(LoadCursorW(std::ptr::null_mut(), cur));
    }
}

pub fn drag_end(src: HWND, x: i32, y: i32, drop: bool) {
    let side = ui(|u| u.sidebar);
    list::set_drop_row(side, None);
    if !drop || !drag_source(src) {
        return;
    }
    match target_at(src, x, y) {
        Target::Playlist(pl, _) if src == ui(|u| u.grid) => add_to_playlist(pl, &crate::grid::selected_ids()),
        Target::Playlist(pl, _) => add_to_playlist(pl, &app::selected_ids()),
        Target::Reorder(pl, to) => {
            let rows = list::selection(ui(|u| u.songs));
            if !rows.is_empty() {
                move_rows(pl, &rows, to);
            }
        }
        Target::None => {}
    }
}
