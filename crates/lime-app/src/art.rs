//! Album art: one background loader (lime-art's disk cache and decoder)
//! for everything that shows covers, and ready-to-draw images of the
//! loaded thumbnails. A finished load posts `Msg::Art`, which repaints the
//! panels that show art.
//!
//! The sidebar artwork panel (cover with a reflection, "NOW PLAYING" /
//! "SELECTED ITEM") is here too, ported from the Win32 build's artpanel.rs.

use crate::app;
use crate::skin::{self, Font};
use crate::ui;
use lime_art::{ArtCache, ArtLoader, LoaderConfig, RequestStatus, ThumbSize};
use lime_ui::{dt, px, rgb, Canvas, Fill, Image, Panel, Rect};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// Ready images kept (each at most 320×320).
const IMAGES_MAX: usize = 96;

#[derive(Default)]
struct St {
    loader: Option<ArtLoader<u8>>,
    images: HashMap<(String, ThumbSize), Option<Rc<Image>>>,
    order: Vec<(String, ThumbSize)>,
    /// Shown in the artwork panel: (track id, path, playing).
    shown: Option<(i64, String, bool)>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

/// Start the loader (inside `lime_ui::run`, for the proxy).
pub fn init() {
    let Some(proxy) = lime_ui::proxy() else { return };
    let proxy = Mutex::new(proxy);
    let loader = ArtCache::default_dir().and_then(|d| ArtCache::new(d).ok()).map(|cache| {
        ArtLoader::new(Arc::new(cache), LoaderConfig { threads: 2, memory_budget: 24 << 20 }, move |_k: u8, _res| {
            if let Ok(p) = proxy.lock() {
                p.post(Box::new(ui::Msg::Art));
            }
        })
    });
    ST.with(|s| s.borrow_mut().loader = loader);
}

/// Drop the loader (and its threads) before quitting.
pub fn shutdown() {
    let l = ST.with(|s| s.borrow_mut().loader.take());
    drop(l);
}

/// The cover of `path` at `size`, if loaded (queues it otherwise; a
/// `Msg::Art` follows). `None` also for files without art.
pub fn image(path: &str, size: ThumbSize) -> Option<Rc<Image>> {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let key = (path.to_string(), size);
        if let Some(img) = s.images.get(&key) {
            return img.clone();
        }
        let status = s.loader.as_ref()?.request(0, path, size, 0);
        let img = match status {
            RequestStatus::Ready(t) => Image::from_bgra_premul(t.width, t.height, &t.bgra).map(Rc::new),
            RequestStatus::NoArt => None,
            _ => return None, // pending: ask again after Msg::Art
        };
        if s.order.len() >= IMAGES_MAX {
            let old = s.order.remove(0);
            s.images.remove(&old);
        }
        s.order.push(key.clone());
        s.images.insert(key, img.clone());
        img
    })
}

/// Forget the ready images (covers were rewritten): they load again.
pub fn forget_all() {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.images.clear();
        s.order.clear();
    });
}

/// A cover finished loading: repaint what shows art.
pub fn on_loaded() {
    ui::art_changed();
}

/// Playing track, else the focused / first selected song.
fn want() -> Option<(i64, String, bool)> {
    if let Some(np) = app::now_playing() {
        return Some((np.row.id, np.row.path, true));
    }
    let row = ui::songs_selected()?;
    let id = app::row_id(row)?;
    let path = app::with(|a| a.cache.get(&id).map(|r| r.path.clone()).or_else(|| a.db.path_of(id).ok().flatten())).flatten()?;
    Some((id, path, false))
}

/// On the UI poll: repaint the artwork panel when its track changed.
pub fn poll() {
    let now = want();
    let changed = ST.with(|s| {
        let mut s = s.borrow_mut();
        if s.shown != now {
            s.shown = now;
            true
        } else {
            false
        }
    });
    if changed {
        ui::art_changed();
    }
}

/// Panel geometry for a width: label row, margin, square art, reflection.
fn metrics(width: i32) -> (i32, i32, i32, i32) {
    let label = px(22.0);
    let m = px(12.0);
    let art = (width - m * 2).max(px(40.0));
    let refl = art * 22 / 100;
    (label, m, art, refl)
}

/// Height the panel needs at `width`.
pub fn height_for(width: i32) -> i32 {
    let (label, _, art, refl) = metrics(width);
    label + art + refl + px(6.0)
}

/// The sidebar's artwork panel.
pub struct ArtPanel;

impl Panel for ArtPanel {
    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let cr = c.bounds();
        c.fill(&cr, sk.art_bg);
        let (label, m, art, refl) = metrics(cr.right);
        c.rect(0.0, 0.0, cr.right as f32, 1.0, Fill::Solid(rgb(0x02, 0x02, 0x03)));
        if !sk.flat {
            c.rect(0.0, 1.0, cr.right as f32, 1.0, Fill::A(lime_ui::wa(16)));
        }
        let shown = ST.with(|s| s.borrow().shown.clone());
        let caption = match &shown {
            Some((_, _, true)) => "NOW PLAYING",
            Some(_) => "SELECTED ITEM",
            None => "NOTHING PLAYING",
        };
        let small = skin::font(Font::Small);
        let lr = Rect::new(m, px(2.0), cr.right - m, label);
        if let Some(shadow) = sk.section_shadow {
            let mut s = lr.offset(0, 1);
            c.text(caption, &mut s, shadow, small, dt::LEFT | dt::VCENTER | dt::SINGLELINE);
        }
        let mut lr = lr;
        c.text(caption, &mut lr, sk.art_label, small, dt::LEFT | dt::VCENTER | dt::SINGLELINE);
        let x = (cr.right - art) / 2;
        let img = shown.as_ref().and_then(|(_, p, _)| image(p, ThumbSize::for_px(art as u32)));
        sk.art_with_reflection(c, x, label, art, refl, img.as_deref());
    }
}
