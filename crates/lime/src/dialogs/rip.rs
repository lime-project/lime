//! Rip CD: choose a drive (or the simulated demo disc), read the disc
//! (TOC, CD-Text), optionally look it up online (MusicBrainz candidates,
//! cover art, AccurateRip / CTDB entries, the drive's read offset), edit
//! album and track names, pick tracks, format and read mode, rip with
//! progress, show the verification results, then add the files to the
//! library (`lime_ops::rip`).
//!
//! Everything that touches the drive or the network runs on a worker thread
//! ([`run_bg`]); results come back through completion closures. Each disc
//! read bumps a generation counter so late results for an older disc are
//! dropped.

use super::*;
use crate::app;
use crate::tools::run_bg;
use lime_ops::rip::{OnlineOptions, OnlineResults, RipFormat, RipRequest};
use lime_rip::session::{AlbumMetadata, DiscInfo};
use lime_rip::verify::musicbrainz::CoverArt;
use lime_rip::{CancelToken, CdDrive, ReadMode};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq)]
enum Drive {
    Real(String),
    Demo,
}

struct St {
    hwnd: HWND,
    drives: Vec<Drive>,
    /// Drive model per entry ("VENDOR - PRODUCT"), the key of per-drive offsets.
    models: Vec<Option<String>>,
    drive: HWND,
    release: HWND,
    artist: HWND,
    album: HWND,
    year: HWND,
    offset: HWND,
    apply_btn: HWND,
    detect_btn: HWND,
    offset_info: HWND,
    online_info: HWND,
    note: HWND,
    note_btn: HWND,
    tracks: HWND,
    format: HWND,
    mode: HWND,
    test_copy: HWND,
    out: HWND,
    status: HWND,
    rip_btn: HWND,
    cancel: Option<CancelToken>,
    busy: bool,
    /// Disc generation (bumped on every read).
    gen: u64,
    disc: Option<(Drive, DiscInfo)>,
    meta: AlbumMetadata,
    meta_source: Option<String>,
    track_nos: Vec<u8>,
    results: OnlineResults,
    lookups_running: bool,
    /// MusicBrainz candidates shown in the release combo.
    releases: Vec<lime_ops::rip::Candidate>,
    cover: Option<CoverArt>,
    preview: Option<(u32, u32, Vec<u8>)>,
    suggested: Option<i32>,
    /// Debug/screenshot hook: import into this folder once lookups finish.
    auto_import: Option<String>,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

static PROGRESS: Mutex<Option<String>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

const ID_DRIVE: usize = 100;
const ID_READ: usize = 101;
const ID_RIP: usize = 102;
const ID_STOP: usize = 103;
const ID_BROWSE: usize = 104;
const ID_TRACKS: usize = 105;
const ID_RELEASE: usize = 112;
const ID_APPLY: usize = 113;
const ID_DETECT: usize = 114;
const ID_ENABLE_ONLINE: usize = 115;
const TIMER: usize = 1;

/// Cover box (96-dpi units).
const COVER: (i32, i32, i32, i32) = (618, 44, 128, 128);

// Track list columns.
const COL_TITLE: i32 = 0;
const COL_NO: i32 = 1;
const COL_LEN: i32 = 2;
const COL_AR: i32 = 3;
const COL_RESULT: i32 = 4;

pub fn open() {
    open_auto(None, None);
}

/// Open the dialog; `auto` = select this drive ("demo" or a path like
/// `F:`) and read it right away; `import_to` = then import into that folder
/// once the lookups are done (debug / screenshot hooks).
pub fn open_auto(auto: Option<&str>, import_to: Option<String>) {
    let settings = app::settings();
    let h = create("LimeRip", "Rip CD", 760, 646, proc_);
    label(h, "Drive:", 14, 16, 60, 18);
    let mut drives: Vec<Drive> = Vec::new();
    let mut models: Vec<Option<String>> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for d in lime_ops::rip::list_drives() {
        let n = match &d.info {
            Some(i) => format!("{}  {}", d.path, i.display_name()),
            None => format!("{}  ({})", d.path, d.error.clone().unwrap_or_default()),
        };
        names.push(n);
        models.push(d.info.as_ref().map(|i| i.display_name()));
        drives.push(Drive::Real(d.path));
    }
    names.push("Demo disc (simulated drive)".into());
    models.push(Some(lime_ops::rip::demo_drive().info().display_name()));
    drives.push(Drive::Demo);
    let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
    let drive = combo(h, &refs, 76, 12, 530, ID_DRIVE);
    let first = match auto {
        Some(a) if a.eq_ignore_ascii_case("demo") => drives.len() - 1,
        Some(a) => drives
            .iter()
            .position(|d| matches!(d, Drive::Real(p) if p.trim_end_matches(['\\', ':']).to_ascii_uppercase().ends_with(&a.trim_end_matches(['\\', ':']).to_ascii_uppercase())))
            .unwrap_or(0),
        // The first drive that answered (else the demo disc).
        None => models.iter().position(Option::is_some).unwrap_or(0),
    };
    combo_set(drive, first);
    button(h, "Read Disc", 618, 11, 128, ID_READ);

    label(h, "Release:", 14, 50, 60, 18);
    let release = combo(h, &[], 76, 46, 530, ID_RELEASE);
    enable(release, false);
    label(h, "Artist:", 14, 82, 60, 18);
    let artist = edit(h, "", 76, 78, 530, 106);
    label(h, "Album:", 14, 112, 60, 18);
    let album = edit(h, "", 76, 108, 380, 107);
    label(h, "Year:", 470, 112, 40, 18);
    let year = edit(h, "", 512, 108, 94, 116);

    label(h, "Read offset:", 14, 144, 80, 18);
    let offset = edit(h, "", 96, 140, 60, 117);
    cue(offset, "not set");
    label(h, "samples", 162, 144, 56, 18);
    let apply_btn = button(h, "Apply", 222, 139, 110, ID_APPLY);
    let detect_btn = button(h, "Detect offset from this disc", 338, 139, 200, ID_DETECT);
    enable(apply_btn, false);
    enable(detect_btn, false);
    let offset_info = ctl(h, "STATIC", "", 0x80 | 0x4000 /* SS_ENDELLIPSIS */, 14, 174, 732, 18, 0);

    let online_info = ctl(h, "STATIC", "", 0x80, 14, 196, 732, 34, 0);
    let note = ctl(
        h,
        "STATIC",
        "Online lookups are off. Lime can look this disc up in MusicBrainz (album and track names, cover art) and verify rips against AccurateRip and CTDB. Only disc ids and the TOC are sent.",
        0x80,
        14,
        196,
        566,
        34,
        0,
    );
    let note_btn = button(h, "Turn on online lookups", 588, 199, 158, ID_ENABLE_ONLINE);
    let show_note = !settings.online.enabled && !settings.online_note_shown;
    unsafe {
        ShowWindow(note, if show_note { SW_SHOW } else { SW_HIDE });
        ShowWindow(note_btn, if show_note { SW_SHOW } else { SW_HIDE });
        ShowWindow(online_info, if show_note { SW_HIDE } else { SW_SHOW });
    }
    if show_note {
        app::update_settings(|s| s.online_note_shown = true);
        app::save_settings();
    }

    label(h, "Tracks (tick the ones to import; click a selected title to edit it):", 14, 236, 600, 18);
    let tracks = ctl(
        h,
        "SysListView32",
        "",
        WS_TABSTOP | WS_BORDER | LVS_REPORT | LVS_EDITLABELS | LVS_SHOWSELALWAYS | LVS_SINGLESEL | LVS_NOSORTHEADER,
        14,
        256,
        732,
        204,
        ID_TRACKS,
    );
    lv_init(tracks);

    label(h, "Format:", 14, 476, 60, 18);
    let format = combo(h, &["FLAC (lossless)", "WAV"], 76, 472, 150, 108);
    combo_set(format, 0);
    label(h, "Read mode:", 240, 476, 80, 18);
    let mode = combo(h, &["Burst (fast)", "Secure", "Paranoid"], 322, 472, 120, 109);
    combo_set(mode, 1);
    let test_copy = check(h, "Test && copy", 456, 474, 120, 110);
    set_checked(test_copy, true);
    label(h, "Save to:", 14, 510, 60, 18);
    let default_out = import_to.clone().unwrap_or_else(|| {
        app::with(|a| a.db.folders().ok().and_then(|f| f.into_iter().next()))
            .flatten()
            .unwrap_or_else(|| std::env::var("USERPROFILE").map(|p| format!("{p}\\Music")).unwrap_or_default())
    });
    let out = edit(h, &default_out, 76, 506, 580, 111);
    button(h, "Browse\u{2026}", 662, 505, 84, ID_BROWSE);
    let status = ctl(h, "STATIC", "Choose a drive and click Read Disc.", 0x80, 14, 542, 732, 60, 0);
    let rip_btn = default_button(h, "Rip", 490, 610, 80, ID_RIP);
    enable(rip_btn, false);
    button(h, "Stop", 576, 610, 80, ID_STOP);
    button(h, "Close", 666, 610, 80, IDCANCEL as usize);
    ST.with(|s| {
        *s.borrow_mut() = Some(St {
            hwnd: h,
            drives,
            models,
            drive,
            release,
            artist,
            album,
            year,
            offset,
            apply_btn,
            detect_btn,
            offset_info,
            online_info,
            note,
            note_btn,
            tracks,
            format,
            mode,
            test_copy,
            out,
            status,
            rip_btn,
            cancel: None,
            busy: false,
            gen: 0,
            disc: None,
            meta: AlbumMetadata::default(),
            meta_source: None,
            track_nos: Vec::new(),
            results: OnlineResults::default(),
            lookups_running: false,
            releases: Vec::new(),
            cover: None,
            preview: None,
            suggested: None,
            auto_import: import_to,
        })
    });
    drive_changed();
    refresh_online_info();
    unsafe { SetTimer(h, TIMER, 250, None) };
    if auto.is_some() {
        read_disc();
    }
    run_modal(h, Some(drive));
    ST.with(|s| s.borrow_mut().take());
}

// ------------------------------------------------------------ list view --

fn lv_col(lv: HWND, i: i32, title: &str, width: i32, right: bool) {
    let t = w(title);
    let c = LVCOLUMNW {
        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT | LVCF_SUBITEM,
        fmt: if right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
        cx: crate::win::px(width as f32),
        pszText: t.as_ptr() as *mut u16,
        cchTextMax: 0,
        iSubItem: i,
        iImage: 0,
        iOrder: 0,
        cxMin: 0,
        cxDefault: 0,
        cxIdeal: 0,
    };
    unsafe { SendMessageW(lv, LVM_INSERTCOLUMNW, i as usize, &c as *const _ as LPARAM) };
}

fn lv_init(lv: HWND) {
    unsafe {
        let ex = LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        SendMessageW(lv, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as LPARAM);
    }
    lv_col(lv, COL_TITLE, "Title", 232, false);
    lv_col(lv, COL_NO, "#", 32, true);
    lv_col(lv, COL_LEN, "Length", 54, true);
    lv_col(lv, COL_AR, "AccurateRip", 172, false);
    lv_col(lv, COL_RESULT, "CTDB / result", 214, false);
    // Show the track number first; the title (column 0) stays the
    // editable, checkable item text.
    let order = [COL_NO, COL_TITLE, COL_LEN, COL_AR, COL_RESULT];
    unsafe { SendMessageW(lv, LVM_SETCOLUMNORDERARRAY, order.len(), order.as_ptr() as LPARAM) };
}

fn lv_clear(lv: HWND) {
    unsafe { SendMessageW(lv, LVM_DELETEALLITEMS, 0, 0) };
}

fn lv_count(lv: HWND) -> usize {
    unsafe { SendMessageW(lv, LVM_GETITEMCOUNT, 0, 0).max(0) as usize }
}

fn lv_add(lv: HWND, row: usize, title: &str) {
    let t = w(title);
    let mut it: LVITEMW = unsafe { zeroed() };
    it.mask = LVIF_TEXT;
    it.iItem = row as i32;
    it.pszText = t.as_ptr() as *mut u16;
    unsafe { SendMessageW(lv, LVM_INSERTITEMW, 0, &it as *const _ as LPARAM) };
}

fn lv_set(lv: HWND, row: usize, col: i32, s: &str) {
    let t = w(s);
    let mut it: LVITEMW = unsafe { zeroed() };
    it.iSubItem = col;
    it.pszText = t.as_ptr() as *mut u16;
    unsafe { SendMessageW(lv, LVM_SETITEMTEXTW, row, &it as *const _ as LPARAM) };
}

fn lv_checked(lv: HWND, row: usize) -> bool {
    let st = unsafe { SendMessageW(lv, LVM_GETITEMSTATE, row, LVIS_STATEIMAGEMASK as LPARAM) } as u32;
    (st & LVIS_STATEIMAGEMASK) >> 12 == 2
}

fn lv_set_checked(lv: HWND, row: usize, on: bool) {
    let mut it: LVITEMW = unsafe { zeroed() };
    it.stateMask = LVIS_STATEIMAGEMASK;
    it.state = (if on { 2u32 } else { 1u32 }) << 12;
    unsafe { SendMessageW(lv, LVM_SETITEMSTATE, row, &it as *const _ as LPARAM) };
}

// --------------------------------------------------------------- helpers --

fn show(h: HWND, on: bool) {
    unsafe { ShowWindow(h, if on { SW_SHOW } else { SW_HIDE }) };
}

fn selected_drive() -> Option<Drive> {
    with(|s| combo_sel(s.drive).and_then(|i| s.drives.get(i).cloned())).flatten()
}

fn set_status(t: &str) {
    with(|s| set_text(s.status, t));
}

fn online_opts() -> OnlineOptions {
    app::settings().online.options()
}

/// Model key of the selected drive (or of the disc's drive once read).
fn drive_model(s: &St) -> Option<String> {
    if let Some((_, info)) = &s.disc {
        return Some(info.drive.display_name());
    }
    combo_sel(s.drive).and_then(|i| s.models.get(i).cloned()).flatten()
}

fn parse_offset(t: &str) -> Option<i32> {
    let t = t.trim();
    t.strip_prefix('+').unwrap_or(t).parse().ok()
}

fn fmt_offset(o: i32) -> String {
    format!("{o:+}")
}

/// Show the configured offset of the selected drive.
fn drive_changed() {
    with(|s| {
        if s.disc.as_ref().is_some_and(|(d, _)| Some(d) != combo_sel(s.drive).and_then(|i| s.drives.get(i))) {
            s.disc = None;
        }
        let cfg = drive_model(s).and_then(|m| app::settings().drive_offsets.get(&m).copied());
        set_text(s.offset, &cfg.map(fmt_offset).unwrap_or_default());
    });
    refresh_offset_ui();
}

/// Persist the offset for the current drive model.
fn save_offset(o: i32) {
    if let Some(m) = with(|s| drive_model(s)).flatten() {
        app::update_settings(|x| {
            x.drive_offsets.insert(m, o);
        });
        app::save_settings();
    }
}

fn refresh_offset_ui() {
    with(|s| {
        let model = drive_model(s);
        let configured = model.as_ref().and_then(|m| app::settings().drive_offsets.get(m).copied());
        let current = parse_offset(&text(s.offset));
        let sug = s.suggested;
        set_text(s.apply_btn, &sug.map(|o| format!("Apply {}", fmt_offset(o))).unwrap_or_else(|| "Apply".into()));
        enable(s.apply_btn, !s.busy && sug.is_some() && sug != current);
        enable(s.detect_btn, !s.busy && s.disc.is_some() && lime_ops::rip::ar_chunks(&s.results).is_some());
        let mut info = String::new();
        if let Some(t) = lime_ops::rip::offset_lookup_text(&s.results) {
            info.push_str(&t);
        }
        match (configured, sug) {
            (None, Some(o)) => info.push_str(&format!(". No offset is configured for this drive: apply {}?", fmt_offset(o))),
            (Some(c), Some(o)) if c != o => info.push_str(&format!(". The configured {} differs.", fmt_offset(c))),
            (Some(_), Some(_)) => info.push_str(". Matches the configured offset."),
            (None, None) if info.is_empty() => info.push_str("No read offset configured for this drive (0 is used)."),
            (Some(c), None) if info.is_empty() => info = format!("Configured read offset for this drive: {}", fmt_offset(c)),
            _ => {}
        }
        set_text(s.offset_info, &info);
    });
}

fn refresh_online_info() {
    with(|s| {
        let opts = app::settings().online.options();
        let t = if !opts.any() {
            "Online lookups are off (Edit \u{203a} Preferences). Track names come from CD-Text; rips are not verified.".to_string()
        } else if s.disc.is_none() {
            "Online lookups are on: the disc is looked up after reading it.".to_string()
        } else if s.lookups_running {
            "Looking the disc up online\u{2026}".to_string()
        } else {
            let info = &s.disc.as_ref().unwrap().1;
            let r = &s.results;
            let mut parts = Vec::new();
            if opts.use_musicbrainz() {
                parts.push(lime_ops::rip::mb_status_text(r));
            }
            if opts.use_accuraterip() {
                parts.push(lime_ops::rip::ar_status_text(r));
            }
            if opts.use_ctdb() {
                parts.push(lime_ops::rip::ctdb_status_text(info, r));
            }
            parts.join("  \u{00b7}  ")
        };
        set_text(s.online_info, &t);
    });
}

fn invalidate_cover() {
    with(|s| unsafe {
        let r = cover_rect();
        InvalidateRect(s.hwnd, &r, 1);
    });
}

fn cover_rect() -> RECT {
    let px = crate::win::px;
    let (x, y, cw, ch) = COVER;
    RECT { left: px(x as f32), top: px(y as f32), right: px((x + cw) as f32), bottom: px((y + ch) as f32) }
}

fn set_cover(s: &mut St, c: Option<CoverArt>) {
    s.preview = c.as_ref().and_then(|c| lime_art::decode(&c.data)).map(|r| (r.width, r.height, crate::gfx::rgba_to_bgra_on_white(&r.pixels)));
    s.cover = c;
}

/// Fill the track list from `s.meta` (titles) and `s.results` (AccurateRip).
fn fill_tracks(s: &mut St, lengths: &[(u8, u64)]) {
    lv_clear(s.tracks);
    s.track_nos.clear();
    for (row, (n, secs)) in lengths.iter().enumerate() {
        let title = s.meta.tracks.get(n).map(|t| t.title.clone()).unwrap_or_else(|| format!("Track {n:02}"));
        lv_add(s.tracks, row, &title);
        lv_set(s.tracks, row, COL_NO, &n.to_string());
        lv_set(s.tracks, row, COL_LEN, &app::fmt_time(*secs));
        lv_set_checked(s.tracks, row, true);
        s.track_nos.push(*n);
    }
    refresh_ar_column(s);
}

fn track_lengths(info: &DiscInfo) -> Vec<(u8, u64)> {
    let toc = &info.toc;
    toc.audio_tracks()
        .map(|t| (t.number, (toc.track_end(t.number).unwrap_or(toc.leadout) - t.start).max(0) as u64 / 75))
        .collect()
}

fn refresh_ar_column(s: &St) {
    for row in 0..s.track_nos.len() {
        lv_set(s.tracks, row, COL_AR, &lime_ops::rip::ar_track_text(&s.results, row));
        lv_set(s.tracks, row, COL_RESULT, "");
    }
}

/// Show album fields and track titles of `s.meta`.
fn show_meta(s: &mut St) {
    set_text(s.artist, &s.meta.artist);
    set_text(s.album, &s.meta.title);
    set_text(s.year, s.meta.date.as_deref().and_then(|d| d.get(..4)).unwrap_or(""));
    for (row, n) in s.track_nos.iter().enumerate() {
        let title = s.meta.tracks.get(n).map(|t| t.title.clone()).unwrap_or_default();
        lv_set(s.tracks, row, COL_TITLE, &title);
    }
}

// ------------------------------------------------------------- read disc --

fn read_disc() {
    let Some(drive) = selected_drive() else { return };
    let Some(gen) = with(|s| {
        if s.busy {
            return None;
        }
        s.busy = true;
        s.gen += 1;
        s.disc = None;
        s.results = OnlineResults::default();
        s.releases.clear();
        s.suggested = None;
        s.meta_source = None;
        set_cover(s, None);
        unsafe { SendMessageW(s.release, CB_RESETCONTENT, 0, 0) };
        enable(s.release, false);
        enable(s.rip_btn, false);
        Some(s.gen)
    })
    .flatten() else {
        return;
    };
    invalidate_cover();
    refresh_offset_ui();
    set_status("Reading the disc\u{2026}");
    run_bg("Reading CD\u{2026}", move |_db| {
        let res = match &drive {
            Drive::Real(p) => lime_ops::rip::open_drive(p).and_then(lime_ops::rip::inspect).map(|s| s.info().clone()),
            Drive::Demo => lime_ops::rip::inspect(lime_ops::rip::demo_drive()).map(|s| s.info().clone()),
        };
        Box::new(move || {
            let ok = with(|s| {
                s.busy = false;
                if s.gen != gen {
                    return false;
                }
                match res {
                    Ok(info) => {
                        s.meta = AlbumMetadata::placeholder(&info);
                        s.meta_source = info.cd_text.is_some().then(|| "CD-Text".to_string());
                        let lens = track_lengths(&info);
                        s.disc = Some((drive, info));
                        fill_tracks(s, &lens);
                        show_meta(s);
                        enable(s.rip_btn, !lens.is_empty());
                        set_text(s.status, &format!("{} audio tracks. Edit names if needed, then click Import.", lens.len()));
                        let cfg = drive_model(s).and_then(|m| app::settings().drive_offsets.get(&m).copied());
                        set_text(s.offset, &cfg.map(fmt_offset).unwrap_or_default());
                        true
                    }
                    Err(e) => {
                        lv_clear(s.tracks);
                        s.track_nos.clear();
                        enable(s.rip_btn, false);
                        set_text(s.status, &format!("Could not read the disc: {e}"));
                        false
                    }
                }
            })
            .unwrap_or(false);
            refresh_offset_ui();
            refresh_online_info();
            if ok {
                start_lookups();
            }
        })
    });
}

// --------------------------------------------------------------- lookups --

fn start_lookups() {
    let opts = online_opts();
    if !opts.any() {
        refresh_online_info();
        return;
    }
    let Some((gen, info)) = with(|s| {
        let info = s.disc.as_ref()?.1.clone();
        s.lookups_running = true;
        Some((s.gen, info))
    })
    .flatten() else {
        return;
    };
    refresh_online_info();
    run_bg("Looking the disc up online\u{2026}", move |_db| {
        let res = lime_ops::rip::lookup(&info, &opts);
        let cands = lime_ops::rip::release_candidates(&info, &res);
        Box::new(move || {
            let applied = with(|s| {
                if s.gen != gen {
                    return false;
                }
                s.lookups_running = false;
                s.suggested = lime_ops::rip::offset_suggestion(&res).map(|x| x.0);
                s.releases = cands;
                unsafe { SendMessageW(s.release, CB_RESETCONTENT, 0, 0) };
                for c in &s.releases {
                    combo_add(s.release, &c.label());
                }
                let cover = res.cover_art.clone();
                s.results = res;
                refresh_ar_column(s);
                if s.releases.is_empty() {
                    combo_add(s.release, "(no MusicBrainz match: CD-Text / manual entry)");
                    combo_set(s.release, 0);
                    enable(s.release, false);
                } else {
                    combo_set(s.release, 0);
                    enable(s.release, true);
                    apply_release(s, 0, cover);
                }
                true
            })
            .unwrap_or(false);
            if !applied {
                return;
            }
            invalidate_cover();
            refresh_offset_ui();
            refresh_online_info();
            if let Some(dir) = with(|s| s.auto_import.take()).flatten() {
                with(|s| set_text(s.out, &dir));
                start_rip();
            }
        })
    });
}

/// Apply release candidate `i` to the album fields and track titles;
/// `prefetched` is the cover from the lookup (used if it belongs to it).
fn apply_release(s: &mut St, i: usize, prefetched: Option<CoverArt>) {
    let Some(cand) = s.releases.get(i).cloned() else { return };
    let rel = cand.release.clone();
    let Some((_, info)) = &s.disc else { return };
    let info = info.clone();
    s.meta = rel.to_metadata(&info.toc);
    s.meta_source = Some(cand.source());
    show_meta(s);
    let have = prefetched.filter(|c| c.release_id == rel.id).or_else(|| s.cover.clone().filter(|c| c.release_id == rel.id));
    if have.is_some() || !rel.has_front_cover || !online_opts().use_cover_art() {
        set_cover(s, have);
        return;
    }
    set_cover(s, None);
    let (gen, id, opts) = (s.gen, rel.id.clone(), online_opts());
    run_bg("Fetching cover art\u{2026}", move |_db| {
        let c = lime_ops::rip::fetch_cover(&info, &id, &opts);
        Box::new(move || {
            with(|s| {
                let current = combo_sel(s.release).and_then(|i| s.releases.get(i)).map(|c| c.release.id.clone());
                if s.gen == gen && current.as_deref() == Some(id.as_str()) {
                    set_cover(s, c);
                }
            });
            invalidate_cover();
        })
    });
}

fn release_changed() {
    with(|s| {
        if let Some(i) = combo_sel(s.release) {
            apply_release(s, i, None);
        }
    });
    invalidate_cover();
}

fn enable_online() {
    app::update_settings(|s| {
        s.online.enabled = true;
        s.online_note_shown = true;
    });
    app::save_settings();
    with(|s| {
        show(s.note, false);
        show(s.note_btn, false);
        show(s.online_info, true);
    });
    refresh_online_info();
    let have_disc = with(|s| s.disc.is_some() && !s.busy).unwrap_or(false);
    if have_disc {
        start_lookups();
    }
}

// ---------------------------------------------------------------- offset --

fn apply_suggestion() {
    let Some(o) = with(|s| s.suggested).flatten() else { return };
    with(|s| set_text(s.offset, &fmt_offset(o)));
    save_offset(o);
    refresh_offset_ui();
}

fn detect_offset() {
    let Some((drive, results, gen, cancel)) = with(|s| {
        if s.busy || lime_ops::rip::ar_chunks(&s.results).is_none() {
            return None;
        }
        let (d, _) = s.disc.as_ref()?;
        let cancel = CancelToken::new();
        s.cancel = Some(cancel.clone());
        s.busy = true;
        enable(s.rip_btn, false);
        Some((d.clone(), s.results.clone(), s.gen, cancel))
    })
    .flatten() else {
        return;
    };
    refresh_offset_ui();
    set_status("Detecting the read offset (reading a few sectors of each track)\u{2026}");
    run_bg("Detecting read offset\u{2026}", move |_db| {
        let res = match &drive {
            Drive::Real(p) => lime_ops::rip::open_drive(p)
                .and_then(lime_ops::rip::inspect)
                .and_then(|mut s| lime_ops::rip::detect_offset(&mut s, &results, &cancel)),
            Drive::Demo => lime_ops::rip::inspect(lime_ops::rip::demo_drive())
                .and_then(|mut s| lime_ops::rip::detect_offset(&mut s, &results, &cancel)),
        };
        Box::new(move || {
            let found = with(|s| {
                s.busy = false;
                s.cancel = None;
                enable(s.rip_btn, !s.track_nos.is_empty());
                match &res {
                    Ok(d) => {
                        let msg = lime_ops::rip::detection_text(d);
                        set_text(s.status, &msg);
                        if let Some(o) = d.best().filter(|_| s.gen == gen) {
                            set_text(s.offset, &fmt_offset(o));
                            Some(o)
                        } else {
                            None
                        }
                    }
                    Err(e) => {
                        set_text(s.status, &format!("Offset detection failed: {e}"));
                        None
                    }
                }
            })
            .flatten();
            if let Some(o) = found {
                save_offset(o);
            }
            refresh_offset_ui();
        })
    });
}

// ------------------------------------------------------------------- rip --

fn rip_with<D: CdDrive>(d: D, req: &RipRequest, meta: &AlbumMetadata, cancel: &CancelToken) -> lime_ops::Result<lime_rip::RipOutcome> {
    let mut session = lime_ops::rip::inspect(d)?;
    lime_ops::rip::rip(
        &mut session,
        req,
        Some(meta),
        &mut |e| {
            let msg = match &e {
                lime_rip::RipEvent::Progress { track, pass, sectors_done, sectors_total } => {
                    Some(format!("Track {track:02} ({pass:?}): {}%", sectors_done * 100 / (*sectors_total).max(1)))
                }
                other => lime_ops::rip::describe_event(other),
            };
            if let Some(m) = msg {
                *PROGRESS.lock().unwrap() = Some(m);
            }
        },
        cancel,
    )
}

/// The album metadata as currently edited in the dialog.
fn edited_meta(s: &St) -> AlbumMetadata {
    let mut meta = s.meta.clone();
    let (artist, album, year) = (text(s.artist), text(s.album), text(s.year));
    if !artist.trim().is_empty() {
        meta.artist = artist.trim().to_string();
    }
    if !album.trim().is_empty() {
        meta.title = album.trim().to_string();
    }
    let year = year.trim();
    if year.is_empty() {
        meta.date = None;
    } else if meta.date.as_deref().and_then(|d| d.get(..4)) != Some(year) {
        meta.date = Some(year.to_string());
    }
    meta
}

fn start_rip() {
    let Some(drive) = selected_drive() else { return };
    let opts = online_opts();
    let Some((req, meta, cancel, offset_typed)) = with(|s| {
        if s.busy || s.disc.is_none() {
            return None;
        }
        let out = text(s.out);
        if out.trim().is_empty() {
            return None;
        }
        let mut req = RipRequest::new(PathBuf::from(out.trim()));
        req.format = if combo_sel(s.format) == Some(1) { RipFormat::Wav } else { RipFormat::Flac };
        req.mode = match combo_sel(s.mode) {
            Some(0) => ReadMode::Burst,
            Some(2) => ReadMode::Paranoid,
            _ => ReadMode::Secure,
        };
        req.test_and_copy = checked(s.test_copy);
        let sel: Vec<usize> = (0..lv_count(s.tracks)).filter(|&i| lv_checked(s.tracks, i)).collect();
        if sel.is_empty() {
            return None;
        }
        if sel.len() != s.track_nos.len() {
            req.tracks = sel.iter().filter_map(|i| s.track_nos.get(*i).copied()).collect();
        }
        let offset_typed = parse_offset(&text(s.offset));
        req.offset = offset_typed;
        // Verification data already looked up is reused; anything missing
        // (lookups still running) is fetched by the rip itself.
        let r = &s.results;
        if r.accuraterip.is_some() || r.ctdb.is_some() {
            req.verification = Some(r.verification());
        }
        req.online = OnlineOptions { musicbrainz: false, cover_art: false, ..opts.clone() };
        req.metadata_source = s.meta_source.clone();
        req.cover = s.cover.clone();
        let meta = edited_meta(s);
        let cancel = CancelToken::new();
        s.cancel = Some(cancel.clone());
        s.busy = true;
        enable(s.rip_btn, false);
        for row in 0..s.track_nos.len() {
            lv_set(s.tracks, row, COL_RESULT, if sel.contains(&row) { "waiting\u{2026}" } else { "" });
        }
        Some((req, meta, cancel, offset_typed))
    })
    .flatten() else {
        set_status("Read the disc and tick at least one track and choose an output folder first.");
        return;
    };
    if let Some(o) = offset_typed {
        let configured = with(|s| drive_model(s)).flatten().and_then(|m| app::settings().drive_offsets.get(&m).copied());
        if configured != Some(o) {
            save_offset(o);
        }
    }
    refresh_offset_ui();
    set_status("Importing\u{2026}");
    let root = req.output_dir.clone();
    run_bg("Ripping CD\u{2026}", move |db| {
        let res = match &drive {
            Drive::Real(p) => lime_ops::rip::open_drive(p).and_then(|d| rip_with(d, &req, &meta, &cancel)),
            Drive::Demo => rip_with(lime_ops::rip::demo_drive(), &req, &meta, &cancel),
        };
        let added = match &res {
            Ok(o) => lime_ops::rip::add_to_library(db, o).map_err(|e| e.to_string()),
            Err(_) => Ok(0),
        };
        Box::new(move || {
            let msg = match (&res, &added) {
                (Ok(o), Ok(n)) => format!(
                    "Done: {}. {n} songs added to the library.\n{}",
                    lime_ops::rip::outcome_summary(o, &root),
                    lime_ops::rip::verification_summary(o)
                ),
                (Ok(o), Err(e)) => format!("Ripped {} but adding to the library failed: {e}", lime_ops::rip::outcome_summary(o, &root)),
                (Err(e), _) => format!("Rip failed: {e}"),
            };
            with(|s| {
                s.busy = false;
                s.cancel = None;
                enable(s.rip_btn, true);
                set_text(s.status, &msg);
                for row in 0..s.track_nos.len() {
                    lv_set(s.tracks, row, COL_RESULT, "");
                }
                if let Ok(o) = &res {
                    for t in &o.tracks {
                        if let Some(row) = s.track_nos.iter().position(|n| *n == t.track) {
                            let (ar, ct) = lime_ops::rip::track_result_text(t);
                            lv_set(s.tracks, row, COL_AR, &ar);
                            let crc = format!("CRC {:08X}", t.sums.crc32);
                            lv_set(s.tracks, row, COL_RESULT, &if ct.is_empty() { crc } else { format!("{ct}, {crc}") });
                        }
                    }
                }
            });
            refresh_offset_ui();
            crate::tools::refresh_all();
        })
    });
}

/// End of an in-place title edit: keep the new title.
fn title_edited(row: usize, title: &str) {
    with(|s| {
        if let Some(n) = s.track_nos.get(row).copied() {
            s.meta.tracks.entry(n).or_default().title = title.trim().to_string();
        }
    });
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = loword(wp);
            let code = hiword(wp) as u32;
            match id {
                ID_READ => read_disc(),
                ID_RIP => start_rip(),
                ID_APPLY => apply_suggestion(),
                ID_DETECT => detect_offset(),
                ID_ENABLE_ONLINE => enable_online(),
                ID_DRIVE if code == CBN_SELCHANGE => drive_changed(),
                ID_RELEASE if code == CBN_SELCHANGE => release_changed(),
                117 if code == EN_CHANGE => refresh_offset_ui(),
                ID_STOP => {
                    with(|s| {
                        if let Some(c) = &s.cancel {
                            c.cancel();
                            set_text(s.status, "Stopping\u{2026}");
                        }
                    });
                }
                ID_BROWSE => {
                    if let Some(p) = crate::win::pick_folder("Save ripped files to") {
                        with(|s| set_text(s.out, &p));
                    }
                }
                x if x == IDCANCEL as usize => {
                    if with(|s| s.busy).unwrap_or(false) {
                        crate::win::message_box("A disc operation is still running. Click Stop first and wait for it to finish.");
                    } else {
                        close(h);
                    }
                }
                _ => {}
            }
            0
        }
        WM_NOTIFY => {
            let hdr = &*(lp as *const NMHDR);
            if hdr.idFrom == ID_TRACKS && hdr.code == LVN_ENDLABELEDITW {
                let di = &*(lp as *const NMLVDISPINFOW);
                if di.item.pszText.is_null() {
                    return 0;
                }
                let mut n = 0;
                while *di.item.pszText.add(n) != 0 {
                    n += 1;
                }
                let t = String::from_utf16_lossy(std::slice::from_raw_parts(di.item.pszText, n));
                if t.trim().is_empty() {
                    return 0;
                }
                title_edited(di.item.iItem.max(0) as usize, &t);
                return 1;
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(h, &mut ps);
            let b = cover_rect();
            let (well, edge, dim) = crate::dark::well_colors();
            FillRect(dc, &b, well);
            FrameRect(dc, &b, edge);
            let drawn = with(|s| {
                if let Some((pw, ph, bgra)) = &s.preview {
                    let r = crate::gfx::fit(*pw, *ph, b.left + 1, b.top + 1, b.right - b.left - 2, b.bottom - b.top - 2);
                    crate::gfx::draw_bgra(dc, r, *pw, *ph, bgra);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if !drawn {
                let mut r = b;
                let t: Vec<u16> = "No cover".encode_utf16().collect();
                SetBkMode(dc, TRANSPARENT as i32);
                SelectObject(dc, crate::win::ui(|u| u.font) as HGDIOBJ);
                SetTextColor(dc, dim);
                DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            EndPaint(h, &ps);
            0
        }
        WM_TIMER => {
            if let Some(p) = PROGRESS.lock().unwrap().take() {
                with(|s| {
                    if s.busy {
                        set_text(s.status, &p);
                    }
                });
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_parse_and_format() {
        assert_eq!(parse_offset("+6"), Some(6));
        assert_eq!(parse_offset(" -667 "), Some(-667));
        assert_eq!(parse_offset(""), None);
        assert_eq!(parse_offset("abc"), None);
        assert_eq!(fmt_offset(6), "+6");
        assert_eq!(fmt_offset(0), "+0");
        assert_eq!(fmt_offset(-30), "-30");
    }
}
