//! Column browser: Genre | Artist | Album panes above the song list (library
//! view). Each pane has an "All (N …)" row; a selection narrows the panes to
//! its right and the song list (via `BrowseFilter` / `browse_ids`).

use crate::app::{self, Cell, CellStyle, Source};
use crate::list;
use crate::win::{self, ui};
use lime_db::{AlbumEntry, AlbumSort, BrowseEntry, BrowseFilter};

#[derive(Default)]
pub struct Browser {
    pub genres: Vec<BrowseEntry>,
    pub artists: Vec<BrowseEntry>,
    pub albums: Vec<AlbumEntry>,
    /// Selected key per pane (None = All).
    pub sel: [Option<String>; 3],
}

impl Browser {
    pub fn is_all(&self) -> bool {
        self.sel.iter().all(|s| s.is_none())
    }

    /// Filter for the current selection.
    pub fn filter(&self, search: Option<&str>) -> BrowseFilter {
        BrowseFilter {
            genres: self.sel[0].iter().cloned().collect(),
            artists: self.sel[1].iter().cloned().collect(),
            albums: self.sel[2].iter().cloned().collect(),
            search: search.map(str::to_string),
            ..BrowseFilter::default()
        }
    }

    fn len(&self, pane: u8) -> usize {
        match pane {
            0 => self.genres.len(),
            1 => self.artists.len(),
            _ => self.albums.len(),
        }
    }

    fn key(&self, pane: u8, i: usize) -> Option<String> {
        match pane {
            0 => self.genres.get(i).map(|e| e.key.clone()),
            1 => self.artists.get(i).map(|e| e.key.clone()),
            _ => self.albums.get(i).map(|e| e.key.clone()),
        }
    }

    fn index_of(&self, pane: u8, key: &str) -> Option<usize> {
        match pane {
            0 => self.genres.iter().position(|e| e.key == key),
            1 => self.artists.iter().position(|e| e.key == key),
            _ => self.albums.iter().position(|e| e.key == key),
        }
    }
}

fn pane_hwnd(p: u8) -> windows_sys::Win32::Foundation::HWND {
    ui(|u| u.browse[p as usize])
}

/// Re-query panes starting at `from` (keeping selections that still exist).
fn reload_from(from: u8) {
    if !win::browser_visible() {
        return;
    }
    let counts = app::with(|a| {
        let search = (!a.search.trim().is_empty()).then(|| a.search.clone());
        for p in from..3 {
            // Filter from the panes to the left only.
            let mut f = a.browser.filter(search.as_deref());
            if p <= 2 {
                f.albums.clear();
            }
            if p <= 1 {
                f.artists.clear();
            }
            if p == 0 {
                f.genres.clear();
            }
            match p {
                0 => a.browser.genres = a.db.browse_genres(&f).unwrap_or_default(),
                1 => a.browser.artists = a.db.browse_artists(&f).unwrap_or_default(),
                _ => a.browser.albums = a.db.browse_albums(&f, AlbumSort::Artist).unwrap_or_default(),
            }
            if let Some(k) = a.browser.sel[p as usize].clone() {
                if a.browser.index_of(p, &k).is_none() {
                    a.browser.sel[p as usize] = None;
                }
            }
        }
        (0..3u8)
            .map(|p| (a.browser.len(p), a.browser.sel[p as usize].as_deref().and_then(|k| a.browser.index_of(p, k))))
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    for (p, (n, sel)) in counts.into_iter().enumerate() {
        if (p as u8) < from {
            continue;
        }
        let h = pane_hwnd(p as u8);
        list::set_count(h, n + 1, false);
        list::select(h, Some(sel.map_or(0, |i| i + 1)));
    }
}

pub fn reload_panes() {
    reload_from(0);
}

/// Drop the selection (e.g. when the browser is hidden).
pub fn reset() {
    app::with(|a| a.browser.sel = [None, None, None]);
}

pub fn cell(pane: u8, row: usize) -> Cell {
    app::with(|a| {
        let b = &a.browser;
        if row == 0 {
            let n = b.len(pane);
            let what = match (pane, n == 1) {
                (0, true) => "Genre",
                (0, false) => "Genres",
                (1, true) => "Artist",
                (1, false) => "Artists",
                (_, true) => "Album",
                (_, false) => "Albums",
            };
            return Cell::new(format!("All ({n} {what})"), CellStyle::Strong);
        }
        let i = row - 1;
        let text = match pane {
            0 => b.genres.get(i).map(|e| if e.name.is_empty() { "Unknown Genre".to_string() } else { e.name.clone() }),
            1 => b.artists.get(i).map(|e| if e.name.is_empty() { "Unknown Artist".to_string() } else { e.name.clone() }),
            _ => b.albums.get(i).map(|e| {
                let album = if e.album.is_empty() { "Unknown Album" } else { &e.album };
                if a.browser.sel[1].is_none() && !e.artist.is_empty() {
                    format!("{album}  \u{b7}  {}", e.artist)
                } else {
                    album.to_string()
                }
            }),
        };
        Cell::new(text.unwrap_or_default(), CellStyle::Normal)
    })
    .unwrap_or_else(Cell::empty)
}

pub fn on_select(pane: u8, row: usize) {
    let changed = app::with(|a| {
        let key = if row == 0 { None } else { a.browser.key(pane, row - 1) };
        if a.browser.sel[pane as usize] == key {
            return false;
        }
        a.browser.sel[pane as usize] = key;
        for p in pane as usize + 1..3 {
            a.browser.sel[p] = None;
        }
        true
    })
    .unwrap_or(false);
    if !changed {
        return;
    }
    if pane < 2 {
        reload_from(pane + 1);
    }
    if app::source() != Source::Library {
        app::set_source(Source::Library);
    } else {
        app::reload_view(false);
        crate::grid::reload();
    }
}
