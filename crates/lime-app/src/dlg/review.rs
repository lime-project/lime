//! Review tag changes proposed by MusicBrainz for an import: nothing is
//! written until the user clicks Apply. Discard drops the proposal, Later
//! keeps it for another time (the import toast's Review…). Ported from the
//! Win32 build's `dialogs/review.rs`.

use super::{Dialog, ListState, Ui};
use crate::app;
use lime_ops::import;
use lime_ui::{dt, Rect};

fn field_label(f: &str) -> &str {
    match f {
        "album_artist" => "album artist",
        "track_total" => "track total",
        "disc_total" => "disc total",
        "track" => "track #",
        "disc" => "disc #",
        x => x,
    }
}

struct Group {
    head: String,
    lines: Vec<String>,
    accept: bool,
    list: ListState,
}

pub struct Review {
    batch: i64,
    summary: String,
    groups: Vec<Group>,
}

const W: f32 = 640.0;

pub fn open(batch: i64) {
    let b = app::with(|a| a.db.import_batch(batch).ok().flatten()).flatten();
    let Some(b) = b else { return };
    let reviews = import::reviews_of(&b);
    if reviews.is_empty() {
        crate::ui::message("This import has no tag changes waiting for review.");
        return;
    }
    let groups = reviews
        .iter()
        .map(|r| {
            let head = format!("{} - {}   ({}, {:.0}% match)", r.release.artist, r.release.title, r.release.describe(), r.confidence * 100.0);
            let mut lines = Vec::new();
            for f in &r.files {
                let name = std::path::Path::new(&f.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                for c in &f.changes {
                    let old = c.old.as_deref().filter(|o| !o.is_empty()).unwrap_or("(empty)");
                    lines.push(format!("{name}    {}:  {old}  \u{2192}  {}", field_label(&c.field), c.new));
                }
            }
            if r.cover.is_some() {
                lines.push("Front cover from the Cover Art Archive  \u{2192}  cover.jpg in the album folder".into());
            }
            Group { head, lines, accept: true, list: ListState::default() }
        })
        .collect();
    super::open("review", Review { batch, summary: b.summary.clone(), groups }, true);
}

impl Review {
    fn list_h(&self) -> f32 {
        (300.0 / self.groups.len().max(1) as f32).clamp(90.0, 300.0)
    }

    fn apply(&self) {
        let batch = self.batch;
        let accept: Vec<bool> = self.groups.iter().map(|g| g.accept).collect();
        let online = app::settings().online.library;
        crate::jobs::run("Writing tags\u{2026}", move |db| {
            let client = lime_rip::online::HttpClient::new(std::time::Duration::from_secs(20));
            let get = |u: &str| client.get(u);
            let f = lime_ops::mb::Fetcher::online(&get, false);
            let res = import::apply_review(db, batch, &accept, online.then_some(&f), &lime_organize::Template::Default);
            Box::new(move || {
                crate::jobs::refresh_all();
                match res {
                    Ok(n) => crate::toast::show(&format!("Applied {n} tag changes"), "Files re-read and re-organized", None, false),
                    Err(e) => crate::ui::message(&format!("Could not write the tags:\n{e}")),
                }
            })
        });
    }
}

impl Dialog for Review {
    fn title(&self) -> String {
        "Review Tag Changes".into()
    }

    fn size(&self) -> (f32, f32) {
        let h = 60.0 + self.groups.len() as f32 * (self.list_h() + 30.0) + 50.0;
        (W, h.max(300.0))
    }

    fn ui(&mut self, u: &mut Ui) {
        let (w, h) = self.size();
        u.wrap((14.0, 10.0, w - 28.0, 40.0), &format!("{}\nMusicBrainz suggests these changes. Nothing is written until you click Apply.", self.summary));
        let mut y = 56.0;
        let lh = self.list_h();
        let font = crate::skin::font(crate::skin::Font::Normal);
        let ink = u.sk.field_text;
        for g in &mut self.groups {
            u.check((14.0, y, w - 28.0, 22.0), &g.head, &mut g.accept);
            y += 26.0;
            let lines = g.lines.clone();
            u.list((14.0, y, w - 28.0, lh), lines.len(), 20.0, &mut g.list, |c, rr, i, _| {
                let k = lime_ui::px(1.0).max(1);
                let mut t = Rect::new(rr.left + 6 * k, rr.top, rr.right - 6 * k, rr.bottom);
                c.text(&lines[i], &mut t, ink, font, dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
            });
            y += lh + 4.0;
        }
        let by = h - 42.0;
        if u.default_button((w - 286.0, by, 84.0, 28.0), "Apply") {
            self.apply();
            u.close();
        }
        if u.button((w - 194.0, by, 84.0, 28.0), "Discard") {
            let b = self.batch;
            app::with(|a| import::discard_review(&a.db, b));
            u.close();
        }
        if u.button((w - 102.0, by, 84.0, 28.0), "Later") {
            u.close();
        }
    }
}
