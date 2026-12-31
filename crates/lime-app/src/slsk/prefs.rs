//! Soulseek Preferences, redesigned from the Win32 build's two-tab dialog
//! into pages:
//!
//! * Account: the agreement (Turn Off), username, password, Remember me,
//!   Connect at startup, Forget Saved Password, the listen port and UPnP.
//! * Downloads: the downloads and incomplete folders, the watch folder,
//!   how Import adds downloads, album covers, the checks on finished
//!   downloads and the wishlist.
//! * Sharing (off by default): folders, exclusions, slots, speed limit,
//!   per-user queue, ban list, rescan with the share count.

use super::config::{self, CoverMode, SlskSettings};
use crate::dlg::widgets::split;
use crate::dlg::{self, Col, Dialog, ListState, Ui};
use crate::edit::TextEdit;
use lime_ops::import::Mode;
use lime_ui::{dt, Rect};
use std::path::PathBuf;
use std::sync::Mutex;

const MODES: [Mode; 3] = [Mode::InPlace, Mode::Copy, Mode::Move];
const PAGES: [&str; 3] = ["Account", "Downloads", "Sharing"];

const W: f32 = 680.0;
const H: f32 = 470.0;
const PX: f32 = 190.0;
const PW: f32 = W - PX - 22.0;
const LW: f32 = 112.0;

/// A share rescan finished: (folders, files).
static RESCANNED: Mutex<Option<(usize, usize)>> = Mutex::new(None);

pub struct Prefs {
    page: usize,
    user: TextEdit,
    pass: TextEdit,
    saved_pw: bool,
    remember: bool,
    auto: bool,
    port: TextEdit,
    upnp: bool,
    dl: TextEdit,
    inc: TextEdit,
    watch: Option<String>,
    watch_added: bool,
    mode: usize,
    cover: usize,
    check_files: bool,
    verify_flac: bool,
    wishlist: bool,
    wish_size: usize,
    share_on: bool,
    folders: Vec<String>,
    folder_list: ListState,
    exclude: TextEdit,
    slots: TextEdit,
    speed: TextEdit,
    per_user: TextEdit,
    banned: TextEdit,
    count: String,
}

fn csv(v: &[String]) -> String {
    v.join(", ")
}

fn parse_csv(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

fn count_text(c: Option<(usize, usize)>, on: bool) -> String {
    match (c, on) {
        (_, false) => "Not sharing.".into(),
        (Some((d, f)), true) => format!("Shared: {f} files in {d} folders"),
        (None, true) => "Shared: not scanned yet".into(),
    }
}

/// Open the dialog (on the Sharing page with `sharing`).
pub fn open(sharing: bool) {
    let cfg = super::with(|s| s.cfg.clone()).unwrap_or_default();
    let sh = &cfg.share;
    let watch = super::watch_folder_list().into_iter().next();
    let d = Prefs {
        page: if sharing { 2 } else { 0 },
        user: TextEdit::new(&cfg.username),
        pass: TextEdit::default(),
        saved_pw: cfg.password_dpapi.is_some(),
        remember: cfg.remember,
        auto: cfg.auto_connect,
        port: TextEdit::new(&cfg.listen_port.to_string()),
        upnp: cfg.upnp,
        dl: TextEdit::new(&cfg.download_dir().to_string_lossy()),
        inc: TextEdit::new(&cfg.incomplete_dir().to_string_lossy()),
        watch,
        watch_added: false,
        mode: MODES.iter().position(|m| m.as_str() == cfg.import_mode).unwrap_or(1),
        cover: CoverMode::ALL.iter().position(|m| *m == cfg.cover_mode()).unwrap_or(0),
        check_files: cfg.check_files,
        verify_flac: cfg.verify_flac,
        wishlist: cfg.wishlist_missing,
        wish_size: config::WISHLIST_SIZES.iter().position(|&n| n == cfg.wishlist_albums).unwrap_or(2),
        share_on: sh.enabled,
        folders: sh.folders.clone(),
        folder_list: ListState::default(),
        exclude: TextEdit::new(&csv(&sh.exclude)),
        slots: TextEdit::new(&sh.upload_slots.to_string()),
        speed: TextEdit::new(&sh.speed_limit_kib.to_string()),
        per_user: TextEdit::new(&sh.max_queued_per_user.to_string()),
        banned: TextEdit::new(&csv(&sh.banned)),
        count: count_text(super::with(|s| s.share_counts).flatten(), sh.enabled),
    };
    dlg::open("slsk-prefs", d, true);
}

/// Client event: the share index was rebuilt.
pub fn on_rescanned(dirs: usize, files: usize) {
    *RESCANNED.lock().unwrap_or_else(|e| e.into_inner()) = Some((dirs, files));
}

impl Prefs {
    fn share(&self) -> config::SharePrefs {
        let num = |t: &TextEdit, d: u32| t.text.trim().parse::<u32>().unwrap_or(d);
        let d = config::SharePrefs::default();
        config::SharePrefs {
            enabled: self.share_on,
            folders: self.folders.clone(),
            exclude: parse_csv(&self.exclude.text),
            upload_slots: num(&self.slots, d.upload_slots).clamp(1, 50),
            speed_limit_kib: num(&self.speed, 0),
            max_queued_per_user: num(&self.per_user, d.max_queued_per_user).max(1),
            banned: parse_csv(&self.banned.text),
        }
    }

    fn rescan(&mut self) {
        self.count = "Scanning\u{2026}".into();
        let cfg = lime_slsk::ShareConfig { enabled: true, ..self.share().to_config() };
        std::thread::spawn(move || {
            let r = lime_slsk::share::ShareIndex::scan(&cfg).map(|i| (i.dir_count(), i.file_count())).unwrap_or((0, 0));
            *RESCANNED.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        });
    }

    fn save(&self) -> bool {
        let old = super::with(|s| s.cfg.clone()).unwrap_or_default();
        let mut new: SlskSettings = old.clone();
        let Some(port) = self.port.text.trim().parse::<u16>().ok().filter(|p| *p >= 1024) else {
            crate::ui::message("The listen port must be a number from 1024 to 65535.");
            return false;
        };
        new.username = self.user.text.trim().to_string();
        new.remember = self.remember;
        new.auto_connect = self.auto;
        new.listen_port = port;
        new.upnp = self.upnp;
        let dl = self.dl.text.trim().to_string();
        new.download_dir = (!dl.is_empty() && PathBuf::from(&dl) != config::default_download_dir()).then_some(dl);
        let inc = self.inc.text.trim().to_string();
        new.incomplete_dir = (!inc.is_empty() && PathBuf::from(&inc) != old.incomplete_dir_default()).then_some(inc);
        new.import_mode = MODES[self.mode.min(2)].as_str().into();
        new.cover_mode = Some(CoverMode::ALL[self.cover.min(2)]);
        new.check_files = self.check_files;
        new.verify_flac = self.verify_flac;
        new.wishlist_missing = self.wishlist;
        new.wishlist_albums = config::WISHLIST_SIZES[self.wish_size.min(config::WISHLIST_SIZES.len() - 1)];
        new.share = self.share();
        if new.share.enabled && new.share.folders.is_empty() {
            crate::ui::message("Add at least one folder to share, or turn sharing off.");
            return false;
        }
        if !new.remember {
            if new.password_dpapi.is_some() {
                config::forget_stored();
            }
            new.password_dpapi = None;
        }
        super::with(|s| s.cfg = new.clone());
        if !self.pass.text.is_empty() {
            // New password: kept for this session; stored when remembered.
            super::login_saved_only(self.pass.text.clone(), new.remember);
        } else if new.remember && old.password_dpapi.is_none() {
            super::remember_session_password();
        }
        super::apply_prefs(&old);
        true
    }

    fn account(&mut self, u: &mut Ui) {
        let mut c = Col::new(PX, 14.0, PW);
        u.section(c.row(20.0), "Account");
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Username");
        u.edit((b.0, b.1, 220.0, b.3), &mut self.user);
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Password");
        let cue = if self.saved_pw { "(saved, unchanged)" } else { "" };
        u.edit_password((b.0, b.1, 220.0, b.3), &mut self.pass, cue);
        let r = c.row_in(LW + 8.0, 22.0);
        u.check(r, "Remember me", &mut self.remember);
        let r = c.row_in(LW + 8.0, 22.0);
        u.check(r, "Connect when Lime starts", &mut self.auto);
        let r = c.row_in(LW + 8.0, 26.0);
        u.set_enabled(self.saved_pw);
        if u.button((r.0, r.1, 180.0, 26.0), "Forget Saved Password") {
            super::forget_password();
            self.saved_pw = false;
            u.changed();
        }
        u.set_enabled(true);
        c.space(8.0);
        u.section(c.row(20.0), "Network");
        let (a, b) = split(c.row(26.0), LW, 8.0);
        u.label(a, "Listen port");
        let (p, rest) = split(b, 70.0, 14.0);
        u.edit(p, &mut self.port);
        u.check(rest, "Open the port on the router with UPnP", &mut self.upnp);
        c.space(8.0);
        u.section(c.row(20.0), "Agreement");
        let cfg = super::with(|s| s.cfg.clone()).unwrap_or_default();
        let agreed = match (cfg.unlocked(), cfg.terms_accepted_at) {
            (true, Some(t)) => format!("Enabled. Agreement version {} accepted on {}.", cfg.terms_version, config::fmt_date(t)),
            _ => "Not enabled. Open Soulseek in the sidebar to read and accept the agreement.".into(),
        };
        let row = c.row(34.0);
        let (a, b) = crate::dlg::widgets::split_right(row, 150.0, 10.0);
        u.wrap(a, &agreed);
        if u.button((b.0, b.1 + 4.0, b.2, 26.0), if cfg.unlocked() { "Turn Off Soulseek\u{2026}" } else { "Open Soulseek" }) {
            if super::unlocked() {
                if crate::ui::confirm("Turn off Soulseek?\n\nLime disconnects, stops sharing and locks the Soulseek screen until you accept the agreement again. Your downloads stay where they are.") {
                    u.close();
                    super::revoke_terms();
                }
            } else {
                u.close();
                crate::app::set_source(crate::app::Source::Soulseek);
            }
        }
    }

    fn downloads(&mut self, u: &mut Ui) {
        let mut c = Col::new(PX, 14.0, PW);
        u.section(c.row(20.0), "Folders");
        for (label, which) in [("Downloads", 0), ("Incomplete", 1)] {
            let (a, b) = split(c.row(26.0), LW, 8.0);
            u.label(a, label);
            let (e, btn) = crate::dlg::widgets::split_right(b, 88.0, 8.0);
            let te = if which == 0 { &mut self.dl } else { &mut self.inc };
            u.edit(e, te);
            if u.button(btn, "Choose\u{2026}") {
                let title = if which == 0 { "Choose the folder for finished Soulseek downloads" } else { "Choose the folder for incomplete downloads" };
                if let Some(p) = lime_ui::sys::pick_folder(dlg::top(), title) {
                    let te = if which == 0 { &mut self.dl } else { &mut self.inc };
                    te.set_text(&p.to_string_lossy());
                    u.changed();
                }
            }
        }
        let row = c.row(34.0);
        let (a, b) = crate::dlg::widgets::split_right(row, 170.0, 10.0);
        match self.watch.clone() {
            Some(wf) => {
                u.wrap(a, &format!("Watch folder: {wf}. Downloads sent there are imported automatically."));
                if u.button((b.0, b.1 + 4.0, b.2, 26.0), "Send Downloads There") {
                    self.dl.set_text(&wf);
                    u.changed();
                }
            }
            None => {
                u.wrap(a, "Make the downloads folder a watch folder to import finished downloads automatically.");
                u.set_enabled(!self.watch_added);
                if u.button((b.0, b.1 + 4.0, b.2, 26.0), "Add as Watch Folder") {
                    let dir = PathBuf::from(self.dl.text.trim());
                    match super::add_download_dir_as_watch(&dir) {
                        Ok(()) => {
                            self.watch_added = true;
                            crate::ui::message(&format!("{} is now a watch folder.\n\nFinished Soulseek downloads there are imported automatically.", dir.display()));
                        }
                        Err(e) => crate::ui::message(&e),
                    }
                }
                u.set_enabled(true);
            }
        }
        c.space(6.0);
        u.section(c.row(20.0), "Import");
        let (a, b) = split(c.row(26.0), LW + 60.0, 8.0);
        u.label(a, "Import adds downloads by");
        let labels: Vec<&str> = MODES.iter().map(|m| m.label()).collect();
        u.combo(b, &labels, &mut self.mode);
        let (a, b) = split(c.row(26.0), LW + 60.0, 8.0);
        u.label(a, "Album covers");
        let labels: Vec<&str> = CoverMode::ALL.iter().map(|m| m.label()).collect();
        u.combo(b, &labels, &mut self.cover);
        c.space(6.0);
        u.section(c.row(20.0), "Checks");
        u.check(c.row(22.0), "Check downloaded files match my filters", &mut self.check_files);
        u.check(c.row(22.0), "Verify FLAC checksums", &mut self.verify_flac);
        let (a, b) = crate::dlg::widgets::split_right(c.row(26.0), 150.0, 8.0);
        u.check(a, "Keep looking for albums with missing songs", &mut self.wishlist);
        u.set_enabled(self.wishlist);
        let sizes: Vec<String> = config::WISHLIST_SIZES.iter().map(|&n| if n == 0 { "All albums".to_string() } else { format!("Up to {n} albums") }).collect();
        let sizes: Vec<&str> = sizes.iter().map(String::as_str).collect();
        u.combo(b, &sizes, &mut self.wish_size);
        u.set_enabled(true);
    }

    fn sharing(&mut self, u: &mut Ui) {
        let mut c = Col::new(PX, 14.0, PW);
        u.section(c.row(20.0), "Sharing");
        u.check(c.row(22.0), "Share these folders with other Soulseek users", &mut self.share_on);
        u.hint(c.row_in(24.0, 30.0), "Off by default. Only the folders listed here are shared, and only while you are connected.");
        u.set_enabled(self.share_on);
        let row = c.row(96.0);
        let (l, btns) = crate::dlg::widgets::split_right(row, 96.0, 8.0);
        let folders = self.folders.clone();
        let sk = u.sk;
        let font = crate::skin::font(crate::skin::Font::Normal);
        u.list(l, folders.len(), 22.0, &mut self.folder_list, |c, rr, i, _| {
            let k = lime_ui::px(1.0).max(1);
            let mut t = Rect::new(rr.left + 6 * k, rr.top, rr.right - 6 * k, rr.bottom);
            c.text(&folders[i], &mut t, sk.field_text, font, dt::VCENTER | dt::SINGLELINE | dt::PATH_ELLIPSIS | dt::NOPREFIX);
        });
        if u.button((btns.0, btns.1, btns.2, 26.0), "Add\u{2026}") {
            if let Some(p) = lime_ui::sys::pick_folder(dlg::top(), "Choose a folder to share on Soulseek") {
                let p = p.to_string_lossy().into_owned();
                if !self.folders.iter().any(|f| f == &p) {
                    self.folders.push(p);
                }
                u.changed();
            }
        }
        u.set_enabled(self.share_on && self.folder_list.sel.is_some());
        if u.button((btns.0, btns.1 + 32.0, btns.2, 26.0), "Remove") {
            if let Some(i) = self.folder_list.sel.filter(|&i| i < self.folders.len()) {
                self.folders.remove(i);
                self.folder_list.sel = None;
                u.changed();
            }
        }
        u.set_enabled(self.share_on);
        u.label(c.row(18.0), "Leave out (names or patterns with * and ?, separated by commas)");
        u.edit(c.row(26.0), &mut self.exclude);
        let (a, b) = split(c.row(26.0), 150.0, 8.0);
        u.label(a, "Upload slots");
        let (e, rest) = split(b, 60.0, 20.0);
        u.edit(e, &mut self.slots);
        let (l2, e2) = split(rest, 170.0, 8.0);
        u.label(l2, "Speed limit (KiB/s, 0 = none)");
        u.edit((e2.0, e2.1, 60.0, e2.3), &mut self.speed);
        let (a, b) = split(c.row(26.0), 150.0, 8.0);
        u.label(a, "Files queued per user");
        u.edit((b.0, b.1, 60.0, b.3), &mut self.per_user);
        u.label(c.row(18.0), "Banned users (separated by commas)");
        u.edit(c.row(26.0), &mut self.banned);
        c.space(4.0);
        let row = c.row(26.0);
        if u.button((row.0, row.1, 110.0, 26.0), "Rescan Now") {
            self.rescan();
            u.changed();
        }
        u.set_enabled(true);
        let count = if self.share_on { self.count.clone() } else { count_text(None, false) };
        u.label((row.0 + 122.0, row.1, row.2 - 122.0, 26.0), &count);
    }
}

impl Dialog for Prefs {
    fn title(&self) -> String {
        "Soulseek Preferences".into()
    }

    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn tick_ms(&self) -> u32 {
        250
    }

    fn tick(&mut self) -> bool {
        match RESCANNED.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(r) => {
                self.count = count_text(Some(r), true);
                true
            }
            None => false,
        }
    }

    fn ui(&mut self, u: &mut Ui) {
        u.paint((0.0, 0.0, 172.0, H), |c, r| {
            let sk = crate::skin::cur();
            c.fill(&r, crate::skin::mix(sk.dialog_bg, 0, 0.22));
        });
        u.nav((10.0, 12.0, 152.0, 0.0), &PAGES, 30.0, &mut self.page);
        match self.page {
            0 => self.account(u),
            1 => self.downloads(u),
            _ => self.sharing(u),
        }
        let by = H - 44.0;
        if u.default_button((W - 202.0, by, 88.0, 28.0), "OK") && self.save() {
            u.close();
        }
        if u.button((W - 106.0, by, 88.0, 28.0), "Cancel") {
            u.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_fields_parse_and_clamp() {
        assert_eq!(parse_csv(" a, b ,,c "), vec!["a", "b", "c"]);
        assert_eq!(csv(&["x".into(), "y".into()]), "x, y");
        assert_eq!(count_text(Some((2, 30)), true), "Shared: 30 files in 2 folders");
        assert_eq!(count_text(Some((2, 30)), false), "Not sharing.");
    }
}
