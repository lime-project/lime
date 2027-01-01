//! Song actions: the song list's context menu and shortcuts (play next,
//! queue, playlists, rating, Show in Finder, reorder, remove, delete).
//! Ported from the Win32 build's actions.rs.

use crate::app::{self, Source};
use crate::popup::{self, cmd_key, Item};
use crate::sidebar;
use crate::ui;
use lime_db::PlaylistKind;
use lime_ui::{vk, Mods};

/// The playlist being shown, when it is a normal (editable) one.
pub fn manual_source() -> Option<i64> {
    match app::source() {
        Source::Playlist(id) => app::with(|a| a.db.playlist(id).ok().flatten().filter(|p| p.kind == PlaylistKind::Manual).map(|p| p.id)).flatten(),
        _ => None,
    }
}

/// Rows are playlist positions only in natural order without a search.
pub fn natural_order() -> bool {
    app::with(|a| a.sort.is_none() && a.search.trim().is_empty()).unwrap_or(false)
}

fn message(text: &str) {
    lime_ui::sys::message_box(ui::win(), text, false);
}

pub fn remove_from_playlist() {
    let Some(pl) = manual_source() else { return };
    let rows = ui::songs_selection();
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
    ui::songs_select_rows(&[]);
}

pub fn delete_from_library() {
    delete_ids(&app::selected_ids());
}

/// Remove tracks from the library (after confirming). Files stay on disk.
pub fn delete_ids(ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    let msg = if ids.len() == 1 {
        "Remove the selected song from your library?\n\nThe file is not deleted; it may come back on the next scan if it is still in a library folder.".to_string()
    } else {
        format!("Remove the {} selected songs from your library?\n\nThe files are not deleted; they may come back on the next scan if they are still in a library folder.", ids.len())
    };
    if !lime_ui::sys::confirm(ui::win(), &msg) {
        return;
    }
    if let Some(Err(e)) = app::with(|a| a.db.delete_tracks(ids)) {
        message(&format!("Could not remove:\n{e}"));
    }
    app::reload_view(true);
    ui::songs_select_rows(&[]);
}

/// "Show in Finder" / "Show in Folder".
pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Show in Finder"
    } else {
        "Show in Folder"
    }
}

/// Arguments for macOS `open` that show folder `p` and never launch it.
/// Folder names can come from strangers (Soulseek), and `open Album.app`
/// starts a program, so a name with an extension is only revealed (-R).
fn mac_folder_args(p: &std::path::Path) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = Vec::new();
    if p.extension().is_some() {
        a.push("-R".into());
    }
    a.push(p.into());
    a
}

/// Open a folder in Finder (the file manager on Linux).
pub fn open_folder(p: &std::path::Path) -> std::io::Result<std::process::Child> {
    if cfg!(target_os = "macos") {
        std::process::Command::new("open").args(mac_folder_args(p)).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(p).spawn()
    }
}

#[cfg(test)]
mod open_tests {
    #[test]
    fn folders_that_look_like_programs_are_only_revealed() {
        for n in ["Album.app", "Album.APP", "x.prefPane", "x.workflow", "x.pkg"] {
            let p = std::path::Path::new("/tmp/dl").join(n);
            assert_eq!(super::mac_folder_args(&p), vec![std::ffi::OsString::from("-R"), p.into()], "{n}");
        }
        assert_eq!(super::mac_folder_args("/tmp/dl/Album (2020)".as_ref()), vec![std::ffi::OsString::from("/tmp/dl/Album (2020)")]);
    }
}

/// Show the song's file in Finder (the file manager on Linux).
pub fn show_in_finder(id: i64) {
    let Some(path) = app::with(|a| a.db.path_of(id).ok().flatten()).flatten() else { return };
    let p = std::path::PathBuf::from(path);
    if cfg!(target_os = "macos") {
        let r = if p.exists() { std::process::Command::new("open").arg("-R").arg(&p).spawn() } else { open_folder(p.parent().unwrap_or(&p)) };
        if r.is_err() {
            message("Could not open Finder.");
        }
    } else {
        let dir = if p.is_dir() { p.clone() } else { p.parent().map(|d| d.to_path_buf()).unwrap_or(p.clone()) };
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

/// Move the selected rows of a playlist up (-1) or down (+1).
pub fn move_selection(delta: i32) {
    let Some(pl) = manual_source() else { return };
    if !natural_order() {
        message("Sort the playlist by its own order (click the first column header) to rearrange it.");
        return;
    }
    let rows = ui::songs_selection();
    let (Some(&first), Some(&last)) = (rows.first(), rows.last()) else { return };
    let n = app::row_count();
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

/// Move playlist rows `rows` to land before row `to` (natural order).
pub fn move_rows(pl: i64, rows: &[usize], to: usize) {
    if rows.is_empty() || app::with(|a| a.db.playlist_move(pl, rows, to)).is_none() {
        return;
    }
    app::reload_view(true);
    let before = rows.iter().filter(|r| **r < to).count();
    let start = to - before;
    let sel: Vec<usize> = (start..start + rows.len()).collect();
    ui::songs_select_rows(&sel);
}

pub fn add_to_playlist(pl: i64, ids: &[i64]) {
    if let Some(Err(e)) = app::with(|a| a.db.playlist_add(pl, ids, None)) {
        message(&format!("Could not add to the playlist:\n{e}"));
        return;
    }
    if app::source() == Source::Playlist(pl) {
        app::reload_view(true);
    }
}

fn play_selected() {
    if let Some(r) = ui::songs_selected() {
        app::play_view_from(r);
    }
}

/// The song list's context menu at (x, y) in window pixels.
pub fn song_menu(x: i32, y: i32) {
    let ids = app::selected_ids();
    if ids.is_empty() {
        return;
    }
    song_menu_items(ids, x, y, Box::new(play_selected), true);
}

/// The song context menu for `ids` from outside the song list (album
/// grid): `play` runs for "Play"; no list-only items (move, remove).
pub fn song_menu_for(ids: Vec<i64>, x: i32, y: i32, play: Box<dyn Fn()>) {
    if !ids.is_empty() {
        song_menu_items(ids, x, y, play, false);
    }
}

fn song_menu_items(ids: Vec<i64>, x: i32, y: i32, play: Box<dyn Fn()>, list: bool) {
    let src = app::source();
    let manual = manual_source().filter(|_| list);
    let playlists = app::with(|a| a.db.playlists().unwrap_or_default()).unwrap_or_default();
    let mut items = vec![Item::new("Play", play), {
        let ids = ids.clone();
        Item::new("Play Next", move || app::up_next_add(&ids, true))
    }, {
        let ids = ids.clone();
        Item::new("Add to Queue", move || app::up_next_add(&ids, false))
    }];
    items.push(Item::sep());
    // Add to Playlist ▸
    let mut pls = vec![{
        let ids = ids.clone();
        Item::new("New Playlist from Selection", move || sidebar::new_playlist_from_ids(&ids))
    }];
    let lists: Vec<_> = playlists.iter().filter(|(_, p)| matches!(p.kind, PlaylistKind::Manual | PlaylistKind::Folder) && p.builtin.is_none()).collect();
    if !lists.is_empty() {
        pls.push(Item::sep());
    }
    for (depth, p) in lists {
        let label = format!("{}{}", "    ".repeat(*depth), p.name);
        if p.kind == PlaylistKind::Folder {
            pls.push(Item::label(label));
        } else {
            let (pl, ids) = (p.id, ids.clone());
            pls.push(Item::new(label, move || add_to_playlist(pl, &ids)));
        }
    }
    items.push(Item::sub("Add to Playlist", pls));
    // Rating ▸ (checked: the rating all selected songs share).
    let shared = app::with(|a| {
        let rows = app::rows_chunked(&a.db, &ids[..ids.len().min(500)]);
        let first = rows.first().map(|r| ((r.rating as u32 + 10) / 20) as u8);
        first.filter(|f| rows.iter().all(|r| ((r.rating as u32 + 10) / 20) as u8 == *f))
    })
    .flatten();
    let mut rate = Vec::new();
    for s in 0..=5u8 {
        let ids = ids.clone();
        let label = if s == 0 { "None".to_string() } else { "\u{2605}".repeat(s as usize) };
        rate.push(Item::new(label, move || app::set_rating(&ids, s)).radio(shared == Some(s)).accel(cmd_key(&s.to_string())));
    }
    items.push(Item::sub("Rating", rate));
    items.push(Item::sep());
    let first = ids[0];
    {
        let ids = ids.clone();
        items.push(Item::new("Get Info", move || crate::dlg::info::open(&ids)).accel(cmd_key("I")));
    }
    items.push(Item::new(reveal_label(), move || show_in_finder(first)));
    items.push(Item::sep());
    if manual.is_some() {
        let alt = if cfg!(target_os = "macos") { "\u{2325}" } else { "Alt+" };
        items.push(Item::new("Move Up", || move_selection(-1)).accel(format!("{alt}\u{2191}")));
        items.push(Item::new("Move Down", || move_selection(1)).accel(format!("{alt}\u{2193}")));
        items.push(Item::new("Remove from Playlist", remove_from_playlist).accel(delete_key()));
    }
    if src == Source::UpNext && list {
        items.push(Item::new("Remove from Queue", || app::up_next_remove_rows(&ui::songs_selection())).accel(delete_key()));
    }
    let del = ids.clone();
    items.push(Item::new("Delete from Library\u{2026}", move || delete_ids(&del)).accel(if manual.is_none() && src != Source::UpNext { delete_key() } else { String::new() }));
    popup::popup(x, y, items);
}

fn delete_key() -> String {
    if cfg!(target_os = "macos") {
        "\u{232B}".into()
    } else {
        "Del".into()
    }
}

/// Song-list shortcuts; true = handled.
pub fn on_key(k: u16, mods: Mods) -> bool {
    match k {
        vk::DELETE | vk::BACK if !mods.cmd => {
            match app::source() {
                Source::UpNext => app::up_next_remove_rows(&ui::songs_selection()),
                Source::Playlist(_) if manual_source().is_some() => remove_from_playlist(),
                _ => delete_from_library(),
            }
            true
        }
        vk::UP if mods.alt => {
            move_selection(-1);
            true
        }
        vk::DOWN if mods.alt => {
            move_selection(1);
            true
        }
        v if mods.cmd && v == b'I' as u16 => {
            crate::dlg::info::open_selection();
            true
        }
        // Cmd/Ctrl+0..5: rating.
        v if mods.cmd && (b'0' as u16..=b'5' as u16).contains(&v) => {
            let ids = app::selected_ids();
            if !ids.is_empty() {
                app::set_rating(&ids, (v - b'0' as u16) as u8);
            }
            true
        }
        _ => false,
    }
}
