//! Get Info (one or many songs): tag fields, rating, compilation, artwork,
//! and a summary of the file. With several songs, fields that differ start
//! empty ("Mixed") and only the fields the user edits are applied.
//!
//! Saving writes the tags on a background job (`lime_ops::tags::
//! write_and_refresh`: the file, then its library row); failures are
//! reported. Ported from the Win32 build's dialogs/info.rs, with the
//! fields split over Details / Sorting / File tabs.

use super::widgets::split;
use super::{Dialog, Ui};
use crate::app;
use crate::columns::{fmt_date, fmt_size};
use crate::edit::TextEdit;
use lime_db::TrackDetail;
use lime_ui::{dt, Fill, Image, Rect};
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

    fn idx(self) -> usize {
        FIELDS.iter().position(|x| *x == self).unwrap_or(0)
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

/// Compilation flag: on, off, or different across the songs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tri {
    On,
    Off,
    Mixed,
}

pub struct Info {
    tab: usize,
    ids: Vec<i64>,
    paths: Vec<PathBuf>,
    title: String,
    fields: Vec<TextEdit>,
    initial: Vec<String>,
    mixed: Vec<bool>,
    comp: Tri,
    comp0: Tri,
    /// Stars 0..5; None = mixed and untouched.
    rating: Option<u8>,
    rating0: Option<u8>,
    art: Art,
    preview: Option<std::rc::Rc<Image>>,
    summary: Vec<String>,
    error: Option<String>,
}

fn stars(d: &TrackDetail) -> u8 {
    ((d.rating as u32 + 10) / 20).min(5) as u8
}

/// Get Info for these songs.
pub fn open(ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    let details: Vec<TrackDetail> = app::with(|a| ids.iter().take(5000).filter_map(|id| a.db.track(*id).ok().flatten()).collect()).unwrap_or_default();
    if details.is_empty() {
        return;
    }
    let n = details.len();
    let title = if n == 1 { details[0].title.clone() } else { format!("{n} Songs") };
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
    let comp0 = if details.iter().all(|d| d.compilation == details[0].compilation) {
        if details[0].compilation {
            Tri::On
        } else {
            Tri::Off
        }
    } else {
        Tri::Mixed
    };
    let rating0 = details.iter().all(|d| stars(d) == stars(&details[0])).then(|| stars(&details[0]));
    let preview = cover_image(&details[0].path);
    let d = Info {
        tab: 0,
        ids: details.iter().map(|d| d.id).collect(),
        paths: details.iter().map(|d| PathBuf::from(&d.path)).collect(),
        title,
        fields: initial.iter().map(|s| TextEdit::new(s)).collect(),
        initial,
        mixed,
        comp: comp0,
        comp0,
        rating: rating0,
        rating0,
        art: Art::Unchanged,
        preview,
        summary: summary_lines(&details),
        error: None,
    };
    super::open("info", d, true);
}

/// Get Info for the selected songs.
pub fn open_selection() {
    open(&app::selected_ids());
}

fn cover_image(path: &str) -> Option<std::rc::Rc<Image>> {
    let bytes = lime_art::find_cover(std::path::Path::new(path))?;
    let r = lime_art::decode(&bytes)?;
    Image::from_rgba(r.width, r.height, &r.pixels).map(std::rc::Rc::new)
}

fn summary_lines(ds: &[TrackDetail]) -> Vec<String> {
    if ds.len() == 1 {
        let d = &ds[0];
        let opt = |v: Option<String>| v.unwrap_or_else(|| "-".into());
        let rg = |v: Option<f32>, unit: &str| v.map(|x| format!("{x:.2}{unit}")).unwrap_or_else(|| "-".into());
        let date = |t: Option<i64>| Some(fmt_date(t)).filter(|s| !s.is_empty()).unwrap_or_else(|| "-".into());
        vec![
            format!("Kind\t{}", d.codec),
            format!("Size\t{}", fmt_size(d.size)),
            format!("Duration\t{}", app::fmt_time(d.duration_ms / 1000)),
            format!("Bit rate\t{}", opt(d.bitrate.map(|b| format!("{b} kbps")))),
            format!("Sample rate\t{}", opt(d.sample_rate.map(|s| format!("{:.1} kHz", s as f32 / 1000.0)))),
            format!("Channels\t{}", opt(d.channels.map(|c| c.to_string()))),
            format!("Bit depth\t{}", opt(d.bit_depth.map(|c| format!("{c} bit")))),
            format!("Plays\t{}   (skips {})", d.play_count, d.skip_count),
            format!("Last played\t{}", date(d.last_played)),
            format!("Date added\t{}", date(Some(d.date_added))),
            format!("Modified\t{}", date(Some(d.date_modified))),
            format!("ReplayGain\ttrack {} (peak {}), album {} (peak {})", rg(d.rg[0], " dB"), rg(d.rg[1], ""), rg(d.rg[2], " dB"), rg(d.rg[3], "")),
            format!("Where\t{}", d.path),
        ]
    } else {
        let size: i64 = ds.iter().map(|d| d.size).sum();
        let dur: u64 = ds.iter().map(|d| d.duration_ms).sum();
        let plays: u64 = ds.iter().map(|d| d.play_count as u64).sum();
        vec![format!("Songs\t{}", ds.len()), format!("Total size\t{}", fmt_size(size)), format!("Total time\t{}", app::fmt_time(dur / 1000)), format!("Total plays\t{plays}")]
    }
}

const W: f32 = 680.0;
const H: f32 = 470.0;
/// The fields column.
const FX: f32 = 214.0;
const FW: f32 = W - FX - 20.0;
const LW: f32 = 104.0;

impl Info {
    /// Collect the changed fields; Err = a message for an invalid entry.
    fn collect(&self) -> Result<(Edits, Option<u8>), String> {
        let mut e = Edits::default();
        for (i, f) in FIELDS.iter().enumerate() {
            if self.fields[i].text != self.initial[i] {
                apply_field(&mut e, *f, &self.fields[i].text)?;
            }
        }
        if self.comp != self.comp0 && self.comp != Tri::Mixed {
            e.file.compilation = Some(self.comp == Tri::On);
            e.db.compilation = Some(self.comp == Tri::On);
        }
        match &self.art {
            Art::Set(bytes) => e.file.front_cover = Some(Some(lime_tags::Artwork::front_cover(bytes.clone()))),
            Art::Remove => e.file.front_cover = Some(None),
            Art::Unchanged => {}
        }
        let rating = self.rating.filter(|r| Some(*r) != self.rating0);
        Ok((e, rating))
    }

    fn save(&mut self) -> bool {
        let (edits, rating) = match self.collect() {
            Ok(v) => v,
            Err(m) => {
                self.error = Some(m);
                return false;
            }
        };
        if let Some(r) = rating {
            app::set_rating(&self.ids, r);
        }
        if edits.file.is_empty() {
            app::reload_keep_selection();
            return true;
        }
        start_write(self.paths.clone(), edits);
        true
    }

    fn field(&mut self, u: &mut Ui, r: super::R, f: F) {
        let i = f.idx();
        let cue = if self.mixed[i] { "Mixed" } else { "" };
        if u.edit_cue(r, &mut self.fields[i], cue) {
            self.error = None;
        }
    }

    /// A labelled full-width field row.
    fn row(&mut self, u: &mut Ui, y: f32, f: F) {
        let (a, b) = split((FX, y, FW, 26.0), LW, 10.0);
        u.label_right(a, f.label());
        self.field(u, b, f);
    }

    fn details(&mut self, u: &mut Ui) {
        let mut y = 58.0;
        for f in [F::Title, F::Artist, F::AlbumArtist, F::Album, F::Genre, F::Composer] {
            self.row(u, y, f);
            y += 32.0;
        }
        // Year, track and disc on one row; BPM and grouping on the next.
        let x = FX + LW + 10.0;
        u.label_right((FX, y, LW, 26.0), "Year");
        self.field(u, (x, y, 62.0, 26.0), F::Year);
        u.label_right((x + 70.0, y, 44.0, 26.0), "Track");
        self.field(u, (x + 120.0, y, 44.0, 26.0), F::TrackNo);
        u.label((x + 170.0, y, 18.0, 26.0), "of");
        self.field(u, (x + 188.0, y, 44.0, 26.0), F::TrackTotal);
        u.label_right((x + 236.0, y, 40.0, 26.0), "Disc");
        self.field(u, (x + 282.0, y, 36.0, 26.0), F::DiscNo);
        u.label((x + 322.0, y, 18.0, 26.0), "of");
        self.field(u, (x + 338.0, y, 22.0 + (FW - LW - 10.0 - 360.0).max(14.0), 26.0), F::DiscTotal);
        y += 32.0;
        u.label_right((FX, y, LW, 26.0), "BPM");
        self.field(u, (x, y, 62.0, 26.0), F::Bpm);
        u.label_right((x + 70.0, y, 70.0, 26.0), "Grouping");
        self.field(u, (x + 148.0, y, FW - LW - 10.0 - 148.0, 26.0), F::Grouping);
        y += 32.0;
        self.row(u, y, F::Comments);
    }

    fn sorting(&mut self, u: &mut Ui) {
        let mut y = 58.0;
        for f in [F::SortTitle, F::SortArtist, F::SortAlbumArtist, F::SortAlbum, F::SortComposer] {
            self.row(u, y, f);
            y += 32.0;
        }
        u.hint((FX + LW + 10.0, y + 4.0, FW - LW - 10.0, 40.0), "Lime sorts by these when they are set (\"Beatles, The\").");
    }

    fn file(&mut self, u: &mut Ui) {
        let font = crate::skin::font(crate::skin::Font::Normal);
        let (ink, dim) = (u.ink(), u.dim());
        let mut y = 58.0;
        // Where first (it wraps), then the facts.
        let mut lines: Vec<&String> = self.summary.iter().filter(|l| l.starts_with("Where\t")).collect();
        lines.extend(self.summary.iter().filter(|l| !l.starts_with("Where\t")));
        for line in lines {
            let (k, v) = line.split_once('\t').unwrap_or(("", line));
            let wide = k == "Where";
            u.text((FX, y, LW, 20.0), k, dim, font, dt::RIGHT | dt::VCENTER | dt::SINGLELINE);
            let flags = if wide { dt::WORDBREAK } else { dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS };
            let h = if wide { 52.0 } else { 20.0 };
            u.text((FX + LW + 10.0, y + if wide { 2.0 } else { 0.0 }, FW - LW - 10.0, h), v, ink, font, flags);
            y += if wide { 58.0 } else { 22.0 };
        }
    }

    fn artwork(&mut self, u: &mut Ui) {
        let r = (18.0, 58.0, 176.0, 176.0);
        let removed = matches!(self.art, Art::Remove);
        let preview = self.preview.clone();
        u.paint(r, |c, rr| {
            let sk = crate::skin::cur();
            let k = lime_ui::px(1.0).max(1) as f32;
            c.rrect(rr.left as f32, rr.top as f32, rr.width() as f32, rr.height() as f32, 5.0 * k, Fill::Solid(sk.field_bg), Some(crate::skin::mix(sk.dialog_bg, sk.dialog_text, 0.2)));
            match &preview {
                Some(img) => {
                    let pad = (3.0 * k) as i32;
                    let (x, y, w, h) = lime_ui::fit(img.width(), img.height(), rr.left + pad, rr.top + pad, rr.width() - 2 * pad, rr.height() - 2 * pad);
                    c.image(img, &Rect::xywh(x, y, w, h));
                }
                None => {
                    let mut t = rr;
                    let msg = if removed { "Will be removed" } else { "No artwork" };
                    c.text(msg, &mut t, crate::skin::mix(sk.field_text, sk.field_bg, 0.5), crate::skin::font(crate::skin::Font::Normal), dt::CENTER | dt::VCENTER | dt::SINGLELINE);
                }
            }
        });
        if u.button((18.0, 242.0, 84.0, 26.0), "Add\u{2026}") {
            let filters: [lime_ui::sys::Filter; 1] = [("Images", &["jpg", "jpeg", "png", "gif", "bmp", "webp"])];
            if let Some(p) = lime_ui::sys::open_file(super::top(), "Choose artwork", &filters) {
                match std::fs::read(&p) {
                    Ok(b) => match lime_art::decode(&b).and_then(|r| Image::from_rgba(r.width, r.height, &r.pixels)) {
                        Some(img) => {
                            self.preview = Some(std::rc::Rc::new(img));
                            self.art = Art::Set(b);
                        }
                        None => self.error = Some("That file is not a supported image.".into()),
                    },
                    Err(e) => self.error = Some(format!("Could not read the image: {e}")),
                }
                u.changed();
            }
        }
        u.set_enabled(self.preview.is_some());
        if u.button((110.0, 242.0, 84.0, 26.0), "Remove") {
            self.preview = None;
            self.art = Art::Remove;
        }
        u.set_enabled(true);
        // Rating: five stars (clicking the current one clears it).
        u.label((18.0, 284.0, 176.0, 20.0), "Rating");
        let sr = (18.0, 306.0, 120.0, 22.0);
        if let Some((lime_ui::Event::MouseDown { .. }, x, _)) = u.mouse(sr) {
            let s = ((x / 24.0).floor() as u8 + 1).min(5);
            self.rating = Some(if self.rating == Some(s) { s - 1 } else { s });
            u.changed();
        }
        let rating = self.rating;
        u.paint(sr, |c, rr| {
            let sk = crate::skin::cur();
            let k = lime_ui::px(1.0).max(1) as f32;
            for i in 0..5u8 {
                let on = rating.is_some_and(|r| i < r);
                let cx = rr.left as f32 + (12.0 + 24.0 * i as f32) * k;
                let cy = (rr.top + rr.bottom) as f32 / 2.0;
                let col = if on { sk.accent } else { crate::skin::mix(sk.dialog_bg, sk.dialog_text, 0.25) };
                c.poly(&star(cx, cy, 8.5 * k), col);
            }
        });
        if rating.is_none() {
            let d = u.dim();
            u.text((140.0, 306.0, 60.0, 22.0), "Mixed", d, crate::skin::font(crate::skin::Font::Normal), dt::VCENTER | dt::SINGLELINE);
        }
        let mut on = self.comp == Tri::On;
        let label = if self.comp == Tri::Mixed { "Compilation (mixed)" } else { "Part of a compilation" };
        if u.check((18.0, 340.0, 186.0, 22.0), label, &mut on) {
            self.comp = if on { Tri::On } else { Tri::Off };
        }
        if self.ids.len() == 1 && u.button((18.0, 378.0, 176.0, 26.0), crate::actions::reveal_label()) {
            crate::actions::show_in_finder(self.ids[0]);
        }
    }
}

/// A five-pointed star around (cx, cy).
fn star(cx: f32, cy: f32, r: f32) -> Vec<(f32, f32)> {
    (0..10)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
            let rr = if i % 2 == 0 { r } else { r * 0.45 };
            (cx + rr * a.cos(), cy + rr * a.sin())
        })
        .collect()
}

impl Dialog for Info {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn ui(&mut self, u: &mut Ui) {
        u.tabs((FX, 14.0, FW, 28.0), &["Details", "Sorting", "File"], &mut self.tab);
        u.paint((0.0, 0.0, 200.0, H), |c, r| {
            let sk = crate::skin::cur();
            c.fill(&r, crate::skin::mix(sk.dialog_bg, 0, 0.18));
        });
        match self.tab {
            0 => self.details(u),
            1 => self.sorting(u),
            _ => self.file(u),
        }
        // After the fields: Tab order starts at Name.
        self.artwork(u);
        let by = H - 44.0;
        if let Some(e) = self.error.clone() {
            let red = lime_ui::rgb(0xFF, 0x8A, 0x80);
            u.text((FX, by, FW - 200.0, 28.0), &e, red, crate::skin::font(crate::skin::Font::Normal), dt::VCENTER | dt::WORDBREAK);
        }
        if u.default_button((W - 202.0, by, 88.0, 28.0), "OK") && self.save() {
            u.close();
        }
        if u.button((W - 106.0, by, 88.0, 28.0), "Cancel") {
            u.close();
        }
    }
}

/// Write tags on a background job (each file, then its library row);
/// failures are reported afterwards.
fn start_write(paths: Vec<PathBuf>, edits: Edits) {
    let n = paths.len();
    crate::jobs::run(&format!("Writing tags to {n} file{}\u{2026}", if n == 1 { "" } else { "s" }), move |db| {
        let mut failed = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            if n > 1 {
                crate::jobs::set_progress(format!("Writing tags\u{2026} {} of {n}", i + 1));
            }
            if let Err(e) = lime_ops::tags::write_and_refresh(db, p, &edits.file) {
                failed.push(format!("{}: {e}", p.display()));
            }
        }
        Box::new(move || {
            app::reload_keep_selection();
            crate::grid::reload();
            crate::art::forget_all();
            crate::ui::art_changed();
            if !failed.is_empty() {
                let mut msg = format!("{} of {n} files could not be updated:\n\n", failed.len());
                for f in failed.iter().take(12) {
                    msg.push_str(f);
                    msg.push('\n');
                }
                if failed.len() > 12 {
                    msg.push('\u{2026}');
                }
                lime_ui::sys::message_box(crate::ui::win(), &msg, true);
            }
        })
    });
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
        assert_eq!(e.file.track_no, Some(None));
        assert!(e.file.artist.is_none() && e.db.artist.is_none());
        assert!(apply_field(&mut e, F::Bpm, "fast").is_err());
        assert!(apply_field(&mut e, F::DiscNo, "70000").is_err());
    }

    #[test]
    fn only_edited_fields_are_written() {
        let initial: Vec<String> = FIELDS.iter().map(|f| if *f == F::Artist { "Old".into() } else { String::new() }).collect();
        let mut d = Info {
            tab: 0,
            ids: vec![1, 2],
            paths: vec![],
            title: String::new(),
            fields: initial.iter().map(|s| TextEdit::new(s)).collect(),
            initial,
            mixed: vec![true; FIELDS.len()],
            comp: Tri::Mixed,
            comp0: Tri::Mixed,
            rating: None,
            rating0: None,
            art: Art::Unchanged,
            preview: None,
            summary: vec![],
            error: None,
        };
        let (e, r) = d.collect().unwrap();
        assert!(e.file.is_empty() && r.is_none(), "nothing touched, nothing written");
        d.fields[F::Album.idx()].set_text("Abbey Road");
        d.comp = Tri::On;
        d.rating = Some(4);
        let (e, r) = d.collect().unwrap();
        assert_eq!(e.file.album, Some(Some("Abbey Road".into())));
        assert!(e.file.artist.is_none(), "mixed fields stay as they are");
        assert_eq!(e.file.compilation, Some(true));
        assert_eq!(r, Some(4));
        d.fields[F::Year.idx()].set_text("nineteen");
        assert!(d.collect().is_err());
    }
}
