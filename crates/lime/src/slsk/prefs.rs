//! Preferences ▸ Soulseek: General (agreement, account, network, folders,
//! import) and Sharing (off by default: folders, exclusions, slots, speed
//! limit, per-user queue, ban list, rescan + share count).

use super::config::{self, CoverMode, SlskSettings};
use crate::dialogs::{button, check, checked, close, combo, combo_sel, combo_set, create, ctl, default_button, edit, enable, group, label, list_add, run_modal, set_checked, set_text, text};
use crate::win;
use lime_ops::import::Mode;
use std::cell::RefCell;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ID_GENERAL: usize = 200;
const ID_SHARING: usize = 201;
const ID_REVOKE: usize = 202;
const ID_FORGET: usize = 203;
const ID_DL_BROWSE: usize = 204;
const ID_INC_BROWSE: usize = 205;
const ID_USE_WATCH: usize = 206;
const ID_SHARE_ON: usize = 207;
const ID_SHARE_ADD: usize = 208;
const ID_SHARE_REMOVE: usize = 209;
const ID_RESCAN: usize = 210;
const ID_SHARE_LIST: usize = 211;
/// Local rescan finished: wparam = dirs, lparam = files.
const WM_RESCANNED: u32 = WM_USER + 72;

const MODES: [Mode; 3] = [Mode::InPlace, Mode::Copy, Mode::Move];

struct St {
    hwnd: HWND,
    tabs: [HWND; 2],
    general: Vec<HWND>,
    sharing: Vec<HWND>,
    share_ctls: Vec<HWND>,
    user: HWND,
    pass: HWND,
    remember: HWND,
    auto: HWND,
    port: HWND,
    upnp: HWND,
    dl: HWND,
    inc: HWND,
    mode: HWND,
    cover_mode: HWND,
    check_files: HWND,
    verify_flac: HWND,
    wishlist: HWND,
    /// wish: wishlist size combo.
    wish_size: HWND,
    share_on: HWND,
    share_list: HWND,
    folders: Vec<String>,
    exclude: HWND,
    slots: HWND,
    speed: HWND,
    per_user: HWND,
    banned: HWND,
    count: HWND,
    watch: Option<String>,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn page(sharing: bool) {
    ST.with(|st| {
        if let Some(s) = st.borrow().as_ref() {
            for (i, t) in s.tabs.iter().enumerate() {
                let on = (i == 1) == sharing;
                let style = if on { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
                unsafe { SendMessageW(*t, BM_SETSTYLE, style as usize, 1) };
            }
            for h in &s.general {
                unsafe { ShowWindow(*h, if sharing { SW_HIDE } else { SW_SHOW }) };
            }
            for h in &s.sharing {
                unsafe { ShowWindow(*h, if sharing { SW_SHOW } else { SW_HIDE }) };
            }
        }
    });
}

fn csv(v: &[String]) -> String {
    v.join(", ")
}

fn parse_csv(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

pub fn open(sharing: bool) {
    let cfg = super::with(|s| s.cfg.clone()).unwrap_or_default();
    let h = create("LimeSlskPrefs", "Preferences \u{25B8} Soulseek", 480, 650, proc_);
    // Page switch: two buttons; the current page's is the highlighted one.
    let t_gen = button(h, "General", 10, 10, 110, ID_GENERAL);
    let t_share = button(h, "Sharing", 124, 10, 110, ID_SHARING);

    // ---- General
    let mut g = Vec::new();
    g.push(group(h, "Agreement", 10, 44, 460, 58));
    let agreed = match (cfg.unlocked(), cfg.terms_accepted_at) {
        (true, Some(t)) => format!("Enabled. Agreement version {} accepted on {}", cfg.terms_version, config::fmt_date(t)),
        _ => "Not enabled. Open Soulseek in the sidebar to read and accept the agreement.".into(),
    };
    g.push(label(h, &agreed, 22, 66, 300, 30));
    g.push(button(h, if cfg.unlocked() { "Turn Off Soulseek\u{2026}" } else { "Open Soulseek" }, 330, 62, 130, ID_REVOKE));
    g.push(group(h, "Account", 10, 108, 460, 110));
    g.push(label(h, "Username:", 22, 132, 84, 18));
    let user = edit(h, &cfg.username, 110, 128, 200, 0);
    g.push(user);
    g.push(label(h, "Password:", 22, 162, 84, 18));
    let pass = ctl(h, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32 | ES_PASSWORD as u32, 110, 158, 200, 22, 0);
    crate::dialogs::cue(pass, if cfg.password_dpapi.is_some() { "(saved, unchanged)" } else { "" });
    g.push(pass);
    let remember = check(h, "Remember me", 322, 130, 140, 0);
    set_checked(remember, cfg.remember);
    let auto = check(h, "Connect at startup", 322, 160, 140, 0);
    set_checked(auto, cfg.auto_connect);
    g.push(remember);
    g.push(auto);
    let forget = button(h, "Forget Saved Password", 110, 186, 160, ID_FORGET);
    enable(forget, cfg.password_dpapi.is_some());
    g.push(forget);
    g.push(group(h, "Network", 10, 224, 460, 58));
    g.push(label(h, "Listen port:", 22, 250, 84, 18));
    let port = edit(h, &cfg.listen_port.to_string(), 110, 246, 70, 0);
    g.push(port);
    let upnp = check(h, "Open the port on the router with UPnP", 196, 248, 260, 0);
    set_checked(upnp, cfg.upnp);
    g.push(upnp);
    g.push(group(h, "Folders", 10, 288, 460, 206));
    g.push(label(h, "Downloads:", 22, 312, 84, 18));
    let dl = edit(h, &cfg.download_dir().to_string_lossy(), 110, 308, 262, 0);
    g.push(dl);
    g.push(button(h, "Browse\u{2026}", 378, 306, 80, ID_DL_BROWSE));
    g.push(label(h, "Incomplete:", 22, 342, 84, 18));
    let inc = edit(h, &cfg.incomplete_dir().to_string_lossy(), 110, 338, 262, 0);
    g.push(inc);
    g.push(button(h, "Browse\u{2026}", 378, 336, 80, ID_INC_BROWSE));
    let watches = super::watch_folder_list();
    let watch = watches.first().cloned();
    match &watch {
        Some(wf) => {
            g.push(label(h, &format!("Watch folder: {wf}\nDownloads sent there are imported automatically."), 22, 372, 300, 32));
            g.push(button(h, "Send Downloads There", 330, 372, 130, ID_USE_WATCH));
        }
        None => {
            g.push(label(h, "Make the downloads folder a watch folder to import finished downloads automatically.", 22, 372, 300, 32));
            g.push(button(h, "Add as Watch Folder", 330, 372, 130, ID_USE_WATCH));
        }
    }
    g.push(label(h, "Import button adds downloads by:", 22, 420, 200, 18));
    let labels: Vec<&str> = MODES.iter().map(|m| m.label()).collect();
    let mode = combo(h, &labels, 210, 416, 250, 0);
    combo_set(mode, MODES.iter().position(|m| m.as_str() == cfg.import_mode).unwrap_or(1));
    g.push(mode);
    g.push(label(h, "Folders in a watch folder are imported automatically instead.", 22, 448, 436, 18));
    g.push(label(h, "Album covers from Soulseek:", 22, 472, 180, 18));
    let cover_labels: Vec<&str> = CoverMode::ALL.iter().map(|m| m.label()).collect();
    let cover_mode = combo(h, &cover_labels, 210, 468, 250, 0);
    combo_set(cover_mode, CoverMode::ALL.iter().position(|m| *m == cfg.cover_mode()).unwrap_or(0));
    g.push(cover_mode);
    // Advanced: checks on finished downloads (both on by default).
    g.push(group(h, "Advanced", 10, 500, 460, 84));
    let check_files = check(h, "Check downloaded files match my filters", 22, 518, 436, 0);
    set_checked(check_files, cfg.check_files);
    let verify_flac = check(h, "Verify FLAC checksums", 22, 540, 436, 0);
    set_checked(verify_flac, cfg.verify_flac);
    g.push(check_files);
    g.push(verify_flac);
    let wishlist = check(h, "Keep looking for albums with missing songs (wishlist)", 22, 562, 310, 0);
    set_checked(wishlist, cfg.wishlist_missing);
    g.push(wishlist);
    // wish: how many albums (the most wanted first).
    let size_labels: Vec<String> = config::WISHLIST_SIZES.iter().map(|&n| if n == 0 { "All albums".to_string() } else { format!("Up to {n} albums") }).collect();
    let wish_size = combo(h, &size_labels.iter().map(String::as_str).collect::<Vec<_>>(), 338, 559, 120, 0);
    combo_set(wish_size, config::WISHLIST_SIZES.iter().position(|&n| n == cfg.wishlist_albums).unwrap_or(2));
    g.push(wish_size);

    // ---- Sharing
    let sh = &cfg.share;
    let mut s_ = Vec::new();
    let mut sc = Vec::new();
    s_.push(group(h, "Sharing (off by default)", 10, 44, 460, 518));
    let share_on = check(h, "Share these folders with other Soulseek users", 22, 66, 420, ID_SHARE_ON);
    set_checked(share_on, sh.enabled);
    s_.push(share_on);
    s_.push(label(h, "Only the folders listed here are shared, and only while you are connected. Other users can search, browse and download them.", 40, 88, 418, 30));
    let share_list = ctl(h, "LISTBOX", "", WS_VSCROLL | WS_TABSTOP | WS_BORDER | LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32, 22, 124, 340, 100, ID_SHARE_LIST);
    for f in &sh.folders {
        list_add(share_list, f);
    }
    let add = button(h, "Add\u{2026}", 370, 124, 90, ID_SHARE_ADD);
    let rem = button(h, "Remove", 370, 154, 90, ID_SHARE_REMOVE);
    let l1 = label(h, "Exclude (comma-separated names or patterns, * and ?):", 22, 234, 436, 18);
    let exclude = edit(h, &csv(&sh.exclude), 22, 252, 436, 0);
    let l2 = label(h, "Upload slots:", 22, 290, 100, 18);
    let slots = edit(h, &sh.upload_slots.to_string(), 130, 286, 60, 0);
    let l3 = label(h, "Speed limit (KiB/s, 0 = none):", 210, 290, 180, 18);
    let speed = edit(h, &sh.speed_limit_kib.to_string(), 398, 286, 60, 0);
    let l4 = label(h, "Max files queued per user:", 22, 322, 160, 18);
    let per_user = edit(h, &sh.max_queued_per_user.to_string(), 190, 318, 60, 0);
    let l5 = label(h, "Banned users (comma-separated):", 22, 354, 436, 18);
    let banned = edit(h, &csv(&sh.banned), 22, 372, 436, 0);
    let rescan = button(h, "Rescan Now", 22, 410, 110, ID_RESCAN);
    let counts = super::with(|s| s.share_counts).flatten();
    let count = label(h, &count_text(counts, sh.enabled), 142, 415, 316, 18);
    s_.extend([share_list, add, rem, l1, exclude, l2, slots, l3, speed, l4, per_user, l5, banned, rescan, count]);
    sc.extend([share_list, add, rem, exclude, slots, speed, per_user, banned, rescan]);

    default_button(h, "OK", 300, 616, 80, IDOK as usize);
    button(h, "Cancel", 388, 616, 80, IDCANCEL as usize);
    ST.with(|st| {
        *st.borrow_mut() = Some(St {
            hwnd: h,
            tabs: [t_gen, t_share],
            general: g,
            sharing: s_,
            share_ctls: sc,
            user,
            pass,
            remember,
            auto,
            port,
            upnp,
            dl,
            inc,
            mode,
            cover_mode,
            check_files,
            verify_flac,
            wishlist,
            wish_size,
            share_on,
            share_list,
            folders: sh.folders.clone(),
            exclude,
            slots,
            speed,
            per_user,
            banned,
            count,
            watch,
        })
    });
    share_enabled_changed();
    page(sharing);
    run_modal(h, Some(if sharing { share_on } else { user }));
    ST.with(|st| st.borrow_mut().take());
}

fn count_text(c: Option<(usize, usize)>, on: bool) -> String {
    match (c, on) {
        (_, false) => "Not sharing.".into(),
        (Some((d, f)), true) => format!("Shared: {f} files in {d} folders"),
        (None, true) => "Shared: not scanned yet".into(),
    }
}

fn share_enabled_changed() {
    ST.with(|st| {
        if let Some(s) = st.borrow().as_ref() {
            let on = checked(s.share_on);
            for c in &s.share_ctls {
                enable(*c, on);
            }
        }
    });
}

/// Client event: the share index was rebuilt.
pub fn on_rescanned(dirs: usize, files: usize) {
    ST.with(|st| {
        if let Some(s) = st.borrow().as_ref() {
            set_text(s.count, &count_text(Some((dirs, files)), true));
        }
    });
}

fn share_from_dialog(s: &St) -> config::SharePrefs {
    let num = |h: HWND, d: u32| text(h).trim().parse::<u32>().unwrap_or(d);
    let d = config::SharePrefs::default();
    config::SharePrefs {
        enabled: checked(s.share_on),
        folders: s.folders.clone(),
        exclude: parse_csv(&text(s.exclude)),
        upload_slots: num(s.slots, d.upload_slots).clamp(1, 50),
        speed_limit_kib: num(s.speed, 0),
        max_queued_per_user: num(s.per_user, d.max_queued_per_user).max(1),
        banned: parse_csv(&text(s.banned)),
    }
}

fn rescan() {
    let Some((h, share, count)) = ST.with(|st| st.borrow().as_ref().map(|s| (s.hwnd, share_from_dialog(s), s.count))) else { return };
    set_text(count, "Scanning\u{2026}");
    let cfg = lime_slsk::ShareConfig { enabled: true, ..share.to_config() };
    let hh = h as isize;
    std::thread::spawn(move || {
        let (d, f) = lime_slsk::share::ShareIndex::scan(&cfg).map(|i| (i.dir_count(), i.file_count())).unwrap_or((0, 0));
        unsafe { PostMessageW(hh as HWND, WM_RESCANNED, d, f as LPARAM) };
    });
}

fn save() -> bool {
    let old = super::with(|s| s.cfg.clone()).unwrap_or_default();
    let mut new: SlskSettings = old.clone();
    let mut new_pass = String::new();
    let ok = ST.with(|st| {
        let st = st.borrow();
        let Some(s) = st.as_ref() else { return false };
        let port: Option<u16> = text(s.port).trim().parse().ok().filter(|p| *p >= 1024);
        let Some(port) = port else {
            win::message_box("The listen port must be a number from 1024 to 65535.");
            return false;
        };
        new.username = text(s.user).trim().to_string();
        new.remember = checked(s.remember);
        new.auto_connect = checked(s.auto);
        new.listen_port = port;
        new.upnp = checked(s.upnp);
        let dl = text(s.dl).trim().to_string();
        new.download_dir = (!dl.is_empty() && PathBuf::from(&dl) != config::default_download_dir()).then_some(dl);
        let inc = text(s.inc).trim().to_string();
        new.incomplete_dir = (!inc.is_empty() && PathBuf::from(&inc) != old.incomplete_dir_default()).then_some(inc);
        new.import_mode = MODES[combo_sel(s.mode).unwrap_or(1).min(2)].as_str().into();
        new.cover_mode = Some(CoverMode::ALL[combo_sel(s.cover_mode).unwrap_or(0).min(2)]);
        new.check_files = checked(s.check_files);
        new.verify_flac = checked(s.verify_flac);
        new.wishlist_missing = checked(s.wishlist);
        new.wishlist_albums = config::WISHLIST_SIZES[combo_sel(s.wish_size).unwrap_or(2).min(config::WISHLIST_SIZES.len() - 1)];
        new.share = share_from_dialog(s);
        new_pass = text(s.pass);
        true
    });
    if !ok {
        return false;
    }
    if new.share.enabled && new.share.folders.is_empty() {
        win::message_box("Add at least one folder to share, or turn sharing off.");
        return false;
    }
    if !new.remember {
        new.password_dpapi = None;
    }
    super::with(|s| s.cfg = new.clone());
    if !new_pass.is_empty() {
        // New password: keep it for this session; encrypted when remembered.
        super::login_saved_only(new_pass, new.remember);
    } else if new.remember && old.password_dpapi.is_none() {
        super::remember_session_password();
    }
    super::apply_prefs(&old);
    true
}

fn pick(target: HWND, title: &str) {
    if let Some(p) = win::pick_folder(title) {
        set_text(target, &p);
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_RESCANNED => {
            ST.with(|st| {
                if let Some(s) = st.borrow().as_ref() {
                    set_text(s.count, &count_text(Some((wp, lp as usize)), true));
                }
            });
            0
        }
        WM_COMMAND => {
            let id = wp & 0xFFFF;
            match id as i32 {
                IDOK => {
                    if save() {
                        close(h);
                    }
                }
                IDCANCEL => close(h),
                _ => match id {
                    ID_GENERAL => page(false),
                    ID_SHARING => page(true),
                    ID_SHARE_ON => share_enabled_changed(),
                    ID_REVOKE => {
                        if super::unlocked() {
                            if win::confirm("Turn off Soulseek?\n\nLime disconnects, stops sharing and locks the Soulseek screen until you accept the agreement again. Your downloads stay where they are.") {
                                close(h);
                                super::revoke_terms();
                            }
                        } else {
                            close(h);
                            crate::app::set_source(crate::app::Source::Soulseek);
                        }
                    }
                    ID_FORGET => {
                        super::forget_password();
                        ST.with(|st| {
                            if let Some(s) = st.borrow().as_ref() {
                                crate::dialogs::cue(s.pass, "");
                            }
                        });
                        enable(lp as HWND, false);
                    }
                    ID_DL_BROWSE => {
                        if let Some(t) = ST.with(|st| st.borrow().as_ref().map(|s| s.dl)) {
                            pick(t, "Choose the folder for finished Soulseek downloads");
                        }
                    }
                    ID_INC_BROWSE => {
                        if let Some(t) = ST.with(|st| st.borrow().as_ref().map(|s| s.inc)) {
                            pick(t, "Choose the folder for incomplete downloads");
                        }
                    }
                    ID_USE_WATCH => {
                        let (dl, watch) = ST.with(|st| st.borrow().as_ref().map(|s| (s.dl, s.watch.clone()))).unwrap_or((std::ptr::null_mut(), None));
                        match watch {
                            Some(wf) => set_text(dl, &wf),
                            None => {
                                let dir = PathBuf::from(text(dl).trim());
                                match super::add_download_dir_as_watch(&dir) {
                                    Ok(()) => {
                                        win::info(&format!("{} is now a watch folder.\n\nFinished Soulseek downloads there are imported automatically (Preferences \u{25B8} Library \u{25B8} Watch folders).", dir.display()));
                                        enable(lp as HWND, false);
                                    }
                                    Err(e) => win::message_box(&e),
                                }
                            }
                        }
                    }
                    ID_SHARE_ADD => {
                        if let Some(p) = win::pick_folder("Choose a folder to share on Soulseek") {
                            ST.with(|st| {
                                if let Some(s) = st.borrow_mut().as_mut() {
                                    if !s.folders.iter().any(|f| f.eq_ignore_ascii_case(&p)) {
                                        list_add(s.share_list, &p);
                                        s.folders.push(p);
                                    }
                                }
                            });
                        }
                    }
                    ID_SHARE_REMOVE => ST.with(|st| {
                        if let Some(s) = st.borrow_mut().as_mut() {
                            let r = SendMessageW(s.share_list, LB_GETCURSEL, 0, 0);
                            if r >= 0 && (r as usize) < s.folders.len() {
                                s.folders.remove(r as usize);
                                SendMessageW(s.share_list, LB_DELETESTRING, r as usize, 0);
                            }
                        }
                    }),
                    ID_RESCAN => rescan(),
                    _ => {}
                },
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
