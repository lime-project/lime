//! Song Info (one or many tracks): tag fields, rating, compilation, artwork,
//! and a summary of the file. In batch mode fields that differ start empty
//! ("Mixed") and only fields the user edits are applied.
//!
//! Saving writes the tags to the files on a background thread
//! (`lime_tags::write_batch`), then updates the database for the files that
//! were written; failures are reported.

use super::*;
use crate::app;
use crate::columns::{fmt_date, fmt_size};
use lime_db::TrackDetail;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum F {
    Title,
    Artist,
    AlbumArtist,
    Album,
    Composer,
    Genre,
    Grouping,
    Year,
    Bpm,
    TrackNo,
    TrackTotal,
    DiscNo,
    DiscTotal,
    SortTitle,
    SortArtist,
    SortAlbumArtist,
    SortAlbum,
    SortComposer,
    Comments,
}

const FIELDS: [F; 19] = [
    F::Title,
    F::Artist,
    F::AlbumArtist,
    F::Album,
    F::Composer,
    F::Genre,
    F::Grouping,
    F::Year,
    F::Bpm,
    F::TrackNo,
    F::TrackTotal,
    F::DiscNo,
    F::DiscTotal,
    F::SortTitle,
    F::SortArtist,
    F::SortAlbumArtist,
    F::SortAlbum,
    F::SortComposer,
    F::Comments,
];

impl F {
    fn label(self) -> &'static str {
        match self {
            F::Title => "Name",
            F::Artist => "Artist",
            F::AlbumArtist => "Album Artist",
            F::Album => "Album",
            F::Composer => "Composer",
            F::Genre => "Genre",
            F::Grouping => "Grouping",
            F::Year => "Year",
            F::Bpm => "BPM",
            F::TrackNo => "Track",
            F::TrackTotal => "of",
            F::DiscNo => "Disc",
            F::DiscTotal => "of",
            F::SortTitle => "Sort Name",
            F::SortArtist => "Sort Artist",
            F::SortAlbumArtist => "Sort Album Artist",
            F::SortAlbum => "Sort Album",
            F::SortComposer => "Sort Composer",
            F::Comments => "Comments",
        }
    }

    fn numeric(self) -> bool {
        matches!(self, F::Year | F::Bpm | F::TrackNo | F::TrackTotal | F::DiscNo | F::DiscTotal)
    }

    fn get(self, d: &TrackDetail) -> String {
        let s = |v: &Option<String>| v.clone().unwrap_or_default();
        let n = |v: Option<u16>| v.map(|x| x.to_string()).unwrap_or_default();
        match self {
            F::Title => d.title.clone(),
            F::Artist => s(&d.artist),
            F::AlbumArtist => s(&d.album_artist),
            F::Album => s(&d.album),
            F::Composer => s(&d.composer),
            F::Genre => s(&d.genre),
            F::Grouping => s(&d.grouping),
            F::Year => d.year.map(|y| y.to_string()).unwrap_or_default(),
            F::Bpm => n(d.bpm),
            F::TrackNo => n(d.track_no),
            F::TrackTotal => n(d.track_total),
            F::DiscNo => n(d.disc_no),
            F::DiscTotal => n(d.disc_total),
            F::SortTitle => s(&d.sort_title),
            F::SortArtist => s(&d.sort_artist),
            F::SortAlbumArtist => s(&d.sort_album_artist),
            F::SortAlbum => s(&d.sort_album),
            F::SortComposer => s(&d.sort_composer),
            F::Comments => s(&d.comments),
        }
    }
}

/// Edits for the files and the database built from the changed fields.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Edits {
    pub file: lime_tags::TagEdit,
    pub db: lime_db::TagEdit,
}

/// Apply one changed field value to both edits. `Err` = invalid number.
fn apply_field(e: &mut Edits, f: F, v: &str) -> Result<(), String> {
    let v = if f == F::Comments { v.to_string() } else { v.trim().to_string() };
    let txt = |v: &str| if v.trim().is_empty() { None } else { Some(v.to_string()) };
    if f.numeric() {
        let n: Option<u32> = if v.is_empty() { None } else { Some(v.parse().map_err(|_| format!("{}: \"{v}\" is not a number.", f.label()))?) };
        let small = |n: Option<u32>| -> Result<Option<u16>, String> { n.map(|x| u16::try_from(x).map_err(|_| format!("{}: {x} is too large.", f.label()))).transpose() };
        match f {
            F::Year => {
                e.file.year = Some(n);
                e.db.year = Some(n);
            }
            F::Bpm => {
                let n = small(n)?;
                e.file.bpm = Some(n);
                e.db.bpm = Some(n);
            }
            F::TrackNo => {
                let n = small(n)?;
                e.file.track_no = Some(n);
                e.db.track_no = Some(n);
            }
            F::TrackTotal => {
                let n = small(n)?;
                e.file.track_total = Some(n);
                e.db.track_total = Some(n);
            }
            F::DiscNo => {
                let n = small(n)?;
                e.file.disc_no = Some(n);
                e.db.disc_no = Some(n);
            }
            F::DiscTotal => {
                let n = small(n)?;
                e.file.disc_total = Some(n);
                e.db.disc_total = Some(n);
            }
            _ => {}
        }
        return Ok(());
    }
    let (file, db) = (Some(txt(&v)), Some(v.clone()));
    match f {
        F::Title => (e.file.title, e.db.title) = (file, db),
        F::Artist => (e.file.artist, e.db.artist) = (file, db),
        F::AlbumArtist => (e.file.album_artist, e.db.album_artist) = (file, db),
        F::Album => (e.file.album, e.db.album) = (file, db),
        F::Composer => (e.file.composer, e.db.composer) = (file, db),
        F::Genre => (e.file.genre, e.db.genre) = (file, db),
        F::Grouping => (e.file.grouping, e.db.grouping) = (file, db),
        F::SortTitle => (e.file.sort_title, e.db.sort_title) = (file, db),
        F::SortArtist => (e.file.sort_artist, e.db.sort_artist) = (file, db),
        F::SortAlbumArtist => (e.file.sort_album_artist, e.db.sort_album_artist) = (file, db),
        F::SortAlbum => (e.file.sort_album, e.db.sort_album) = (file, db),
        F::SortComposer => (e.file.sort_composer, e.db.sort_composer) = (file, db),
        F::Comments => (e.file.comment, e.db.comments) = (file, db),
        _ => {}
    }
    Ok(())
}

#[derive(Clone)]
enum Art {
    Unchanged,
    Set(Vec<u8>),
    Remove,
}

struct St {
    hwnd: HWND,
    ids: Vec<i64>,
    paths: Vec<PathBuf>,
    edits: Vec<HWND>,
    dirty: Vec<bool>,
    mixed: Vec<bool>,
    compilation: HWND,
    comp_initial: u32,
    rating: HWND,
    rating_initial: Option<usize>,
    art: Art,
    /// Preview: (w, h, BGRA on white).
    preview: Option<(u32, u32, Vec<u8>)>,
    art_box: RECT,
    building: bool,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

const ID_F0: usize = 300;
const ID_COMP: usize = 400;
const ID_RATING: usize = 401;
const ID_ART_ADD: usize = 402;
const ID_ART_REMOVE: usize = 403;


pub fn open(ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    let details: Vec<TrackDetail> = app::with(|a| ids.iter().filter_map(|id| a.db.track(*id).ok().flatten()).collect()).unwrap_or_default();
    if details.is_empty() {
        return;
    }
    let n = details.len();
    let title = if n == 1 { format!("{}: Info", details[0].title) } else { format!("Song Info ({n} songs)") };
    const CW: i32 = 900;
    let h = create("LimeInfo", &title, CW, 560, proc_);
    let mut edits = vec![null_mut(); FIELDS.len()];
    let mut mixed = vec![false; FIELDS.len()];
    let initial: Vec<String> = FIELDS
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let first = f.get(&details[0]);
            if details.iter().any(|d| f.get(d) != first) {
                mixed[i] = true;
                String::new()
            } else {
                first
            }
        })
        .collect();
    let idx = |f: F| FIELDS.iter().position(|x| *x == f).unwrap();
    // Column 1.
    let col1 = [F::Title, F::Artist, F::AlbumArtist, F::Album, F::Composer, F::Genre, F::Grouping, F::Year, F::Bpm];
    for (r, f) in col1.iter().enumerate() {
        let y = 14 + r as i32 * 30;
        label_right(h, f.label(), 14, y + 3, 96, 20);
        let wd = if f.numeric() { 70 } else { 260 };
        edits[idx(*f)] = edit(h, &initial[idx(*f)], 116, y, wd, ID_F0 + idx(*f));
    }
    // Column 2.
    let x2 = 396;
    let pair = |r: i32, a: F, b: F, edits: &mut Vec<HWND>| {
        let y = 14 + r * 30;
        label_right(h, a.label(), x2, y + 3, 110, 20);
        edits[idx(a)] = edit(h, &initial[idx(a)], x2 + 116, y, 60, ID_F0 + idx(a));
        label(h, "of", x2 + 182, y + 3, 20, 20);
        edits[idx(b)] = edit(h, &initial[idx(b)], x2 + 206, y, 60, ID_F0 + idx(b));
    };
    pair(0, F::TrackNo, F::TrackTotal, &mut edits);
    pair(1, F::DiscNo, F::DiscTotal, &mut edits);
    label_right(h, "Rating", x2, 14 + 2 * 30 + 3, 110, 20);
    let rating = combo(h, &["none", "\u{2605}", "\u{2605}\u{2605}", "\u{2605}\u{2605}\u{2605}", "\u{2605}\u{2605}\u{2605}\u{2605}", "\u{2605}\u{2605}\u{2605}\u{2605}\u{2605}"], x2 + 116, 14 + 2 * 30, 150, ID_RATING);
    let stars = |d: &TrackDetail| ((d.rating as usize + 10) / 20).min(5);
    let rating_initial = if details.iter().all(|d| stars(d) == stars(&details[0])) { Some(stars(&details[0])) } else { None };
    if let Some(r) = rating_initial {
        combo_set(rating, r);
    }
    let compilation = ctl(h, "BUTTON", "Part of a compilation", WS_TABSTOP | if n > 1 { BS_AUTO3STATE } else { BS_AUTOCHECKBOX } as u32, x2 + 116, 14 + 3 * 30 + 2, 200, 20, ID_COMP);
    let comp_initial = if details.iter().all(|d| d.compilation == details[0].compilation) {
        if details[0].compilation { BST_CHECKED } else { BST_UNCHECKED }
    } else {
        BST_INDETERMINATE
    };
    unsafe { SendMessageW(compilation, BM_SETCHECK, comp_initial as usize, 0) };
    let col2 = [F::SortTitle, F::SortArtist, F::SortAlbumArtist, F::SortAlbum, F::SortComposer];
    for (r, f) in col2.iter().enumerate() {
        let y = 14 + (r as i32 + 4) * 30;
        label_right(h, f.label(), x2, y + 3, 110, 20);
        edits[idx(*f)] = edit(h, &initial[idx(*f)], x2 + 116, y, 190, ID_F0 + idx(*f));
    }
    // Artwork.
    let ax = 718;
    label(h, "Artwork", ax + 4, 8, 120, 16);
    button(h, "Add\u{2026}", ax, 190, 78, ID_ART_ADD);
    button(h, "Remove", ax + 86, 190, 78, ID_ART_REMOVE);
    let art_box = RECT { left: px(ax as f32 + 4.0), top: px(26.0), right: px(ax as f32 + 160.0), bottom: px(182.0) };
    // Comments.
    label(h, "Comments", 14, 288, 120, 18);
    let ce = ctl(h, "EDIT", &initial[idx(F::Comments)], WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32, 14, 306, CW - 28, 52, ID_F0 + idx(F::Comments));
    edits[idx(F::Comments)] = ce;
    for (i, e) in edits.iter().enumerate() {
        if mixed[i] {
            cue(*e, "Mixed");
        }
    }
    // Summary.
    label(h, "Summary", 14, 366, 120, 18);
    let summary = ctl(h, "EDIT", &summary_text(&details), WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32, 14, 384, CW - 28, 124, 0);
    let _ = summary;
    default_button(h, "OK", CW - 184, 520, 80, IDOK as usize);
    button(h, "Cancel", CW - 96, 520, 80, IDCANCEL as usize);
    let preview = details.first().and_then(|d| lime_art::find_cover(std::path::Path::new(&d.path))).and_then(|b| lime_art::decode(&b)).map(|r| (r.width, r.height, crate::gfx::rgba_to_bgra_on_white(&r.pixels)));
    let first_edit = edits[0];
    ST.with(|s| {
        *s.borrow_mut() = Some(St {
            hwnd: h,
            ids: details.iter().map(|d| d.id).collect(),
            paths: details.iter().map(|d| PathBuf::from(&d.path)).collect(),
            edits,
            dirty: vec![false; FIELDS.len()],
            mixed,
            compilation,
            comp_initial,
            rating,
            rating_initial,
            art: Art::Unchanged,
            preview,
            art_box,
            building: false,
        })
    });
    run_modal(h, Some(first_edit));
    ST.with(|s| s.borrow_mut().take());
}

fn summary_text(ds: &[TrackDetail]) -> String {
    let nl = "\r\n";
    if ds.len() == 1 {
        let d = &ds[0];
        let opt = |v: Option<String>| v.unwrap_or_else(|| "-".into());
        let rg = |v: Option<f32>, unit: &str| v.map(|x| format!("{x:.2}{unit}")).unwrap_or_else(|| "-".into());
        [
            format!("Location:  {}", d.path),
            format!(
                "Kind:  {}    Size:  {}    Bit rate:  {}    Sample rate:  {}    Channels:  {}    Bit depth:  {}",
                d.codec,
                fmt_size(d.size),
                opt(d.bitrate.map(|b| format!("{b} kbps"))),
                opt(d.sample_rate.map(|s| format!("{s} Hz"))),
                opt(d.channels.map(|c| c.to_string())),
                opt(d.bit_depth.map(|c| c.to_string()))
            ),
            format!("Duration:  {}    Plays:  {}    Skips:  {}    Last played:  {}    Last skipped:  {}", app::fmt_time(d.duration_ms / 1000), d.play_count, d.skip_count, opt(Some(fmt_date(d.last_played)).filter(|s| !s.is_empty())), opt(Some(fmt_date(d.last_skipped)).filter(|s| !s.is_empty()))),
            format!("Date added:  {}    Date modified:  {}    Checked:  {}", fmt_date(Some(d.date_added)), fmt_date(Some(d.date_modified)), if d.checked { "yes" } else { "no" }),
            format!("ReplayGain:  track {} (peak {}), album {} (peak {})", rg(d.rg[0], " dB"), rg(d.rg[1], ""), rg(d.rg[2], " dB"), rg(d.rg[3], "")),
        ]
        .join(nl)
    } else {
        let size: i64 = ds.iter().map(|d| d.size).sum();
        let dur: u64 = ds.iter().map(|d| d.duration_ms).sum();
        let plays: u64 = ds.iter().map(|d| d.play_count as u64).sum();
        [format!("{} songs selected", ds.len()), format!("Total size:  {}    Total time:  {}    Total plays:  {plays}", fmt_size(size), app::fmt_time(dur / 1000))].join(nl)
    }
}

/// Collect changed fields; Err = message for an invalid entry.
fn collect() -> Option<Result<(Edits, Option<u8>, Art, Vec<i64>, Vec<PathBuf>), String>> {
    with(|s| {
        let mut e = Edits::default();
        for (i, f) in FIELDS.iter().enumerate() {
            if s.dirty[i] {
                if let Err(m) = apply_field(&mut e, *f, &text(s.edits[i])) {
                    return Err(m);
                }
            }
        }
        let comp = unsafe { SendMessageW(s.compilation, BM_GETCHECK, 0, 0) as u32 };
        if comp != s.comp_initial && comp != BST_INDETERMINATE {
            e.file.compilation = Some(comp == BST_CHECKED);
            e.db.compilation = Some(comp == BST_CHECKED);
        }
        let rating = combo_sel(s.rating).filter(|r| Some(*r) != s.rating_initial).map(|r| r as u8);
        match &s.art {
            Art::Set(bytes) => e.file.front_cover = Some(Some(lime_tags::Artwork::front_cover(bytes.clone()))),
            Art::Remove => e.file.front_cover = Some(None),
            Art::Unchanged => {}
        }
        Ok((e, rating, s.art.clone(), s.ids.clone(), s.paths.clone()))
    })
}

fn save(h: HWND) {
    let Some(res) = collect() else { return };
    let (edits, rating, _art, ids, paths) = match res {
        Ok(v) => v,
        Err(m) => {
            let t = w(&m);
            let c = w("Song Info");
            unsafe { MessageBoxW(h, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING) };
            return;
        }
    };
    if let Some(r) = rating {
        crate::actions::set_rating(&ids, r);
    }
    close(h);
    if edits.file.is_empty() {
        app::reload_keep_selection();
        return;
    }
    start_write(ids, paths, edits);
}

/// Write tags on a background thread (each file, then its library row is
/// refreshed from the file); failures are reported afterwards.
fn start_write(ids: Vec<i64>, paths: Vec<PathBuf>, edits: Edits) {
    let n = ids.len();
    crate::tools::run_bg(&format!("Writing tags to {n} file{}…", if n == 1 { "" } else { "s" }), move |db| {
        let mut failed = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            crate::tools::set_progress(format!("Writing tags… {} of {n}", i + 1));
            if let Err(e) = lime_ops::tags::write_and_refresh(db, p, &edits.file) {
                failed.push(format!("{}: {e}", p.display()));
            }
        }
        let _ = ids;
        Box::new(move || {
            crate::browser::reload_panes();
            app::reload_keep_selection();
            crate::grid::reload();
            if !failed.is_empty() {
                let mut msg = format!("{} of {n} files could not be updated:\n\n", failed.len());
                for f in failed.iter().take(12) {
                    msg.push_str(f);
                    msg.push('\n');
                }
                if failed.len() > 12 {
                    msg.push('…');
                }
                crate::win::message_box(&msg);
            }
        })
    });
}

fn set_art_bytes(bytes: Vec<u8>) {
    let preview = lime_art::decode(&bytes).map(|r| (r.width, r.height, crate::gfx::rgba_to_bgra_on_white(&r.pixels)));
    if preview.is_none() {
        crate::win::message_box("That file is not a supported image.");
        return;
    }
    with(|s| {
        s.preview = preview;
        s.art = Art::Set(bytes);
        unsafe { InvalidateRect(s.hwnd, &s.art_box, 1) };
    });
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (loword(wp), hiword(wp));
            match id as i32 {
                IDOK => save(h),
                IDCANCEL => close(h),
                _ => {
                    if (ID_F0..ID_F0 + FIELDS.len()).contains(&id) && code == EN_CHANGE as usize {
                        with(|s| {
                            if !s.building {
                                s.dirty[id - ID_F0] = true;
                                let _ = &s.mixed;
                            }
                        });
                    } else if id == ID_ART_ADD {
                        if let Some(p) = open_image_file(h) {
                            match std::fs::read(&p) {
                                Ok(b) => set_art_bytes(b),
                                Err(e) => crate::win::message_box(&format!("Could not read the image:\n{e}")),
                            }
                        }
                    } else if id == ID_ART_REMOVE {
                        with(|s| {
                            s.art = Art::Remove;
                            s.preview = None;
                            InvalidateRect(s.hwnd, &s.art_box, 1);
                        });
                    }
                }
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(h, &mut ps);
            with(|s| {
                let b = s.art_box;
                let (well, edge, dim) = crate::dark::well_colors();
                FillRect(dc, &b, well);
                FrameRect(dc, &b, edge);
                if let Some((pw, ph, bgra)) = &s.preview {
                    let r = crate::gfx::fit(*pw, *ph, b.left + 1, b.top + 1, b.right - b.left - 2, b.bottom - b.top - 2);
                    crate::gfx::draw_bgra(dc, r, *pw, *ph, bgra);
                } else {
                    let mut r = b;
                    let t: Vec<u16> = (if matches!(s.art, Art::Remove) { "(will be removed)" } else { "No artwork" }).encode_utf16().collect();
                    SetBkMode(dc, TRANSPARENT as i32);
                    SelectObject(dc, crate::win::ui(|u| u.font) as HGDIOBJ);
                    SetTextColor(dc, dim);
                    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
            });
            EndPaint(h, &ps);
            0
        }
        WM_CLOSE => {
            close(h);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_edits() {
        let mut e = Edits::default();
        apply_field(&mut e, F::Title, "  New Title ").unwrap();
        apply_field(&mut e, F::Genre, "").unwrap();
        apply_field(&mut e, F::Year, "1999").unwrap();
        apply_field(&mut e, F::TrackNo, "").unwrap();
        assert_eq!(e.file.title, Some(Some("New Title".into())));
        assert_eq!(e.db.title, Some("New Title".into()));
        assert_eq!(e.file.genre, Some(None));
        assert_eq!(e.db.genre, Some(String::new()));
        assert_eq!(e.file.year, Some(Some(1999)));
        assert_eq!(e.db.year, Some(Some(1999)));
        assert_eq!(e.file.track_no, Some(None));
        assert_eq!(e.db.track_no, Some(None));
        assert!(e.file.artist.is_none() && e.db.artist.is_none());
        assert!(apply_field(&mut e, F::Bpm, "fast").is_err());
        assert!(apply_field(&mut e, F::DiscNo, "70000").is_err());
    }
}
