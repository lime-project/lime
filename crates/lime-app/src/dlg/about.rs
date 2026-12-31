//! About Lime and the Licenses viewer (Lime > About Lime, Help > Licenses).
//!
//! About: the Lime disc, name, version and build, a details block (audio
//! output, graphics, system, library: non-personal, for bug reports, with
//! Copy Details), the copyright, license and trademark notices.
//!
//! Licenses: Lime's LICENSE and every third-party notice for the platform
//! this build is for (`build.rs` generates them with the same code
//! lime-pack ships), searchable by crate name.

use super::{Dialog, ListState, TextView, Ui};
use crate::app;
use crate::edit::TextEdit;
use crate::skin;
use lime_ui::{dt, rgb, Fill, Rect};

const LICENSE: &str = include_str!(concat!(env!("OUT_DIR"), "/LICENSE.txt"));
const NOTICES: &str = include_str!(concat!(env!("OUT_DIR"), "/THIRD-PARTY-NOTICES.txt"));

/// Build id: the git hash when built from a checkout, else the build time.
fn build_id() -> String {
    if !lime_update::GIT_HASH.is_empty() {
        lime_update::GIT_HASH.to_string()
    } else {
        env!("LIME_BUILD_STAMP").to_string()
    }
}

/// "macOS 27.0" / the Linux distribution's name.
fn os_name() -> String {
    if cfg!(target_os = "macos") {
        let v = std::process::Command::new("sw_vers").arg("-productVersion").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        return format!("macOS {v}").trim().to_string();
    }
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())))
        .unwrap_or_else(|| std::env::consts::OS.to_string())
}

fn library_line() -> String {
    app::with(|a| {
        let t = a.db.totals(None).unwrap_or_default();
        let albums = a.db.album_count().unwrap_or(0);
        format!("{} {} \u{b7} {albums} {} \u{b7} {}", t.count, if t.count == 1 { "song" } else { "songs" }, if albums == 1 { "album" } else { "albums" }, crate::columns::fmt_size(t.size as i64))
    })
    .unwrap_or_default()
}

pub struct About {
    details: Vec<(&'static str, String)>,
    copied: bool,
}

pub fn open() {
    let gpu = lime_ui::host::stats().1;
    let audio = app::current_device().unwrap_or_else(|| "System default output".into());
    let details = vec![
        ("Version", format!("{} ({})", env!("CARGO_PKG_VERSION"), build_id())),
        ("Audio", audio),
        ("Graphics", if gpu.is_empty() { "-".into() } else { gpu }),
        ("System", format!("{} ({})", os_name(), std::env::consts::ARCH)),
        ("Library", library_line()),
    ];
    super::open("about", About { details, copied: false }, false);
}

const W: f32 = 520.0;
const H: f32 = 520.0;

impl Dialog for About {
    fn title(&self) -> String {
        "About Lime".into()
    }

    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn ui(&mut self, u: &mut Ui) {
        // The Lime disc.
        u.paint((W / 2.0 - 48.0, 18.0, 96.0, 96.0), |c, r| {
            let sk = skin::cur();
            let (x, y, d) = (r.left as f32, r.top as f32, r.width() as f32);
            let k = lime_ui::px(1.0).max(1) as f32;
            c.ellipse_a(x - 10.0 * k, y - 10.0 * k, d + 20.0 * k, d + 20.0 * k, Fill::Radial(lime_ui::ca(sk.accent, 70), lime_ui::ca(sk.accent, 0)), None);
            c.ellipse(x, y, d, d, Fill::Vertical(skin::mix(sk.accent, 0xFFFFFF, 0.25), sk.accent_lo), Some(skin::mix(sk.accent_lo, 0, 0.4)));
            // Segments, like a lime slice.
            let (cx, cy, rr) = (x + d / 2.0, y + d / 2.0, d / 2.0);
            c.ellipse(cx - rr * 0.86, cy - rr * 0.86, rr * 1.72, rr * 1.72, Fill::Solid(skin::mix(sk.accent, 0xFFFFFF, 0.55)), None);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::PI / 4.0;
                c.line(cx, cy, cx + rr * 0.86 * a.cos(), cy + rr * 0.86 * a.sin(), 2.0 * k, skin::mix(sk.accent, 0xFFFFFF, 0.2));
            }
            c.ellipse(cx - rr * 0.14, cy - rr * 0.14, rr * 0.28, rr * 0.28, Fill::Solid(skin::mix(sk.accent, 0xFFFFFF, 0.7)), None);
            c.rect(x, y, d, d * 0.45, Fill::VA(lime_ui::wa(0), lime_ui::wa(0)));
        });
        let ink = u.ink();
        u.text((0.0, 124.0, W, 28.0), "Lime", ink, skin::font(skin::Font::Big), dt::CENTER | dt::VCENTER | dt::SINGLELINE);
        let dim = u.dim();
        let font = skin::font(skin::Font::Normal);
        u.text((0.0, 152.0, W, 18.0), &format!("Version {} \u{b7} {}", env!("CARGO_PKG_VERSION"), build_id()), dim, font, dt::CENTER | dt::VCENTER | dt::SINGLELINE);
        // Details block.
        let top = 184.0;
        let rows = self.details.len() as f32;
        u.paint((24.0, top, W - 48.0, rows * 22.0 + 14.0), |c, r| {
            let sk = skin::cur();
            let k = lime_ui::px(1.0).max(1) as f32;
            c.rrect(r.left as f32, r.top as f32, r.width() as f32, r.height() as f32, 5.0 * k, Fill::Solid(sk.field_bg), Some(skin::mix(sk.dialog_bg, sk.dialog_text, 0.18)));
        });
        for (i, (k, v)) in self.details.iter().enumerate() {
            let y = top + 7.0 + i as f32 * 22.0;
            u.text((36.0, y, 84.0, 22.0), k, dim, font, dt::VCENTER | dt::SINGLELINE);
            u.text((122.0, y, W - 48.0 - 110.0, 22.0), v, ink, font, dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS);
        }
        let y = top + rows * 22.0 + 24.0;
        u.text((24.0, y, W - 48.0, 34.0), &format!("{}. Free software under the GNU General Public License version 3. Third-party components are listed under Licenses.", lime_update::notices::COPYRIGHT), dim, font, dt::WORDBREAK);
        u.text((24.0, y + 40.0, W - 48.0, 60.0), lime_update::notices::TRADEMARK_NOTICE, skin::mix(dim, u.sk.dialog_bg, 0.3), font, dt::WORDBREAK);
        let by = H - 44.0;
        if u.button((18.0, by, 100.0, 28.0), "Licenses\u{2026}") {
            open_licenses();
        }
        if u.button((126.0, by, 120.0, 28.0), if self.copied { "Copied" } else { "Copy Details" }) {
            let text: Vec<String> = self.details.iter().map(|(k, v)| format!("{k}: {v}")).collect();
            self.copied = lime_ui::sys::set_clipboard_text(&text.join("\n"));
        }
        if u.button((254.0, by, 100.0, 28.0), "Website") {
            crate::open_url(env!("CARGO_PKG_HOMEPAGE"));
        }
        if u.default_button((W - 106.0, by, 88.0, 28.0), "OK") {
            u.close();
        }
    }
}

// ------------------------------------------------------------ licenses --

struct Entry {
    title: String,
    license: String,
    repository: String,
    /// Key in the full texts ("name version").
    key: Option<String>,
}

pub struct Licenses {
    all: Vec<Entry>,
    filter: TextEdit,
    shown: Vec<usize>,
    list: ListState,
    text: String,
    view: TextView,
}

pub fn open_licenses() {
    let mut all = vec![Entry { title: "Lime".into(), license: lime_update::notices::LIME_LICENSE.into(), repository: env!("CARGO_PKG_REPOSITORY").into(), key: None }];
    all.extend(lime_update::notices::parse(NOTICES).into_iter().map(|n| Entry {
        title: format!("{} {}", n.name, n.version),
        key: Some(format!("{} {}", n.name, n.version)),
        license: n.license,
        repository: n.repository,
    }));
    let shown = (0..all.len()).collect();
    let mut d = Licenses { all, filter: TextEdit::default(), shown, list: ListState { sel: Some(0), top: 0.0 }, text: String::new(), view: TextView::default() };
    d.select();
    super::open("licenses", d, false);
}

/// The full license / notice texts that apply to `key` ("name version").
fn texts_for(key: &str) -> String {
    let Some(start) = NOTICES.find(lime_update::notices::TEXTS_MARKER) else { return String::new() };
    let full = &NOTICES[start..];
    let mut out = String::new();
    // Blocks are separated by a line of dashes; each starts "Applies to:".
    for block in full.split("-------------------------------------------------------------------------------") {
        let b = block.trim_matches(['\r', '\n']);
        let head_end = b.find("\n\n").or_else(|| b.find("\r\n\r\n")).unwrap_or(b.len().min(4000));
        let head = &b[..head_end];
        let applies = head.contains(&format!("{key} (")) || head.contains(&format!("{key},")) || head.contains(&format!("{key}:"));
        if applies {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&b.replace('\r', ""));
        }
    }
    out
}

impl Licenses {
    fn select(&mut self) {
        let Some(e) = self.list.sel.and_then(|i| self.shown.get(i)).and_then(|i| self.all.get(*i)) else {
            self.text.clear();
            return;
        };
        let mut t = format!("{}\nLicense: {}\n", e.title, e.license);
        if !e.repository.is_empty() {
            t.push_str(&format!("{}\n", e.repository));
        }
        t.push('\n');
        match &e.key {
            None => t.push_str(&LICENSE.replace('\r', "")),
            Some(k) => {
                let body = texts_for(k);
                t.push_str(if body.is_empty() { "The license text is in THIRD-PARTY-NOTICES.txt next to Lime." } else { &body });
            }
        }
        self.text = t;
        self.view.reset();
    }

    fn refilter(&mut self) {
        let q = self.filter.text.to_lowercase();
        self.shown = (0..self.all.len()).filter(|i| q.is_empty() || self.all[*i].title.to_lowercase().contains(&q) || self.all[*i].license.to_lowercase().contains(&q)).collect();
        self.list = ListState { sel: (!self.shown.is_empty()).then_some(0), top: 0.0 };
        self.select();
    }
}

const LW: f32 = 860.0;
const LH: f32 = 560.0;

impl Dialog for Licenses {
    fn title(&self) -> String {
        "Licenses".into()
    }

    fn size(&self) -> (f32, f32) {
        (LW, LH)
    }

    fn ui(&mut self, u: &mut Ui) {
        if u.edit_cue((18.0, 14.0, 250.0, 26.0), &mut self.filter, "Search components") {
            self.refilter();
        }
        let sk = u.sk;
        let font = skin::font(skin::Font::Normal);
        let rows: Vec<(String, String)> = self.shown.iter().map(|i| (self.all[*i].title.clone(), self.all[*i].license.clone())).collect();
        let resp = u.list((18.0, 48.0, 250.0, LH - 48.0 - 60.0), rows.len(), 34.0, &mut self.list, |c, rr, i, _| {
            let k = lime_ui::px(1.0).max(1) as f32;
            let mut t = Rect::new(rr.left + (8.0 * k) as i32, rr.top + (2.0 * k) as i32, rr.right - (6.0 * k) as i32, rr.top + (18.0 * k) as i32);
            c.text(&rows[i].0, &mut t, sk.field_text, skin::font(skin::Font::Bold), dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
            let mut b = Rect::new(rr.left + (8.0 * k) as i32, rr.top + (17.0 * k) as i32, rr.right - (6.0 * k) as i32, rr.bottom - k as i32);
            c.text(&rows[i].1, &mut b, skin::mix(sk.field_text, sk.field_bg, 0.45), font, dt::VCENTER | dt::SINGLELINE | dt::END_ELLIPSIS | dt::NOPREFIX);
        });
        if resp.changed {
            self.select();
        }
        let n = self.all.len() - 1;
        let d = u.dim();
        u.text((18.0, LH - 52.0, 300.0, 20.0), &format!("{n} third-party components"), d, font, dt::VCENTER | dt::SINGLELINE);
        let text = self.text.clone();
        u.text_view((280.0, 14.0, LW - 298.0, LH - 14.0 - 60.0), &text, &mut self.view);
        if u.default_button((LW - 106.0, LH - 44.0, 88.0, 28.0), "Close") {
            u.close();
        }
        let _ = rgb(0, 0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_are_embedded_and_found() {
        assert!(LICENSE.contains("GNU GENERAL PUBLIC LICENSE") || LICENSE.contains("GPL"), "Lime's license text");
        let list = lime_update::notices::parse(NOTICES);
        assert!(list.len() > 50, "third-party list");
        // Every listed component has its license text.
        let missing: Vec<String> = list.iter().map(|n| format!("{} {}", n.name, n.version)).filter(|k| texts_for(k).is_empty()).take(5).collect();
        assert!(missing.is_empty(), "no text for {missing:?}");
    }
}
