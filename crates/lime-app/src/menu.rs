//! Lime's menus, defined once ([`model`]): on macOS they become the menu
//! bar (muda), elsewhere the menu row in Lime's caption opens them as
//! Lime's own popup menus ([`row_titles`], [`popup_items`]). Commands are
//! ids handled by [`command`]; shortcuts come from the same model (macOS:
//! the menu bar handles them; elsewhere [`shortcut`]).
//!
//! The menu bar sees ⌘-shortcuts before the window does, so Cut / Copy /
//! Paste / Select All are Lime's own commands acting on the focused panel
//! (Lime's text fields are not Cocoa controls: the system's edit actions
//! would not reach them).

use crate::app;
use crate::skin;
use crate::ui;
use lime_ui::{vk, Mods};

const ORDERS: [&str; 5] = ["In Order", "Repeat All", "Repeat One", "Random", "Shuffle"];

/// A key of a shortcut.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    /// A letter or digit (upper case).
    Ch(char),
    Comma,
    Left,
    Right,
    Up,
    Down,
}

/// A shortcut: Cmd (Ctrl off macOS) plus optional Shift / Option (Alt).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Accel {
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

const fn cmd(key: Key) -> Option<Accel> {
    Some(Accel { shift: false, alt: false, key })
}

const fn cmd_shift(key: Key) -> Option<Accel> {
    Some(Accel { shift: true, alt: false, key })
}

const fn cmd_alt(key: Key) -> Option<Accel> {
    Some(Accel { shift: false, alt: true, key })
}

impl Accel {
    /// "⇧⌘N" on macOS, "Ctrl+Shift+N" elsewhere.
    pub fn text(&self) -> String {
        let key = match self.key {
            Key::Ch(c) => c.to_string(),
            Key::Comma => ",".into(),
            Key::Left => "\u{2190}".into(),
            Key::Right => "\u{2192}".into(),
            Key::Up => "\u{2191}".into(),
            Key::Down => "\u{2193}".into(),
        };
        if cfg!(target_os = "macos") {
            format!("{}{}\u{2318}{key}", if self.alt { "\u{2325}" } else { "" }, if self.shift { "\u{21E7}" } else { "" })
        } else {
            format!("Ctrl+{}{}{key}", if self.shift { "Shift+" } else { "" }, if self.alt { "Alt+" } else { "" })
        }
    }

    /// The virtual key code of the key.
    fn vk(&self) -> u16 {
        match self.key {
            Key::Ch(c) => c as u16,
            Key::Comma => vk::OEM_COMMA,
            Key::Left => vk::LEFT,
            Key::Right => vk::RIGHT,
            Key::Up => vk::UP,
            Key::Down => vk::DOWN,
        }
    }

    fn matches(&self, k: u16, m: Mods) -> bool {
        m.cmd && m.shift == self.shift && m.alt == self.alt && k == self.vk()
    }
}

/// macOS system items (nothing elsewhere).
#[derive(Clone, Copy, Debug)]
pub enum Mac {
    Services,
    Hide,
    HideOthers,
    ShowAll,
    Fullscreen,
    Minimize,
    Zoom,
    BringAllToFront,
}

/// A menu entry.
#[derive(Clone, Debug)]
pub enum E {
    Item { id: String, label: String, accel: Option<Accel> },
    /// A check mark item (`radio`: one of a group).
    Check { id: String, label: String, on: bool, radio: bool, accel: Option<Accel> },
    Sep,
    Sub { label: String, items: Vec<E> },
    Mac(Mac),
}

fn it(id: &str, label: &str, accel: Option<Accel>) -> E {
    E::Item { id: id.into(), label: label.into(), accel }
}

fn check(id: &str, label: &str, on: bool, accel: Option<Accel>) -> E {
    E::Check { id: id.into(), label: label.into(), on, radio: false, accel }
}

fn radio(id: &str, label: &str, on: bool) -> E {
    E::Check { id: id.into(), label: label.into(), on, radio: true, accel: None }
}

fn sub(label: &str, items: Vec<E>) -> E {
    E::Sub { label: label.into(), items }
}

thread_local! {
    /// Output device names (listed once: the menu bar is built once).
    static DEVICES: std::cell::OnceCell<Vec<String>> = const { std::cell::OnceCell::new() };
}

/// The menus with their current check marks: (title, entries).
pub fn model() -> Vec<(&'static str, Vec<E>)> {
    let mac = cfg!(target_os = "macos");
    let s = app::settings();
    let mut menus = Vec::new();
    if mac {
        menus.push((
            "Lime",
            vec![
                it("about", "About Lime", None),
                E::Sep,
                it("settings", "Settings\u{2026}", cmd(Key::Comma)),
                E::Sep,
                E::Mac(Mac::Services),
                E::Sep,
                E::Mac(Mac::Hide),
                E::Mac(Mac::HideOthers),
                E::Mac(Mac::ShowAll),
                E::Sep,
                it("quit", "Quit Lime", cmd(Key::Ch('Q'))),
            ],
        ));
    }
    let mut file = vec![
        it("new_playlist", "New Playlist", cmd(Key::Ch('N'))),
        it("new_playlist_sel", "New Playlist from Selection", cmd_shift(Key::Ch('N'))),
        it("new_smart", "New Smart Playlist\u{2026}", cmd_alt(Key::Ch('N'))),
        it("new_folder", "New Playlist Folder", None),
        E::Sep,
        it("add_folder", "Add Folder to Library\u{2026}", cmd(Key::Ch('O'))),
        it("rescan", "Update Library", None),
        it("sync", "Sync iPod or Folder\u{2026}", None),
        E::Sep,
        it("info", "Get Info", cmd(Key::Ch('I'))),
        E::Sep,
        it("close", "Close Window", cmd(Key::Ch('W'))),
    ];
    if !mac {
        file.push(it("quit", "Quit", cmd(Key::Ch('Q'))));
    }
    menus.push(("File", file));
    let mut edit = vec![
        it("cut", "Cut", cmd(Key::Ch('X'))),
        it("copy", "Copy", cmd(Key::Ch('C'))),
        it("paste", "Paste", cmd(Key::Ch('V'))),
        it("select_all", "Select All", cmd(Key::Ch('A'))),
        E::Sep,
        it("find", "Find", cmd(Key::Ch('F'))),
    ];
    if !mac {
        edit.push(E::Sep);
        edit.push(it("settings", "Settings\u{2026}", cmd(Key::Comma)));
    }
    menus.push(("Edit", edit));
    let cur = skin::cur().kind;
    let skins: Vec<E> = skin::Kind::ALL.iter().map(|k| radio(&format!("skin:{}", k.name()), k.title(), *k == cur)).collect();
    let mut view = vec![
        radio("view_songs", "as Songs", !s.grid),
        radio("view_grid", "as Album Grid", s.grid),
        E::Sep,
        check("flow", "Album Flow", s.coverflow, None),
        check("art_panel", "Show Artwork", s.art_panel, None),
        check("mini", "Mini Player", crate::mini::shown(), cmd(Key::Ch('M'))),
        E::Sep,
        sub("Skin", skins),
    ];
    if mac {
        view.push(E::Sep);
        view.push(E::Mac(Mac::Fullscreen));
    }
    menus.push(("View", view));
    let cur_order = app::order_index(app::order()) as usize;
    let orders: Vec<E> = ORDERS.iter().enumerate().map(|(i, t)| radio(&format!("order:{i}"), t, i == cur_order)).collect();
    let cur_dev = app::current_device();
    let names = DEVICES.with(|d| d.get_or_init(|| lime_audio::output_devices().into_iter().take(32).map(|d| d.name).collect()).clone());
    let mut devices = vec![radio("device:", "System Default", cur_dev.is_none())];
    if !names.is_empty() {
        devices.push(E::Sep);
    }
    for n in names {
        let on = cur_dev.as_deref() == Some(n.as_str());
        devices.push(radio(&format!("device:{n}"), &n, on));
    }
    menus.push((
        "Controls",
        vec![
            it("play_pause", "Play / Pause", None),
            it("stop", "Stop", None),
            it("next", "Next", cmd(Key::Right)),
            it("prev", "Previous", cmd(Key::Left)),
            E::Sep,
            it("vol_up", "Increase Volume", cmd(Key::Up)),
            it("vol_down", "Decrease Volume", cmd(Key::Down)),
            E::Sep,
            sub("Order", orders),
            check("sac", "Stop After Current", app::stop_after_current(), None),
            E::Sep,
            sub("Output Device", devices),
            E::Sep,
            it("eq", "Equalizer\u{2026}", cmd_alt(Key::Ch('E'))),
        ],
    ));
    menus.push((
        "Library",
        vec![
            it("missing", "Find Missing Tracks", None),
            E::Sep,
            it("watch_folders", "Watch Folders\u{2026}", None),
            it("review_import", "Review Import Tags\u{2026}", None),
            it("undo_import", "Undo Last Import\u{2026}", None),
            E::Sep,
            it("soulseek", "Soulseek", None),
            it("slsk_prefs", "Soulseek Preferences\u{2026}", None),
        ],
    ));
    if mac {
        menus.push(("Window", vec![E::Mac(Mac::Minimize), E::Mac(Mac::Zoom), E::Sep, E::Mac(Mac::BringAllToFront)]));
    }
    let mut help = vec![it("website", "Lime Website", None), it("licenses", "Licenses", None)];
    if !mac {
        help.push(E::Sep);
        help.push(it("about", "About Lime", None));
    }
    menus.push(("Help", help));
    menus
}

/// A shortcut from the model (not macOS, where the menu bar has them).
pub fn shortcut(k: u16, m: Mods) -> bool {
    fn find(items: &[E], k: u16, m: Mods) -> Option<String> {
        items.iter().find_map(|e| match e {
            E::Item { id, accel: Some(a), .. } | E::Check { id, accel: Some(a), .. } if a.matches(k, m) => Some(id.clone()),
            E::Sub { items, .. } => find(items, k, m),
            _ => None,
        })
    }
    if !m.cmd {
        return false;
    }
    let Some(id) = model().iter().find_map(|(_, items)| find(items, k, m)) else { return false };
    command(&id);
    true
}

// --------------------------------------------------- the menu row ---

/// Titles of the in-window menu row (not macOS).
pub fn row_titles() -> Vec<&'static str> {
    model().into_iter().map(|(t, _)| t).collect()
}

/// Menu `title` as popup items.
pub fn popup_items(title: &str) -> Vec<crate::popup::Item> {
    use crate::popup::Item;
    fn conv(items: &[E]) -> Vec<Item> {
        items
            .iter()
            .filter_map(|e| {
                Some(match e {
                    E::Item { id, label, accel } => {
                        let id = id.clone();
                        Item::new(label.clone(), move || command(&id)).accel(accel.map(|a| a.text()).unwrap_or_default())
                    }
                    E::Check { id, label, on, radio, accel } => {
                        let id = id.clone();
                        let i = Item::new(label.clone(), move || command(&id)).accel(accel.map(|a| a.text()).unwrap_or_default());
                        if *radio {
                            i.radio(*on)
                        } else {
                            i.checked(*on)
                        }
                    }
                    E::Sep => Item::sep(),
                    E::Sub { label, items } => Item::sub(label.clone(), conv(items)),
                    E::Mac(_) => return None,
                })
            })
            .fold(Vec::new(), |mut v: Vec<Item>, i| {
                // No separator first, last or twice (macOS items dropped).
                if !(i.sep && v.last().is_none_or(|l| l.sep)) {
                    v.push(i);
                }
                v
            })
            .into_iter()
            .rev()
            .skip_while(|i| i.sep)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }
    model().iter().find(|(t, _)| *t == title).map(|(_, items)| conv(items)).unwrap_or_default()
}

// --------------------------------------------------------- commands ---

/// Run a menu command.
pub fn command(id: &str) {
    // A modal dialog is up: only editing, closing it and quitting.
    if crate::dlg::modal_open() && !matches!(id, "cut" | "copy" | "paste" | "select_all" | "close" | "quit") {
        return;
    }
    match id {
        "close" if crate::dlg::cancel_top() => {}
        "quit" => {
            crate::dlg::close_all();
            ui::request_close();
        }
        "eq" => crate::dlg::eq::open(),
        "settings" => crate::dlg::prefs::open(),
        "info" => crate::dlg::info::open_selection(),
        "sync" => crate::dlg::sync::choose(),
        "missing" => {
            app::set_source(app::Source::Missing);
            crate::missing_view::check(false);
        }
        "watch_folders" => crate::dlg::prefs::open_at(3),
        "review_import" => {
            let b = app::with(|a| a.db.import_batches(50).unwrap_or_default().into_iter().find(|b| b.review.is_some() && !b.undone)).flatten();
            match b {
                Some(b) => crate::dlg::review::open(b.id),
                None => ui::message("No import has tag changes waiting for review."),
            }
        }
        "undo_import" => crate::importer::undo_last(),
        "soulseek" => app::set_source(app::Source::Soulseek),
        "slsk_prefs" => crate::slsk::open_prefs(),
        "about" => crate::dlg::about::open(),
        "licenses" => crate::dlg::about::open_licenses(),
        "close" if crate::mini::shown() => crate::mini::toggle(),
        "close" => ui::request_close(),
        "mini" | "mini_main" => crate::mini::toggle(),
        "mini_top" => crate::mini::set_topmost(!crate::mini::prefs().0),
        "mini_spectrum" => crate::mini::set_scope(false),
        "mini_scope" => crate::mini::set_scope(true),
        "mini_exit" => {
            crate::mini::toggle();
            ui::request_close();
        }
        "add_folder" => ui::add_folder(),
        "new_playlist" => crate::sidebar::new_playlist(),
        "new_playlist_sel" => crate::sidebar::new_playlist_from_ids(&app::selected_ids()),
        "new_folder" => crate::sidebar::new_folder(),
        "new_smart" => crate::sidebar::new_smart_playlist(),
        "rescan" => app::start_scan(),
        "cut" => ui::edit_command(ui::Edit::Cut),
        "copy" => ui::edit_command(ui::Edit::Copy),
        "paste" => ui::edit_command(ui::Edit::Paste),
        "select_all" => ui::edit_command(ui::Edit::SelectAll),
        "find" => ui::focus_search(),
        "play_pause" => app::play_pause(),
        "stop" => app::stop(),
        "next" => app::next(),
        "prev" => app::prev(),
        "vol_up" => ui::nudge_volume(0.05),
        "vol_down" => ui::nudge_volume(-0.05),
        "art_panel" => ui::toggle_art_panel(),
        "flow" => ui::toggle_flow(),
        "view_songs" => ui::set_grid(false),
        "view_grid" => ui::set_grid(true),
        "sac" => {
            app::toggle_stop_after_current();
        }
        "website" => crate::open_url(env!("CARGO_PKG_HOMEPAGE")),
        _ => {
            if let Some(name) = id.strip_prefix("skin:") {
                if let Some(k) = skin::Kind::parse(name) {
                    ui::set_skin(k);
                }
            } else if let Some(i) = id.strip_prefix("order:").and_then(|i| i.parse::<u8>().ok()) {
                app::set_order(app::order_from_index(i));
            } else if let Some(name) = id.strip_prefix("device:") {
                let name = (!name.is_empty()).then(|| name.to_string());
                if let Err(e) = app::select_device(name) {
                    lime_ui::sys::message_box(None, &e, true);
                }
            }
        }
    }
    refresh_checks();
    ui::now_playing_changed();
}

// ------------------------------------------------------- macOS bar ---

#[cfg(target_os = "macos")]
mod bar {
    use super::{Accel, Key, Mac, E};
    use crate::ui::Msg;
    use muda::accelerator::{Accelerator, Code, Modifiers};
    use muda::{CheckMenuItem, ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    struct Bar {
        /// Keeps the menu bar alive.
        _bar: Menu,
        checks: HashMap<String, CheckMenuItem>,
    }

    thread_local! {
        static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    }

    const LETTERS: [Code; 26] = [
        Code::KeyA, Code::KeyB, Code::KeyC, Code::KeyD, Code::KeyE, Code::KeyF, Code::KeyG, Code::KeyH, Code::KeyI, Code::KeyJ, Code::KeyK, Code::KeyL, Code::KeyM,
        Code::KeyN, Code::KeyO, Code::KeyP, Code::KeyQ, Code::KeyR, Code::KeyS, Code::KeyT, Code::KeyU, Code::KeyV, Code::KeyW, Code::KeyX, Code::KeyY, Code::KeyZ,
    ];
    const DIGITS: [Code; 10] = [Code::Digit0, Code::Digit1, Code::Digit2, Code::Digit3, Code::Digit4, Code::Digit5, Code::Digit6, Code::Digit7, Code::Digit8, Code::Digit9];

    fn accel(a: Option<Accel>) -> Option<Accelerator> {
        let a = a?;
        let code = match a.key {
            Key::Ch(c @ 'A'..='Z') => LETTERS[(c as u8 - b'A') as usize],
            Key::Ch(c @ '0'..='9') => DIGITS[(c as u8 - b'0') as usize],
            Key::Ch(_) => return None,
            Key::Comma => Code::Comma,
            Key::Left => Code::ArrowLeft,
            Key::Right => Code::ArrowRight,
            Key::Up => Code::ArrowUp,
            Key::Down => Code::ArrowDown,
        };
        let mut m = Modifiers::META;
        if a.shift {
            m |= Modifiers::SHIFT;
        }
        if a.alt {
            m |= Modifiers::ALT;
        }
        Some(Accelerator::new(m, code))
    }

    fn fill(menu: &Submenu, items: &[E], checks: &mut HashMap<String, CheckMenuItem>) {
        for e in items {
            let _ = match e {
                E::Item { id, label, accel: a } => menu.append(&MenuItem::with_id(id.as_str(), label, true, accel(*a))),
                E::Check { id, label, on, accel: a, .. } => {
                    let c = CheckMenuItem::with_id(id.as_str(), label, true, *on, accel(*a));
                    let r = menu.append(&c);
                    checks.insert(id.clone(), c);
                    r
                }
                E::Sep => menu.append(&PredefinedMenuItem::separator()),
                E::Sub { label, items } => {
                    let s = Submenu::new(label, true);
                    fill(&s, items, checks);
                    menu.append(&s)
                }
                E::Mac(m) => menu.append(&match m {
                    Mac::Services => PredefinedMenuItem::services(None),
                    Mac::Hide => PredefinedMenuItem::hide(Some("Hide Lime")),
                    Mac::HideOthers => PredefinedMenuItem::hide_others(None),
                    Mac::ShowAll => PredefinedMenuItem::show_all(None),
                    Mac::Fullscreen => PredefinedMenuItem::fullscreen(Some("Enter Full Screen")),
                    Mac::Minimize => PredefinedMenuItem::minimize(None),
                    Mac::Zoom => PredefinedMenuItem::maximize(Some("Zoom")),
                    Mac::BringAllToFront => PredefinedMenuItem::bring_all_to_front(None),
                }),
            };
        }
    }

    /// Build the menu bar and route its commands to the UI thread.
    pub fn install() {
        let bar = Menu::new();
        let mut checks = HashMap::new();
        let mut window = None;
        let mut help = None;
        for (title, items) in super::model() {
            let s = Submenu::new(title, true);
            fill(&s, &items, &mut checks);
            let _ = bar.append(&s);
            match title {
                "Window" => window = Some(s),
                "Help" => help = Some(s),
                _ => {}
            }
        }
        bar.init_for_nsapp();
        if let Some(w) = window {
            w.set_as_windows_menu_for_nsapp();
        }
        if let Some(h) = help {
            h.set_as_help_menu_for_nsapp();
        }
        // Menu commands arrive on AppKit's side; hand them to the UI thread.
        if let Some(proxy) = lime_ui::proxy() {
            let proxy = Mutex::new(proxy);
            MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
                if let Ok(p) = proxy.lock() {
                    p.post(Box::new(Msg::Menu(e.id().0.clone())));
                }
            })));
        }
        BAR.with(|b| *b.borrow_mut() = Some(Bar { _bar: bar, checks }));
    }

    /// Tick the check marks to match the current state.
    pub fn refresh_checks() {
        fn walk(items: &[E], f: &mut impl FnMut(&str, bool)) {
            for e in items {
                match e {
                    E::Check { id, on, .. } => f(id, *on),
                    E::Sub { items, .. } => walk(items, f),
                    _ => {}
                }
            }
        }
        BAR.with(|b| {
            let b = b.borrow();
            let Some(b) = b.as_ref() else { return };
            for (_, items) in super::model() {
                walk(&items, &mut |id, on| {
                    if let Some(c) = b.checks.get(id) {
                        c.set_checked(on);
                    }
                });
            }
        });
    }

    /// The mini player's right-click menu at (x, y) (window pixels), native.
    pub fn mini_context_menu(win: lime_ui::WinId, x: i32, y: i32) {
        let Some(view) = lime_ui::ns_view(win) else { return };
        let (top, scope) = crate::mini::prefs();
        let item = |id: &str, t: &str, a: Option<Accelerator>| MenuItem::with_id(id, t, true, a);
        let m = Menu::new();
        let _ = m.append_items(&[
            &item("play_pause", if crate::app::is_playing() { "Pause" } else { "Play" }, None),
            &item("stop", "Stop", None),
            &item("prev", "Previous", None),
            &item("next", "Next", None),
            &PredefinedMenuItem::separator(),
            &CheckMenuItem::with_id("mini_spectrum", "Spectrum Analyzer", true, !scope, None),
            &CheckMenuItem::with_id("mini_scope", "Oscilloscope", true, scope, None),
            &CheckMenuItem::with_id("mini_top", "Always on Top", true, top, None),
            &PredefinedMenuItem::separator(),
            &item("mini_main", "Show Main Window", accel(super::cmd(Key::Ch('M')))),
            &item("mini_exit", "Quit Lime", None),
        ]);
        let k = lime_ui::scale();
        let pos = muda::dpi::Position::Logical(muda::dpi::LogicalPosition::new(x as f64 / k, y as f64 / k));
        // SAFETY: the view comes from the live window it belongs to.
        unsafe {
            m.show_context_menu_for_nsview(view, Some(pos));
        }
    }
}

#[cfg(target_os = "macos")]
pub use bar::{install, mini_context_menu};

/// Tick the menu bar's check marks (macOS; the menu row reads the model
/// when it opens).
pub fn refresh_checks() {
    #[cfg(target_os = "macos")]
    bar::refresh_checks();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accelerators() {
        let a = Accel { shift: true, alt: false, key: Key::Ch('N') };
        let m = Mods { cmd: true, shift: true, ..Default::default() };
        assert!(a.matches(b'N' as u16, m));
        assert!(!a.matches(b'N' as u16, Mods { cmd: true, ..Default::default() }), "Shift is part of it");
        assert!(!a.matches(b'N' as u16, Mods { shift: true, ..Default::default() }), "Cmd is required");
        if cfg!(target_os = "macos") {
            assert_eq!(a.text(), "\u{21E7}\u{2318}N");
        } else {
            assert_eq!(a.text(), "Ctrl+Shift+N");
        }
        assert_eq!(Accel { shift: false, alt: false, key: Key::Comma }.vk(), vk::OEM_COMMA);
    }
}
