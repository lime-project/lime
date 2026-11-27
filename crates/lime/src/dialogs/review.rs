//! Review tag changes proposed by MusicBrainz for an import: nothing is
//! written until the user clicks Apply. "Discard" drops the proposal,
//! "Later" keeps it for another time (toast / Library ▸ Review Import Tags).

use super::*;
use crate::app;
use lime_ops::import;

struct St {
    batch: i64,
    pick: Vec<HWND>,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

const ID_APPLY: usize = 200;
const ID_DISCARD: usize = 201;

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

pub fn open(batch: i64) {
    let b = app::with(|a| a.db.import_batch(batch).ok().flatten()).flatten();
    let Some(b) = b else { return };
    let reviews = import::reviews_of(&b);
    if reviews.is_empty() {
        crate::win::info("This import has no tag changes waiting for review.");
        return;
    }
    let h = create("LimeReview", "Review Tag Changes", 640, 470, proc_);
    label(h, &format!("{}\nMusicBrainz suggests these changes. Nothing is written until you click Apply.", b.summary), 14, 10, 612, 34);
    let mut y = 50;
    let mut pick = Vec::new();
    let list_h = (300 / reviews.len().max(1) as i32).max(90).min(300);
    for (i, r) in reviews.iter().enumerate() {
        let head = format!(
            "{} - {}   ({}, {:.0}% match)",
            r.release.artist,
            r.release.title,
            r.release.describe(),
            r.confidence * 100.0
        );
        let c = check(h, &head, 14, y, 612, 300 + i);
        set_checked(c, true);
        pick.push(c);
        y += 22;
        let lb = ctl(h, "LISTBOX", "", WS_VSCROLL | WS_TABSTOP | WS_BORDER | LBS_NOINTEGRALHEIGHT as u32 | LBS_NOSEL as u32, 14, y, 612, list_h, 400 + i);
        for f in &r.files {
            let name = std::path::Path::new(&f.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            for c in &f.changes {
                let old = c.old.as_deref().filter(|o| !o.is_empty()).unwrap_or("(empty)");
                list_add(lb, &format!("{name}    {}:  {old}  \u{2192}  {}", field_label(&c.field), c.new));
            }
        }
        if r.cover.is_some() {
            list_add(lb, "Front cover from the Cover Art Archive  \u{2192}  cover.jpg in the album folder");
        }
        y += list_h + 8;
    }
    let by = y.max(400);
    default_button(h, "Apply", 380, by, 80, ID_APPLY);
    button(h, "Discard", 466, by, 80, ID_DISCARD);
    button(h, "Later", 552, by, 80, IDCANCEL as usize);
    unsafe {
        // Fit the window to the content.
        let mut r = RECT { left: 0, top: 0, right: crate::win::px(640.0), bottom: crate::win::px((by + 36) as f32) };
        AdjustWindowRectEx(&mut r, WS_POPUP | WS_CAPTION | WS_SYSMENU, 0, WS_EX_DLGMODALFRAME);
        SetWindowPos(h, null_mut(), 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER);
    }
    ST.with(|s| *s.borrow_mut() = Some(St { batch, pick }));
    run_modal(h, None);
    ST.with(|s| s.borrow_mut().take());
}

fn apply(h: HWND) {
    let Some((batch, accept)) = ST.with(|s| s.borrow().as_ref().map(|s| (s.batch, s.pick.iter().map(|c| checked(*c)).collect::<Vec<bool>>()))) else { return };
    close(h);
    let online = app::settings().online.library;
    crate::tools::run_bg("Writing tags\u{2026}", move |db| {
        let client = lime_rip::online::HttpClient::new(std::time::Duration::from_secs(20));
        let get = |u: &str| client.get(u);
        let f = lime_ops::mb::Fetcher::online(&get, false);
        let res = import::apply_review(db, batch, &accept, online.then_some(&f), &lime_organize::Template::Default);
        Box::new(move || {
            crate::tools::refresh_all();
            match res {
                Ok(n) => crate::toast::show(&format!("Applied {n} tag changes"), "Files re-read and re-organized", None, false),
                Err(e) => crate::win::message_box(&format!("Could not write the tags:\n{e}")),
            }
        })
    });
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            match loword(wp) {
                ID_APPLY => apply(h),
                ID_DISCARD => {
                    if let Some(b) = ST.with(|s| s.borrow().as_ref().map(|s| s.batch)) {
                        app::with(|a| import::discard_review(&a.db, b));
                    }
                    close(h);
                }
                x if x == IDCANCEL as usize => close(h),
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            close(h);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
