//! Preferences: appearance (skin, applied live), crossfade (seconds, gapless within albums), volume leveling
//! (ReplayGain source mode, processing, loudness level presets, preamps with
//! / without ReplayGain, Lime's own loudness measurement and its background
//! analysis, "Restore Defaults"), the peak limiter, the opt-in online lookups used by
//! Rip CD (AccurateRip, CTDB, MusicBrainz, cover art; off by default),
//! Library lookups (MusicBrainz for the missing-tracks finder and import
//! tag matching; off by default), and the watch folders for auto-import.

use super::*;
use crate::app;
use lime_ops::import::Mode;

struct Watch {
    path: String,
    mode: Mode,
    auto: bool,
    /// Added in this dialog without importing what is already there.
    skip_existing: bool,
}

struct St {
    /// Skin when the dialog opened (restored on Cancel) and the pickers.
    skin0: crate::skin::Kind,
    skins: Vec<HWND>,
    xfade_on: HWND,
    xfade: HWND,
    xfade_label: HWND,
    skip_album: HWND,
    sound: HWND,
    processing: HWND,
    level: HWND,
    preamp: HWND,
    preamp_label: HWND,
    preamp_norg: HWND,
    preamp_norg_label: HWND,
    measured: HWND,
    auto: HWND,
    limiter: HWND,
    online: HWND,
    services: [HWND; 4],
    library: HWND,
    watch_list: HWND,
    watch_mode: HWND,
    watch_auto: HWND,
    watch_remove: HWND,
    watches: Vec<Watch>,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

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

const WATCH_MODES: [Mode; 3] = [Mode::InPlace, Mode::Copy, Mode::Move];

const ID_XFADE_ON: usize = 100;
const ID_XFADE: usize = 101;
const ID_ONLINE: usize = 106;
const ID_LEVEL: usize = 111;
const ID_PREAMP: usize = 115;
const ID_PREAMP_NORG: usize = 116;
const ID_VOLUME_DEFAULTS: usize = 117;
const ID_PROCESSING: usize = 118;
const ID_WATCH_LIST: usize = 120;
const ID_WATCH_ADD: usize = 121;
const ID_WATCH_REMOVE: usize = 122;
const ID_WATCH_MODE: usize = 123;
const ID_WATCH_AUTO: usize = 124;
const ID_SLSK: usize = 130; // slsk:
/// Skin radio buttons and their preview swatches (`skin::Kind::ALL` order).
const ID_SKIN0: usize = 140;
const ID_SWATCH0: usize = 150;

fn secs_label(v: i32) -> String {
    format!("{} seconds", v)
}

fn watch_line(w: &Watch) -> String {
    format!("{}    ({}{})", w.path, w.mode.label(), if w.auto { ", auto tags" } else { "" })
}

/// The Volume section as its controls hold it (indices into [`MODES`] /
/// [`PROCESSING`]; `preamp` in half-dB steps, `preamp_norg` in dB). Kept
/// apart from the controls so the settings round trip can be tested.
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
    fn from_settings(s: &crate::settings::Settings) -> Self {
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
        Self::from_settings(&crate::settings::Settings::default())
    }

    fn apply(&self, x: &mut crate::settings::Settings) {
        x.sound_check = MODES[self.mode.min(MODES.len() - 1)].0.into();
        x.rg_processing = PROCESSING[self.processing.min(PROCESSING.len() - 1)].0.into();
        x.rg_preamp = from_half_steps(self.preamp.clamp(PREAMP_RG.0 * 2, PREAMP_RG.1 * 2));
        x.rg_preamp_norg = self.preamp_norg.clamp(PREAMP_NORG.0, PREAMP_NORG.1) as f32;
        x.rg_use_measured = self.use_measured;
        x.rg_auto_analyze = self.auto_analyze;
        x.limiter = self.limiter;
    }

    /// Loudness level combo index for a preamp (half-dB steps): its
    /// preset, else "Custom".
    fn level(preamp: i32) -> usize {
        LEVELS.iter().position(|l| half_steps(l.0) == preamp).unwrap_or(LEVELS.len())
    }

    fn read(s: &St) -> Self {
        VolumeForm {
            mode: combo_sel(s.sound).unwrap_or(1),
            processing: combo_sel(s.processing).unwrap_or(1),
            preamp: tb_pos(s.preamp),
            preamp_norg: tb_pos(s.preamp_norg),
            use_measured: checked(s.measured),
            auto_analyze: checked(s.auto),
            limiter: checked(s.limiter),
        }
    }

    fn show(&self, s: &St) {
        combo_set(s.sound, self.mode);
        combo_set(s.processing, self.processing);
        tb_set(s.preamp, self.preamp);
        tb_set(s.preamp_norg, self.preamp_norg);
        set_checked(s.measured, self.use_measured);
        set_checked(s.auto, self.auto_analyze);
        set_checked(s.limiter, self.limiter);
    }
}

pub fn open() {
    let s = app::settings();
    let h = create("LimePrefs", "Preferences", 460, 914, proc_);
    // Appearance: the skin, applied live (Cancel puts the old one back).
    let skin0 = crate::skin::cur().kind;
    group(h, "Appearance", 10, 8, 440, 56);
    let skins: Vec<HWND> = crate::skin::Kind::ALL
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let x = 22 + i as i32 * 200;
            ctl(h, "STATIC", "", 0x0D /* SS_OWNERDRAW */, x, 30, 40, 24, ID_SWATCH0 + i);
            let style = WS_TABSTOP | BS_AUTORADIOBUTTON as u32 | if i == 0 { WS_GROUP } else { 0 };
            let r = ctl(h, "BUTTON", k.title(), style, x + 48, 32, 130, 20, ID_SKIN0 + i);
            set_checked(r, *k == skin0);
            r
        })
        .collect();
    group(h, "Crossfade", 10, 78, 440, 104);
    let xfade_on = check(h, "Crossfade songs", 22, 100, 200, ID_XFADE_ON);
    set_checked(xfade_on, s.crossfade_on);
    let xfade = trackbar(h, false, 22, 124, 300, 28, 1, 12, ID_XFADE);
    tb_set(xfade, s.crossfade.round().clamp(1.0, 12.0) as i32);
    let xfade_label = label(h, &secs_label(s.crossfade.round().clamp(1.0, 12.0) as i32), 330, 130, 100, 18);
    let skip_album = check(h, "Play songs of the same album gaplessly", 22, 156, 400, 103);
    set_checked(skip_album, s.skip_same_album);
    for c in [xfade, skip_album] {
        enable(c, s.crossfade_on);
    }
    group(h, "Volume Leveling (ReplayGain)", 10, 190, 440, 286);
    label(h, "Volume leveling:", 22, 215, 100, 18);
    let labels: Vec<&str> = MODES.iter().map(|m| m.1).collect();
    let sound = combo(h, &labels, 126, 211, 314, 104);
    label(h, "Processing:", 22, 245, 100, 18);
    let proc_labels: Vec<&str> = PROCESSING.iter().map(|m| m.1).collect();
    let processing = combo(h, &proc_labels, 126, 241, 314, ID_PROCESSING);
    label(h, "Loudness level:", 22, 275, 100, 18);
    let level_labels: Vec<&str> = LEVELS.iter().map(|l| l.1).chain(["Custom (preamp below)"]).collect();
    let level = combo(h, &level_labels, 126, 271, 314, ID_LEVEL);
    label(h, "Preamp, songs with ReplayGain:", 22, 306, 200, 18);
    let preamp = trackbar(h, false, 22, 324, 330, 26, PREAMP_RG.0 * 2, PREAMP_RG.1 * 2, ID_PREAMP);
    let preamp_label = label(h, "", 360, 328, 80, 18);
    label(h, "Preamp, songs without ReplayGain:", 22, 354, 200, 18);
    let preamp_norg = trackbar(h, false, 22, 372, 330, 26, PREAMP_NORG.0, PREAMP_NORG.1, ID_PREAMP_NORG);
    let preamp_norg_label = label(h, "", 360, 376, 80, 18);
    let measured = check(h, "Use Lime's loudness measurement instead of the files' ReplayGain tags", 22, 402, 420, 113);
    let auto = check(h, "Analyze songs without ReplayGain automatically (in the background)", 22, 422, 420, 114);
    let limiter = check(h, "Soft limiter (only catches overs above full scale)", 22, 446, 280, 105);
    button(h, "Restore Defaults", 310, 442, 130, ID_VOLUME_DEFAULTS);
    group(h, "Online lookups (Rip CD)", 10, 484, 440, 128);
    let online = check(h, "Look discs up online (only disc ids and TOCs are sent)", 22, 506, 410, ID_ONLINE);
    set_checked(online, s.online.enabled);
    let o = &s.online;
    let services = [
        check(h, "AccurateRip (verification, drive offset)", 40, 530, 250, 107),
        check(h, "CUETools DB (verification)", 40, 552, 250, 108),
        check(h, "MusicBrainz (album and track names)", 40, 574, 250, 109),
        check(h, "Cover art", 300, 530, 140, 110),
    ];
    for (c, on) in services.iter().zip([o.accuraterip, o.ctdb, o.musicbrainz, o.cover_art]) {
        set_checked(*c, on);
        enable(*c, o.enabled);
    }
    group(h, "Online lookups (Library)", 10, 620, 440, 66);
    let library = check(h, "Library lookups: match albums on MusicBrainz (Missing, import tags)", 22, 640, 420, 112);
    set_checked(library, s.online.library);
    label(h, "Only album titles, artist names, track counts and MusicBrainz ids are sent.", 40, 662, 400, 18);

    group(h, "Library \u{25B8} Watch folders (auto-import new downloads)", 10, 694, 440, 176);
    // Owner-drawn: folder name and mode on one line, the full path under it.
    let watch_list = ctl(h, "LISTBOX", "", WS_VSCROLL | WS_TABSTOP | WS_BORDER | LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32 | LBS_OWNERDRAWFIXED as u32 | LBS_HASSTRINGS as u32, 22, 716, 330, 88, ID_WATCH_LIST);
    button(h, "Add\u{2026}", 360, 716, 80, ID_WATCH_ADD);
    let watch_remove = button(h, "Remove", 360, 746, 80, ID_WATCH_REMOVE);
    label(h, "Mode:", 22, 816, 50, 18);
    let mode_labels: Vec<&str> = WATCH_MODES.iter().map(|m| m.label()).collect();
    let watch_mode = combo(h, &mode_labels, 70, 812, 282, ID_WATCH_MODE);
    let watch_auto = check(h, "Apply tag fixes automatically when the match is confident", 22, 842, 420, ID_WATCH_AUTO);
    let watches: Vec<Watch> = app::with(|a| a.db.watch_folders().unwrap_or_default())
        .unwrap_or_default()
        .into_iter()
        .map(|w| Watch { path: w.path, mode: Mode::parse(&w.mode).unwrap_or(Mode::InPlace), auto: w.auto_tags, skip_existing: false })
        .collect();
    for w in &watches {
        list_add(watch_list, &watch_line(w));
    }
    button(h, "Soulseek\u{2026}", 10, 880, 100, ID_SLSK); // slsk: Preferences ▸ Soulseek
    default_button(h, "OK", 284, 880, 80, IDOK as usize);
    button(h, "Cancel", 370, 880, 80, IDCANCEL as usize);
    ST.with(|st| {
        let st_ = St { skin0, skins, xfade_on, xfade, xfade_label, skip_album, sound, processing, level, preamp, preamp_label, preamp_norg, preamp_norg_label, measured, auto, limiter, online, services, library, watch_list, watch_mode, watch_auto, watch_remove, watches };
        VolumeForm::from_settings(&s).show(&st_);
        *st.borrow_mut() = Some(st_);
    });
    sync_preamp(true);
    select_watch(if ST.with(|s| s.borrow().as_ref().is_some_and(|s| !s.watches.is_empty())) { Some(0) } else { None });
    run_modal(h, Some(xfade_on));
    ST.with(|st| st.borrow_mut().take());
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

/// Preamp sliders -> their labels and the Loudness level combo (a preset
/// when the preamp matches one, else "Custom").
fn sync_preamp(set_level: bool) {
    ST.with(|st| {
        let st = st.borrow();
        let Some(s) = st.as_ref() else { return };
        let v = tb_pos(s.preamp);
        set_text(s.preamp_label, &db_label(from_half_steps(v)));
        set_text(s.preamp_norg_label, &db_label(tb_pos(s.preamp_norg) as f32));
        if set_level {
            combo_set(s.level, VolumeForm::level(v));
        }
    });
}

/// Loudness level combo -> preamp slider.
fn level_changed() {
    ST.with(|st| {
        let st = st.borrow();
        let Some(s) = st.as_ref() else { return };
        if let Some(l) = combo_sel(s.level).and_then(|i| LEVELS.get(i)) {
            tb_set(s.preamp, half_steps(l.0));
        }
    });
    sync_preamp(false);
}

/// "Restore Defaults": the Volume section back to Lime's own defaults
/// (saved with OK, like every other change here).
fn volume_defaults() {
    ST.with(|st| {
        if let Some(s) = st.borrow().as_ref() {
            VolumeForm::defaults().show(s);
        }
    });
    sync_preamp(true);
}

fn selected_watch(s: &St) -> Option<usize> {
    let r = unsafe { SendMessageW(s.watch_list, LB_GETCURSEL, 0, 0) };
    (r >= 0).then_some(r as usize).filter(|i| *i < s.watches.len())
}

fn select_watch(i: Option<usize>) {
    ST.with(|st| {
        let st = st.borrow();
        let Some(s) = st.as_ref() else { return };
        unsafe { SendMessageW(s.watch_list, LB_SETCURSEL, i.map(|i| i as usize).unwrap_or(usize::MAX), 0) };
        let w = i.and_then(|i| s.watches.get(i));
        for c in [s.watch_mode, s.watch_auto, s.watch_remove] {
            enable(c, w.is_some());
        }
        if let Some(w) = w {
            combo_set(s.watch_mode, WATCH_MODES.iter().position(|m| *m == w.mode).unwrap_or(0));
            set_checked(s.watch_auto, w.auto);
        }
    });
}

fn rewrite_line(i: usize) {
    ST.with(|st| {
        let st = st.borrow();
        let Some(s) = st.as_ref() else { return };
        let Some(w) = s.watches.get(i) else { return };
        unsafe { SendMessageW(s.watch_list, LB_DELETESTRING, i, 0) };
        let t = w_(&watch_line(w));
        unsafe { SendMessageW(s.watch_list, LB_INSERTSTRING, i, t.as_ptr() as LPARAM) };
        unsafe { SendMessageW(s.watch_list, LB_SETCURSEL, i, 0) };
    });
}

fn w_(s: &str) -> Vec<u16> {
    crate::win::w(s)
}

fn add_watch() {
    let Some(p) = crate::win::pick_folder("Choose a folder to watch for new music (e.g. Downloads\\Music)") else { return };
    let exists = ST.with(|st| st.borrow().as_ref().is_some_and(|s| s.watches.iter().any(|w| w.path.eq_ignore_ascii_case(&p))));
    if exists {
        return;
    }
    let lib = app::with(|a| a.db.folders().unwrap_or_default()).unwrap_or_default();
    if lib.iter().any(|l| lime_ops::import::within(std::path::Path::new(l), std::path::Path::new(&p)) || lime_ops::import::within(std::path::Path::new(&p), std::path::Path::new(l))) {
        crate::win::message_box("That folder is (inside) a library folder already. Choose a separate folder, such as Downloads\\Music.");
        return;
    }
    let import_now = crate::win::confirm(&format!(
        "Watch\n\n    {p}\n\nfor new music?\n\nImport the songs that are already in it now too?\n(Yes = import them; No = only new arrivals)"
    ));
    let i = ST.with(|st| {
        let mut st = st.borrow_mut();
        let s = st.as_mut()?;
        let w = Watch { path: p, mode: if lib.is_empty() { Mode::InPlace } else { Mode::Copy }, auto: false, skip_existing: !import_now };
        list_add(s.watch_list, &watch_line(&w));
        s.watches.push(w);
        Some(s.watches.len() - 1)
    });
    select_watch(i);
}

fn remove_watch() {
    let i = ST.with(|st| {
        let mut st = st.borrow_mut();
        let s = st.as_mut()?;
        let i = selected_watch(s)?;
        s.watches.remove(i);
        unsafe { SendMessageW(s.watch_list, LB_DELETESTRING, i, 0) };
        Some(i)
    });
    if let Some(i) = i {
        let n = ST.with(|st| st.borrow().as_ref().map(|s| s.watches.len()).unwrap_or(0));
        select_watch((n > 0).then(|| i.min(n - 1)));
    }
}

fn watch_changed() {
    let i = ST.with(|st| {
        let mut st = st.borrow_mut();
        let s = st.as_mut()?;
        let i = selected_watch(s)?;
        let mode = WATCH_MODES[combo_sel(s.watch_mode).unwrap_or(0).min(2)];
        let auto = checked(s.watch_auto);
        let w = &mut s.watches[i];
        w.mode = mode;
        w.auto = auto;
        Some(i)
    });
    if let Some(i) = i {
        rewrite_line(i);
    }
}

fn save() {
    let mut watches: Vec<(String, Mode, bool, bool)> = Vec::new();
    let mut library_on = false;
    ST.with(|st| {
        let st = st.borrow();
        let Some(s) = st.as_ref() else { return };
        let (on, secs, skip) = (checked(s.xfade_on), tb_pos(s.xfade), checked(s.skip_album));
        let volume = VolumeForm::read(s);
        library_on = checked(s.library);
        let online = crate::settings::OnlineLookups {
            enabled: checked(s.online),
            accuraterip: checked(s.services[0]),
            ctdb: checked(s.services[1]),
            musicbrainz: checked(s.services[2]),
            cover_art: checked(s.services[3]),
            library: library_on,
        };
        app::update_settings(|x| {
            x.crossfade_on = on;
            x.crossfade = secs as f32;
            x.skip_same_album = skip;
            volume.apply(x);
            x.online = online;
        });
        watches = s.watches.iter().map(|w| (w.path.clone(), w.mode, w.auto, w.skip_existing)).collect();
    });
    // Watch folders live in the library database.
    let changed = app::with(|a| {
        let before = a.db.watch_folders().unwrap_or_default();
        let mut changed = false;
        for b in &before {
            if !watches.iter().any(|w| w.0 == b.path) {
                let _ = a.db.watch_folder_remove(&b.path);
                changed = true;
            }
        }
        for (path, mode, auto, skip) in &watches {
            let same = before.iter().any(|b| &b.path == path && b.mode == mode.as_str() && b.auto_tags == *auto);
            if !same {
                let _ = a.db.watch_folder_set(path, mode.as_str(), *auto);
                changed = true;
            }
            if *skip {
                let _ = lime_ops::import::mark_existing_seen(&a.db, std::path::Path::new(path));
            }
        }
        changed
    })
    .unwrap_or(false);
    // Engine first (the playing song changes level at once), then disk.
    app::apply_audio_settings();
    app::refresh_queue_replaygain();
    app::save_settings();
    crate::loudscan::set_enabled(app::with(|a| a.settings.rg_auto_analyze).unwrap_or(false));
    crate::importer::set_online(library_on);
    if changed {
        crate::importer::start();
    }
    crate::missing_view::refresh();
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Skin switched (here or from View > Skin): the radios follow.
        m if m == crate::skin::wm_skin() => {
            pick_skin(crate::skin::cur().kind.index());
            0
        }
        WM_COMMAND => {
            let id = loword(wp);
            let code = hiword(wp);
            match id as i32 {
                IDOK => {
                    save();
                    close(h);
                }
                IDCANCEL => {
                    revert_skin();
                    close(h);
                }
                _ => match id {
                    i if (ID_SKIN0..ID_SKIN0 + crate::skin::Kind::ALL.len()).contains(&i) => pick_skin(i - ID_SKIN0),
                    ID_ONLINE => ST.with(|st| {
                        if let Some(s) = st.borrow().as_ref() {
                            let on = checked(s.online);
                            for c in s.services {
                                enable(c, on);
                            }
                        }
                    }),
                    ID_XFADE_ON => ST.with(|st| {
                        if let Some(s) = st.borrow().as_ref() {
                            let on = checked(s.xfade_on);
                            enable(s.xfade, on);
                            enable(s.skip_album, on);
                        }
                    }),
                    ID_LEVEL if code == CBN_SELCHANGE as usize => level_changed(),
                    ID_VOLUME_DEFAULTS => volume_defaults(),
                    ID_WATCH_ADD => add_watch(),
                    ID_WATCH_REMOVE => remove_watch(),
                    ID_WATCH_LIST if code == LBN_SELCHANGE as usize => {
                        let i = ST.with(|st| st.borrow().as_ref().and_then(selected_watch));
                        select_watch(i);
                    }
                    ID_WATCH_MODE if code == CBN_SELCHANGE as usize => watch_changed(),
                    ID_WATCH_AUTO => watch_changed(),
                    ID_SLSK => {
                        // slsk: save + close, then open Preferences ▸ Soulseek.
                        save();
                        close(h);
                        crate::slsk::open_prefs();
                    }
                    _ => {}
                },
            }
            0
        }
        WM_MEASUREITEM => {
            let mi = &mut *(lp as *mut MEASUREITEMSTRUCT);
            if mi.CtlID as usize == ID_WATCH_LIST {
                mi.itemHeight = crate::win::px(34.0) as u32;
                return 1;
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_DRAWITEM => {
            let di = &*(lp as *const DRAWITEMSTRUCT);
            let n = crate::skin::Kind::ALL.len();
            if (ID_SWATCH0..ID_SWATCH0 + n).contains(&(di.CtlID as usize)) {
                draw_swatch(di, crate::skin::Kind::ALL[di.CtlID as usize - ID_SWATCH0]);
                return 1;
            }
            if di.CtlID as usize == ID_WATCH_LIST {
                draw_watch(di);
                return 1;
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_HSCROLL => {
            ST.with(|st| {
                if let Some(s) = st.borrow().as_ref() {
                    set_text(s.xfade_label, &secs_label(tb_pos(s.xfade)));
                }
            });
            sync_preamp(true);
            0
        }
        WM_CLOSE => {
            revert_skin();
            close(h);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// A skin radio button was clicked: switch the whole app to it now.
fn pick_skin(i: usize) {
    let Some(k) = crate::skin::Kind::ALL.get(i).copied() else { return };
    if crate::skin::cur().kind != k {
        crate::win::set_skin(k);
    }
    ST.with(|st| {
        if let Some(s) = st.borrow().as_ref() {
            for (j, r) in s.skins.iter().enumerate() {
                set_checked(*r, j == i);
            }
        }
    });
}

/// Cancel: back to the skin the dialog opened with.
fn revert_skin() {
    let k0 = ST.with(|st| st.borrow().as_ref().map(|s| s.skin0));
    if let Some(k0) = k0.filter(|k| *k != crate::skin::cur().kind) {
        crate::win::set_skin(k0);
    }
}

/// A tiny preview of a skin: chrome band, a selected row and a lime bar,
/// drawn the way that skin draws them.
unsafe fn draw_swatch(di: &DRAWITEMSTRUCT, k: crate::skin::Kind) {
    use crate::gfx::{argb, Fill, G};
    let cur = crate::skin::cur();
    let sk = crate::skin::Skin::get(k);
    let dc = di.hDC;
    let r = di.rcItem;
    crate::win::fill(dc, &r, cur.dialog_bg);
    // Exact fills: the swatch shows its own skin, whatever is active.
    let g = G::new(dc).exact();
    let (x, y, w, h) = (r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let p = crate::win::px(1.0) as f32;
    let rad = 3.0 * p;
    g.clip_rrect(x, y, w, h, rad);
    g.rect(x, y, w, h, Fill::Solid(sk.list_bg));
    let band = (h * 0.34).round();
    if sk.flat {
        g.rect(x, y, w, band, Fill::Solid(sk.flat_chrome()));
    } else {
        let t = sk.tint_deep;
        g.rect(x, y, w, band, Fill::Stops([(0.0, argb(crate::skin::tg(0x46, t, 0.05))), (0.5, argb(crate::skin::tg(0x22, t, 0.12))), (0.5, argb(crate::skin::tg(0x12, t, 0.25))), (1.0, argb(crate::skin::tg(0x0A, t, 0.4)))]));
    }
    g.rect(x, y + band, w, 1.0, Fill::Solid(0));
    // Play button in the band.
    let d = band - 2.0 * p;
    sk.button(&g, x + 3.0 * p, y + p, d, crate::skin::Glyph::Play, crate::skin::BtnState::Normal, true);
    // A selected row.
    let ry = y + band + 3.0 * p;
    let rh = (h * 0.24).round();
    let st = sk.sel_stops();
    if sk.flat {
        g.rect(x, ry, w, rh, Fill::Solid(st[0]));
    } else {
        g.rect(x, ry, w, rh, Fill::Stops([(0.0, argb(st[0])), (0.5, argb(st[1])), (0.5, argb(st[2])), (1.0, argb(st[3]))]));
        g.rect(x, ry, w, 1.0, Fill::Solid(crate::skin::mix(sk.accent, sk.accent_hi, 0.2)));
    }
    // A lime progress bar.
    sk.track(&g, x + 4.0 * p, y + h - 6.0 * p, w - 8.0 * p, 3.0 * p, Some(0.6), 0.0);
    g.unclip();
    let edge = if crate::skin::cur().kind == k { argb(sk.accent) } else { argb(crate::skin::mix(cur.dialog_bg, cur.dialog_text, 0.25)) };
    g.rrect_line(x, y, w, h, rad, edge, 1.0);
}

/// One watch-folder row: "Albums — Move into library (organize)" over the path.
unsafe fn draw_watch(di: &DRAWITEMSTRUCT) {
    let sk = crate::skin::cur();
    let dc = di.hDC;
    let r = di.rcItem;
    let sel = di.itemState & ODS_SELECTED != 0;
    let (bg, ink, dim) = if sel {
        (crate::skin::mix(sk.field_bg, sk.accent, 0.35), sk.sel_text, crate::skin::mix(sk.sel_text, sk.field_bg, 0.3))
    } else {
        (sk.field_bg, sk.field_text, crate::skin::mix(sk.field_text, sk.field_bg, 0.45))
    };
    crate::win::fill(dc, &r, bg);
    let Some((path, mode, auto)) = ST.with(|st| st.borrow().as_ref().and_then(|s| s.watches.get(di.itemID as usize).map(|w| (w.path.clone(), w.mode, w.auto)))) else { return };
    let leaf = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
    let p = crate::win::px;
    let mut t = RECT { left: r.left + p(6.0), top: r.top + p(2.0), right: r.right - p(4.0), bottom: r.top + p(18.0) };
    let line = format!("{leaf}  \u{b7}  {}{}", mode.label(), if auto { ", auto tags" } else { "" });
    crate::win::text(dc, &line, &mut t, ink, crate::skin::font(crate::skin::Font::Bold), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    let mut b = RECT { left: r.left + p(6.0), top: r.top + p(17.0), right: r.right - p(4.0), bottom: r.bottom - p(1.0) };
    crate::win::text(dc, &path, &mut b, dim, crate::skin::font(crate::skin::Font::Normal), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_PATH_ELLIPSIS);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use lime_audio::{RgMode, RgProcessing};

    /// Settings → controls → settings.json → reload → controls is lossless
    /// for every value the Volume section can hold, and what reloads is
    /// what the engine gets.
    #[test]
    fn volume_section_round_trips_through_settings_json() {
        let modes = [RgMode::None, RgMode::Track, RgMode::Album, RgMode::ByPlaybackOrder];
        let procs = [RgProcessing::ApplyGain, RgProcessing::ApplyGainPreventClipping, RgProcessing::PreventClippingOnly];
        for mode in 0..MODES.len() {
            for processing in 0..PROCESSING.len() {
                // `preamp` in half-dB steps.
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
                        assert_eq!((back.rg_use_measured, back.rg_auto_analyze, back.limiter), (f.use_measured, f.auto_analyze, f.limiter));
                    }
                }
            }
        }
    }

    #[test]
    fn volume_defaults_are_limes_own() {
        let d = VolumeForm::defaults();
        assert_eq!(d, VolumeForm::from_settings(&Settings::default()));
        assert_eq!(MODES[d.mode].0, "track");
        assert_eq!(PROCESSING[d.processing].0, "apply_clip");
        assert_eq!((d.preamp, d.preamp_norg), (15, 0), "+7.5 dB with ReplayGain");
        assert_eq!(LEVELS[VolumeForm::level(d.preamp)], (7.5, "Loud (default)"), "the default preset is selected");
        assert_eq!(VolumeForm::level(d.preamp), LEVELS.len() - 1);
        assert_eq!(db_label(7.5), "+7.5 dB");
        assert_eq!(db_label(4.0), "+4 dB");
        assert_eq!(db_label(-1.5), "-1.5 dB");
        assert!(d.use_measured && d.auto_analyze && d.limiter);
        // Restoring the defaults over changed settings gives the defaults back.
        let mut s = Settings::from_json(r#"{"sound_check":"none","rg_processing":"clip","rg_preamp":-6,"rg_preamp_norg":12,"rg_use_measured":false,"rg_auto_analyze":false,"limiter":false}"#);
        assert_ne!(VolumeForm::from_settings(&s), d);
        d.apply(&mut s);
        assert_eq!(VolumeForm::from_settings(&Settings::from_json(&s.to_json())), d);
    }

    #[test]
    fn loudness_level_presets_follow_the_preamp() {
        for (i, l) in LEVELS.iter().enumerate() {
            assert_eq!(VolumeForm::level(half_steps(l.0)), i);
            assert!((PREAMP_RG.0 as f32..=PREAMP_RG.1 as f32).contains(&l.0), "preset within the slider range");
            assert_eq!(from_half_steps(half_steps(l.0)), l.0, "preset on a slider step");
        }
        assert_eq!(VolumeForm::level(3), LEVELS.len(), "custom (+1.5 dB)");
        assert_eq!(VolumeForm::level(14), LEVELS.len(), "custom (+7 dB)");
        assert_eq!(VolumeForm::level(-6), LEVELS.len(), "custom");
    }

    #[test]
    fn odd_settings_values_load_sanely() {
        // Unknown keys fall back to Lime's defaults; out-of-range and
        // fractional preamps snap to the sliders.
        let s = Settings::from_json(r#"{"sound_check":"bogus","rg_processing":"?","rg_preamp":40.4,"rg_preamp_norg":-2.6}"#);
        let f = VolumeForm::from_settings(&s);
        assert_eq!((MODES[f.mode].0, PROCESSING[f.processing].0), ("track", "apply_clip"));
        assert_eq!((f.preamp, f.preamp_norg), (PREAMP_RG.1 * 2, -3));
        let f2 = VolumeForm::from_settings(&Settings::from_json(r#"{"rg_preamp":5.3}"#));
        assert_eq!(f2.preamp, 11, "5.3 dB snaps to the 5.5 dB step");
        let mut x = Settings::default();
        VolumeForm { preamp: 99, preamp_norg: -99, ..f }.apply(&mut x);
        assert_eq!((x.rg_preamp, x.rg_preamp_norg), (PREAMP_RG.1 as f32, PREAMP_NORG.0 as f32));
    }
}
