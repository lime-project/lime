//! Settings (Lime > Settings, Cmd+,), redesigned from the Win32 build's
//! one long Preferences dialog into pages:
//!
//! * General: the skin, applied live (Cancel puts the old one back).
//! * Playback: crossfade, gapless albums, volume leveling in two plain
//!   choices (how, and how loud), the limiter.
//! * Library: the music folders, the opt-in MusicBrainz lookups.
//! * Import: watch folders (new music there is imported automatically),
//!   each with how it is added and whether tag fixes apply on their own.
//! * Advanced: ReplayGain processing, both preamps, Lime's own loudness
//!   measurement and its background analysis, Restore Defaults.
//!
//! Not here yet: the CD lookups (with CD import, January).

use super::widgets::split;
use super::{Col, Dialog, ListState, Ui};
use crate::app;
use crate::settings::Settings;
use crate::skin::{self, BtnState, Glyph, Kind, Skin};
use lime_ui::{argb, dt, Canvas, Fill, Rect};

const MODES: [(&str, &str); 4] = [("none", "Off"), ("track", "Track (each song)"), ("album", "Album"), ("auto", "Automatic (album in order, track when shuffled)")];

/// ReplayGain processing: (settings key, label).
const PROCESSING: [(&str, &str); 3] = [
    ("apply", "Apply gain"),
    ("apply_clip", "Apply gain and prevent clipping according to peak"),
    ("clip", "Only prevent clipping according to peak"),
];

/// Preamp slider ranges (dB). The with-ReplayGain slider moves in half-dB
/// steps (its positions are half dB), the other in whole dB.
const PREAMP_RG: (i32, i32) = (-6, 12);
const PREAMP_NORG: (i32, i32) = (-12, 12);

/// Loudness targets for volume leveling: (preamp dB, label). The last one is
/// Lime's default (`Settings::rg_preamp`).
const LEVELS: [(f32, &str); 4] = [
    (0.0, "-18 LUFS (ReplayGain standard, quietest)"),
    (2.0, "-16 LUFS"),
    (4.0, "-14 LUFS (like most players and streaming)"),
    (7.5, "Loud (default)"),
];

/// dB -> half-dB slider steps, and back.
fn half_steps(db: f32) -> i32 {
    (db * 2.0).round() as i32
}
fn from_half_steps(h: i32) -> f32 {
    h as f32 / 2.0
}

fn db_label(v: f32) -> String {
    if v == 0.0 {
        "0 dB".into()
    } else if v.fract() == 0.0 {
        format!("{:+} dB", v as i32)
    } else {
        format!("{v:+.1} dB")
    }
}

/// The volume settings as the controls hold them (indices into [`MODES`] /
/// [`PROCESSING`]; `preamp` in half-dB steps, `preamp_norg` in dB).
#[derive(Debug, Clone, PartialEq)]
struct VolumeForm {
    mode: usize,
    processing: usize,
    preamp: i32,
    preamp_norg: i32,
    use_measured: bool,
    auto_analyze: bool,
    limiter: bool,
}

impl VolumeForm {
    fn from_settings(s: &Settings) -> Self {
        VolumeForm {
            mode: MODES.iter().position(|m| m.0 == s.sound_check).unwrap_or(1),
            processing: PROCESSING.iter().position(|m| m.0 == s.rg_processing).unwrap_or(1),
            preamp: half_steps(s.rg_preamp.clamp(PREAMP_RG.0 as f32, PREAMP_RG.1 as f32)),
            preamp_norg: s.rg_preamp_norg.round().clamp(PREAMP_NORG.0 as f32, PREAMP_NORG.1 as f32) as i32,
            use_measured: s.rg_use_measured,
            auto_analyze: s.rg_auto_analyze,
            limiter: s.limiter,
        }
    }

    /// Lime's own defaults (what a fresh install uses).
    fn defaults() -> Self {
        Self::from_settings(&Settings::default())
    }

    fn apply(&self, x: &mut Settings) {
        x.sound_check = MODES[self.mode.min(MODES.len() - 1)].0.into();
        x.rg_processing = PROCESSING[self.processing.min(PROCESSING.len() - 1)].0.into();
        x.rg_preamp = from_half_steps(self.preamp.clamp(PREAMP_RG.0 * 2, PREAMP_RG.1 * 2));
        x.rg_preamp_norg = self.preamp_norg.clamp(PREAMP_NORG.0, PREAMP_NORG.1) as f32;
        x.rg_use_measured = self.use_measured;
        x.rg_auto_analyze = self.auto_analyze;
        x.limiter = self.limiter;
    }

    /// Loudness level index for a preamp (half-dB steps): its preset, else
    /// "Custom".
    fn level(preamp: i32) -> usize {
        LEVELS.iter().position(|l| half_steps(l.0) == preamp).unwrap_or(LEVELS.len())
    }
}

const PAGES: [&str; 5] = ["General", "Playback", "Library", "Import", "Advanced"];

/// How a watch folder adds its music.
const WATCH_MODES: [lime_ops::import::Mode; 3] = [lime_ops::import::Mode::InPlace, lime_ops::import::Mode::Copy, lime_ops::import::Mode::Move];

/// A watch folder as the page holds it.
#[derive(Clone, Debug)]
struct Watch {
    path: String,
    mode: usize,
    auto: bool,
    /// Added here without importing what is already in it.
    skip_existing: bool,
}

pub struct Prefs {
    page: usize,
    /// Skin when the dialog opened (Cancel restores it).
    skin0: Kind,
    xfade_on: bool,
    xfade: i32,
    skip_album: bool,
    vol: VolumeForm,
    library_lookups: bool,
    folders: Vec<String>,
    folder_list: ListState,
    watches: Vec<Watch>,
    watch_list: ListState,
}

pub fn open() {
    open_at(0);
}

/// Open on a page (0 General, 1 Playback, 2 Library, 3 Import, 4 Advanced).
pub fn open_at(page: usize) {
    let s = app::settings();
    let d = Prefs {
        page: page.min(PAGES.len() - 1),
        skin0: skin::cur().kind,
        xfade_on: s.crossfade_on,
        xfade: s.crossfade.round().clamp(1.0, 12.0) as i32,
        skip_album: s.skip_same_album,
        vol: VolumeForm::from_settings(&s),
        library_lookups: s.online.library,
        folders: app::with(|a| a.db.folders().unwrap_or_default()).unwrap_or_default(),
        folder_list: ListState::default(),
        watches: app::with(|a| a.db.watch_folders().unwrap_or_default())
            .unwrap_or_default()
            .into_iter()
            .map(|w| Watch { path: w.path, mode: WATCH_MODES.iter().position(|m| m.as_str() == w.mode).unwrap_or(0), auto: w.auto_tags, skip_existing: false })
            .collect(),
        watch_list: ListState::default(),
    };
    super::open("prefs", d, true);
}

const W: f32 = 680.0;
const H: f32 = 430.0;
/// The page column.
const PX: f32 = 190.0;
const PW: f32 = W - PX - 22.0;
/// Label column width on the pages.
const LW: f32 = 118.0;

impl Prefs {
    fn save(&self) {
        let (on, secs, skip, vol, lib) = (self.xfade_on, self.xfade, self.skip_album, self.vol.clone(), self.library_lookups);
        app::update_settings(|x| {
            x.crossfade_on = on;
            x.crossfade = secs as f32;
            x.skip_same_album = skip;
            vol.apply(x);
            x.online.library = lib;
        });
        // Engine first (the playing song changes level at once), then disk.
        app::apply_audio_settings();
        app::refresh_queue_replaygain();
        app::save_settings();
        crate::loudscan::set_enabled(self.vol.auto_analyze);
        crate::importer::set_online(lib);
        // Watch folders live in the library database.
        let watches = self.watches.clone();
        let changed = app::with(|a| {
            let before = a.db.watch_folders().unwrap_or_default();
            let mut changed = false;
            for b in &before {
                if !watches.iter().any(|w| w.path == b.path) {
                    let _ = a.db.watch_folder_remove(&b.path);
                    changed = true;
                }
            }
            for w in &watches {
                let mode = WATCH_MODES[w.mode.min(2)].as_str();
                if !before.iter().any(|b| b.path == w.path && b.mode == mode && b.auto_tags == w.auto) {
                    let _ = a.db.watch_folder_set(&w.path, mode, w.auto);
                    changed = true;
                }
                if w.skip_existing {
                    let _ = lime_ops::import::mark_existing_seen(&a.db, std::path::Path::new(&w.path));
                }
            }
            changed
        })
        .unwrap_or(false);
        if changed {
            crate::importer::start();
        }
        crate::missing_view::refresh();
    }

    fn import(&mut self, u: &mut Ui) {
        let mut c = Col::new(PX, 14.0, PW);
        u.section(c.row(20.0), "Watch folders");
        u.hint(c.row(34.0), "New music that arrives in these folders (downloads, for example) is added to your library on its own.");
        let watches = self.watches.clone();
        let ink = u.sk.field_text;
        let dim = skin::mix(u.sk.field_text, u.sk.field_bg, 0.45);
        let font = skin::font(skin::Font::Normal);
        let bold = skin::font(skin::Font::Bold);
        let row = c.row(132.0);
        let (l, btns) = super::widgets::split_right(row, 96.0, 8.0);
        u.list(l, watches.len(), 34.0, &mut self.watch_list, |c, rr, i, _| {
            let w = &watches[i];
            let k = lime_ui::px(1.0).max(1) as f32;
            let leaf = std::path::Path::new(&w.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| w.path.clone());
            let how = format!("{}{}", WATCH_MODES[w.mode.min(2)].label(), if w.auto { ", tag fixes on their own" } else { "" });
            let mut t = Rect::new(rr.left + (8.0 * k) as i32, rr.top + (2.0 * k) as i32, rr.right - (6.0 * k) as i32, rr.top + (18.0 * k) as i32);
            c.text(&format!("{leaf}   \u{b7}   {how}"), &mut t, ink, bold, dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
            let mut b = Rect::new(rr.left + (8.0 * k) as i32, rr.top + (17.0 * k) as i32, rr.right - (6.0 * k) as i32, rr.bottom - k as i32);
            c.text(&w.path, &mut b, dim, font, dt::VCENTER | dt::SINGLELINE | dt::PATH_ELLIPSIS | dt::NOPREFIX);
        });
        if watches.is_empty() {
            let d = u.dim();
            u.text((l.0, l.1, l.2, l.3), "No watch folders.", d, font, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
        }
        if u.button((btns.0, btns.1, btns.2, 26.0), "Add\u{2026}") {
            self.add_watch();
            u.changed();
        }
        let sel = self.watch_list.sel.filter(|&i| i < self.watches.len());
        u.set_enabled(sel.is_some());
        if u.button((btns.0, btns.1 + 32.0, btns.2, 26.0), "Remove") {
            if let Some(i) = sel {
                self.watches.remove(i);
                self.watch_list.sel = None;
                u.changed();
            }
        }
        c.space(4.0);
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Adds music by");
        let labels: Vec<&str> = WATCH_MODES.iter().map(|m| m.label()).collect();
        let mut mode = sel.map(|i| self.watches[i].mode).unwrap_or(0);
        if u.combo(b, &labels, &mut mode) {
            if let Some(i) = sel {
                self.watches[i].mode = mode;
            }
        }
        let mut auto = sel.is_some_and(|i| self.watches[i].auto);
        if u.check(c.row(22.0), "Apply tag fixes on their own when the match is confident", &mut auto) {
            if let Some(i) = sel {
                self.watches[i].auto = auto;
            }
        }
        u.set_enabled(true);
        c.space(10.0);
        if u.button((PX, c.y, 190.0, 26.0), "Soulseek Preferences\u{2026}") {
            self.save();
            u.close();
            crate::slsk::open_prefs();
        }
    }

    /// Add… on the Import page: pick a folder outside the library.
    fn add_watch(&mut self) {
        let Some(p) = lime_ui::sys::pick_folder(super::top(), "Choose a folder to watch for new music") else { return };
        let p = p.to_string_lossy().into_owned();
        if self.watches.iter().any(|w| w.path == p) {
            return;
        }
        let lib = app::with(|a| a.db.folders().unwrap_or_default()).unwrap_or_default();
        let inside = |a: &str, b: &str| lime_ops::import::within(std::path::Path::new(a), std::path::Path::new(b));
        if lib.iter().any(|l| inside(l, &p) || inside(&p, l)) {
            crate::ui::message("That folder is (inside) a library folder already. Choose a separate folder, such as a downloads folder.");
            return;
        }
        let import_now = crate::ui::confirm(&format!("Watch\n\n    {p}\n\nfor new music?\n\nImport the songs that are already in it now too?\n(Yes imports them; No adds only new arrivals.)"));
        self.watches.push(Watch { path: p, mode: if lib.is_empty() { 0 } else { 1 }, auto: false, skip_existing: !import_now });
        self.watch_list.sel = Some(self.watches.len() - 1);
    }

    fn revert_skin(&self) {
        if skin::cur().kind != self.skin0 {
            crate::ui::set_skin(self.skin0);
            crate::menu_refresh();
        }
    }

    fn general(&mut self, u: &mut Ui) {
        let mut c = Col::new(PX, 14.0, PW);
        u.section(c.row(20.0), "Appearance");
        c.space(4.0);
        let top = c.y;
        let cur = skin::cur().kind;
        for (i, k) in Kind::ALL.iter().enumerate() {
            let x = PX + i as f32 * 228.0;
            let card = (x, top, 212.0, 118.0);
            // The swatch picks too.
            if let Some((lime_ui::Event::MouseDown { .. }, _, _)) = u.mouse((x, top, 212.0, 90.0)) {
                pick_skin(*k);
            }
            let selected = cur == *k;
            u.paint(card, |c, r| {
                let sk = skin::cur();
                let kk = lime_ui::px(1.0).max(1) as f32;
                let edge = if selected { sk.accent } else { skin::mix(sk.dialog_bg, sk.dialog_text, 0.18) };
                c.rrect(r.left as f32, r.top as f32, r.width() as f32, r.height() as f32, 6.0 * kk, Fill::Solid(skin::mix(sk.dialog_bg, 0, 0.18)), Some(edge));
                let pad = 8.0 * kk;
                swatch(c, *k, Rect::new(r.left + pad as i32, r.top + pad as i32, r.right - pad as i32, r.top + (84.0 * kk) as i32));
            });
            if u.radio((x + 10.0, top + 90.0, 190.0, 22.0), k.title(), selected) {
                pick_skin(*k);
            }
        }
        c.y = top + 118.0 + 14.0;
        u.hint(c.row(36.0), "The skin changes at once. Cancel goes back to the one you had. View > Skin switches it too.");
    }

    fn playback(&mut self, u: &mut Ui) {
        let mut c = Col::new(PX, 14.0, PW);
        u.section(c.row(20.0), "Crossfade");
        u.check(c.row(22.0), "Crossfade songs", &mut self.xfade_on);
        u.set_enabled(self.xfade_on);
        let (s, l) = split(c.row_in(22.0, 26.0), 300.0, 12.0);
        u.slider(s, 1, 12, &mut self.xfade);
        u.label(l, &format!("{} seconds", self.xfade));
        u.check(c.row_in(22.0, 22.0), "Play songs of the same album gaplessly", &mut self.skip_album);
        u.set_enabled(true);
        c.space(10.0);
        u.section(c.row(20.0), "Volume leveling");
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Leveling");
        let labels: Vec<&str> = MODES.iter().map(|m| m.1).collect();
        u.combo(b, &labels, &mut self.vol.mode);
        u.set_enabled(self.vol.mode != 0);
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Loudness");
        let levels: Vec<&str> = LEVELS.iter().map(|l| l.1).chain(["Custom (see Advanced)"]).collect();
        let mut level = VolumeForm::level(self.vol.preamp);
        if u.combo(b, &levels, &mut level) {
            if let Some(l) = LEVELS.get(level) {
                self.vol.preamp = half_steps(l.0);
            }
        }
        u.set_enabled(true);
        u.check(c.row(22.0), "Soft limiter (only catches overs above full scale)", &mut self.vol.limiter);
        c.space(2.0);
        u.hint(c.row(34.0), "Leveling evens out the loudness of songs and albums using ReplayGain. Advanced has the preamps and Lime's own loudness measurement.");
    }

    fn library(&mut self, u: &mut Ui) {
        let mut c = Col::new(PX, 14.0, PW);
        u.section(c.row(20.0), "Music folders");
        let folders = self.folders.clone();
        let ink = u.sk.field_text;
        let dim = skin::mix(u.sk.field_text, u.sk.field_bg, 0.45);
        let font = skin::font(skin::Font::Normal);
        let bold = skin::font(skin::Font::Bold);
        let r = c.row(132.0);
        u.list(r, folders.len(), 34.0, &mut self.folder_list, |c, rr, i, _| {
            let path = &folders[i];
            let k = lime_ui::px(1.0).max(1) as f32;
            let leaf = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
            let mut t = Rect::new(rr.left + (8.0 * k) as i32, rr.top + (2.0 * k) as i32, rr.right - (6.0 * k) as i32, rr.top + (18.0 * k) as i32);
            c.text(&leaf, &mut t, ink, bold, dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
            let mut b = Rect::new(rr.left + (8.0 * k) as i32, rr.top + (17.0 * k) as i32, rr.right - (6.0 * k) as i32, rr.bottom - k as i32);
            c.text(path, &mut b, dim, font, dt::VCENTER | dt::SINGLELINE | dt::PATH_ELLIPSIS | dt::NOPREFIX);
        });
        if folders.is_empty() {
            let d = u.dim();
            u.text((r.0, r.1, r.2, r.3), "No music folders yet.", d, font, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
        }
        let row = c.row(26.0);
        if u.button((row.0, row.1, 130.0, 26.0), "Add Folder\u{2026}") {
            if let Some(p) = lime_ui::sys::pick_folder(super::top(), "Add a music folder to your library") {
                app::add_folder(&p.to_string_lossy());
                self.folders = app::with(|a| a.db.folders().unwrap_or_default()).unwrap_or_default();
                u.changed();
            }
        }
        u.set_enabled(!app::is_scanning());
        if u.button((row.0 + 140.0, row.1, 130.0, 26.0), "Update Library") {
            app::start_scan();
        }
        u.set_enabled(true);
        c.space(10.0);
        u.section(c.row(20.0), "Online lookups");
        u.check(c.row(22.0), "Match albums on MusicBrainz (missing tracks, import tags)", &mut self.library_lookups);
        u.hint(c.row_in(22.0, 34.0), "Off by default. Only album titles, artist names, track counts and MusicBrainz ids are sent.");
    }

    fn advanced(&mut self, u: &mut Ui) {
        let mut c = Col::new(PX, 14.0, PW);
        u.section(c.row(20.0), "ReplayGain");
        u.set_enabled(self.vol.mode != 0);
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Processing");
        let labels: Vec<&str> = PROCESSING.iter().map(|m| m.1).collect();
        u.combo(b, &labels, &mut self.vol.processing);
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Preamp, tagged");
        let (s, l) = split(b, 262.0, 10.0);
        u.slider(s, PREAMP_RG.0 * 2, PREAMP_RG.1 * 2, &mut self.vol.preamp);
        u.label(l, &db_label(from_half_steps(self.vol.preamp)));
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Preamp, untagged");
        let (s, l) = split(b, 262.0, 10.0);
        u.slider(s, PREAMP_NORG.0, PREAMP_NORG.1, &mut self.vol.preamp_norg);
        u.label(l, &db_label(self.vol.preamp_norg as f32));
        u.set_enabled(true);
        c.space(8.0);
        u.section(c.row(20.0), "Loudness measurement");
        u.check(c.row(22.0), "Use Lime's measurement instead of the files' ReplayGain tags", &mut self.vol.use_measured);
        u.check(c.row(22.0), "Analyze songs in the background", &mut self.vol.auto_analyze);
        u.hint(c.row_in(22.0, 34.0), "Lime measures each album with ReplayGain 2.0 at low priority. Files are never changed.");
        c.space(4.0);
        if u.button((PX, c.y, 150.0, 26.0), "Restore Defaults") {
            self.vol = VolumeForm::defaults();
            u.changed();
        }
    }
}

/// A skin card was clicked: switch the whole app to it now.
fn pick_skin(k: Kind) {
    if skin::cur().kind != k {
        crate::ui::set_skin(k);
        crate::menu_refresh();
    }
}

impl Dialog for Prefs {
    fn title(&self) -> String {
        "Settings".into()
    }

    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn cancel(&mut self) -> bool {
        self.revert_skin();
        true
    }

    fn ui(&mut self, u: &mut Ui) {
        // The page list, on a darker band.
        u.paint((0.0, 0.0, 172.0, H), |c, r| {
            let sk = skin::cur();
            c.fill(&r, skin::mix(sk.dialog_bg, 0, 0.22));
        });
        u.nav((10.0, 12.0, 152.0, 0.0), &PAGES, 30.0, &mut self.page);
        match self.page {
            0 => self.general(u),
            1 => self.playback(u),
            2 => self.library(u),
            3 => self.import(u),
            _ => self.advanced(u),
        }
        let by = H - 44.0;
        if u.default_button((W - 202.0, by, 88.0, 28.0), "OK") {
            self.save();
            u.close();
        }
        if u.button((W - 106.0, by, 88.0, 28.0), "Cancel") {
            self.revert_skin();
            u.close();
        }
    }
}

/// A small preview of a skin: chrome band, a selected row and a lime
/// bar, drawn the way that skin draws them.
fn swatch(c: &mut Canvas, k: Kind, r: Rect) {
    let sk = Skin::get(k);
    let (x, y, w, h) = (r.left as f32, r.top as f32, r.width() as f32, r.height() as f32);
    let p = lime_ui::px(1.0).max(1) as f32;
    let rad = 4.0 * p;
    let flat0 = c.is_flat();
    // Exact fills: the swatch shows its own skin, whatever is active.
    c.set_flat(sk.flat);
    c.clip_rrect(x, y, w, h, rad);
    c.rect(x, y, w, h, Fill::Solid(sk.list_bg));
    let band = (h * 0.34).round();
    if sk.flat {
        c.rect(x, y, w, band, Fill::Solid(sk.flat_chrome()));
    } else {
        let t = sk.tint_deep;
        c.rect(x, y, w, band, Fill::Stops([(0.0, argb(skin::tg(0x46, t, 0.05))), (0.5, argb(skin::tg(0x22, t, 0.12))), (0.5, argb(skin::tg(0x12, t, 0.25))), (1.0, argb(skin::tg(0x0A, t, 0.4)))]));
    }
    c.rect(x, y + band, w, 1.0, Fill::Solid(0));
    let d = band - 6.0 * p;
    sk.button(c, x + 6.0 * p, y + 3.0 * p, d, Glyph::Play, BtnState::Normal, true);
    let ry = y + band + 6.0 * p;
    let rh = (h * 0.2).round();
    let st = sk.sel_stops();
    if sk.flat {
        c.rect(x, ry, w, rh, Fill::Solid(st[0]));
    } else {
        c.rect(x, ry, w, rh, Fill::Stops([(0.0, argb(st[0])), (0.5, argb(st[1])), (0.5, argb(st[2])), (1.0, argb(st[3]))]));
        c.rect(x, ry, w, 1.0, Fill::Solid(skin::mix(sk.accent, sk.accent_hi, 0.2)));
    }
    sk.track(c, x + 8.0 * p, y + h - 10.0 * p, w - 16.0 * p, 4.0 * p, Some(0.6), 0.0);
    c.unclip();
    c.set_flat(flat0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lime_audio::{RgMode, RgProcessing};

    /// Settings → controls → settings.json → reload → controls is lossless
    /// for every value the volume settings can hold, and what reloads is
    /// what the engine gets.
    #[test]
    fn volume_section_round_trips_through_settings_json() {
        let modes = [RgMode::None, RgMode::Track, RgMode::Album, RgMode::ByPlaybackOrder];
        let procs = [RgProcessing::ApplyGain, RgProcessing::ApplyGainPreventClipping, RgProcessing::PreventClippingOnly];
        for mode in 0..MODES.len() {
            for processing in 0..PROCESSING.len() {
                for (preamp, preamp_norg) in [(PREAMP_RG.0 * 2, PREAMP_NORG.0), (0, 0), (3, -3), (8, 5), (15, 1), (PREAMP_RG.1 * 2, PREAMP_NORG.1)] {
                    for flags in 0..8u8 {
                        let f = VolumeForm { mode, processing, preamp, preamp_norg, use_measured: flags & 1 != 0, auto_analyze: flags & 2 != 0, limiter: flags & 4 != 0 };
                        let mut s = Settings::default();
                        f.apply(&mut s);
                        let back = Settings::from_json(&s.to_json());
                        assert_eq!(back, s);
                        assert_eq!(VolumeForm::from_settings(&back), f);
                        let rg = app::rg_settings(&back);
                        assert_eq!((rg.mode, rg.processing), (modes[mode], procs[processing]));
                        assert_eq!((rg.preamp_with_rg, rg.preamp_without_rg), (preamp as f32 / 2.0, preamp_norg as f32));
                    }
                }
            }
        }
    }

    #[test]
    fn volume_defaults_are_limes_own() {
        let d = VolumeForm::defaults();
        assert_eq!(MODES[d.mode].0, "track");
        assert_eq!(PROCESSING[d.processing].0, "apply_clip");
        assert_eq!((d.preamp, d.preamp_norg), (15, 0), "+7.5 dB with ReplayGain");
        assert_eq!(LEVELS[VolumeForm::level(d.preamp)], (7.5, "Loud (default)"));
        assert_eq!(db_label(7.5), "+7.5 dB");
        assert_eq!(db_label(4.0), "+4 dB");
        assert_eq!(db_label(-1.5), "-1.5 dB");
        assert!(d.use_measured && d.auto_analyze && d.limiter);
    }

    #[test]
    fn loudness_level_presets_follow_the_preamp() {
        for (i, l) in LEVELS.iter().enumerate() {
            assert_eq!(VolumeForm::level(half_steps(l.0)), i);
            assert!((PREAMP_RG.0 as f32..=PREAMP_RG.1 as f32).contains(&l.0));
        }
        assert_eq!(VolumeForm::level(3), LEVELS.len(), "custom (+1.5 dB)");
    }

    #[test]
    fn odd_settings_values_load_sanely() {
        let s = Settings::from_json(r#"{"sound_check":"bogus","rg_processing":"?","rg_preamp":40.4,"rg_preamp_norg":-2.6}"#);
        let f = VolumeForm::from_settings(&s);
        assert_eq!((MODES[f.mode].0, PROCESSING[f.processing].0), ("track", "apply_clip"));
        assert_eq!((f.preamp, f.preamp_norg), (PREAMP_RG.1 * 2, -3));
        let mut x = Settings::default();
        VolumeForm { preamp: 99, preamp_norg: -99, ..f }.apply(&mut x);
        assert_eq!((x.rg_preamp, x.rg_preamp_norg), (PREAMP_RG.1 as f32, PREAMP_NORG.0 as f32));
    }
}
