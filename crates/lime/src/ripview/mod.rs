//! CD import as a view in the main window (sidebar ▸ DEVICES ▸ a drive).
//!
//! The hero is the disc itself ([`disc`], GPU): it slides in when a disc is
//! inserted, turns with the read speed while ripping, a read head follows
//! the LBA and trouble spots appear where they physically are. Beside it the
//! album header (editable in place, release picker strip, verification
//! badges) and an LCD with the live readout; below, the track list that
//! turns into the rip monitor and ends with result badges; a finish card
//! with a quality score; a settings drawer and a one-time drive setup card.
//!
//! Drive / network / rip work runs on worker threads ([`run_bg`]); live rip
//! progress is shared through [`model::Live`]. Every disc read bumps the
//! slot's generation so late results for an older disc are dropped.
//!
//! Inserting a disc (`WM_DEVICECHANGE` media arrival) shows it here, looks
//! it up and — with "Show & rip" — rips it and ejects it (batch ripping).
//! The simulated drive ([`sim`], `LIME_RIP_SIM=1` or the debug commands)
//! exercises everything without a real drive.

pub mod disc;
pub mod model;
pub mod sim;
mod ui;
mod view;

use crate::app::{self, Source};
use crate::tools::run_bg;
use lime_ops::rip::{Candidate, OnlineResults};
use lime_rip::drive::{CdDrive, DriveCapabilities};
use lime_rip::session::{AlbumMetadata, DiscInfo, RipOutcome};
use lime_rip::verify::musicbrainz::CoverArt;
use lime_rip::profile::{DriveDb, DriveProfile, OffsetStatus, ProbeOptions};
use lime_rip::CancelToken;
use lime_ops::rip::pipeline::{self, AlbumRipRequest, AlbumRipResult, CopyTarget, LibraryTarget};
use model::{Finish, Live, RipSettings, TrackResult};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;

// ----------------------------------------------------------------- state --

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    /// A real drive (`F:`).
    Real(String),
    /// The simulated showcase drive.
    Sim,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DiscState {
    /// Not looked at yet (real drives are only touched when asked).
    Unknown,
    Empty,
    Reading,
    Ready,
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Lookup {
    Off,
    Running,
    Done,
}

#[derive(Clone, Debug)]
pub(crate) struct TrackRow {
    pub number: u8,
    pub secs: u32,
    pub selected: bool,
    pub pre_emphasis: bool,
    pub isrc: Option<String>,
}

pub(crate) struct RipRun {
    pub live: Arc<Mutex<Live>>,
    pub cancel: CancelToken,
    pub running: bool,
    pub results: BTreeMap<u8, TrackResult>,
    pub finish: Option<Finish>,
    pub auto: bool,
    /// The finished rip (for re-ripping its failed tracks).
    pub outcome: Option<RipOutcome>,
}

pub(crate) struct Disc {
    pub info: DiscInfo,
    /// Simulated album index.
    pub album: Option<usize>,
    pub meta: AlbumMetadata,
    pub label: String,
    pub source: Option<String>,
    pub releases: Vec<Candidate>,
    pub release: Option<usize>,
    /// Release id → (decoded thumbnail).
    pub thumbs: HashMap<String, disc::Art>,
    pub cover: Option<CoverArt>,
    pub art: Option<disc::Art>,
    pub results: OnlineResults,
    pub lookup: Lookup,
    pub tracks: Vec<TrackRow>,
    pub htoa_secs: u32,
    pub rip_htoa: bool,
    pub rip: Option<RipRun>,
    pub note: Option<String>,
    /// Detecting the offset.
    pub detecting: bool,
}

impl Disc {
    pub fn compilation(&self) -> bool {
        let a = &self.meta.artist;
        a.eq_ignore_ascii_case("various artists") || self.meta.tracks.values().any(|t| t.artist.as_ref().is_some_and(|x| x != a))
    }
    pub fn ripping(&self) -> bool {
        self.rip.as_ref().is_some_and(|r| r.running)
    }
    pub fn total_secs(&self) -> u32 {
        self.tracks.iter().map(|t| t.secs).sum()
    }
    pub fn title(&self) -> String {
        if self.meta.title.trim().is_empty() || self.meta.title.starts_with("Unknown") {
            String::new()
        } else {
            self.meta.title.clone()
        }
    }
}

pub(crate) struct Slot {
    pub id: String,
    pub kind: Kind,
    pub model: Option<String>,
    pub caps: Option<DriveCapabilities>,
    pub state: DiscState,
    pub disc: Option<Disc>,
    pub gen: u64,
    /// A disc arrived (media arrival) and has not been ejected since.
    pub arrived: bool,
    /// Probed drive profile and the offset evidence (`DriveDb`).
    pub profile: Option<DriveProfile>,
    pub offset_status: Option<OffsetStatus>,
}

impl Slot {
    pub fn letter(&self) -> String {
        match &self.kind {
            Kind::Real(p) => p.trim_end_matches(['\\', ':']).chars().last().map(|c| format!("{c}:")).unwrap_or_else(|| p.clone()),
            Kind::Sim => "Demo".into(),
        }
    }

    /// Sidebar label: the album when known, else the drive.
    pub fn label(&self) -> String {
        if let Some(t) = self.disc.as_ref().map(|d| d.title()).filter(|t| !t.is_empty()) {
            return t;
        }
        match &self.kind {
            Kind::Sim => "Demo Drive".into(),
            Kind::Real(_) => format!("CD Drive ({})", self.letter()),
        }
    }

    /// Offset in use: set by the user (settings), else the drive database's.
    pub fn configured_offset(&self) -> Option<i32> {
        self.model.as_ref().and_then(|m| app::settings().drive_offsets.get(m).copied()).or_else(|| self.offset_status.as_ref().and_then(|s| s.offset))
    }

    /// Key discs agreeing with `offset`.
    pub fn confirmations(&self, offset: i32) -> usize {
        self.offset_status.as_ref().filter(|s| s.offset == Some(offset)).map_or(0, |s| s.agreeing)
    }
}

/// One disc of this session's batch.
#[derive(Clone, Debug)]
pub(crate) struct SessionDisc {
    pub title: String,
    pub tracks: usize,
    pub accurate: usize,
    pub score: u8,
    pub failed: usize,
}

#[derive(Default)]
pub(crate) struct St {
    pub hwnd: HWND,
    pub disc_hwnd: HWND,
    pub edit: HWND,
    pub slots: Vec<Slot>,
    pub sel: usize,
    pub session: Vec<SessionDisc>,
    pub view: view::ViewSt,
    pub glint: u32,
    pub sim_on: bool,
    /// Debug: never eject after an automatic rip (finish card screenshots).
    pub keep_disc: bool,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

pub(crate) fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

pub(crate) fn rip_settings() -> RipSettings {
    app::settings().rip
}

pub(crate) fn update_rip_settings(f: impl FnOnce(&mut RipSettings)) {
    app::update_settings(|s| f(&mut s.rip));
    app::save_settings();
}

// -------------------------------------------------------------- windows --

pub fn create(main: HWND) {
    view::register();
    disc::register();
    let h = view::create_window(main);
    let dh = disc::create(h);
    let edit = view::create_edit(h);
    let sim = std::env::var_os("LIME_RIP_SIM").is_some();
    let sim_only = std::env::var_os("LIME_RIP_SIM_ONLY").is_some();
    let mut slots: Vec<Slot> = Vec::new();
    if !sim_only {
        for l in optical_letters() {
            slots.push(Slot { id: format!("{l}:"), kind: Kind::Real(format!("{l}:")), model: None, caps: None, state: DiscState::Unknown, disc: None, gen: 0, arrived: false, profile: None, offset_status: None });
        }
    }
    with(|s| {
        s.hwnd = h;
        s.disc_hwnd = dh;
        s.edit = edit;
        s.slots = slots;
        s.sim_on = false;
    });
    if sim || sim_only {
        enable_sim();
    }
}

/// Optical drive letters (no device is opened).
fn optical_letters() -> Vec<char> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i as u8) as char)
        .filter(|c| {
            let p: Vec<u16> = format!("{c}:\\\0").encode_utf16().collect();
            unsafe { GetDriveTypeW(p.as_ptr()) == 5 /* DRIVE_CDROM */ }
        })
        .collect()
}

fn enable_sim() {
    let added = with(|s| {
        if s.slots.iter().any(|x| x.kind == Kind::Sim) {
            return false;
        }
        let info = sim::drive_info();
        s.slots.push(Slot { id: "sim".into(), kind: Kind::Sim, model: Some(info.display_name()), caps: None, state: DiscState::Unknown, disc: None, gen: 0, arrived: false, profile: None, offset_status: None });
        s.sim_on = true;
        true
    })
    .unwrap_or(false);
    if added {
        crate::sidebar::refresh();
    }
}

pub fn shown() -> bool {
    matches!(app::source(), Source::Device(_))
}

fn hwnd() -> HWND {
    with(|s| s.hwnd).unwrap_or(std::ptr::null_mut())
}

/// Main layout: place the view (shown) or hide it.
pub fn layout(x: i32, y: i32, cw: i32, ch: i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let h = hwnd();
    if h.is_null() {
        return;
    }
    unsafe {
        if shown() {
            SetWindowPos(h, std::ptr::null_mut(), x, y, cw, ch, SWP_NOZORDER | SWP_NOACTIVATE);
            ShowWindow(h, SW_SHOW);
            view::relayout();
        } else {
            ShowWindow(h, SW_HIDE);
        }
    }
    disc::kick();
}

pub(crate) fn refresh() {
    let h = hwnd();
    if !h.is_null() {
        unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(h, std::ptr::null(), 0) };
    }
    disc::kick();
}

fn sidebar_refresh() {
    crate::sidebar::refresh();
}

/// Sidebar rows: (label, source, icon) — icon 10 = drive, 11 = ripping.
pub fn devices() -> Vec<(String, Source, u8)> {
    with(|s| s.slots.iter().map(|x| (x.label(), Source::Device(x.id.clone()), if x.disc.as_ref().is_some_and(|d| d.ripping()) { 11 } else { 10 })).collect()).unwrap_or_default()
}

/// status: what a drive row shows — "no disc" (dimmed), the disc, a
/// spinner while reading / ripping (with %), a red diamond on errors.
pub fn device_status(id: &str) -> Option<crate::status::Indicator> {
    use crate::status::{Dot, Indicator};
    with(|s| {
        let x = s.slots.iter().find(|x| x.id == id)?;
        let drive = match &x.kind {
            Kind::Real(_) => format!("Drive {}", x.letter()),
            Kind::Sim => "Demo drive".into(),
        };
        if let Some(d) = &x.disc {
            if let Some(r) = d.rip.as_ref().filter(|r| r.running) {
                let (p, track, n) = r.live.lock().map(|l| (l.progress(), l.track, l.tracks.len())).unwrap_or((0.0, None, 0));
                let pct = (p * 100.0).round().clamp(0.0, 100.0) as u8;
                let t = track.map(|t| format!(" \u{b7} track {t} of {n}")).unwrap_or_default();
                return Some(Indicator { spin: true, pct: Some(pct), tip: format!("Ripping {}: {pct}%{t}", d.label), ..Default::default() });
            }
            let title = d.title();
            let what = if title.is_empty() { "Audio CD".to_string() } else { title };
            return Some(Indicator::tip(format!("{drive}: {what} \u{b7} {} tracks, {}:{:02}", d.tracks.len(), d.total_secs() / 60, d.total_secs() % 60)));
        }
        Some(match &x.state {
            DiscState::Empty => Indicator { note: Some("no disc".into()), dim: true, tip: format!("{drive}: no disc"), ..Default::default() },
            DiscState::Reading => Indicator { spin: true, tip: format!("{drive}: reading the disc\u{2026}"), ..Default::default() },
            DiscState::Error(e) => Indicator { dot: Some(Dot::Error), tip: format!("{drive}: {e}"), ..Default::default() },
            DiscState::Unknown | DiscState::Ready => Indicator::tip(format!("{drive}: click to look at the disc")),
        })
    })
    .flatten()
}

/// The sidebar selected a drive.
pub fn on_show() {
    let Source::Device(id) = app::source() else { return };
    let read = with(|s| {
        let i = s.slots.iter().position(|x| x.id == id)?;
        s.sel = i;
        s.view.scroll = 0;
        Some((i, s.slots[i].state == DiscState::Unknown))
    })
    .flatten();
    view::relayout();
    refresh();
    if let Some((i, true)) = read {
        read_disc(i, false);
    }
}

/// File ▸ Rip CD: show the first drive with a disc (or the first drive).
pub fn open() {
    if with(|s| s.slots.is_empty()).unwrap_or(true) {
        enable_sim();
    }
    let id = with(|s| s.slots.iter().find(|x| x.disc.is_some()).or(s.slots.first()).map(|x| x.id.clone())).flatten();
    if let Some(id) = id {
        app::set_source(Source::Device(id));
    }
}

/// Main poll timer (100 ms): repaint while something moves.
pub fn poll() {
    // status: the drive row (spinner + %) repaints itself via crate::status.
    let (busy, _ripping) = with(|s| {
        let ripping = s.slots.iter().any(|x| x.disc.as_ref().is_some_and(|d| d.ripping()));
        let busy = ripping || s.slots.iter().any(|x| x.state == DiscState::Reading || x.disc.as_ref().is_some_and(|d| d.lookup == Lookup::Running || d.detecting));
        (busy, ripping)
    })
    .unwrap_or((false, false));
    if busy && shown() {
        view::follow_current();
        refresh();
    }
}

pub fn shutdown() {
    with(|s| {
        for x in &s.slots {
            if let Some(r) = x.disc.as_ref().and_then(|d| d.rip.as_ref()) {
                r.cancel.cancel();
            }
        }
    });
    disc::shutdown();
}

/// What the disc window shows.
pub(crate) fn scene() -> disc::Scene {
    with(|s| {
        let Some(slot) = s.slots.get(s.sel) else { return disc::Scene::default() };
        let reading = slot.state == DiscState::Reading;
        // While the TOC is read the disc is known to be there only after a
        // media arrival (or in the simulated tray).
        let known = slot.arrived || (slot.kind == Kind::Sim && sim::loaded().is_some());
        let mut sc = disc::Scene { glint: s.glint, busy: reading, present: reading && known, ..Default::default() };
        if let Some(d) = &slot.disc {
            sc.present = true;
            sc.art = d.art.clone();
            sc.busy |= d.lookup == Lookup::Running || d.detecting;
            if let Some(r) = &d.rip {
                sc.live = Some(r.live.clone());
                sc.ripping = r.running;
                sc.outcome = r.finish.as_ref().map(|f| f.level());
                let (a, b) = r.live.lock().map(|l| (l.tracks.values().map(|t| t.first).min().unwrap_or(0), l.tracks.values().map(|t| t.end).max().unwrap_or(1))).unwrap_or((0, 1));
                let span = (b - a).max(1) as f32;
                sc.ticks = r.live.lock().map(|l| l.tracks.values().skip(1).map(|t| (t.first - a) as f32 / span).collect()).unwrap_or_default();
            }
        }
        sc
    })
    .unwrap_or_default()
}

// ---------------------------------------------------------------- disc --

fn meta_label(rel: Option<&lime_rip::verify::musicbrainz::MbRelease>) -> String {
    let Some(r) = rel else { return String::new() };
    let mut parts: Vec<String> = Vec::new();
    if let Some(l) = &r.label {
        parts.push(l.clone());
    }
    if let Some(c) = &r.catalog_number {
        parts.push(c.clone());
    }
    if let Some(c) = &r.country {
        parts.push(c.clone());
    }
    parts.join(" \u{00b7} ")
}

fn new_disc(info: DiscInfo, album: Option<usize>) -> Disc {
    let meta = AlbumMetadata::placeholder(&info);
    let toc = &info.toc;
    let tracks: Vec<TrackRow> = toc
        .audio_tracks()
        .map(|t| TrackRow {
            number: t.number,
            secs: ((toc.track_end(t.number).unwrap_or(toc.leadout) - t.start).max(0) / 75) as u32,
            selected: true,
            pre_emphasis: t.pre_emphasis,
            isrc: info.layout.track(t.number).and_then(|x| x.isrc.clone()),
        })
        .collect();
    let htoa = (info.layout.htoa_sectors() / 75) as u32;
    Disc {
        source: info.cd_text.is_some().then(|| "CD-Text".to_string()),
        info,
        album,
        meta,
        label: String::new(),
        releases: Vec::new(),
        release: None,
        thumbs: HashMap::new(),
        cover: None,
        art: None,
        results: OnlineResults::default(),
        lookup: Lookup::Off,
        tracks,
        htoa_secs: htoa,
        rip_htoa: htoa >= 4,
        rip: None,
        note: None,
        detecting: false,
    }
}

fn decode_art(data: &[u8]) -> Option<disc::Art> {
    let img = lime_art::decode(data)?;
    let mut bgra = img.pixels;
    for p in bgra.chunks_exact_mut(4) {
        p.swap(0, 2);
        p[3] = 255;
    }
    Some((crate::gpu::util::key_of(data), img.width, img.height, Arc::new(bgra)))
}

fn drive_db() -> DriveDb {
    DriveDb::load(&pipeline::drive_db_path()).unwrap_or_default()
}

/// Read the disc (TOC, gaps, ISRC/MCN, CD-Text); probe the drive the first
/// time it is seen (stored in the drive database).
fn inspect_probe<D: CdDrive>(d: D) -> Result<(DiscInfo, Option<DriveProfile>, OffsetStatus), String> {
    let mut s = lime_ops::rip::inspect(d).map_err(|e| e.to_string())?;
    let mut db = drive_db();
    let drive = s.info().drive.clone();
    let mut profile = db.get(&drive).and_then(|r| r.profile.clone());
    if profile.is_none() {
        if let Ok(p) = pipeline::probe_and_store(&mut s, &mut db, &ProbeOptions::default(), &CancelToken::new()) {
            let _ = db.save(&pipeline::drive_db_path());
            profile = Some(p);
        }
    }
    let status = db.offset_status(&drive);
    Ok((s.info().clone(), profile, status))
}

/// Read the disc in slot `i` (TOC, gaps, CD-Text, drive capabilities),
/// then look it up; `auto` = rip once the lookups are done.
pub(crate) fn read_disc(i: usize, auto: bool) {
    let Some((kind, gen)) = with(|s| {
        let slot = s.slots.get_mut(i)?;
        if slot.disc.as_ref().is_some_and(|d| d.ripping()) {
            return None;
        }
        slot.gen += 1;
        slot.state = DiscState::Reading;
        slot.disc = None;
        Some((slot.kind.clone(), slot.gen))
    })
    .flatten() else {
        return;
    };
    refresh();
    run_bg("Reading CD\u{2026}", move |_db| {
        let res: Result<(DiscInfo, Option<usize>, Option<DriveProfile>, OffsetStatus), String> = match &kind {
            Kind::Sim => match sim::loaded() {
                None => Err(String::new()),
                Some(a) => inspect_probe(sim::drive(a)).map(|(i, p, o)| (i, Some(a), p, o)),
            },
            Kind::Real(p) => lime_ops::rip::open_drive(p).map_err(|e| e.to_string()).and_then(inspect_probe).map(|(i, p, o)| (i, None, p, o)),
        };
        Box::new(move || {
            let ok = with(|s| {
                let slot = s.slots.get_mut(i)?;
                if slot.gen != gen {
                    return None;
                }
                match res {
                    Ok((info, album, profile, status)) => {
                        slot.model = Some(info.drive.display_name());
                        if let Some(p) = &profile {
                            slot.caps = Some(p.capabilities.clone());
                        }
                        slot.profile = profile.or(slot.profile.take());
                        slot.offset_status = Some(status);
                        slot.disc = Some(new_disc(info, album));
                        slot.state = DiscState::Ready;
                        Some(true)
                    }
                    Err(e) => {
                        let empty = e.is_empty() || e.to_ascii_lowercase().contains("no disc") || e.contains("not ready") || e.contains("0x3a");
                        slot.state = if empty { DiscState::Empty } else { DiscState::Error(e) };
                        Some(false)
                    }
                }
            })
            .flatten()
            .unwrap_or(false);
            view::relayout();
            refresh();
            sidebar_refresh();
            if ok {
                start_lookup(i, false, auto);
            }
        })
    });
}

/// Online lookups (MusicBrainz, cover art, AccurateRip, CTDB, offset).
/// `mb_only` = MusicBrainz retry.
pub(crate) fn start_lookup(i: usize, mb_only: bool, auto: bool) {
    let mut opts = app::settings().online.options();
    if mb_only {
        opts.accuraterip = false;
        opts.ctdb = false;
    }
    let job = with(|s| {
        let slot = s.slots.get_mut(i)?;
        let d = slot.disc.as_mut()?;
        if !opts.any() {
            d.lookup = Lookup::Off;
            return None;
        }
        d.lookup = Lookup::Running;
        Some((d.info.clone(), d.album, slot.gen))
    })
    .flatten();
    let Some((info, album, gen)) = job else {
        refresh();
        if auto {
            start_rip(i, true);
        }
        return;
    };
    refresh();
    run_bg("Looking the disc up online\u{2026}", move |_db| {
        let opts = pipeline::with_cache(opts);
        let (res, thumbs) = match album {
            Some(a) => {
                let get = sim::http_get(a, &info);
                let r = if mb_only {
                    OnlineResults { musicbrainz: Some(lime_rip::online::retry_musicbrainz_with(&info, &opts, &get)), ..Default::default() }
                } else {
                    lime_rip::online::lookup_all_with(&info, &opts, &get)
                };
                let cands = lime_ops::rip::release_candidates(&info, &r);
                let mut th = Vec::new();
                if opts.use_cover_art() {
                    for c in cands.iter().take(6) {
                        if let Ok(cv) = lime_rip::verify::musicbrainz::fetch_front_cover(&c.release.id, &get) {
                            th.push((c.release.id.clone(), cv));
                        }
                    }
                }
                (r, th)
            }
            None => {
                let r = if mb_only {
                    OnlineResults { musicbrainz: Some(pipeline::retry_musicbrainz(&info, &opts)), ..Default::default() }
                } else {
                    lime_ops::rip::lookup(&info, &opts)
                };
                let cands = lime_ops::rip::release_candidates(&info, &r);
                let mut th = Vec::new();
                if let Some(c) = &r.cover_art {
                    th.push((c.release_id.clone(), c.clone()));
                }
                for c in cands.iter().skip(1).take(4).filter(|c| c.release.has_front_cover) {
                    if let Some(cv) = lime_ops::rip::fetch_cover(&info, &c.release.id, &opts) {
                        th.push((c.release.id.clone(), cv));
                    }
                }
                (r, th)
            }
        };
        let cands = lime_ops::rip::release_candidates(&info, &res);
        let decoded: Vec<(String, CoverArt, Option<disc::Art>)> = thumbs.into_iter().map(|(id, c)| {
            let a = decode_art(&c.data);
            (id, c, a)
        }).collect();
        Box::new(move || {
            let go = with(|s| {
                let slot = s.slots.get_mut(i)?;
                if slot.gen != gen {
                    return None;
                }
                let d = slot.disc.as_mut()?;
                d.lookup = Lookup::Done;
                if mb_only {
                    d.results.musicbrainz = res.musicbrainz.clone();
                    if res.cover_art.is_some() {
                        d.results.cover_art = res.cover_art.clone();
                    }
                } else {
                    d.results = res;
                }
                for (id, cv, art) in decoded {
                    if let Some(a) = art {
                        d.thumbs.insert(id.clone(), a);
                    }
                    if d.cover.is_none() {
                        d.cover = Some(cv);
                    }
                }
                if !cands.is_empty() {
                    d.releases = cands;
                    apply_release(d, 0);
                }
                Some(())
            })
            .flatten()
            .is_some();
            view::relayout();
            refresh();
            sidebar_refresh();
            if go && auto {
                start_rip(i, true);
            }
        })
    });
}

/// Use release candidate `k` for the album fields, titles and cover.
pub(crate) fn apply_release(d: &mut Disc, k: usize) {
    let Some(c) = d.releases.get(k).cloned() else { return };
    let old_sel: Vec<bool> = d.tracks.iter().map(|t| t.selected).collect();
    d.meta = c.release.to_metadata(&d.info.toc);
    d.source = Some(c.source());
    d.release = Some(k);
    d.label = meta_label(Some(&c.release));
    for (t, s) in d.tracks.iter_mut().zip(old_sel) {
        t.selected = s;
    }
    if let Some(a) = d.thumbs.get(&c.release.id).cloned() {
        d.art = Some(a);
        if let Some(cv) = &d.cover {
            if cv.release_id != c.release.id {
                d.cover = None;
            }
        }
    }
}

pub(crate) fn select_release(k: usize) {
    with(|s| {
        if let Some(d) = s.slots.get_mut(s.sel).and_then(|x| x.disc.as_mut()) {
            if !d.ripping() {
                apply_release(d, k);
            }
        }
    });
    refresh();
    sidebar_refresh();
}

// ----------------------------------------------------------------- rip --

pub(crate) fn output_root(rs: &RipSettings) -> PathBuf {
    if !rs.folder.trim().is_empty() {
        return PathBuf::from(rs.folder.trim());
    }
    app::with(|a| a.db.folders().ok().and_then(|f| f.into_iter().next()))
        .flatten()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::var("USERPROFILE").map(|p| PathBuf::from(p).join("Music")).unwrap_or_default())
}

/// Start ripping the selected tracks of slot `i`.
pub(crate) fn start_rip(i: usize, auto: bool) {
    rip_job(i, auto, None);
}

/// Re-rip the failed tracks of the last rip of the selected drive.
pub(crate) fn start_rerip() {
    let Some((i, prev)) = with(|s| {
        let i = s.sel;
        let r = s.slots.get(i)?.disc.as_ref()?.rip.as_ref()?;
        let o = r.outcome.clone()?;
        let failed = r.finish.as_ref().map(|f| f.failed.clone()).unwrap_or_default();
        Some((i, (o, failed)))
    })
    .flatten() else {
        return;
    };
    rip_job(i, false, Some(prev));
}

/// The album request for the current settings.
fn album_request(rs: &RipSettings, d: &Disc, offset: Option<i32>, sim: bool, info_db: Option<&DriveDb>) -> AlbumRipRequest {
    let root = output_root(rs);
    let mut base = lime_ops::rip::RipRequest::new(root.clone());
    base.tracks = if d.tracks.iter().all(|t| t.selected) { Vec::new() } else { d.tracks.iter().filter(|t| t.selected).map(|t| t.number).collect() };
    base.mode = rs.read_mode();
    base.offset = offset;
    base.test_and_copy = rs.test_and_copy;
    let r = &d.results;
    if r.accuraterip.is_some() || r.ctdb.is_some() {
        base.verification = Some(r.verification());
    }
    // Verification data missing: the rip may fetch it (not for the simulated
    // drive, which is answered from its own responses).
    if !sim {
        base.online = pipeline::with_cache(lime_rip::OnlineOptions { musicbrainz: false, cover_art: false, ..app::settings().online.options() });
    }
    base.metadata_source = d.source.clone();
    base.cover = d.cover.clone();
    let mut req = AlbumRipRequest::new(base);
    if let Some(db) = info_db {
        let mut ro = db.read_options(&d.info.drive);
        ro.mode = rs.read_mode();
        req.read = Some(ro);
        req.drive_profile = db.get(&d.info.drive).and_then(|x| x.profile.as_ref()).map(|p| p.summary_line());
    }
    req.extras.nfo = rs.nfo;
    req.extras.sfv = rs.sfv;
    req.extras.md5 = rs.md5;
    req.extras.sha256 = rs.sha256;
    req.extras.cover = rs.cover_jpg;
    req.extras.state_json = true;
    req.cover_jpeg = rs.cover_jpg;
    req.replaygain = rs.replaygain;
    req.rip_htoa = d.rip_htoa;
    if rs.alac {
        req.copies.push(CopyTarget { profile: lime_encode::Profile::Alac, root: root.join("ALAC") });
    }
    if rs.aac {
        req.copies.push(CopyTarget { profile: lime_encode::Profile::Aac { kbps: 256 }, root: root.join("AAC") });
    }
    let template = if rs.template.trim().is_empty() || rs.template.trim() == model::DEFAULT_TEMPLATE { lime_organize::Template::Default } else { lime_organize::Template::Custom(rs.template.trim().to_string()) };
    req.library = Some(LibraryTarget { root, template, overwrite: false });
    req
}

/// Worker side: rip (or re-rip), then record this disc as a key disc for
/// the drive's offset when AccurateRip confirms the rip.
fn run_album<D: CdDrive>(
    drive: D,
    req: &AlbumRipRequest,
    meta: &AlbumMetadata,
    prev: Option<&(RipOutcome, Vec<u8>)>,
    results: &OnlineResults,
    db: Option<&mut lime_db::Db>,
    events: &mut dyn FnMut(lime_rip::RipEvent),
    cancel: &CancelToken,
) -> Result<(AlbumRipResult, Option<OffsetStatus>), String> {
    let mut s = lime_ops::rip::inspect(drive).map_err(|e| e.to_string())?;
    let res = match prev {
        Some((o, tracks)) => pipeline::rerip_album(&mut s, o, Some(tracks), req, meta, db, events, cancel),
        None => pipeline::rip_album(&mut s, req, meta, db, events, cancel),
    }
    .map_err(|e| e.to_string())?;
    let mut status = None;
    let accurate = res.outcome.tracks.iter().filter(|t| t.accuraterip.as_ref().is_some_and(|a| a.status == lime_rip::verify::accuraterip::ArStatus::Accurate)).count();
    if prev.is_none() && accurate > 0 && lime_ops::rip::ar_chunks(results).is_some() && !cancel.is_cancelled() {
        let mut ddb = drive_db();
        if let Ok((_, st)) = pipeline::confirm_offset(&mut s, results, &mut ddb, cancel) {
            let _ = ddb.save(&pipeline::drive_db_path());
            status = Some(st);
        }
    }
    Ok((res, status))
}

fn rip_job(i: usize, auto: bool, prev: Option<(RipOutcome, Vec<u8>)>) {
    let rs = rip_settings();
    let ddb = drive_db();
    let job = with(|s| {
        let slot = s.slots.get_mut(i)?;
        let offset = slot.configured_offset();
        let kind = slot.kind.clone();
        let gen = slot.gen;
        let speed_scale = if kind == Kind::Sim { 1.0 / sim::accel() } else { 1.0 };
        let d = slot.disc.as_mut()?;
        if d.ripping() {
            return None;
        }
        let sel: Vec<u8> = match &prev {
            Some((_, t)) => t.clone(),
            None => d.tracks.iter().filter(|t| t.selected).map(|t| t.number).collect(),
        };
        if sel.is_empty() && !d.rip_htoa {
            return None;
        }
        // Provisional jobs until the back end's plan arrives.
        let toc = &d.info.toc;
        let mut jobs: Vec<(u8, i32, i32)> = Vec::new();
        if (d.rip_htoa && d.htoa_secs > 0 && sel.contains(&1) && prev.is_none()) || sel.contains(&0) {
            jobs.push((0, 0, toc.track(1).map(|t| t.start).unwrap_or(0)));
        }
        for &n in sel.iter().filter(|n| **n > 0) {
            if let Some(t) = toc.track(n) {
                jobs.push((n, t.start, toc.track_end(n).unwrap_or(toc.leadout)));
            }
        }
        let live = Arc::new(Mutex::new(Live::new(&jobs, if rs.test_and_copy { 2 } else { 1 }, speed_scale)));
        let cancel = CancelToken::new();
        let old_results = d.rip.as_ref().map(|r| r.results.clone()).unwrap_or_default();
        d.rip = Some(RipRun { live: live.clone(), cancel: cancel.clone(), running: true, results: if prev.is_some() { old_results } else { BTreeMap::new() }, finish: None, auto, outcome: None });
        let req = album_request(&rs, d, offset, kind == Kind::Sim, Some(&ddb));
        Some((kind, d.album, req, d.meta.clone(), d.results.clone(), live, cancel, gen))
    })
    .flatten();
    let Some((kind, album, req, meta, results, live, cancel, gen)) = job else { return };
    with(|s| s.view.manual_scroll = false);
    view::relayout();
    refresh();
    sidebar_refresh();
    let into_library = rs.into_library;
    let t0 = Instant::now();
    run_bg("Ripping CD\u{2026}", move |db| {
        let live2 = live.clone();
        let mut events = move |e: lime_rip::RipEvent| {
            if let Ok(mut l) = live2.lock() {
                l.apply(&e, Instant::now());
            }
        };
        let dbo = if into_library { Some(db) } else { None };
        let res = match (&kind, album) {
            (Kind::Sim, Some(a)) => run_album(sim::drive(a), &req, &meta, prev.as_ref(), &results, dbo, &mut events, &cancel),
            (Kind::Real(p), _) => lime_ops::rip::open_drive(p).map_err(|e| e.to_string()).and_then(|d| run_album(d, &req, &meta, prev.as_ref(), &results, dbo, &mut events, &cancel)),
            _ => Err("drive not available".into()),
        };
        Box::new(move || rip_done(i, gen, res, into_library, t0.elapsed()))
    });
}

fn rip_done(i: usize, gen: u64, res: Result<(AlbumRipResult, Option<OffsetStatus>), String>, into_library: bool, took: Duration) {
    let rs = rip_settings();
    let eject = with(|s| {
        let slot = s.slots.get_mut(i)?;
        if slot.gen != gen {
            return None;
        }
        if let Ok((_, Some(st))) = &res {
            slot.offset_status = Some(st.clone());
        }
        let offset = slot.configured_offset();
        let d = slot.disc.as_mut()?;
        let title = if d.meta.title.is_empty() { "Audio CD".to_string() } else { d.meta.title.clone() };
        let r = d.rip.as_mut()?;
        r.running = false;
        if let Ok(mut l) = r.live.lock() {
            l.finished = true;
            l.track = None;
        }
        let live = r.live.lock().map(|l| l.clone()).ok()?;
        let fin = match &res {
            Ok((a, _)) => {
                let o = &a.outcome;
                let mut results = r.results.clone();
                results.extend(model::track_results(o, &live));
                let accurate = results.values().filter(|r| r.accurate()).count();
                let verified = results.values().any(|r| !matches!(r.ar, model::ArState::NotInDb | model::ArState::Unchecked));
                let failed: Vec<u8> = results.iter().filter(|(_, r)| r.failed()).map(|(n, _)| *n).collect();
                // The back end's quality score (UI estimate as a fallback).
                let (score, mut problems) = if o.quality.grade.is_empty() {
                    model::quality(&results, &rs.mode, offset.is_some())
                } else {
                    (o.quality.score, model::problems_from(&o.quality.reasons))
                };
                if !a.copy_errors.is_empty() {
                    let n = a.copy_errors.len();
                    problems.push(model::Problem { track: None, what: format!("{n} extra cop{} not written", if n == 1 { "y" } else { "ies" }), severe: true });
                }
                let extra = |k: lime_rip::extras::ExtraKind| o.extra_files.iter().find(|e| e.0 == k).map(|e| e.1.clone());
                let f = Finish {
                    accurate,
                    total: results.len(),
                    verified,
                    score,
                    problems,
                    took,
                    folder: Some(o.album_dir.clone()).filter(|p| !p.as_os_str().is_empty()),
                    log: o.log_path.clone().or_else(|| extra(lime_rip::extras::ExtraKind::Log)),
                    nfo: extra(lime_rip::extras::ExtraKind::Nfo),
                    failed,
                    added: into_library.then_some(a.imported),
                    error: None,
                };
                r.results = results;
                r.outcome = Some(o.clone());
                f
            }
            Err(e) => {
                let cancelled = e.to_ascii_lowercase().contains("cancel");
                Finish {
                    accurate: 0,
                    total: 0,
                    verified: false,
                    score: 0,
                    problems: Vec::new(),
                    took,
                    folder: None,
                    log: None,
                    nfo: None,
                    failed: Vec::new(),
                    added: None,
                    error: Some(if cancelled { "Rip stopped".into() } else { format!("Rip failed: {e}") }),
                }
            }
        };
        if fin.error.is_none() {
            s.session.retain(|x| x.title != title);
            s.session.push(SessionDisc { title, tracks: fin.total, accurate: fin.accurate, score: fin.score, failed: fin.failed.len() });
        }
        let auto = r.auto;
        r.finish = Some(fin);
        s.glint = s.glint.wrapping_add(1);
        Some(auto && rs.eject_when_done && res.is_ok() && !s.keep_disc)
    })
    .flatten()
    .unwrap_or(false);
    view::relayout();
    refresh();
    sidebar_refresh();
    crate::tools::refresh_all();
    if eject {
        // Let the finish glint play, then eject (batch ripping).
        let h = hwnd();
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(h, view::TIMER_EJECT + i, 2200, None) };
    }
}

pub(crate) fn stop_rip() {
    with(|s| {
        if let Some(r) = s.slots.get(s.sel).and_then(|x| x.disc.as_ref()).and_then(|d| d.rip.as_ref()) {
            r.cancel.cancel();
        }
    });
}

/// Eject the disc of slot `i`.
pub(crate) fn eject(i: usize) {
    let Some(kind) = with(|s| {
        let slot = s.slots.get_mut(i)?;
        if slot.disc.as_ref().is_some_and(|d| d.ripping()) {
            return None;
        }
        slot.gen += 1;
        slot.disc = None;
        slot.state = DiscState::Empty;
        slot.arrived = false;
        Some(slot.kind.clone())
    })
    .flatten() else {
        return;
    };
    match kind {
        Kind::Sim => sim::eject(),
        Kind::Real(p) => {
            std::thread::spawn(move || eject_real(&p));
        }
    }
    view::relayout();
    refresh();
    sidebar_refresh();
}

fn eject_real(p: &str) {
    if let Ok(mut d) = lime_ops::rip::open_drive(p) {
        let _ = d.eject();
    }
}

/// Simulated drive: put the next demo disc in (like a media arrival).
pub(crate) fn sim_insert() {
    enable_sim();
    sim::insert_next();
    if let Some(i) = with(|s| s.slots.iter().position(|x| x.kind == Kind::Sim)).flatten() {
        disc_arrived(i);
    }
}

/// A disc arrived in slot `i`: act on the insert setting.
fn disc_arrived(i: usize) {
    with(|s| {
        if let Some(x) = s.slots.get_mut(i) {
            x.arrived = true;
        }
    });
    let rs = rip_settings();
    match rs.insert {
        model::InsertAction::Nothing => {
            with(|s| {
                if let Some(x) = s.slots.get_mut(i) {
                    x.state = DiscState::Unknown;
                    x.disc = None;
                }
            });
            sidebar_refresh();
        }
        a => {
            if let Some(id) = with(|s| s.slots.get(i).map(|x| x.id.clone())).flatten() {
                with(|s| s.sel = i);
                if app::source() != Source::Device(id.clone()) {
                    // on_show would read it; read here with the auto flag.
                    with(|s| {
                        if let Some(x) = s.slots.get_mut(i) {
                            x.state = DiscState::Reading;
                        }
                    });
                    app::set_source(Source::Device(id));
                }
                read_disc(i, a == model::InsertAction::Rip);
            }
        }
    }
}

/// `WM_DEVICECHANGE`: media arrival / removal on an optical drive.
pub fn on_device_change(wp: WPARAM, lp: LPARAM) {
    use lime_rip::media::{parse_device_change, MediaChangeKind};
    // SAFETY: lParam of a WM_DEVICECHANGE delivered to our window proc.
    let Some(ch) = (unsafe { parse_device_change(wp, lp) }) else { return };
    if !ch.media {
        return;
    }
    for l in ch.letters {
        let id = format!("{l}:");
        let Some(i) = with(|s| s.slots.iter().position(|x| x.id == id)).flatten() else { continue };
        match ch.kind {
            MediaChangeKind::Arrival => disc_arrived(i),
            MediaChangeKind::Removal => {
                with(|s| {
                    if let Some(x) = s.slots.get_mut(i) {
                        if let Some(r) = x.disc.as_ref().and_then(|d| d.rip.as_ref()) {
                            r.cancel.cancel();
                        }
                        x.gen += 1;
                        x.disc = None;
                        x.state = DiscState::Empty;
                        x.arrived = false;
                    }
                });
                view::relayout();
                refresh();
                sidebar_refresh();
            }
        }
    }
}

// --------------------------------------------------------------- offset --

/// Detect the offset with this disc and record it as a key disc.
fn key_disc<D: CdDrive>(d: D, results: &OnlineResults, cancel: &CancelToken) -> Result<(lime_rip::verify::accuraterip::OffsetDetection, OffsetStatus), String> {
    let mut s = lime_ops::rip::inspect(d).map_err(|e| e.to_string())?;
    let mut db = drive_db();
    let r = pipeline::confirm_offset(&mut s, results, &mut db, cancel).map_err(|e| e.to_string())?;
    let _ = db.save(&pipeline::drive_db_path());
    Ok(r)
}

pub(crate) fn set_offset(o: i32) {
    if let Some(m) = with(|s| s.slots.get(s.sel).and_then(|x| x.model.clone())).flatten() {
        app::update_settings(|x| {
            x.drive_offsets.insert(m, o);
        });
        app::save_settings();
    }
    refresh();
}

/// Detect the read offset with the current disc as key disc.
pub(crate) fn detect_offset() {
    let job = with(|s| {
        let i = s.sel;
        let slot = s.slots.get_mut(i)?;
        let kind = slot.kind.clone();
        let gen = slot.gen;
        let d = slot.disc.as_mut()?;
        if d.ripping() || d.detecting || lime_ops::rip::ar_chunks(&d.results).is_none() {
            return None;
        }
        d.detecting = true;
        d.note = Some("Detecting the read offset (a few sectors of each track)\u{2026}".into());
        Some((i, kind, d.album, d.results.clone(), gen))
    })
    .flatten();
    let Some((i, kind, album, results, gen)) = job else { return };
    refresh();
    run_bg("Detecting read offset\u{2026}", move |_db| {
        let cancel = CancelToken::new();
        let res = match (&kind, album) {
            (Kind::Sim, Some(a)) => key_disc(sim::drive(a), &results, &cancel),
            (Kind::Real(p), _) => lime_ops::rip::open_drive(p).map_err(|e| e.to_string()).and_then(|d| key_disc(d, &results, &cancel)),
            _ => Err("drive not available".into()),
        };
        Box::new(move || {
            let found = with(|s| {
                let slot = s.slots.get_mut(i)?;
                let d = slot.disc.as_mut()?;
                d.detecting = false;
                if slot.gen != gen {
                    return None;
                }
                match &res {
                    Ok((det, st)) => {
                        d.note = Some(format!("{}. {}", lime_ops::rip::detection_text(det), st.text));
                        slot.offset_status = Some(st.clone());
                        det.best()
                    }
                    Err(e) => {
                        d.note = Some(format!("Offset detection failed: {e}"));
                        None
                    }
                }
            })
            .flatten();
            if let Some(o) = found {
                set_offset(o);
            }
            refresh();
        })
    });
}

// ------------------------------------------------------------- sidebar --

/// Sidebar icon: a disc (10), spinning while ripping (11).
pub unsafe fn draw_side_icon(g: &crate::gfx::G, icon: u8, cx: f32, cy: f32, c: COLORREF) {
    let k = crate::win::px(1.0) as f32;
    g.ring(cx - 6.5 * k, cy - 6.5 * k, 13.0 * k, 13.0 * k, 1.6 * k, c);
    g.ellipse(cx - 1.6 * k, cy - 1.6 * k, 3.2 * k, 3.2 * k, crate::gfx::Fill::Solid(c), None);
    let t = if icon == 11 { app_time() * 7.0 } else { -0.7 };
    for d in [0.0f32, std::f32::consts::PI] {
        let a = t + d;
        let (s, co) = a.sin_cos();
        g.line(cx + co * 3.2 * k, cy + s * 3.2 * k, cx + co * 5.0 * k, cy + s * 5.0 * k, 1.5 * k, c);
    }
    if icon == 11 {
        let sk = crate::skin::cur();
        g.ellipse(cx + 3.0 * k, cy + 2.5 * k, 4.4 * k, 4.4 * k, crate::gfx::Fill::Solid(sk.accent), None);
    }
}

fn app_time() -> f32 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f32()
}

// ---------------------------------------------------------------- debug --

/// `--open-dialog ripview[...]` debug / screenshot hooks:
/// `ripview` (demo drive, disc read + looked up), `ripview-empty`,
/// `ripview-rip` (and rip), `ripview-rip-stay` (rip, keep the disc in),
/// `ripview-rip-clean` (the same with the unscratched disc), `ripview-drawer`, `ripview-setup`,
/// `ripview-insert` (next demo disc), `ripview-edit` / `ripview-edit-album`
/// (in-place editor open), `rip:DRIVE`.
pub fn debug(name: &str) {
    enable_sim();
    let sim_i = with(|s| s.slots.iter().position(|x| x.kind == Kind::Sim)).flatten().unwrap_or(0);
    let go = |i: usize| {
        if let Some(id) = with(|s| s.slots.get(i).map(|x| x.id.clone())).flatten() {
            app::set_source(Source::Device(id));
        }
    };
    match name {
        "ripview-empty" => {
            sim::eject();
            with(|s| {
                if let Some(x) = s.slots.get_mut(sim_i) {
                    x.state = DiscState::Empty;
                }
            });
            go(sim_i);
        }
        "ripview-rip" => {
            go(sim_i);
            with(|s| {
                if let Some(x) = s.slots.get_mut(sim_i) {
                    x.state = DiscState::Reading;
                }
            });
            read_disc(sim_i, true);
        }
        "ripview-rip-stay" => {
            with(|s| s.keep_disc = true);
            debug("ripview-rip");
        }
        // The clean demo disc (no scratches), ripped and kept in the tray.
        "ripview-rip-clean" => {
            sim::load(1);
            debug("ripview-rip-stay");
        }
        "ripview-insert" => sim_insert(),
        "ripview-drawer" => view::set_drawer(true),
        "ripview-edit" => view::debug_edit(false),
        "ripview-edit-album" => view::debug_edit(true),
        "ripview-setup" => {
            with(|s| s.view.force_setup = true);
            refresh();
        }
        n if n.starts_with("rip:") => {
            let want = n[4..].trim_end_matches(['\\', ':']).to_ascii_uppercase();
            if want == "DEMO" {
                go(sim_i);
            } else if let Some(i) = with(|s| s.slots.iter().position(|x| x.id.trim_end_matches(':') == want)).flatten() {
                go(i);
            }
        }
        _ => go(sim_i),
    }
}

/// Sidebar ▸ Eject on a drive row.
pub fn eject_id(id: &str) {
    if let Some(i) = with(|s| s.slots.iter().position(|x| x.id == id)).flatten() {
        eject(i);
    }
}
