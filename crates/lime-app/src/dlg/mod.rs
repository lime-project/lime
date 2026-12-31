//! Lime's dialogs: small windows drawn in Lime's own controls (the Win32
//! build used native controls with dark theming, `dialogs/mod.rs`).
//!
//! A dialog is a [`Dialog`]: a size, a title and a `ui` function that lays
//! out its controls on a [`Ui`] (immediate mode). The same function runs
//! for every event and for every paint, so a control's value is just a
//! field of the dialog and enabling one control from another is an `if`.
//!
//! ```ignore
//! fn ui(&mut self, u: &mut Ui) {
//!     u.check((16.0, 16.0, 300.0, 20.0), "Crossfade songs", &mut self.xfade);
//!     u.set_enabled(self.xfade);
//!     u.slider((16.0, 40.0, 240.0, 22.0), 1, 12, &mut self.secs);
//!     u.set_enabled(true);
//!     if u.default_button((300.0, 80.0, 80.0, 26.0), "OK") { self.save(); u.close(); }
//! }
//! ```
//!
//! Coordinates are logical (points on macOS, 96-dpi units elsewhere),
//! relative to the dialog's content (under the title bar). Tab moves the
//! focus, Return presses the default button, Escape and the close box
//! cancel. Modal dialogs block the window under them.

pub mod about;
pub mod eq;
pub mod info;
pub mod prefs;
pub mod review;
pub mod smart;
pub mod smart_model;
pub mod sync;
pub mod widgets;

#[allow(unused_imports)]
pub use widgets::{split, split_right, Col, ListResp, ListState, TextView};

use crate::edit::TextEdit;
use crate::skin::{self, Font, Skin};
use lime_ui::{dt, vk, Canvas, ColorRef, Event, FontId, Panel, PanelId, Rect, WinId, WindowDesc, WindowHandler};
use std::cell::RefCell;
use std::rc::Rc;

/// A rectangle in logical units: (x, y, width, height).
pub type R = (f32, f32, f32, f32);

/// A dialog's code.
pub trait Dialog {
    fn title(&self) -> String;
    /// Content size (logical, without the title bar).
    fn size(&self) -> (f32, f32);
    /// Lay out the controls (runs for every event and paint).
    fn ui(&mut self, u: &mut Ui);
    /// Escape or the close box; return false to stay open.
    fn cancel(&mut self) -> bool {
        true
    }
    /// Milliseconds between [`Dialog::tick`] calls (0 = none).
    fn tick_ms(&self) -> u32 {
        0
    }
    /// Live updates (progress); return true to repaint.
    fn tick(&mut self) -> bool {
        false
    }
}

/// What a pass of `ui` is for.
#[derive(Clone, Copy)]
pub(crate) enum Pass<'e> {
    Paint,
    Event(&'e Event),
    /// Return was pressed: the default button fires.
    Enter,
    /// An Edit menu command for the focused text field.
    Edit(EditCmd),
    /// A layout-only pass (focus order, hot item).
    Probe,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditCmd {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// An open drop-down list (a combo box's items).
pub(crate) struct Drop {
    pub id: u32,
    /// The list's rect (px).
    pub r: Rect,
    pub items: Vec<String>,
    pub sel: usize,
    pub hover: Option<usize>,
    pub top: usize,
    pub row_h: i32,
}

impl Drop {
    pub fn visible_rows(&self) -> usize {
        ((self.r.height() - 2) / self.row_h.max(1)).max(1) as usize
    }

    pub fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.r.contains(x, y) {
            return None;
        }
        let i = self.top + ((y - self.r.top - 1).max(0) / self.row_h.max(1)) as usize;
        (i < self.items.len()).then_some(i)
    }
}

/// Widget state kept between passes.
#[derive(Default)]
pub(crate) struct St {
    pub hot: Option<u32>,
    /// Pressed (mouse down on it, mouse not yet up).
    pub active: Option<u32>,
    pub focus: Option<u32>,
    /// The focused control is a text field.
    pub focus_edit: bool,
    /// Focusable controls in order (from the last pass).
    pub order: Vec<(u32, bool)>,
    pub drop: Option<Drop>,
    /// A drop-down pick to hand to its combo box.
    pub pick: Option<(u32, usize)>,
    /// Select the text of this field when it next lays out (Tab into it).
    pub select_all: Option<u32>,
    /// Pointer (px, panel coordinates).
    pub pointer: Option<(i32, i32)>,
    /// Slider / list drag: value offset at the press.
    pub drag: f32,
    /// Something changed: repaint.
    pub dirty: bool,
    /// The focused text field used the key (else its text follows).
    pub key_used: bool,
    /// Content top (px): the title bar height on macOS.
    pub top: i32,
    pub size: (i32, i32),
    pub title: String,
}

/// The canvas-or-event side of a pass, handed to the dialog's `ui`.
pub struct Ui<'a, 'c> {
    pub(crate) c: Option<&'a mut Canvas<'c>>,
    pub(crate) pass: Pass<'a>,
    pub(crate) st: &'a mut St,
    pub(crate) next: u32,
    pub(crate) enabled: bool,
    pub(crate) close: bool,
    pub(crate) k: f32,
    /// The current skin (colours, painters).
    pub sk: Skin,
}

impl<'a, 'c> Ui<'a, 'c> {
    /// Close the dialog after this pass.
    pub fn close(&mut self) {
        self.close = true;
    }

    /// Following controls are enabled (or greyed out and inert).
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Repaint after this pass (state changed outside a control).
    pub fn changed(&mut self) {
        self.st.dirty = true;
    }

    /// True in the paint pass.
    pub fn painting(&self) -> bool {
        self.c.is_some()
    }

    /// Logical rect -> panel pixels.
    pub fn px(&self, r: R) -> Rect {
        let k = self.k;
        let x0 = (r.0 * k).round() as i32;
        let y0 = (r.1 * k).round() as i32 + self.st.top;
        Rect::new(x0, y0, x0 + (r.2 * k).round() as i32, y0 + (r.3 * k).round() as i32)
    }

    /// Logical -> pixels (a length).
    pub fn s(&self, v: f32) -> f32 {
        v * self.k
    }

    pub(crate) fn id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    /// Text colour for the current enabled state.
    pub fn ink(&self) -> ColorRef {
        if self.enabled {
            self.sk.dialog_text
        } else {
            skin::mix(self.sk.dialog_text, self.sk.dialog_bg, 0.55)
        }
    }

    /// Secondary text colour.
    pub fn dim(&self) -> ColorRef {
        skin::mix(self.ink(), self.sk.dialog_bg, 0.4)
    }

    /// Draw text (paint pass only).
    pub fn text(&mut self, r: R, s: &str, color: ColorRef, font: FontId, flags: u32) {
        let mut rr = self.px(r);
        if let Some(c) = self.c.as_deref_mut() {
            c.text(s, &mut rr, color, font, flags | dt::NOPREFIX);
        }
    }

    /// Paint with the canvas in pixels (paint pass only): `f(canvas, rect)`.
    pub fn paint(&mut self, r: R, f: impl FnOnce(&mut Canvas, Rect)) {
        let rr = self.px(r);
        if let Some(c) = self.c.as_deref_mut() {
            f(c, rr);
        }
    }

    /// Mouse position over `r`, if the pointer is in it.
    pub(crate) fn over(&self, rr: &Rect) -> bool {
        self.st.pointer.is_some_and(|(x, y)| rr.contains(x, y))
    }
}

// ----------------------------------------------------------------- host ---

struct Host {
    d: Box<dyn Dialog>,
    st: St,
    win: WinId,
    panel: Option<PanelId>,
    /// The window it blocks (modal) and gives the focus back to.
    owner: Option<WinId>,
    modal: bool,
    /// Focus in the owner before the dialog opened.
    owner_focus: Option<PanelId>,
}

struct Entry {
    win: WinId,
    host: Rc<RefCell<Host>>,
    kind: &'static str,
}

thread_local! {
    static OPEN: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

const TIMER_TICK: u32 = 1;

/// Title bar height (logical) when Lime draws it (macOS: the traffic
/// lights sit in it).
fn title_h() -> f32 {
    if cfg!(target_os = "macos") {
        28.0
    } else {
        0.0
    }
}

fn kpx() -> f32 {
    lime_ui::px(1.0).max(1) as f32
}

impl Host {
    /// One pass of the dialog's `ui`.
    fn run(&mut self, c: Option<&mut Canvas>, pass: Pass) -> bool {
        let k = kpx();
        self.st.top = (title_h() * k).round() as i32;
        let painting = c.is_some();
        let mut u = Ui { c, pass, st: &mut self.st, next: 0, enabled: true, close: false, k, sk: skin::cur() };
        if !painting {
            u.st.order.clear();
        }
        self.d.ui(&mut u);
        let close = u.close;
        // The focus left with its control (a page switched).
        if !painting && self.st.focus.is_some_and(|f| !self.st.order.iter().any(|o| o.0 == f)) {
            self.st.focus = None;
            self.st.focus_edit = false;
        }
        close
    }

    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let (w, h) = (c.width(), c.height());
        c.fill(&Rect::new(0, 0, w, h), sk.dialog_bg);
        if self.st.top > 0 {
            let mut r = Rect::new(0, 0, w, self.st.top);
            c.text(&self.st.title, &mut r, skin::mix(sk.dialog_text, sk.dialog_bg, 0.3), skin::font(Font::Bold), dt::CENTER | dt::VCENTER | dt::SINGLELINE | dt::NOPREFIX | dt::END_ELLIPSIS);
            c.fill(&Rect::new(0, self.st.top - 1, w, self.st.top), skin::mix(sk.dialog_bg, 0, 0.35));
        }
        self.run(Some(c), Pass::Paint);
        widgets::paint_drop(c, &self.st, &sk);
    }
}

struct DlgPanel(Rc<RefCell<Host>>);

/// Finish an event: close if asked, repaint if dirty.
fn after(host: &Rc<RefCell<Host>>, id: PanelId, close: bool) {
    let dirty = std::mem::take(&mut host.borrow_mut().st.dirty);
    if close {
        let win = host.borrow().win;
        // Outside the borrow: closing drops the panel.
        close_win(win);
        return;
    }
    if dirty {
        lime_ui::invalidate(id);
    }
}

impl Panel for DlgPanel {
    fn paint(&mut self, c: &mut Canvas) {
        self.0.borrow_mut().paint(c);
    }

    fn text_input(&self) -> bool {
        self.0.try_borrow().is_ok_and(|h| h.st.focus_edit && h.st.drop.is_none())
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        if std::env::var_os("LIME_DLG_TRACE").is_some() && !matches!(e, Event::MouseMove { .. } | Event::Timer(_)) {
            let h = self.0.borrow();
            eprintln!("dlg event {e:?} focus={:?} edit={}", h.st.focus, h.st.focus_edit);
        }
        let host = self.0.clone();
        let mut close = false;
        let handled = {
            let mut h = host.borrow_mut();
            match e {
                Event::Timer(TIMER_TICK) => {
                    if h.d.tick() {
                        h.st.dirty = true;
                    }
                    true
                }
                Event::Size { .. } => {
                    h.st.dirty = true;
                    true
                }
                Event::Activate(on) => {
                    if *on {
                        lime_ui::set_focus(id);
                    }
                    true
                }
                Event::Focus(_) => {
                    h.st.dirty = true;
                    true
                }
                _ => {
                    if let Some(r) = widgets::drop_event(&mut h.st, e) {
                        if r {
                            // A pick: hand it to the combo box.
                            close = h.run(None, Pass::Probe);
                        }
                        true
                    } else {
                        match e {
                            Event::KeyDown { vk: vk::TAB, mods, .. } => {
                                h.run(None, Pass::Probe);
                                widgets::tab(&mut h.st, mods.shift);
                                true
                            }
                            Event::KeyDown { vk: vk::RETURN, .. } => {
                                close = h.run(None, Pass::Enter);
                                true
                            }
                            Event::KeyDown { vk: vk::ESCAPE, .. } => {
                                close = h.d.cancel();
                                true
                            }
                            Event::MouseMove { x, y, .. } => {
                                h.st.pointer = Some((*x, *y));
                                let before = h.st.hot;
                                h.st.hot = None;
                                close = h.run(None, Pass::Event(e));
                                if h.st.hot != before {
                                    h.st.dirty = true;
                                }
                                true
                            }
                            Event::MouseLeave => {
                                h.st.pointer = None;
                                if h.st.hot.take().is_some() {
                                    h.st.dirty = true;
                                }
                                true
                            }
                            Event::MouseDown { x, y, .. } | Event::MouseUp { x, y, .. } | Event::Wheel { x, y, .. } => {
                                h.st.pointer = Some((*x, *y));
                                if matches!(e, Event::MouseDown { .. }) {
                                    lime_ui::set_focus(id);
                                    let focus0 = h.st.focus;
                                    h.st.focus = None;
                                    h.st.focus_edit = false;
                                    close = h.run(None, Pass::Event(e));
                                    if h.st.focus != focus0 {
                                        h.st.dirty = true;
                                    }
                                    if h.st.active.is_some() {
                                        lime_ui::set_capture(id);
                                    }
                                } else {
                                    close = h.run(None, Pass::Event(e));
                                    if matches!(e, Event::MouseUp { .. }) {
                                        h.st.active = None;
                                        h.st.dirty = true;
                                        lime_ui::release_capture();
                                    }
                                }
                                true
                            }
                            Event::CaptureLost => {
                                h.st.active = None;
                                h.st.dirty = true;
                                true
                            }
                            Event::KeyDown { .. } | Event::Char(_) => {
                                h.st.dirty = true;
                                h.st.key_used = false;
                                close = h.run(None, Pass::Event(e));
                                // A key the text field did not use: its
                                // text comes next as a Char.
                                !(h.st.focus_edit && matches!(e, Event::KeyDown { .. })) || h.st.key_used
                            }
                            _ => false,
                        }
                    }
                }
            }
        };
        after(&host, id, close);
        handled
    }
}

struct DlgWin(Rc<RefCell<Host>>);

impl WindowHandler for DlgWin {
    fn layout(&mut self, _win: WinId, w: i32, h: i32) {
        let p = self.0.try_borrow_mut().ok().and_then(|mut x| {
            x.st.size = (w, h);
            x.panel
        });
        if let Some(p) = p {
            lime_ui::set_rect(p, Rect::new(0, 0, w, h));
        }
    }

    fn close_requested(&mut self, win: WinId) -> bool {
        let ok = self.0.try_borrow_mut().map(|mut h| h.d.cancel()).unwrap_or(true);
        if ok {
            close_win(win);
        }
        false
    }

    fn key(&mut self, win: WinId, k: u16, mods: lime_ui::Mods) -> bool {
        // Cmd+W closes (cancels) a dialog.
        if mods.cmd && k == b'W' as u16 {
            self.close_requested(win);
            return true;
        }
        false
    }
}

/// Open a dialog over the main window (or the topmost dialog). `kind`
/// names it so a second "open" brings the existing one forward.
pub fn open(kind: &'static str, d: impl Dialog + 'static, modal: bool) {
    if let Some(w) = OPEN.with(|o| o.borrow().iter().find(|e| e.kind == kind).map(|e| e.win)) {
        lime_ui::focus_window(w);
        return;
    }
    let owner = top_window();
    let (cw, ch) = d.size();
    let wh = ch + title_h();
    let pos = owner.and_then(|o| {
        let (x, y) = lime_ui::window_position(o)?;
        let (w, h) = lime_ui::window_size(o);
        let k = lime_ui::scale();
        let (ow, oh) = (w as f64 / k, h as f64 / k);
        Some(((x + (ow - cw as f64) / 2.0).max(0.0), (y + (oh - wh as f64) / 3.0).max(0.0)))
    });
    let title = d.title();
    let win = lime_ui::create_window(WindowDesc {
        title: title.clone(),
        width: cw as f64,
        height: wh as f64,
        min_width: 100.0,
        min_height: 60.0,
        resizable: false,
        background: skin::cur().dialog_bg,
        custom_frame: cfg!(target_os = "macos"),
        position: pos,
        dialog: true,
        ..Default::default()
    });
    let owner_focus = lime_ui::focus();
    let host = Rc::new(RefCell::new(Host { d: Box::new(d), st: St { title, ..Default::default() }, win, panel: None, owner, modal, owner_focus }));
    lime_ui::set_handler(win, Rc::new(RefCell::new(DlgWin(host.clone()))));
    let id = lime_ui::add_panel(win, Rc::new(RefCell::new(DlgPanel(host.clone()))));
    let tick = host.borrow().d.tick_ms();
    host.borrow_mut().panel = Some(id);
    if tick > 0 {
        lime_ui::set_timer(id, TIMER_TICK, tick);
    }
    // First focus: the first control that takes it.
    {
        let mut h = host.borrow_mut();
        h.run(None, Pass::Probe);
        if let Some(&(f, edit)) = h.st.order.first() {
            h.st.focus = Some(f);
            h.st.focus_edit = edit;
            if edit {
                h.st.select_all = Some(f);
            }
        }
    }
    if modal {
        if let Some(o) = owner {
            lime_ui::set_window_blocked(o, Some(win));
        }
    }
    lime_ui::set_focus(id);
    OPEN.with(|o| o.borrow_mut().push(Entry { win, host, kind }));
    crate::menu_refresh();
}

/// The window new dialogs open over: the topmost dialog, else the main
/// window.
fn top_window() -> Option<WinId> {
    OPEN.with(|o| o.borrow().last().map(|e| e.win)).or_else(crate::ui::win)
}

fn close_win(win: WinId) {
    let Some(e) = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let i = o.iter().position(|e| e.win == win)?;
        Some(o.remove(i))
    }) else {
        return;
    };
    let (owner, modal, focus) = e.host.try_borrow().map(|h| (h.owner, h.modal, h.owner_focus)).unwrap_or((None, false, None));
    if let (Some(o), true) = (owner, modal) {
        lime_ui::set_window_blocked(o, None);
    }
    lime_ui::close_window(win);
    if let Some(o) = owner {
        lime_ui::focus_window(o);
    }
    if let Some(f) = focus {
        lime_ui::set_focus(f);
    }
    crate::menu_refresh();
}

/// A modal dialog is open (the main window takes no commands).
pub fn modal_open() -> bool {
    OPEN.with(|o| o.borrow().iter().any(|e| e.host.try_borrow().is_ok_and(|h| h.modal)))
}

/// A dialog of this kind is open.
pub fn is_open(kind: &str) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|e| e.kind == kind))
}

/// The focused dialog window, if a dialog has the keyboard.
pub fn focused() -> Option<WinId> {
    let f = lime_ui::focus()?;
    OPEN.with(|o| o.borrow().iter().find(|e| e.host.try_borrow().is_ok_and(|h| h.panel == Some(f))).map(|e| e.win))
}

/// The topmost dialog's window (scripts aim input at it).
pub fn top() -> Option<WinId> {
    OPEN.with(|o| o.borrow().last().map(|e| e.win))
}

/// Close the focused (or topmost) dialog as Cancel would (Cmd+W, File >
/// Close). False when no dialog is open.
pub fn cancel_top() -> bool {
    let win = if modal_open() { focused().or_else(top) } else { focused() };
    let Some(win) = win else { return false };
    let host = OPEN.with(|o| o.borrow().iter().find(|e| e.win == win).map(|e| e.host.clone()));
    if let Some(h) = host {
        let ok = h.try_borrow_mut().map(|mut h| h.d.cancel()).unwrap_or(true);
        if ok {
            close_win(win);
        }
    }
    true
}

/// An Edit menu command for the focused dialog's text field. False when no
/// dialog has the keyboard.
pub fn edit_command(cmd: EditCmd) -> bool {
    let Some(win) = focused() else { return false };
    let host = OPEN.with(|o| o.borrow().iter().find(|e| e.win == win).map(|e| e.host.clone()));
    let Some(host) = host else { return false };
    let (id, close) = {
        let Ok(mut h) = host.try_borrow_mut() else { return true };
        let close = h.run(None, Pass::Edit(cmd));
        h.st.dirty = true;
        (h.panel, close)
    };
    if let Some(id) = id {
        after(&host, id, close);
    }
    true
}

/// Repaint every dialog (skin change, data change).
pub fn refresh_all() {
    let ids: Vec<PanelId> = OPEN.with(|o| o.borrow().iter().filter_map(|e| e.host.try_borrow().ok().and_then(|h| h.panel)).collect());
    for id in ids {
        lime_ui::invalidate(id);
    }
}

/// Resize the dialog whose `ui` is running (a page with a different size).
pub fn resize(kind: &str, w: f32, h: f32) {
    if let Some(win) = OPEN.with(|o| o.borrow().iter().find(|e| e.kind == kind).map(|e| e.win)) {
        lime_ui::set_window_size(win, w as f64, (h + title_h()) as f64);
    }
}

/// Close every dialog (quitting).
pub fn close_all() {
    while let Some(w) = top() {
        close_win(w);
    }
}

// ------------------------------------------------------ small helpers ---

/// A text field's state plus its committed value (most dialogs edit a few
/// strings).
pub fn field(s: &str) -> TextEdit {
    TextEdit::new(s)
}
