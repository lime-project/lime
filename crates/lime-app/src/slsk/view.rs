//! The Soulseek view: agreement page, sign-in page, and the main screen
//! with Search / Transfers / Uploads tabs (+ Browse). Custom painted; the
//! results list is virtual (only the visible rows are drawn, rows are found
//! by binary search on their tops). Ported from the Win32 build's
//! `slsk/view.rs`: the search, username and password fields are small text
//! panels laid over the view (the Win32 EDIT children), and the scroll bar
//! is Lime's overlay bar.

use super::draw::{self, line, para, Pill};
use super::model::{self, Sort};
use super::{config, conn, with, Page, RowRef, St, Tab};
use crate::edit::{Outcome, TextEdit};
use crate::popup::{self, Item};
use crate::skin::{self, Font, COLORREF, RECT};
use lime_slsk::DownloadState;
use lime_ui::{dt, ka, px, rgb, vk, wa, Button, Canvas, Cursor, Event, Fill, Mods, Panel, PanelId, Wheel};
use std::cell::RefCell;
use std::rc::Rc;

const GROUP_H: f32 = 46.0;
/// Single-line rows: the song list's row height.
const FILE_H: f32 = 19.0;
/// A row of the files view.
const FLAT_H: f32 = 40.0;
const JOB_H: f32 = 58.0;
/// The "Covers" line of an expanded album.
const COVERS_H: f32 = 24.0;
const TFILE_H: f32 = 19.0;
/// Repaints the animating download pills (~30 fps while any is visible).
const DL_TIMER: u32 = 31;
/// Overlay scroll bar width.
const BAR_W: f32 = 10.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Agree,
    Enable,
    Remember,
    Login,
    Connect,
    Disconnect,
    Prefs,
    Tab(Tab),
    DoSearch,
    History,
    Lossless,
    Bitrate,
    Quality,
    FreeSlot,
    Queue,
    Complete,
    Sort(Sort),
    ClearWanted,
    RowDownload(usize),
    /// Files view: the row's Download button.
    FileDownload(usize),
    DownloadSelected,
    ClearFinished,
    OpenDownloads,
    JobCancel(usize),
    JobRetry(usize),
    JobOpen(usize),
    JobImport(usize),
    BrowseBack,
    BrowseUp,
    BrowseDlSel,
    BrowseDlFolder,
    BrowseRetry,
    /// Albums view "Covers" line: ask the user for the folder listing.
    CoversLoad(usize),
    /// Albums view: tick a cover candidate (album, file index).
    CoverTick(usize, usize),
    /// Albums view: preview a cover candidate (album, file index).
    CoverPreview(usize, usize),
    /// Files view: preview the cover row.
    FlatPreview(usize),
    /// Browse view: preview the picture row.
    BrowsePreview(usize),
    /// Transfers: "Choose…" (the cover picker for the job).
    JobChooseCover(usize),
    PickerClose,
    /// Picker: preview candidate k.
    PickerFocus(usize),
    PickerUse,
    /// Picker: the "hidden for safety" note (hover explains).
    PickerHidden,
    /// Transfers: a rejected file's actions (job, file).
    FileKeep(usize, usize),
    FileDelete(usize, usize),
    FileFindOther(usize, usize),
    FileDetails(usize, usize),
}

// --------------------------------------------------------------- fields --

/// The text fields laid over the view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Search,
    User,
    Pass,
}

impl Field {
    fn index(self) -> usize {
        self as usize
    }
    fn cue(self) -> &'static str {
        match self {
            Field::Search => "Search the Soulseek network (artist, album\u{2026})",
            Field::User => "Username",
            Field::Pass => "Password",
        }
    }
}

/// One text field (a Win32 EDIT child of the view).
pub struct FieldPanel {
    which: Field,
    edit: TextEdit,
    focused: bool,
    dragging: bool,
}

thread_local! {
    /// The view panel and the three field panels.
    static PANELS: RefCell<Option<Panels>> = const { RefCell::new(None) };
    /// The fields' text, mirrored after every change (read without
    /// borrowing a panel that may be handling an event).
    static TEXT: RefCell<[String; 3]> = RefCell::new(Default::default());
    /// Text to put in a field that was busy when it was set.
    static PENDING: RefCell<[Option<String>; 3]> = RefCell::new(Default::default());
}

struct Panels {
    view: PanelId,
    fields: [(PanelId, Rc<RefCell<FieldPanel>>); 3],
}

fn panels<R>(f: impl FnOnce(&Panels) -> R) -> Option<R> {
    PANELS.with(|p| p.borrow().as_ref().map(f))
}

pub(super) fn view_panel() -> Option<PanelId> {
    panels(|p| p.view)
}

fn field_id(w: Field) -> Option<PanelId> {
    panels(|p| p.fields[w.index()].0)
}

fn field_focused(w: Field) -> bool {
    field_id(w).is_some_and(|id| lime_ui::focus() == Some(id))
}

pub(super) fn get_text(w: Field) -> String {
    TEXT.with(|t| t.borrow()[w.index()].clone())
}

pub(super) fn set_text(w: Field, t: &str) {
    TEXT.with(|x| x.borrow_mut()[w.index()] = t.to_string());
    let Some((id, rc)) = panels(|p| p.fields[w.index()].clone()) else { return };
    match rc.try_borrow_mut() {
        Ok(mut f) => f.edit.set_text(t),
        Err(_) => PENDING.with(|p| p.borrow_mut()[w.index()] = Some(t.to_string())),
    }
    lime_ui::invalidate(id);
}

fn focus_field(w: Field) {
    if let Some(id) = field_id(w) {
        lime_ui::set_focus(id);
    }
}

impl FieldPanel {
    fn take_pending(&mut self) {
        if let Some(t) = PENDING.with(|p| p.borrow_mut()[self.which.index()].take()) {
            self.edit.set_text(&t);
        }
    }
    fn changed(&self) {
        TEXT.with(|t| t.borrow_mut()[self.which.index()] = self.edit.text.clone());
    }
}

/// Run `f` after the current event (actions that repaint or move the
/// fields must not run while a field is borrowed).
fn later(f: impl FnOnce() + 'static) {
    LATER.with(|l| l.borrow_mut().push(Box::new(f)));
    if let Some(v) = view_panel() {
        lime_ui::set_timer(v, LATER_TIMER, 1);
    }
}

const LATER_TIMER: u32 = 32;

thread_local! {
    static LATER: RefCell<Vec<Box<dyn FnOnce()>>> = RefCell::new(Vec::new());
}

fn run_later() {
    let v: Vec<Box<dyn FnOnce()>> = LATER.with(|l| std::mem::take(&mut *l.borrow_mut()));
    for f in v {
        f();
    }
}

impl Panel for FieldPanel {
    fn text_input(&self) -> bool {
        true
    }

    fn paint(&mut self, c: &mut Canvas) {
        self.take_pending();
        let sk = skin::cur();
        let font = skin::font(Font::Normal);
        let r = c.bounds();
        if self.edit.text.is_empty() && !self.focused {
            let mut r = r;
            c.text(self.which.cue(), &mut r, skin::mix(sk.field_text, sk.field_bg, 0.55), font, dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX | dt::END_ELLIPSIS);
            return;
        }
        if self.which == Field::Pass {
            self.edit.masked().paint(c, &r, font, sk.field_text, sk.accent_lo, sk.accent, self.focused);
        } else {
            self.edit.paint(c, &r, font, sk.field_text, sk.accent_lo, sk.accent, self.focused);
        }
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        self.take_pending();
        let font = skin::font(Font::Normal);
        let w = lime_ui::client_rect(id).width();
        let which = self.which;
        match e {
            Event::MouseDown { button: Button::Left, x, clicks, mods, .. } => {
                lime_ui::set_focus(id);
                // Bullets don't line up with the text: a click in the
                // password field selects it all.
                if *clicks >= 2 || which == Field::Pass {
                    self.edit.select_all();
                } else {
                    self.edit.click(*x, font, w, mods.shift);
                    self.dragging = true;
                    lime_ui::set_capture(id);
                }
                lime_ui::invalidate(id);
            }
            Event::MouseMove { x, .. } => {
                lime_ui::set_cursor(Cursor::Text);
                if self.dragging {
                    self.edit.click(*x, font, w, true);
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseUp { .. } => {
                if self.dragging {
                    self.dragging = false;
                    lime_ui::release_capture();
                }
            }
            Event::CaptureLost => self.dragging = false,
            Event::MouseLeave => lime_ui::set_cursor(Cursor::Default),
            Event::Focus(on) => {
                self.focused = *on;
                lime_ui::invalidate(id);
                // The field outline follows the focus.
                if let Some(v) = view_panel() {
                    lime_ui::invalidate(v);
                }
            }
            Event::KeyDown { vk: vk::TAB, mods, .. } if which != Field::Search => {
                let _ = mods;
                focus_field(if which == Field::User { Field::Pass } else { Field::User });
            }
            Event::KeyDown { vk: vk::DOWN, .. } if which == Field::Search => {
                if let Some(v) = view_panel() {
                    lime_ui::set_focus(v);
                }
            }
            _ => match self.edit.handle(e) {
                Outcome::Ignored => return false,
                Outcome::Moved => lime_ui::invalidate(id),
                Outcome::Changed => {
                    lime_ui::invalidate(id);
                    self.changed();
                }
                Outcome::Commit => {
                    self.changed();
                    match which {
                        Field::Search => later(submit_search),
                        Field::User => focus_field(Field::Pass),
                        Field::Pass => later(submit_login),
                    }
                }
                Outcome::Cancel => {
                    if which == Field::Search && !self.edit.text.is_empty() {
                        self.edit.set_text("");
                        self.changed();
                        lime_ui::invalidate(id);
                    }
                }
            },
        }
        true
    }
}

/// Edit menu commands (Cut, Copy, Paste, Select All) for a focused field.
pub fn edit_command(cmd: crate::dlg::EditCmd) -> bool {
    let Some(f) = panels(|p| p.fields.iter().find(|(id, _)| lime_ui::focus() == Some(*id)).cloned()).flatten() else { return false };
    let Ok(mut fp) = f.1.try_borrow_mut() else { return false };
    if fp.which == Field::Pass && matches!(cmd, crate::dlg::EditCmd::Copy | crate::dlg::EditCmd::Cut) {
        // Never put the password on the clipboard.
        return true;
    }
    if crate::dlg::widgets::apply_edit(&mut fp.edit, cmd) {
        fp.changed();
    }
    lime_ui::invalidate(f.0);
    true
}

/// Make the view and its fields (hidden until the Soulseek source shows).
pub fn create(win: lime_ui::WinId) -> PanelId {
    let view = lime_ui::add_panel(win, Rc::new(RefCell::new(SlskPanel)));
    lime_ui::show(view, false);
    let mk = |which: Field| {
        let rc = Rc::new(RefCell::new(FieldPanel { which, edit: TextEdit::default(), focused: false, dragging: false }));
        let id = lime_ui::add_panel(win, rc.clone());
        lime_ui::show(id, false);
        (id, rc)
    };
    let fields = [mk(Field::Search), mk(Field::User), mk(Field::Pass)];
    PANELS.with(|p| *p.borrow_mut() = Some(Panels { view, fields }));
    let name = with(|s| s.cfg.username.clone()).unwrap_or_default();
    set_text(Field::User, &name);
    view
}

pub fn set_search_text(q: &str) {
    if get_text(Field::Search) != q {
        set_text(Field::Search, q);
    }
}

pub fn demo_login_form() {
    set_text(Field::User, "lime_tester");
    set_text(Field::Pass, "mock-password");
    super::refresh();
}

// --------------------------------------------------------------- layout --

pub(super) fn margin() -> i32 {
    px(18.0)
}

/// Fixed header height of the current page/tab (client coordinates).
pub(super) fn head_h(s: &St) -> i32 {
    match s.page() {
        Page::Main => match s.tab {
            Tab::Search => px(150.0) + if s.wanted.is_empty() { 0 } else { px(24.0) },
            Tab::Browse => px(146.0),
            _ => px(116.0),
        },
        _ => 0,
    }
}

/// Search field rectangle (client coordinates).
fn search_field(cw: i32) -> RECT {
    let m = margin();
    let fw = ((cw - 2 * m) as f32 * 0.46).clamp(px(240.0) as f32, px(560.0) as f32) as i32;
    RECT { left: m, top: px(84.0), right: m + fw, bottom: px(84.0) + px(26.0) }
}

fn login_fields() -> (RECT, RECT) {
    let x = margin() + px(96.0);
    let user = RECT { left: x, top: px(168.0), right: x + px(260.0), bottom: px(168.0) + px(26.0) };
    let pass = RECT { left: x, top: px(204.0), right: x + px(260.0), bottom: px(204.0) + px(26.0) };
    (user, pass)
}

/// Show/position the fields for the current page.
pub fn sync_children() {
    let Some((view, ids)) = panels(|p| (p.view, [p.fields[0].0, p.fields[1].0, p.fields[2].0])) else { return };
    let shown = lime_ui::is_visible(view) && super::shown();
    let Some((page, tab)) = with(|s| (s.page(), s.tab)) else { return };
    let vr = lime_ui::rect(view);
    let place = |id: PanelId, r: RECT, left: i32| {
        let eh = px(17.0);
        lime_ui::set_rect(id, RECT::new(vr.left + r.left + left, vr.top + (r.top + r.bottom - eh) / 2, vr.left + r.right - px(8.0), vr.top + (r.top + r.bottom - eh) / 2 + eh));
    };
    let show_search = shown && page == Page::Main && tab == Tab::Search;
    if show_search {
        place(ids[0], search_field(vr.width()), px(28.0));
    }
    lime_ui::show(ids[0], show_search);
    let show_login = shown && page == Page::Login;
    if show_login {
        let (ru, rp) = login_fields();
        place(ids[1], ru, px(9.0));
        place(ids[2], rp, px(9.0));
    }
    lime_ui::show(ids[1], show_login);
    lime_ui::show(ids[2], show_login);
    // A hidden field gives the focus back to the view.
    if let Some(f) = lime_ui::focus() {
        if shown && ((f == ids[0] && !show_search) || ((f == ids[1] || f == ids[2]) && !show_login)) {
            lime_ui::set_focus(view);
        }
    }
}

/// Recompute the results rows (groups + expanded files).
pub fn layout_rows() {
    with(layout_rows_in);
}

pub fn layout_rows_in(s: &mut St) {
    s.rows.clear();
    s.row_y.clear();
    let mut y = 0;
    if !s.albums_mode() {
        for i in 0..s.files.len() {
            s.rows.push(RowRef::Flat(i));
            s.row_y.push(y);
            y += px(FLAT_H);
        }
        s.row_y.push(y);
        return;
    }
    let covers = s.cfg.cover_mode() != config::CoverMode::Never;
    let mut rows = Vec::new();
    for (i, c) in s.cands.iter().enumerate() {
        rows.push((RowRef::Group(i), px(GROUP_H)));
        if s.expanded.contains(&c.key()) {
            // Pictures never show as plain files: safe ones on the
            // "Covers" line, unsafe ones not at all.
            for (k, f) in c.c.files.iter().enumerate() {
                if !is_picture_row(f) {
                    rows.push((RowRef::File(i, k), px(FILE_H)));
                }
            }
            if covers {
                rows.push((RowRef::CoversHead(i), px(COVERS_H)));
                for f in super::choices_in(s, &c.c.user, &c.c.dir).candidates {
                    if let Some(k) = c.c.files.iter().position(|x| x.path == f.path) {
                        rows.push((RowRef::Cover(i, k), px(FILE_H)));
                    }
                }
            }
        }
    }
    for (r, h) in rows {
        s.rows.push(r);
        s.row_y.push(y);
        y += h;
    }
    s.row_y.push(y);
}

/// A picture (safe or not) or a name hiding something: never a plain file
/// row of the albums view.
fn is_picture_row(f: &lime_slsk::FileEntry) -> bool {
    lime_slsk::cover::looks_like_picture(f.file_name()) || f.file_name().chars().any(lime_slsk::cover::is_spoofing_char)
}

fn rows_top(s: &St) -> i32 {
    head_h(s) + px(4.0)
}

/// Key of the group (or file, in the files view) at the top of the
/// visible list, to keep it in place while results stream in.
pub fn top_key(s: &St) -> Option<(String, String)> {
    let r = row_index_at(s, s.scroll[0])?;
    match s.rows[r] {
        RowRef::Group(i) | RowRef::File(i, _) | RowRef::CoversHead(i) | RowRef::Cover(i, _) => s.cands.get(i).map(|c| c.key()),
        RowRef::Flat(i) => s.files.get(i).map(|f| f.key()),
    }
}

pub fn scroll_to_key(s: &mut St, key: &(String, String)) {
    let row = if s.albums_mode() {
        s.cands.iter().position(|c| &c.key() == key).and_then(|ci| s.rows.iter().position(|r| *r == RowRef::Group(ci)))
    } else {
        s.files.iter().position(|f| &f.key() == key).and_then(|i| s.rows.iter().position(|r| *r == RowRef::Flat(i)))
    };
    if let Some(r) = row {
        s.scroll[0] = s.row_y[r];
    }
}

/// Row at content offset `y` (relative to the first row).
fn row_index_at(s: &St, y: i32) -> Option<usize> {
    if s.rows.is_empty() || y < 0 || y >= *s.row_y.last()? {
        return None;
    }
    let i = s.row_y.partition_point(|&t| t <= y);
    Some(i.saturating_sub(1).min(s.rows.len() - 1))
}

// ---------------------------------------------------------------- paint --

fn status_color(st: &conn::Status) -> COLORREF {
    let sk = skin::cur();
    match st {
        conn::Status::Connected { .. } => sk.accent,
        conn::Status::Connecting | conn::Status::Waiting { .. } => rgb(0xF2, 0xB8, 0x2E),
        conn::Status::Error(_) => rgb(0xF0, 0x4A, 0x3A),
        conn::Status::Disconnected => skin::mix(sk.list_bg, sk.row_text, 0.35),
    }
}

/// A result / transfer row's background: the song list's stripes, hover
/// and selection (so Soulseek rows look like every other list in Lime).
fn row_bg(g: &mut Canvas, r: RECT, odd: bool, sel: bool, hot: bool) {
    skin::cur().row_bg(g, &r, odd, sel, true, hot);
}

/// Text colours on a row: (primary, secondary) - white on the selection.
fn row_ink(sel: bool) -> (COLORREF, COLORREF) {
    let sk = skin::cur();
    if sel {
        (sk.sel_text, skin::mix(sk.sel_text, draw::black(), 0.2))
    } else {
        (sk.row_text, sk.dim)
    }
}

/// Rounded input field behind a text field.
fn field(g: &mut Canvas, r: RECT, focused: bool) {
    let sk = skin::cur();
    g.rrect(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32, px(6.0) as f32, Fill::Solid(sk.field_bg), Some(if focused { sk.accent } else { skin::mix(sk.list_bg, sk.row_text, 0.28) }));
}

/// A preview thumbnail as a drawable image (cached by the thumbnail).
fn thumb_image(t: &std::sync::Arc<super::cover::Thumb>) -> Option<Rc<lime_ui::Image>> {
    thread_local! {
        static CACHE: RefCell<Option<(usize, Rc<lime_ui::Image>)>> = const { RefCell::new(None) };
    }
    let key = std::sync::Arc::as_ptr(t) as usize;
    if let Some(img) = CACHE.with(|c| c.borrow().as_ref().filter(|(k, _)| *k == key).map(|(_, i)| i.clone())) {
        return Some(img);
    }
    let img = Rc::new(lime_ui::Image::from_bgra_premul(t.w, t.h, &t.bgra)?);
    CACHE.with(|c| *c.borrow_mut() = Some((key, img.clone())));
    Some(img)
}

pub(super) struct Ctx {
    hits: Vec<(RECT, Hit, bool)>,
    hover: Option<Hit>,
    scroll: i32,
}

impl Ctx {
    /// A header (fixed) hit.
    pub(super) fn fixed(&mut self, r: RECT, h: Hit) {
        self.hits.push((r, h, true));
    }
    /// A content hit drawn at client `r` (stored in content coordinates).
    pub(super) fn content(&mut self, r: RECT, h: Hit) {
        self.hits.push((RECT { top: r.top + self.scroll, bottom: r.bottom + self.scroll, ..r }, h, false));
    }
    pub(super) fn hot(&self, h: Hit) -> bool {
        self.hover == Some(h)
    }
    /// The last registered hit, unscrolled (to re-register it as fixed).
    pub(super) fn take_last(&mut self) -> Option<(RECT, Hit)> {
        let (r, h, _) = self.hits.pop()?;
        Some((RECT { top: r.top - self.scroll, bottom: r.bottom - self.scroll, ..r }, h))
    }
}

/// The login page's note about the remembered password.
fn remember_note() -> &'static str {
    if cfg!(target_os = "macos") {
        "Use your Soulseek username and password. The Soulseek server registers a new username the first time it is used. With \u{201C}Remember me\u{201D} your password is kept in your login Keychain (never stored as plain text)."
    } else {
        "Use your Soulseek username and password. The Soulseek server registers a new username the first time it is used. With \u{201C}Remember me\u{201D} your password is encrypted with a key only your account can read (never stored as plain text)."
    }
}

fn paint(c: &mut Canvas) {
    let sk = skin::cur();
    let cr = c.bounds();
    c.fill(&cr, sk.list_bg);
    let anim = with(|s| {
        s.size = (cr.width(), cr.height());
        let page = s.page();
        let mut cx = Ctx { hits: Vec::new(), hover: s.hover, scroll: s.scroll() };
        s.dl_anim.clear();
        s.dl_tip = None;
        match page {
            Page::Agreement => paint_agreement(c, &cr, s, &mut cx),
            Page::Login => paint_login(c, &cr, s, &mut cx),
            Page::Main => {
                match s.tab {
                    Tab::Search => paint_results(c, &cr, s, &mut cx),
                    Tab::Transfers => paint_transfers(c, &cr, s, &mut cx),
                    Tab::Uploads => paint_uploads(c, &cr, s, &mut cx),
                    Tab::Browse => super::browse::paint_body(c, &cr, s, &mut cx),
                }
                paint_header(c, &cr, s, &mut cx);
                paint_picker(c, &cr, s, cx.hover);
                // The hovered progress pill's facts.
                if let Some((at, t)) = s.dl_tip.take().filter(|(_, t)| !t.is_empty()) {
                    draw::tip(c, &cr, at, &t);
                }
                if cx.hover == Some(Hit::PickerHidden) {
                    let at = s.picker_hits.iter().find(|(_, h)| *h == Hit::PickerHidden).map(|(r, _)| *r).or_else(|| {
                        cx.hits.iter().find(|(_, h, fixed)| *h == Hit::PickerHidden && !fixed).map(|(r, _, _)| RECT { top: r.top - cx.scroll, bottom: r.bottom - cx.scroll, ..*r })
                    });
                    if let Some(at) = at {
                        paint_hidden_tip(c, &cr, at);
                    }
                }
            }
        }
        s.hits = cx.hits;
        paint_scrollbar(c, &cr, s);
        !s.dl_anim.is_empty()
    })
    .unwrap_or(false);
    // Pills that animate (sheen, morph, done pulse): ~30 fps on their own
    // rects only; the timer stops itself once nothing visible animates.
    if anim {
        if let Some(v) = view_panel() {
            lime_ui::set_timer(v, DL_TIMER, 33);
        }
    }
}

/// The overlay scroll bar (right edge, below the fixed header).
fn scroll_track(s: &St, cr: &RECT) -> Option<(RECT, RECT)> {
    let top = if s.page() == Page::Main { head_h(s) } else { 0 };
    let view = cr.bottom - top;
    let content = s.content_h - top;
    if s.page() == Page::Login || content <= view || view <= px(20.0) {
        return None;
    }
    let track = RECT::new(cr.right - px(BAR_W), top + px(2.0), cr.right - px(2.0), cr.bottom - px(2.0));
    let th = ((track.height() as f32) * view as f32 / content as f32).max(px(24.0) as f32) as i32;
    let max_scroll = (s.content_h - cr.bottom).max(1);
    let ty = track.top + ((track.height() - th) as f32 * (s.scroll() as f32 / max_scroll as f32).clamp(0.0, 1.0)) as i32;
    Some((track, RECT::new(track.left, ty, track.right, ty + th)))
}

fn paint_scrollbar(c: &mut Canvas, cr: &RECT, s: &St) {
    let Some((_, thumb)) = scroll_track(s, cr) else { return };
    let sk = skin::cur();
    let a = if s.thumb_drag.is_some() || s.bar_hot { 0.55 } else { 0.32 };
    let col = crate::status::argb(skin::mix(sk.row_text, sk.list_bg, 0.2), a);
    let w = thumb.width() as f32 - px(2.0) as f32;
    c.rrect_a(thumb.left as f32 + px(1.0) as f32, thumb.top as f32, w, thumb.height() as f32, w / 2.0, Fill::A(col), None);
}


/// Title, status light, Connect/Disconnect, Preferences, tabs (+ the
/// search row and filter chips on the Search tab).
fn paint_header(g: &mut Canvas, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let hh = head_h(s);
    g.rect(0.0, 0.0, cr.right as f32, hh as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.06), sk.list_bg));
    g.rect(0.0, (hh - 1) as f32, cr.right as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.6)));
    // Title + status.
    line(g, "Soulseek", m, px(8.0), m + px(120.0), px(38.0), sk.accent, Font::Big, dt::LEFT);
    let tw = draw::measure("Soulseek", Font::Big);
    let st = conn::status();
    let lx = m + tw + px(20.0);
    draw::light(g, lx as f32, px(23.0) as f32, status_color(&st));
    // Buttons right.
    let mut x = cr.right - m;
    let mut right_btn = |label: &str, hit: Hit, kind: Pill, cx: &mut Ctx| {
        let bw = draw::pill_w(label);
        x -= bw;
        let r = draw::pill(g, x, px(12.0), label, kind, cx.hot(hit));
        cx.fixed(r, hit);
        x -= px(6.0);
    };
    right_btn("Preferences\u{2026}", Hit::Prefs, Pill::Normal, cx);
    match st {
        conn::Status::Disconnected | conn::Status::Error(_) => right_btn("Connect", Hit::Connect, Pill::Primary, cx),
        _ => right_btn("Disconnect", Hit::Disconnect, Pill::Normal, cx),
    }
    line(g, &st.text(), lx + px(12.0), px(12.0), x - px(10.0), px(34.0), skin::mix(sk.row_text, sk.list_bg, 0.15), Font::Normal, dt::LEFT);
    // Tabs.
    let mut tx = m;
    let ty = px(50.0);
    for t in s.tabs() {
        let label = match t {
            Tab::Search => "Search".to_string(),
            Tab::Transfers => {
                let n = s.jobs.iter().filter(|j| !j.finished()).count();
                if n > 0 {
                    format!("Transfers ({n})")
                } else {
                    "Transfers".into()
                }
            }
            Tab::Uploads => {
                let n = s.uploads.iter().filter(|u| !u.state.is_terminal()).count();
                if n > 0 {
                    format!("Uploads ({n})")
                } else {
                    "Uploads".into()
                }
            }
            Tab::Browse => format!("Browse: {}", s.browse.as_ref().map(|b| b.user.as_str()).unwrap_or("")),
        };
        let tw = draw::measure(&label, Font::Bold) + px(20.0);
        let on = s.tab == t;
        let hot = cx.hot(Hit::Tab(t));
        let r = RECT { left: tx, top: ty, right: tx + tw, bottom: ty + px(24.0) };
        if on {
            g.rrect(r.left as f32, r.top as f32, tw as f32, px(24.0) as f32, px(5.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.18), skin::mix(sk.list_bg, sk.accent, 0.06)), None);
            g.rect((r.left + px(6.0)) as f32, (r.bottom - px(2.0)) as f32, (tw - px(12.0)) as f32, px(2.0) as f32, Fill::Solid(sk.accent));
        }
        let col = if on { sk.accent_hi } else if hot { sk.row_text } else { sk.dim };
        line(g, &label, r.left, r.top, r.right, r.bottom - px(2.0), col, Font::Bold, dt::CENTER);
        cx.fixed(r, Hit::Tab(t));
        tx += tw + px(6.0);
    }
    // Note on the right of the tab row.
    let share = if s.cfg.share.enabled { "Sharing on" } else { "Sharing off" };
    let activity = model::activity(&s.jobs);
    let (note, col) = match (&activity, s.note.is_empty()) {
        (_, false) => (s.note.clone(), sk.dim),
        (Some(a), true) => (a.clone(), draw::teal()),
        (None, true) => (share.to_string(), sk.dim),
    };
    line(g, &note, tx + px(16.0), ty, cr.right - m, ty + px(24.0), col, Font::Normal, dt::RIGHT);

    match s.tab {
        Tab::Search => paint_search_bar(g, cr, s, cx),
        Tab::Transfers => {
            let y = px(84.0);
            let mut x = m;
            for (label, hit) in [("Clear Finished", Hit::ClearFinished), ("Open Downloads Folder", Hit::OpenDownloads)] {
                let r = draw::pill(g, x, y, label, Pill::Normal, cx.hot(hit));
                cx.fixed(r, hit);
                x = r.right + px(6.0);
            }
            let active: Vec<_> = s.jobs.iter().filter(|j| !j.finished()).collect();
            let sp: f64 = active.iter().map(|j| j.speed()).sum();
            let dir = s.cfg.download_dir();
            let t = if active.is_empty() {
                format!("Saving to {}", dir.display())
            } else if sp > 1.0 {
                format!("{} active \u{b7} {} \u{b7} to {}", active.len(), model::fmt_speed(sp as u64), dir.display())
            } else {
                format!("{} active \u{b7} to {}", active.len(), dir.display())
            };
            // Long folders shorten in the middle, keeping the last folder.
            let mut tr = RECT { left: x + px(12.0), top: y, right: cr.right - m, bottom: y + px(22.0) };
            g.text(&t, &mut tr, sk.dim, skin::font(Font::Normal), dt::RIGHT | dt::SINGLELINE | dt::VCENTER | dt::PATH_ELLIPSIS | dt::NOPREFIX);
        }
        Tab::Uploads => {
            let t = match s.share_counts {
                Some((d, f)) => format!("Sharing {f} files in {d} folders \u{b7} {} upload slots", s.cfg.share.upload_slots),
                None => "Sharing: scanning folders\u{2026}".into(),
            };
            line(g, &t, m, px(84.0), cr.right - m, px(106.0), sk.dim, Font::Normal, dt::LEFT);
        }
        Tab::Browse => super::browse::paint_head(g, cr, s, cx),
    }
}

fn paint_search_bar(g: &mut Canvas, cr: &RECT, s: &St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let f = search_field(cr.right);
    field(g, f, field_focused(Field::Search));
    // Magnifier.
    let k = px(1.0) as f32;
    let (mx, my, rad) = (f.left as f32 + 14.0 * k, (f.top + f.bottom) as f32 / 2.0 - 1.0 * k, 4.5 * k);
    g.ring(mx - rad, my - rad, rad * 2.0, rad * 2.0, 1.6 * k, sk.dim);
    g.line(mx + rad * 0.72, my + rad * 0.72, mx + rad * 1.5, my + rad * 1.5, 2.0 * k, sk.dim);
    let by = f.top + px(2.0);
    let r = draw::pill(g, f.right + px(8.0), by, "Search", Pill::Primary, cx.hot(Hit::DoSearch));
    cx.fixed(r, Hit::DoSearch);
    let r2 = draw::pill(g, r.right + px(4.0), by, "\u{25BE}", if s.cfg.history.is_empty() { Pill::Disabled } else { Pill::Normal }, cx.hot(Hit::History));
    cx.fixed(r2, Hit::History);
    // Files view: Download Selected.
    let mut sum_left = r2.right + px(12.0);
    let albums = s.albums_mode();
    if !albums && !s.fsel.is_empty() {
        let label = format!("Download Selected ({})", s.fsel.len());
        let r3 = draw::pill(g, r2.right + px(12.0), by, &label, Pill::Primary, cx.hot(Hit::DownloadSelected));
        cx.fixed(r3, Hit::DownloadSelected);
        sum_left = r3.right + px(12.0);
    }
    // Summary.
    let searching = s.started.is_some_and(|t| t.elapsed().as_secs() < 25);
    let mut t = if s.query.is_empty() {
        String::new()
    } else if albums {
        let users: std::collections::HashSet<&str> = s.cands.iter().map(|c| c.c.user.as_str()).collect();
        format!("{} from {}", plural(s.cands.len(), "album"), plural(users.len(), "user"))
    } else {
        let users: std::collections::HashSet<&str> = s.files.iter().map(|c| c.user.as_str()).collect();
        format!("{} from {}", plural(s.files.len(), "file"), plural(users.len(), "user"))
    };
    if searching {
        t.push_str(if t.is_empty() { "Searching\u{2026}" } else { " \u{b7} searching\u{2026}" });
    }
    line(g, &t, sum_left, f.top, cr.right - m, f.bottom, if searching { draw::teal() } else { sk.dim }, Font::Normal, dt::RIGHT);
    // Filter chips.
    let y = px(120.0);
    let fp = &s.cfg.filter;
    let mut x = m;
    let mut chip = |label: String, hit: Hit, kind: Pill, cx: &mut Ctx| {
        let r = draw::pill(g, x, y, &label, kind, cx.hot(hit));
        cx.fixed(r, hit);
        x = r.right + px(5.0);
    };
    let q = config::QUALITIES[fp.min_quality.min(3)].0;
    chip("Lossless only".into(), Hit::Lossless, Pill::Toggle(fp.lossless), cx);
    chip(format!("Bitrate \u{2265} {} \u{25BE}", if fp.min_bitrate == 0 { "any".to_string() } else { fp.min_bitrate.to_string() }), Hit::Bitrate, Pill::Toggle(fp.min_bitrate > 0), cx);
    chip(format!("Quality \u{2265} {} \u{25BE}", if fp.min_quality == 0 { "any" } else { q }), Hit::Quality, Pill::Toggle(fp.min_quality > 0), cx);
    chip("Free slot".into(), Hit::FreeSlot, Pill::Toggle(fp.free_slot), cx);
    chip(format!("Queue \u{2264} {} \u{25BE}", if fp.max_queue == 0 { "any".to_string() } else { fp.max_queue.to_string() }), Hit::Queue, Pill::Toggle(fp.max_queue > 0), cx);
    chip("Complete albums".into(), Hit::Complete, Pill::Toggle(albums), cx);
    // Sort, right-aligned.
    let sort = Sort::parse(&s.cfg.sort);
    let sorts = [Sort::Score, Sort::Speed, Sort::Size];
    let widths: Vec<i32> = sorts.iter().map(|o| draw::pill_w(o.label())).collect();
    let mut sx = cr.right - m - widths.iter().sum::<i32>() - px(4.0) * 2;
    if sx > x + px(50.0) {
        line(g, "Sort", sx - px(40.0), y, sx - px(6.0), y + px(22.0), sk.dim, Font::Normal, dt::RIGHT);
        for (o, wd) in sorts.iter().zip(widths) {
            let r = draw::pill(g, sx, y, o.label(), Pill::Toggle(sort == *o), cx.hot(Hit::Sort(*o)));
            cx.fixed(r, Hit::Sort(*o));
            sx += wd + px(4.0);
        }
    }
    if !s.wanted.is_empty() {
        let wy = px(150.0);
        let t = format!("Ranked against {}", s.wanted_label);
        let tw = draw::measure(&t, Font::Normal);
        line(g, &t, m, wy, m + tw + px(4.0), wy + px(20.0), draw::teal(), Font::Normal, dt::LEFT);
        let r = RECT { left: m + tw + px(12.0), top: wy + px(2.0), right: m + tw + px(60.0), bottom: wy + px(18.0) };
        line(g, "Clear", r.left, r.top, r.right, r.bottom, if cx.hot(Hit::ClearWanted) { sk.accent_hi } else { sk.accent }, Font::Bold, dt::LEFT);
        cx.fixed(r, Hit::ClearWanted);
    }
}

/// "1 file", "3 files".
fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// Short preview state for a candidate row: (text, colour).
fn preview_mark(s: &St, user: &str, remote: &str) -> Option<(String, COLORREF)> {
    let sk = skin::cur();
    let p = super::preview_in(s, user, remote)?;
    Some(match &p.state {
        super::cover::PState::Fetching { .. } | super::cover::PState::Waiting => ("Downloading\u{2026}".into(), draw::teal()),
        super::cover::PState::Checking => ("Checking\u{2026}".into(), draw::teal()),
        super::cover::PState::Ready { clean, .. } => (format!("\u{2713} {}\u{d7}{}", clean.width, clean.height), sk.accent),
        super::cover::PState::Failed(_) => ("Refused".into(), rgb(0xF0, 0x6A, 0x4A)),
    })
}

/// Files view: a cover candidate row (picture icon, "Cover" tag, Preview).
#[allow(clippy::too_many_arguments)]
fn paint_flat_cover(g: &mut Canvas, cr: &RECT, s: &St, cx: &mut Ctx, ri: usize, i: usize, y: i32, c: &Cols) {
    let sk = skin::cur();
    let m = margin();
    let h = &s.files[i];
    let hgt = px(FLAT_H);
    let sel = s.fsel.contains(&h.key());
    let hot = s.hover_row == Some(ri);
    let base = skin::mix(sk.list_bg, draw::black(), 0.18);
    if sel {
        g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.30), skin::mix(sk.list_bg, sk.accent, 0.14)));
    } else {
        g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Solid(skin::mix(base, sk.row_text, if hot { 0.06 } else { 0.0 })));
    }
    g.rect(0.0, (y + hgt - 1) as f32, cr.right as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.5)));
    draw::picture_icon(g, (m + px(8.0)) as f32, (y + px(11.0)) as f32, px(18.0) as f32, draw::teal());
    let tx = m + px(44.0);
    let tr = c.files.0 - px(8.0);
    let name = h.file.file_name();
    let nw = draw::measure(name, Font::Bold).min(tr - tx - px(60.0));
    line(g, name, tx, y + px(3.0), tx + nw + px(2.0), y + px(21.0), sk.row_text, Font::Bold, dt::LEFT);
    draw::tag(g, tx + nw + px(8.0), y + px(3.0), px(18.0), "Cover", draw::teal());
    line(g, &format!("{}   \u{b7}   {}", h.user, h.dir()), tx, y + px(20.0), tr, y + px(37.0), sk.dim, Font::Normal, dt::LEFT);
    let mid = (y, y + hgt);
    line(g, &model::fmt_size(h.file.size), c.size.0, mid.0, c.size.1, mid.1, sk.row_text, Font::Normal, dt::RIGHT);
    line(g, &h.file.ext().to_ascii_uppercase(), c.fmt.0, mid.0, c.fmt.1, mid.1, sk.dim, Font::Bold, dt::RIGHT);
    let picked = s.cover_pick.get(&(h.user.clone(), h.dir().to_string())).is_some_and(|(r, _)| *r == h.file.path);
    if picked {
        line(g, "Chosen", c.slot.0, mid.0, c.slot.1, mid.1, sk.accent, Font::Bold, dt::RIGHT);
    } else if let Some((t, col)) = preview_mark(s, &h.user, &h.file.path) {
        line(g, &t, c.speed.0 - px(40.0), mid.0, c.slot.1, mid.1, col, Font::Normal, dt::RIGHT);
    }
    if hot || sel {
        let hit = Hit::FlatPreview(i);
        let r = draw::pill(g, c.dl.0 + px(6.0), y + (hgt - px(22.0)) / 2, "Preview", Pill::Normal, cx.hot(hit));
        cx.content(r, hit);
    }
}

/// Albums view: the "Covers" line of an expanded album.
#[allow(clippy::too_many_arguments)]
fn paint_covers_head(g: &mut Canvas, cr: &RECT, s: &St, cx: &mut Ctx, i: usize, y: i32, _c: &Cols) {
    let sk = skin::cur();
    let m = margin();
    let cd = &s.cands[i];
    let hgt = px(COVERS_H);
    let bg = skin::mix(sk.list_bg, draw::black(), 0.25);
    g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Solid(bg));
    g.rect((m + px(56.0)) as f32, y as f32, (cr.right - 2 * m - px(56.0)) as f32, 1.0, Fill::A(wa(14)));
    let ch = super::choices_in(s, &cd.c.user, &cd.c.dir);
    draw::picture_icon(g, (m + px(44.0)) as f32, (y + px(5.0)) as f32, px(14.0) as f32, draw::teal());
    let key = cd.key();
    let mut t = if ch.candidates.is_empty() { "Covers: no pictures in the results".to_string() } else { format!("Covers ({})", ch.candidates.len()) };
    match s.cover_pick.get(&key) {
        Some((r, _)) => t.push_str(&format!("  \u{b7}  using {}", lime_slsk::model::base_name(r))),
        None if ch.candidates.is_empty() => {}
        None if s.cfg.cover_mode() == config::CoverMode::Auto => t.push_str("  \u{b7}  picked automatically unless you tick one"),
        None => t.push_str("  \u{b7}  tick one to use it, or choose later in Transfers"),
    }
    let tx = m + px(64.0);
    let right = cr.right - m;
    let tw = draw::measure(&t, Font::Bold).min(right - tx);
    line(g, &t, tx, y, tx + tw + px(2.0), y + hgt, draw::teal(), Font::Bold, dt::LEFT);
    let mut x = tx + tw + px(14.0);
    if ch.hidden > 0 {
        let h = format!("{} file{} hidden for safety", ch.hidden, if ch.hidden == 1 { "" } else { "s" });
        let hw = draw::measure(&h, Font::Normal);
        let r = RECT { left: x, top: y + px(3.0), right: x + hw + px(4.0), bottom: y + hgt - px(3.0) };
        line(g, &h, r.left, y, r.right, y + hgt, skin::mix(sk.dim, sk.list_bg, 0.3), Font::Normal, dt::LEFT);
        cx.content(r, Hit::PickerHidden);
        x = r.right + px(14.0);
    }
    if !s.browsed.contains_key(&key) {
        let asking = s.browse_req.contains(&key);
        let label = if asking { format!("Asking {} for the folder\u{2026}", cd.c.user) } else { "Look in the folder".to_string() };
        let lw = draw::measure(&label, Font::Bold);
        let r = RECT { left: x, top: y + px(3.0), right: x + lw + px(4.0), bottom: y + hgt - px(3.0) };
        let hit = Hit::CoversLoad(i);
        line(g, &label, r.left, y, r.right.min(right), y + hgt, if asking { sk.dim } else if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, dt::LEFT);
        if !asking {
            cx.content(r, hit);
        }
    }
}

/// Albums view: one cover candidate (checkbox, icon, tag, Preview).
#[allow(clippy::too_many_arguments)]
fn paint_cover_row(g: &mut Canvas, cr: &RECT, s: &St, cx: &mut Ctx, ri: usize, i: usize, k: usize, y: i32, c: &Cols) {
    let sk = skin::cur();
    let m = margin();
    let cd = &s.cands[i];
    let f = &cd.c.files[k];
    let hgt = px(FILE_H);
    let hot = s.hover_row == Some(ri);
    let bg = skin::mix(sk.list_bg, draw::black(), 0.25);
    g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Solid(bg));
    if hot {
        g.rect((m + px(56.0)) as f32, y as f32, (cr.right - 2 * m - px(56.0)) as f32, hgt as f32, Fill::Solid(skin::mix(bg, sk.row_text, 0.06)));
    }
    let ticked = s.cover_pick.get(&cd.key()).is_some_and(|(r, _)| *r == f.path);
    let tick = Hit::CoverTick(i, k);
    let r = draw::checkbox(g, m + px(64.0), y + (hgt - px(16.0)) / 2, ticked, cx.hot(tick), "", Font::Normal);
    cx.content(RECT { right: r.left + px(18.0), ..r }, tick);
    draw::picture_icon(g, (m + px(88.0)) as f32, (y + px(3.0)) as f32, px(15.0) as f32, draw::teal());
    let tx = m + px(110.0);
    let tr = c.files.0 - px(8.0);
    let name = f.file_name();
    let nw = draw::measure(name, Font::Normal).min(tr - tx - px(60.0));
    line(g, name, tx, y, tx + nw + px(2.0), y + hgt, sk.row_text, Font::Normal, dt::LEFT);
    draw::tag(g, tx + nw + px(8.0), y, hgt, "Cover", draw::teal());
    line(g, &model::fmt_size(f.size), c.size.0, y, c.size.1, y + hgt, sk.dim, Font::Normal, dt::RIGHT);
    line(g, &f.ext().to_ascii_uppercase(), c.fmt.0, y, c.fmt.1, y + hgt, sk.dim, Font::Normal, dt::RIGHT);
    if let Some((t, col)) = preview_mark(s, &cd.c.user, &f.path) {
        line(g, &t, c.speed.0, y, c.slot.1, y + hgt, col, Font::Normal, dt::RIGHT);
    }
    let hit = Hit::CoverPreview(i, k);
    let lw = draw::measure("Preview", Font::Bold);
    let r = RECT { left: c.dl.0 + px(14.0), top: y + px(2.0), right: c.dl.0 + px(18.0) + lw, bottom: y + hgt - px(2.0) };
    line(g, "Preview", r.left, y, r.right, y + hgt, if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, dt::LEFT);
    cx.content(r, hit);
}

/// Width of the cover picker panel.
const PANEL_W: f32 = 340.0;

pub(super) fn picker_rect(s: &St, cr: &RECT) -> RECT {
    let w = px(PANEL_W).min(cr.right - px(40.0));
    RECT { left: cr.right - w - px(12.0), top: head_h(s) + px(8.0), right: cr.right - px(12.0), bottom: cr.bottom - px(12.0) }
}

const HIDDEN_WHY: &str = "Lime only offers plain JPEG, PNG and WebP pictures directly in the album folder, up to 20 MB. Pictures with disguised or program-like names (\u{201C}cover.jpg.exe\u{201D}, \u{201C}front.exe.jpg\u{201D}), other picture types, device names, empty or oversized files are never shown or downloaded.";

/// The cover picker (side panel over the list): preview of the focused
/// candidate, "Use this cover", the folder's safe pictures.
fn paint_picker(g: &mut Canvas, cr: &RECT, s: &mut St, hover: Option<Hit>) {
    let Some(pk) = s.picker.clone() else {
        s.picker_rect = None;
        s.picker_hits.clear();
        return;
    };
    let sk = skin::cur();
    let r = picker_rect(s, cr);
    let mut hits: Vec<(RECT, Hit)> = Vec::new();
    let hot = |h: Hit| hover == Some(h);
    let (pw, ph) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    g.rrect_a(r.left as f32 - 4.0, r.top as f32 - 1.0, pw + 8.0, ph + 8.0, px(12.0) as f32, Fill::A(ka(90)), None);
    g.rrect(r.left as f32, r.top as f32, pw, ph, px(10.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.row_text, 0.09), skin::mix(sk.list_bg, sk.row_text, 0.04)), Some(skin::mix(sk.list_bg, sk.accent, 0.45)));
    let pad = px(14.0);
    let (l, rt) = (r.left + pad, r.right - pad);
    let mut y = r.top + px(10.0);
    line(g, "Album cover", l, y, rt - px(30.0), y + px(24.0), sk.accent, Font::Bold, dt::LEFT);
    let close = RECT { left: rt - px(22.0), top: y, right: rt, bottom: y + px(22.0) };
    line(g, "\u{2715}", close.left, close.top, close.right, close.bottom, if hot(Hit::PickerClose) { sk.accent_hi } else { sk.dim }, Font::Bold, dt::CENTER);
    hits.push((close, Hit::PickerClose));
    y += px(22.0);
    line(g, &format!("{}  \u{b7}  {}", pk.user, lime_slsk::model::base_name(&pk.dir)), l, y, rt, y + px(18.0), sk.dim, Font::Normal, dt::LEFT);
    y += px(20.0);
    // The job this folder belongs to, if any.
    let k = lime_slsk::client::folder_key(&pk.dir);
    if let Some(j) = s.jobs.iter().rev().find(|j| j.cover.as_ref().is_some_and(|t| t.user == pk.user && lime_slsk::client::folder_key(&t.dir) == k)) {
        let st = if j.finished() { "Downloaded" } else { "Downloading" };
        let ct = j.cover_text().unwrap_or_default();
        line(g, &format!("{st}  \u{b7}  {ct}"), l, y, rt, y + px(18.0), draw::teal(), Font::Normal, dt::LEFT);
        y += px(20.0);
    }
    // Preview.
    // The preview gives way so the first pictures of the list (and the
    // hidden-files note) always fit below it in short windows.
    let (n_cand, n_hidden) = {
        let ch = super::choices_in(s, &pk.user, &pk.dir);
        (ch.candidates.len(), ch.hidden)
    };
    let list_need = px(26.0) * n_cand.clamp(1, 3) as i32 + if n_cand > 3 { px(20.0) } else { 0 } + if n_hidden > 0 { px(26.0) } else { 0 };
    let below = px(6.0 + 18.0 + 35.0 + 4.0 + 22.0 + 12.0 + 6.0 + 22.0);
    let room = r.bottom - pad - (y + px(4.0)) - below - list_need;
    let side = (rt - l).min(px(220.0)).min(room).max(px(96.0));
    let bx = l + (rt - l - side) / 2;
    let boxr = RECT { left: bx, top: y + px(4.0), right: bx + side, bottom: y + px(4.0) + side };
    g.rrect(boxr.left as f32, boxr.top as f32, side as f32, side as f32, px(6.0) as f32, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.45)), Some(skin::mix(sk.list_bg, sk.row_text, 0.2)));
    let focus = pk.focus.as_deref().and_then(|f| super::preview_in(s, &pk.user, f));
    let mut ready = false;
    match focus {
        Some(p) => {
            if let Some(t) = p.thumb() {
                let (dx, dy, dw, dh) = lime_ui::fit(t.w, t.h, boxr.left + px(4.0), boxr.top + px(4.0), side - px(8.0), side - px(8.0));
                if let Some(img) = thumb_image(&t) {
                    g.image(&img, &RECT::xywh(dx, dy, dw, dh));
                }
            }
            ready = p.clean().is_some();
            if !ready {
                let col = if matches!(p.state, super::cover::PState::Failed(_)) { rgb(0xF0, 0x6A, 0x4A) } else { draw::teal() };
                let mut tr = RECT { left: boxr.left + px(10.0), top: boxr.top + side / 2 - px(20.0), right: boxr.right - px(10.0), bottom: boxr.top + side / 2 + px(40.0) };
                g.text(&p.status_text(), &mut tr, col, skin::font(Font::Normal), dt::CENTER | dt::WORDBREAK);
            }
        }
        None => {
            let mut tr = RECT { left: boxr.left + px(10.0), top: boxr.top + side / 2 - px(20.0), right: boxr.right - px(10.0), bottom: boxr.top + side / 2 + px(40.0) };
            g.text("Pick a picture below to preview it.", &mut tr, sk.dim, skin::font(Font::Normal), dt::CENTER | dt::WORDBREAK);
        }
    }
    y = boxr.bottom + px(6.0);
    if let Some(p) = focus {
        line(g, lime_slsk::model::base_name(&p.remote), l, y, rt, y + px(18.0), sk.row_text, Font::Bold, dt::CENTER);
        y += px(18.0);
        if ready {
            line(g, &p.status_text(), l, y, rt, y + px(18.0), sk.row_text, Font::Normal, dt::CENTER);
            y += px(17.0);
            line(g, "Checked and re-encoded by Lime", l, y, rt, y + px(16.0), sk.dim, Font::Normal, dt::CENTER);
            y += px(18.0);
        }
    }
    y += px(4.0);
    let use_w = draw::pill_w("Use this cover");
    let close_w = draw::pill_w("Close");
    let bx = l + (rt - l - use_w - close_w - px(6.0)) / 2;
    let ru = draw::pill(g, bx, y, "Use this cover", if ready { Pill::Primary } else { Pill::Disabled }, hot(Hit::PickerUse));
    if ready {
        hits.push((ru, Hit::PickerUse));
    }
    let rc = draw::pill(g, ru.right + px(6.0), y, "Close", Pill::Normal, hot(Hit::PickerClose));
    hits.push((rc, Hit::PickerClose));
    y = ru.bottom + px(12.0);
    g.rect(l as f32, y as f32, (rt - l) as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.5)));
    y += px(6.0);
    // Candidates.
    let ch = super::choices_in(s, &pk.user, &pk.dir);
    let key = (pk.user.clone(), pk.dir.clone());
    let asking = s.browse_req.contains(&key);
    let head = if ch.candidates.is_empty() {
        if asking { format!("Asking {} for the folder\u{2026}", pk.user) } else { "No pictures Lime can offer in this folder.".to_string() }
    } else {
        format!("Pictures in this folder ({})", ch.candidates.len())
    };
    line(g, &head, l, y, rt, y + px(20.0), if asking { draw::teal() } else { sk.row_text }, Font::Bold, dt::LEFT);
    y += px(22.0);
    let rh = px(26.0);
    let bottom_reserve = if ch.hidden > 0 { px(26.0) } else { 0 };
    let mut shown = 0;
    for (ki, f) in ch.candidates.iter().enumerate() {
        // Room for this row, the "+ N more" line if any follow, the note.
        let more = if ki + 1 < ch.candidates.len() { px(20.0) } else { 0 };
        if y + rh + more > r.bottom - pad - bottom_reserve {
            break;
        }
        let row = RECT { left: l - px(4.0), top: y, right: rt + px(4.0), bottom: y + rh };
        let hit = Hit::PickerFocus(ki);
        let focused = pk.focus.as_deref() == Some(f.path.as_str());
        if focused {
            g.rrect(row.left as f32, row.top as f32, (row.right - row.left) as f32, rh as f32, px(5.0) as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.30), skin::mix(sk.list_bg, sk.accent, 0.14)), None);
        } else if hot(hit) {
            g.rrect(row.left as f32, row.top as f32, (row.right - row.left) as f32, rh as f32, px(5.0) as f32, Fill::Solid(skin::mix(sk.list_bg, sk.row_text, 0.10)), None);
        }
        draw::picture_icon(g, l as f32, (y + px(5.0)) as f32, px(16.0) as f32, draw::teal());
        let size = model::fmt_size(f.size);
        let sw = draw::measure(&size, Font::Normal);
        let mark = super::preview_in(s, &pk.user, &f.path).map(|p| if p.clean().is_some() { "\u{2713}" } else if matches!(p.state, super::cover::PState::Failed(_)) { "\u{2715}" } else { "\u{2026}" });
        line(g, f.file_name(), l + px(24.0), y, rt - sw - px(26.0), y + rh, sk.row_text, if focused { Font::Bold } else { Font::Normal }, dt::LEFT);
        line(g, &size, rt - sw - px(20.0), y, rt - px(16.0), y + rh, sk.dim, Font::Normal, dt::RIGHT);
        if let Some(mk) = mark {
            line(g, mk, rt - px(14.0), y, rt, y + rh, sk.accent, Font::Bold, dt::RIGHT);
        }
        hits.push((row, hit));
        y += rh;
        shown += 1;
    }
    if shown < ch.candidates.len() {
        line(g, &format!("+ {} more", ch.candidates.len() - shown), l, y, rt, y + px(18.0), sk.dim, Font::Normal, dt::LEFT);
    }
    if ch.hidden > 0 {
        let t = format!("{} file{} hidden for safety  \u{24D8}", ch.hidden, if ch.hidden == 1 { "" } else { "s" });
        let hy = r.bottom - pad - px(18.0);
        let tw = draw::measure(&t, Font::Normal);
        let hr = RECT { left: l, top: hy, right: l + tw + px(4.0), bottom: hy + px(18.0) };
        line(g, &t, hr.left, hr.top, hr.right, hr.bottom, skin::mix(sk.dim, sk.list_bg, 0.2), Font::Normal, dt::LEFT);
        hits.push((hr, Hit::PickerHidden));
    }
    s.picker_rect = Some(r);
    s.picker_hits = hits;
}

/// The "hidden for safety" explanation next to its note (on hover).
fn paint_hidden_tip(g: &mut Canvas, cr: &RECT, at: RECT) {
    let sk = skin::cur();
    let w = px(300.0).min(cr.right - px(20.0));
    let x = (at.left).min(cr.right - w - px(10.0)).max(px(10.0));
    let h = draw::text_h(HIDDEN_WHY, w - px(20.0), Font::Normal) + px(16.0);
    let y = if at.bottom + h + px(4.0) < cr.bottom { at.bottom + px(4.0) } else { at.top - h - px(4.0) };
    g.rrect(x as f32, y as f32, w as f32, h as f32, px(6.0) as f32, Fill::Solid(skin::mix(sk.list_bg, sk.row_text, 0.16)), Some(skin::mix(sk.list_bg, sk.accent, 0.5)));
    let mut r = RECT { left: x + px(10.0), top: y + px(8.0), right: x + w - px(10.0), bottom: y + h };
    g.text(HIDDEN_WHY, &mut r, sk.row_text, skin::font(Font::Normal), dt::LEFT | dt::WORDBREAK);
}

/// Column layout of a result row (right to left).
struct Cols {
    dl: (i32, i32),
    slot: (i32, i32),
    speed: (i32, i32),
    fmt: (i32, i32),
    size: (i32, i32),
    files: (i32, i32),
}

fn cols(right: i32) -> Cols {
    let mut x = right;
    let mut take = |w: f32| {
        let r = x;
        x -= px(w);
        (x, r - px(8.0))
    };
    let dl = take(104.0);
    let slot = take(84.0);
    let speed = take(78.0);
    let fmt = take(100.0);
    let size = take(72.0);
    let files = take(62.0);
    Cols { dl, slot, speed, fmt, size, files }
}

/// "Download Folder" asked for the listing: a waiting pill until it comes.
fn pending_view(s: &St, key: &(String, String)) -> Option<model::DlView> {
    s.folder_dl.iter().any(|(k, _, _)| k == key).then(|| model::DlView { kind: model::DlKind::Waiting, frac: 0.0, text: "Asking\u{2026}".into(), tip: format!("Asking {} for the full folder listing\u{2026}", key.0), job: usize::MAX, file: None })
}

/// The Download button, or (once clicked) its in-place progress pill:
/// morphs in over 150 ms, pulses when done, tip on hover. Animating pills
/// are remembered for the 30 fps timer.
#[allow(clippy::too_many_arguments)]
pub(super) fn dl_button(g: &mut Canvas, s: &mut St, cx: &mut Ctx, key: (String, String), v: Option<model::DlView>, x: i32, y: i32, w: i32, hit: Hit, show_button: bool, on_sel: bool) {
    let Some(v) = v else {
        if show_button {
            // A lime button would vanish on the lime selection bar.
            let r = draw::pill(g, x, y, "Download", if on_sel { Pill::Normal } else { Pill::Primary }, cx.hot(hit));
            cx.content(r, hit);
        }
        return;
    };
    let now = std::time::Instant::now();
    let e = s.dl_seen.entry(key).or_insert((now, v.kind, now));
    if e.1 != v.kind {
        e.1 = v.kind;
        e.2 = now;
    }
    let morph = (e.0.elapsed().as_secs_f32() / 0.15).min(1.0);
    let since = e.2.elapsed().as_secs_f32();
    let pulse = (v.kind == model::DlKind::Done && e.2 != e.0 && since < 0.6).then_some(since / 0.6);
    let hot = cx.hot(hit);
    let r = draw::dl_pill(g, x, y, w, &v, hot, morph, pulse);
    cx.content(r, hit);
    if morph < 1.0 || pulse.is_some() || v.animated() {
        let pad = px(9.0);
        s.dl_anim.push(RECT { left: r.left - pad, top: r.top - pad, right: r.right + pad, bottom: r.bottom + pad });
    }
    if hot {
        s.dl_tip = Some((r, v.tip.clone()));
    }
}

fn paint_results(g: &mut Canvas, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let top = rows_top(s);
    let scroll = s.scroll[0];
    let total = *s.row_y.last().unwrap_or(&0);
    let c = cols(cr.right - m);
    let hdr_y = top;
    // Visible range.
    let first = row_index_at(s, scroll).unwrap_or(0);
    let selected = s.sel.clone();
    for ri in first..s.rows.len() {
        let y = top + s.row_y[ri] - scroll;
        if y > cr.bottom {
            break;
        }
        match s.rows[ri] {
            RowRef::Group(i) => {
                let cd = &s.cands[i];
                let hgt = px(GROUP_H);
                let is_sel = selected.as_ref() == Some(&cd.key()) && s.sel_files.is_empty();
                let hot = s.hover_row == Some(ri);
                row_bg(g, RECT { left: 0, top: y, right: cr.right, bottom: y + hgt }, i % 2 == 1, is_sel, hot);
                if !is_sel {
                    g.rect(0.0, (y + hgt - 1) as f32, cr.right as f32, 1.0, Fill::A(ka(70)));
                }
                let (ink, ink2) = row_ink(is_sel);
                let open = s.expanded.contains(&cd.key());
                draw::disclosure(g, (m + px(4.0)) as f32, (y + hgt / 2) as f32, open, ink2);
                draw::badge(g, m + px(16.0), y + px(12.0), px(34.0), px(22.0), cd.pct);
                let tx = m + px(60.0);
                let tr = c.files.0 - px(8.0);
                line(g, cd.c.folder_name(), tx, y + px(5.0), tr, y + px(23.0), ink, Font::Bold, dt::LEFT);
                let parent = cd.c.dir.rsplit_once(['\\', '/']).map(|p| p.0).unwrap_or("");
                let mut sub = format!("{}   \u{b7}   {}", cd.c.user, parent);
                if let Some(tl) = &cd.tl {
                    sub = format!("{} of {} wanted   \u{b7}   {sub}", tl.matched.len(), tl.matched.len() + tl.missing.len());
                }
                line(g, &sub, tx, y + px(23.0), tr, y + px(40.0), if is_sel { ink2 } else if cd.tl.as_ref().is_some_and(|t| t.is_complete()) { draw::teal() } else { sk.dim }, Font::Normal, dt::LEFT);
                let mid = (y, y + hgt);
                line(g, &plural(cd.c.track_count(), "file"), c.files.0, mid.0, c.files.1, mid.1, ink, Font::Normal, dt::RIGHT);
                line(g, &model::fmt_size(cd.c.total_size()), c.size.0, mid.0, c.size.1, mid.1, ink, Font::Normal, dt::RIGHT);
                line(g, &cd.format, c.fmt.0, mid.0, c.fmt.1, mid.1, if is_sel { ink } else if cd.c.is_lossless() { draw::teal() } else { sk.row_text }, Font::Bold, dt::RIGHT);
                line(g, &model::fmt_speed(cd.c.avg_speed as u64), c.speed.0, mid.0, c.speed.1, mid.1, ink, Font::Normal, dt::RIGHT);
                let (slot, col) = if cd.c.free_slot { ("Free slot".to_string(), sk.accent) } else { (format!("Queue {}", cd.c.queue_length), skin::mix(sk.row_text, sk.list_bg, 0.3)) };
                line(g, &slot, c.slot.0, mid.0, c.slot.1, mid.1, if is_sel { ink } else { col }, Font::Bold, dt::RIGHT);
                let show = hot || is_sel || selected.as_ref() == Some(&cd.key());
                let key = cd.key();
                let v = model::folder_view(&s.jobs, &key.0, &key.1).or_else(|| pending_view(s, &key));
                dl_button(g, s, cx, key, v, c.dl.0 + px(6.0), y + (hgt - px(22.0)) / 2, c.dl.1 - c.dl.0 - px(6.0), Hit::RowDownload(i), show, is_sel);
            }
            RowRef::Flat(i) if s.files[i].cover => paint_flat_cover(g, cr, s, cx, ri, i, y, &c),
            RowRef::CoversHead(i) => paint_covers_head(g, cr, s, cx, i, y, &c),
            RowRef::Cover(i, k) => paint_cover_row(g, cr, s, cx, ri, i, k, y, &c),
            RowRef::Flat(i) => {
                let h = &s.files[i];
                let hgt = px(FLAT_H);
                let key = h.key();
                let sel = s.fsel.contains(&key);
                let hot = s.hover_row == Some(ri);
                row_bg(g, RECT { left: 0, top: y, right: cr.right, bottom: y + hgt }, i % 2 == 1, sel, hot);
                if !sel {
                    g.rect(0.0, (y + hgt - 1) as f32, cr.right as f32, 1.0, Fill::A(ka(70)));
                }
                let (ink, ink2) = row_ink(sel);
                draw::badge(g, m, y + px(9.0), px(34.0), px(22.0), h.pct);
                let tx = m + px(44.0);
                let tr = c.files.0 - px(8.0);
                if h.wanted {
                    g.ellipse((tx) as f32, (y + px(11.0)) as f32, px(6.0) as f32, px(6.0) as f32, Fill::Solid(if sel { ink } else { sk.accent }), None);
                }
                let title_x = if h.wanted { tx + px(10.0) } else { tx };
                line(g, &model::file_title(&h.file), title_x, y + px(3.0), tr, y + px(21.0), ink, Font::Bold, dt::LEFT);
                let sub = format!("{}   \u{b7}   {}", h.user, h.dir());
                line(g, &sub, tx, y + px(20.0), tr, y + px(37.0), if sel { ink2 } else if h.wanted { draw::teal() } else { sk.dim }, Font::Normal, dt::LEFT);
                let mid = (y, y + hgt);
                if let Some(d) = h.file.duration() {
                    line(g, &model::fmt_len(d), c.files.0, mid.0, c.files.1, mid.1, ink, Font::Normal, dt::RIGHT);
                }
                line(g, &model::fmt_size(h.file.size), c.size.0, mid.0, c.size.1, mid.1, ink, Font::Normal, dt::RIGHT);
                let lossless = lime_slsk::search::is_lossless_ext(&h.file.ext());
                line(g, &h.format(), c.fmt.0, mid.0, c.fmt.1, mid.1, if sel { ink } else if lossless { draw::teal() } else { sk.row_text }, Font::Bold, dt::RIGHT);
                line(g, &model::fmt_speed(h.avg_speed as u64), c.speed.0, mid.0, c.speed.1, mid.1, ink, Font::Normal, dt::RIGHT);
                let (slot, col) = if h.free_slot { ("Free slot".to_string(), sk.accent) } else { (format!("Queue {}", h.queue_length), skin::mix(sk.row_text, sk.list_bg, 0.3)) };
                line(g, &slot, c.slot.0, mid.0, c.slot.1, mid.1, if sel { ink } else { col }, Font::Bold, dt::RIGHT);
                let show = hot || sel;
                let v = model::file_view(&s.jobs, &key.0, &key.1);
                dl_button(g, s, cx, key, v, c.dl.0 + px(6.0), y + (hgt - px(22.0)) / 2, c.dl.1 - c.dl.0 - px(6.0), Hit::FileDownload(i), show, sel);
            }
            RowRef::File(i, k) => {
                let cd = &s.cands[i];
                let f = &cd.c.files[k];
                let hgt = px(FILE_H);
                let sel = selected.as_ref() == Some(&cd.key()) && s.sel_files.contains(&f.path);
                let hot = s.hover_row == Some(ri);
                let bg = skin::mix(sk.list_bg, draw::black(), 0.25);
                g.rect(0.0, y as f32, cr.right as f32, hgt as f32, Fill::Solid(bg));
                if sel || hot {
                    row_bg(g, RECT { left: m + px(56.0), top: y, right: cr.right - m, bottom: y + hgt }, false, sel, hot);
                }
                let (sink, sink2) = row_ink(sel);
                let audio = lime_slsk::search::is_audio_ext(&f.ext());
                let matched = cd.tl.as_ref().is_some_and(|t| t.matched.iter().any(|(_, fi)| *fi == k));
                if matched {
                    g.ellipse((m + px(46.0)) as f32, (y + hgt / 2 - px(3.0)) as f32, px(6.0) as f32, px(6.0) as f32, Fill::Solid(sk.accent), None);
                }
                let ink = if audio { sink } else { sink2 };
                let tx = m + px(64.0);
                line(g, &model::file_title(f), tx, y, c.files.0 - px(8.0), y + hgt, ink, Font::Normal, dt::LEFT);
                if let Some(d) = f.duration() {
                    line(g, &model::fmt_len(d), c.files.0, y, c.files.1, y + hgt, sink2, Font::Normal, dt::RIGHT);
                }
                line(g, &model::fmt_size(f.size), c.size.0, y, c.size.1, y + hgt, sink2, Font::Normal, dt::RIGHT);
                let q = match (f.bitrate(), f.bit_depth(), f.sample_rate()) {
                    (_, Some(b), Some(r)) => format!("{} {b}/{}", f.ext().to_ascii_uppercase(), model::fmt_rate(r)),
                    (Some(br), _, _) => format!("{} {br} kbps", f.ext().to_ascii_uppercase()),
                    _ => f.ext().to_ascii_uppercase(),
                };
                line(g, &q, c.fmt.0, y, c.fmt.1, y + hgt, sink2, Font::Normal, dt::RIGHT);
                if matched {
                    line(g, "wanted", c.slot.0, y, c.slot.1, y + hgt, if sel { sink } else { sk.accent }, Font::Normal, dt::RIGHT);
                }
            }
        }
    }
    // Empty states.
    let albums = s.albums_mode();
    let empty = if albums { s.cands.is_empty() } else { s.files.is_empty() };
    let msg = if s.query.is_empty() {
        Some(if albums {
            "Search the Soulseek network for an artist or album. Complete albums are shown by folder; double-click one to download it. Type -live to leave out live recordings."
        } else {
            "Search the Soulseek network for an artist, album or song. Double-click a file to download it; turn on \u{201C}Complete albums\u{201D} to see whole album folders. Type -live to leave out live recordings, or bitrate>=320 to see only high bitrates."
        }
        .to_string())
    } else if empty {
        Some(if s.started.is_some_and(|t| t.elapsed().as_secs() < 25) {
            "Searching the Soulseek network\u{2026}".into()
        } else if s.token.is_none() && conn::client().is_none() {
            "Not connected.".into()
        } else {
            (if albums { "No complete albums match. Try fewer words, loosen the filters or turn off \u{201C}Complete albums\u{201D}." } else { "No files match. Try fewer words or loosen the filters." }).into()
        })
    } else {
        None
    };
    if let Some(msg) = msg {
        let mut r = RECT { left: m, top: hdr_y + px(40.0), right: cr.right - m, bottom: hdr_y + px(140.0) };
        g.text(&msg, &mut r, sk.dim, skin::font(Font::Big), dt::CENTER | dt::WORDBREAK);
    }
    s.content_h = top + total + px(24.0) + if empty { px(140.0) } else { 0 };
}

fn paint_transfers(g: &mut Canvas, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let scroll = s.scroll[1];
    let mut y = head_h(s) + px(8.0) - scroll;
    let mut trows = Vec::new();
    if s.jobs.is_empty() {
        let mut r = RECT { left: m, top: y + px(40.0), right: cr.right - m, bottom: y + px(140.0) };
        g.text("No downloads yet. Find an album on the Search tab and double-click it.", &mut r, sk.dim, skin::font(Font::Big), dt::CENTER | dt::WORDBREAK);
    }
    for (i, j) in s.jobs.iter().enumerate().rev() {
        let jh = px(JOB_H);
        let card = RECT { left: m - px(6.0), top: y, right: cr.right - m + px(6.0), bottom: y + jh - px(6.0) };
        if card.bottom >= 0 && card.top < cr.bottom {
            g.rrect(card.left as f32, card.top as f32, (card.right - card.left) as f32, (card.bottom - card.top) as f32, px(8.0) as f32, Fill::Vertical(skin::mix(sk.stripe, sk.row_text, 0.05), sk.stripe), Some(skin::mix(sk.list_bg, draw::black(), 0.45)));
            draw::disclosure(g, (m + px(6.0)) as f32, (y + px(16.0)) as f32, j.open, sk.dim);
            // Buttons.
            let fin = j.finished();
            let mut bs: Vec<(&str, Hit, Pill)> = Vec::new();
            if fin && j.ok_count() > 0 && !j.watch && (j.delivered || j.deliver_to.is_none()) {
                bs.push(("Import", Hit::JobImport(i), Pill::Primary));
            }
            if j.failed_count() > 0 {
                bs.push(("Retry", Hit::JobRetry(i), Pill::Normal));
            }
            if !fin {
                bs.push(("Cancel", Hit::JobCancel(i), Pill::Normal));
            }
            bs.push(("Open Folder", Hit::JobOpen(i), Pill::Normal));
            let total_w: i32 = bs.iter().map(|b| draw::pill_w(b.0) + px(6.0)).sum();
            let mut bx = cr.right - m - total_w;
            let left_of_btns = bx;
            for (label, hit, kind) in bs {
                let r = draw::pill(g, bx, y + px(6.0), label, kind, cx.hot(hit));
                cx.content(r, hit);
                bx = r.right + px(6.0);
            }
            let tx = m + px(18.0);
            line(g, &j.name, tx, y + px(4.0), left_of_btns - px(10.0), y + px(22.0), sk.row_text, Font::Bold, dt::LEFT);
            let total = j.total().max(1);
            let frac = j.done_bytes() as f32 / total as f32;
            let bw = (left_of_btns - px(20.0) - tx).clamp(px(120.0), px(420.0));
            let (fill, lo) = if fin && (j.failed_count() > 0 || j.rejected_count() > 0) { (rgb(0xF0, 0x8A, 0x3A), rgb(0x9A, 0x40, 0x10)) } else { (sk.accent_hi, sk.accent_lo) };
            draw::bar(g, tx, y + px(28.0), bw, px(9.0), frac, fill, lo);
            line(g, &format!("{:.0}%", frac * 100.0), tx + bw + px(8.0), y + px(22.0), tx + bw + px(50.0), y + px(43.0), sk.accent, Font::Bold, dt::LEFT);
            // Facts, most important first; whole facts drop when narrow.
            let mut parts = vec![j.state_text(), format!("from {}", j.user), model::fmt_size(j.total())];
            let cover_link = j.cover_link();
            let choose = cover_link.is_some();
            // Small cover indicator: where the album cover came from, or
            // "No cover chosen · Choose…" / "cover: from folder · Change…"
            // (opens the picker).
            if !choose {
                if let Some(ct) = j.cover_text() {
                    parts.push(ct);
                }
            }
            let sx = tx + bw + px(52.0);
            let link = cover_link.unwrap_or("Choose\u{2026}");
            let lw = if choose { draw::measure(link, Font::Bold) + px(6.0) } else { 0 };
            let end = cr.right - m - px(4.0);
            if !choose {
                let sub = draw::fit_join(&parts, "  \u{b7}  ", end - sx, Font::Normal);
                line(g, &sub, sx, y + px(22.0), end, y + px(43.0), sk.dim, Font::Normal, dt::LEFT);
            } else {
                // "… · No cover chosen · Choose…": the note and the link
                // are never cut; only the facts before them shorten.
                let note = if j.cover_choice_open() { "  \u{b7}  No cover chosen  \u{b7}".to_string() } else { format!("  \u{b7}  {}  \u{b7}", j.cover_text().unwrap_or_default()) };
                let note = note.as_str();
                let nw = draw::measure(note, Font::Normal);
                let sub = draw::fit_join(&parts, "  \u{b7}  ", end - lw - nw - px(5.0) - sx, Font::Normal);
                let sw = draw::measure(&sub, Font::Normal);
                let note_x = (sx + sw).min(end - lw - nw - px(5.0)).max(sx);
                line(g, &sub, sx, y + px(22.0), note_x, y + px(43.0), sk.dim, Font::Normal, dt::LEFT);
                line(g, note, note_x, y + px(22.0), note_x + nw + px(2.0), y + px(43.0), sk.dim, Font::Normal, dt::LEFT);
                let lx = note_x + nw + px(5.0);
                let hit = Hit::JobChooseCover(i);
                let r = RECT { left: lx, top: y + px(24.0), right: lx + lw, bottom: y + px(41.0) };
                line(g, link, r.left, y + px(22.0), r.right, y + px(43.0), if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, dt::LEFT);
                cx.content(r, hit);
            }
        }
        trows.push((y + scroll, y + jh + scroll, i, None));
        y += jh;
        if j.open {
            // A waiting state ("Requested", "Queued") is written once for
            // a run of rows in the same state; the rings say the rest.
            let mut prev_wait: Option<String> = None;
            for (k, f) in j.files.iter().enumerate() {
                if let model::Check::Rejected { reason, problem, .. } = &f.check {
                    // A sidecar that isn't text (e.g. a program named .txt)
                    // or a picture that isn't one / won't decode can't be kept.
                    let keepable = !matches!(*problem, lime_slsk::verify::Problem::NotText | lime_slsk::verify::Problem::NotImage);
                    // Rejected: the facts on a second line, actions at the right,
                    // Details (raw data) expanded below on request.
                    let tx0 = m + px(42.0);
                    let det = if f.show_details { super::details_text(j, f) } else { None };
                    let dw = cr.right - m - px(8.0) - tx0 - px(16.0);
                    let dh = det.as_ref().map(|t| draw::text_h(t, dw, Font::Normal) + px(16.0)).unwrap_or(0);
                    let fh = px(TFILE_H + 22.0) + dh;
                    if y + fh >= 0 && y < cr.bottom {
                        let warn = rgb(0xF0, 0x6A, 0x4A);
                        let tx = m + px(30.0);
                        g.rect(tx as f32, y as f32, (cr.right - m - tx) as f32, fh as f32, Fill::Solid(skin::mix(warn, sk.list_bg, 0.9)));
                        // Actions (right to left).
                        let mut ax = cr.right - m - px(4.0);
                        let acts = [(if f.show_details { "Hide Details" } else { "Details" }, Hit::FileDetails(i, k)), ("Find another copy", Hit::FileFindOther(i, k)), ("Delete", Hit::FileDelete(i, k)), ("Keep anyway", Hit::FileKeep(i, k))];
                        let acts = &acts[..if keepable { 4 } else { 3 }];
                        // A rejected folder picture: no other copy to look for.
                        let acts: Vec<(&str, Hit)> = acts.iter().copied().filter(|(_, h)| !(f.is_image() && matches!(h, Hit::FileFindOther(..)))).collect();
                        for (n, &(label, hit)) in acts.iter().enumerate() {
                            let lw = draw::measure(label, Font::Bold);
                            // The Details toggle keeps the width of its longer
                            // label: nothing left of it moves when it flips.
                            let slot = if n == 0 { draw::measure("Hide Details", Font::Bold) } else { lw };
                            let r = RECT { left: ax - lw, top: y + px(1.0), right: ax, bottom: y + px(TFILE_H) - px(1.0) };
                            line(g, label, r.left, y, r.right + px(2.0), y + px(TFILE_H), if cx.hot(hit) { sk.accent_hi } else { sk.accent }, Font::Bold, dt::LEFT);
                            cx.content(r, hit);
                            ax -= slot + px(14.0);
                        }
                        // "Rejected" in the state column of the other rows.
                        let bx = tx + px(310.0).max((cr.right - tx - m) / 3 + px(10.0));
                        let d = px(13.0);
                        crate::status::icon_failed(g, tx as f32, (y + (px(TFILE_H) - d) / 2) as f32, d as f32);
                        line(g, f.name(), tx + px(20.0), y, bx - px(10.0), y + px(TFILE_H), sk.row_text, Font::Normal, dt::LEFT);
                        line(g, "Rejected", bx, y, ax, y + px(TFILE_H), warn, Font::Bold, dt::LEFT);
                        line(g, &format!("{}: {reason}", f.name()), tx + px(12.0), y + px(TFILE_H), cr.right - m, y + px(TFILE_H + 20.0), skin::mix(warn, sk.row_text, 0.35), Font::Normal, dt::LEFT);
                        if let Some(t) = &det {
                            let by = y + px(TFILE_H + 22.0);
                            g.rrect(tx0 as f32, by as f32, (dw + px(16.0)) as f32, (dh - px(6.0)) as f32, px(4.0) as f32, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.45)), Some(skin::mix(sk.list_bg, warn, 0.35)));
                            let mut r = RECT { left: tx0 + px(8.0), top: by + px(5.0), right: tx0 + px(8.0) + dw, bottom: by + dh };
                            g.text(t, &mut r, skin::mix(sk.row_text, sk.list_bg, 0.2), skin::font(Font::Normal), dt::LEFT | dt::WORDBREAK | dt::NOPREFIX);
                        }
                        g.rect(tx as f32, (y + fh - 1) as f32, (cr.right - m - tx) as f32, 1.0, Fill::A(wa(10)));
                    }
                    trows.push((y + scroll, y + fh + scroll, i, Some(k)));
                    y += fh;
                    prev_wait = None;
                    continue;
                }
                let fh = px(TFILE_H);
                if y + fh >= 0 && y < cr.bottom {
                    let tx = m + px(30.0);
                    if k % 2 == 1 {
                        row_bg(g, RECT { left: tx - px(6.0), top: y, right: cr.right - m, bottom: y + fh }, true, false, false);
                    }
                    // Like the song list: a status icon, the name, then
                    // plain columns (format, length) and the size. Normal
                    // text for files that are fine; only problems take a
                    // colour.
                    let d = px(13.0);
                    let (ix, iy) = (tx as f32, (y + (fh - d) / 2) as f32);
                    line(g, f.name(), tx + px(20.0), y, tx + px(300.0).max((cr.right - tx - m) / 3), y + fh, sk.row_text, Font::Normal, dt::LEFT);
                    let bx = tx + px(310.0).max((cr.right - tx - m) / 3 + px(10.0));
                    let total = f.info.as_ref().and_then(|i| i.size).unwrap_or(f.size).max(1);
                    let end = cr.right - m - px(80.0);
                    let warn = rgb(0xF2, 0xB2, 0x2E);
                    let bad = rgb(0xF0, 0x6A, 0x4A);
                    let mut wait = None;
                    match (f.state(), &f.check) {
                        (Some(DownloadState::Completed), model::Check::Passed(sum)) => {
                            crate::status::icon_check(g, ix, iy, d as f32);
                            let (fmt, len, notes) = model::check_columns(sum);
                            line(g, &fmt, bx, y, bx + px(104.0), y + fh, sk.row_text, Font::Normal, dt::LEFT);
                            line(g, &len, bx + px(104.0), y, bx + px(140.0), y + fh, sk.row_text, Font::Normal, dt::RIGHT);
                            line(g, &notes, bx + px(150.0), y, end, y + fh, sk.dim, Font::Normal, dt::LEFT);
                        }
                        (Some(DownloadState::Completed), model::Check::Kept) => {
                            crate::status::icon_warn(g, ix, iy, d as f32);
                            line(g, "Kept anyway", bx, y, end, y + fh, warn, Font::Normal, dt::LEFT);
                        }
                        (Some(DownloadState::Completed), model::Check::Deleted) => {
                            crate::status::icon_failed(g, ix, iy, d as f32);
                            line(g, "Rejected and deleted", bx, y, end, y + fh, bad, Font::Normal, dt::LEFT);
                        }
                        // Being checked: the icon says it; the folder line
                        // counts them ("checking 4 files…").
                        (Some(DownloadState::Completed), _) => crate::status::icon_busy(g, ix, iy, d as f32),
                        (Some(DownloadState::Failed { reason }), _) => {
                            crate::status::icon_failed(g, ix, iy, d as f32);
                            line(g, &format!("Failed: {reason}"), bx, y, end, y + fh, bad, Font::Normal, dt::LEFT);
                        }
                        (Some(DownloadState::Cancelled), _) => {
                            crate::status::icon_wait(g, ix, iy, d as f32);
                            line(g, "Cancelled", bx, y, end, y + fh, sk.dim, Font::Normal, dt::LEFT);
                        }
                        (Some(DownloadState::Transferring), _) => {
                            crate::status::icon_download(g, ix, iy, d as f32);
                            let frac = f.done() as f32 / total as f32;
                            draw::bar(g, bx, y + (fh - px(8.0)) / 2, px(140.0), px(8.0), frac, skin::mix(draw::teal(), rgb(255, 255, 255), 0.25), skin::mix(draw::teal(), draw::black(), 0.3));
                            line(g, &f.state_text(), bx + px(150.0), y, end, y + fh, sk.row_text, Font::Normal, dt::LEFT);
                        }
                        // Waiting (queued, connecting, retrying): dim.
                        _ => {
                            crate::status::icon_wait(g, ix, iy, d as f32);
                            let st = f.state_text();
                            if prev_wait.as_deref() != Some(st.as_str()) {
                                line(g, &st, bx, y, end, y + fh, sk.dim, Font::Normal, dt::LEFT);
                            }
                            wait = Some(st);
                        }
                    }
                    prev_wait = wait;
                    line(g, &model::fmt_size(total), cr.right - m - px(76.0), y, cr.right - m, y + fh, sk.dim, Font::Normal, dt::RIGHT);
                }
                trows.push((y + scroll, y + fh + scroll, i, Some(k)));
                y += fh;
            }
            y += px(8.0);
        }
    }
    s.trows = trows;
    s.content_h = y + scroll + px(20.0);
}

fn paint_uploads(g: &mut Canvas, cr: &RECT, s: &mut St, _cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    let scroll = s.scroll[2];
    let mut y = head_h(s) + px(8.0) - scroll;
    if s.uploads.is_empty() {
        let mut r = RECT { left: m, top: y + px(40.0), right: cr.right - m, bottom: y + px(140.0) };
        g.text("Nobody is downloading from you right now.", &mut r, sk.dim, skin::font(Font::Big), dt::CENTER | dt::WORDBREAK);
    }
    for u in s.uploads.iter().rev() {
        let fh = px(TFILE_H);
        line(g, &u.user, m, y, m + px(140.0), y + fh, sk.row_text, Font::Bold, dt::LEFT);
        let name = lime_slsk::model::base_name(&u.remote_path);
        line(g, name, m + px(150.0), y, cr.right - m - px(360.0), y + fh, sk.row_text, Font::Normal, dt::LEFT);
        let frac = u.bytes_done as f32 / u.size.max(1) as f32;
        draw::bar(g, cr.right - m - px(350.0), y + px(8.0), px(140.0), px(8.0), frac, sk.accent_hi, sk.accent_lo);
        let st = match &u.state {
            lime_slsk::UploadState::Queued => "Queued".to_string(),
            lime_slsk::UploadState::Requested => "Requested".into(),
            lime_slsk::UploadState::Transferring => "Uploading".into(),
            lime_slsk::UploadState::Completed => "Completed".into(),
            lime_slsk::UploadState::Failed { reason } => format!("Failed: {reason}"),
            lime_slsk::UploadState::Cancelled => "Cancelled".into(),
        };
        line(g, &st, cr.right - m - px(200.0), y, cr.right - m, y + fh, sk.dim, Font::Normal, dt::LEFT);
        y += fh;
    }
    s.content_h = y + scroll + px(20.0);
}

const AGREEMENT: &[&str] = &[
    "Soulseek is a third-party peer-to-peer network with its own rules and community guidelines. Lime is not affiliated with it; Lime only connects you to it.",
    "Searches and downloads happen directly between you and other users. Lime\u{2019}s authors do not host, provide, index or check any content on the network and are not responsible for how you use it.",
    "You are responsible for complying with copyright law and the other laws of your country for everything you download or share.",
    "Sharing is off unless you turn it on in Preferences \u{25B8} Soulseek \u{25B8} Sharing. While you are connected, other users can see your username and IP address.",
];

fn paint_agreement(g: &mut Canvas, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let scroll = s.scroll[0];
    let cw = (cr.right - 2 * px(40.0)).min(px(640.0));
    let x = (cr.right - cw) / 2;
    let mut y = px(36.0) - scroll;
    // Emblem: lock in a glossy disc.
    let d = px(58.0);
    g.ellipse(x as f32, y as f32, d as f32, d as f32, Fill::Vertical(skin::mix(sk.list_bg, sk.accent, 0.35), skin::mix(sk.list_bg, draw::black(), 0.4)), Some(skin::mix(sk.accent, draw::black(), 0.3)));
    g.ellipse(x as f32 + 4.0, y as f32 + 3.0, d as f32 - 8.0, (d / 2) as f32, Fill::VA(wa(60), wa(4)), None);
    draw::padlock(g, (x + d / 2) as f32, (y + d / 2 + px(3.0)) as f32, 2.0, sk.accent_hi);
    let tx = x + d + px(18.0);
    line(g, "Soulseek", tx, y + px(4.0), x + cw, y + px(30.0), sk.accent, Font::Big, dt::LEFT);
    line(g, "Search the Soulseek network and download music shared by other users.", tx, y + px(30.0), x + cw, y + px(50.0), sk.dim, Font::Normal, dt::LEFT);
    y += d + px(24.0);
    line(g, "Before you enable Soulseek", x, y, x + cw, y + px(20.0), sk.row_text, Font::Bold, dt::LEFT);
    y += px(28.0);
    for p in AGREEMENT {
        g.ellipse(x as f32 + 2.0, (y + px(5.0)) as f32, px(6.0) as f32, px(6.0) as f32, Fill::Solid(draw::teal()), None);
        y += para(g, p, x + px(18.0), y, cw - px(18.0), sk.row_text, Font::Normal) + px(12.0);
    }
    y += px(6.0);
    let r = draw::checkbox(g, x, y, s.agree, cx.hot(Hit::Agree), "I understand and agree", Font::Bold);
    cx.content(r, Hit::Agree);
    y += px(34.0);
    let r = draw::pill(g, x, y, "Enable Soulseek", if s.agree { Pill::Primary } else { Pill::Disabled }, cx.hot(Hit::Enable));
    if s.agree {
        cx.content(r, Hit::Enable);
    }
    y += px(34.0);
    let note = format!("Agreement version {}. You can turn Soulseek off again at any time in Preferences \u{25B8} Soulseek.", config::TERMS_VERSION);
    y += para(g, &note, x, y, cw, sk.dim, Font::Normal);
    s.content_h = y + scroll + px(30.0);
}

fn paint_login(g: &mut Canvas, cr: &RECT, s: &mut St, cx: &mut Ctx) {
    let sk = skin::cur();
    let m = margin();
    line(g, "Soulseek", m, px(8.0), m + px(160.0), px(38.0), sk.accent, Font::Big, dt::LEFT);
    let tw = draw::measure("Soulseek", Font::Big);
    let st = conn::status();
    let lx = m + tw + px(20.0);
    draw::light(g, lx as f32, px(23.0) as f32, status_color(&st));
    line(g, &st.text(), lx + px(12.0), px(12.0), cr.right - m, px(34.0), skin::mix(sk.row_text, sk.list_bg, 0.15), Font::Normal, dt::LEFT);
    g.rect(0.0, px(48.0) as f32, cr.right as f32, 1.0, Fill::Solid(skin::mix(sk.list_bg, draw::black(), 0.6)));
    let cw = (cr.right - 2 * m).min(px(560.0));
    let mut y = px(66.0);
    line(g, "Sign in to Soulseek", m, y, m + cw, y + px(20.0), sk.row_text, Font::Bold, dt::LEFT);
    y += px(24.0);
    para(g, remember_note(), m, y, cw, sk.dim, Font::Normal);
    let (ru, rp) = login_fields();
    line(g, "Username", m, ru.top, ru.left - px(10.0), ru.bottom, sk.row_text, Font::Normal, dt::LEFT);
    line(g, "Password", m, rp.top, rp.left - px(10.0), rp.bottom, sk.row_text, Font::Normal, dt::LEFT);
    field(g, ru, field_focused(Field::User));
    field(g, rp, field_focused(Field::Pass));
    let mut y = rp.bottom + px(14.0);
    let r = draw::checkbox(g, ru.left, y, s.remember_ui, cx.hot(Hit::Remember), "Remember me on this computer", Font::Normal);
    cx.fixed(r, Hit::Remember);
    y += px(32.0);
    let busy = matches!(st, conn::Status::Connecting);
    let r = draw::pill(g, ru.left, y, if busy { "Connecting\u{2026}" } else { "Connect" }, if busy { Pill::Disabled } else { Pill::Primary }, cx.hot(Hit::Login));
    if !busy {
        cx.fixed(r, Hit::Login);
    }
    let r2 = draw::pill(g, r.right + px(6.0), y, "Preferences\u{2026}", Pill::Normal, cx.hot(Hit::Prefs));
    cx.fixed(r2, Hit::Prefs);
    y += px(36.0);
    if let conn::Status::Error(e) = &st {
        para(g, e, ru.left, y, cw - (ru.left - m), rgb(0xF0, 0x6A, 0x4A), Font::Normal);
        y += px(24.0);
    }
    if !s.note.is_empty() {
        para(g, &s.note, ru.left, y, cw - (ru.left - m), sk.dim, Font::Normal);
        y += px(24.0);
    }
    if super::mock::enabled() {
        para(g, "Test mode (LIME_SLSK_MOCK=1): connects to a local mock server on 127.0.0.1 only.", ru.left, y, cw - (ru.left - m), draw::teal(), Font::Normal);
    }
    s.content_h = 0;
}

// ---------------------------------------------------------------- input --

fn client_h() -> i32 {
    with(|s| s.size.1).unwrap_or(0)
}

fn scroll_to(y: i32) {
    let h = client_h();
    with(|s| {
        let t = s.tab as usize;
        let t = if s.page() == Page::Main { t } else { 0 };
        s.scroll[t] = y.clamp(0, (s.content_h - h).max(0));
    });
    super::refresh();
}

fn hit_at(x: i32, y: i32) -> Option<Hit> {
    with(|s| {
        if s.picker_rect.filter(|r| s.page() == Page::Main && r.contains(x, y)).is_some() {
            return s.picker_hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h);
        }
        let header = y < head_h(s) || s.page() == Page::Login;
        let yy = if header { y } else { y + s.scroll() };
        s.hits.iter().rev().find(|(r, _, fixed)| *fixed == header && x >= r.left && x < r.right && yy >= r.top && yy < r.bottom).map(|(_, h, _)| *h)
    })
    .flatten()
}

/// Client point over the open cover picker (it swallows clicks).
fn over_picker(x: i32, y: i32) -> bool {
    with(|s| s.page() == Page::Main && s.picker_rect.is_some_and(|r| r.contains(x, y))).unwrap_or(false)
}

/// Results row under client y (search tab).
fn result_row_at(y: i32) -> Option<usize> {
    with(|s| {
        if s.page() != Page::Main || s.tab != Tab::Search || y < head_h(s) {
            return None;
        }
        row_index_at(s, y - rows_top(s) + s.scroll[0])
    })
    .flatten()
}

fn transfer_row_at(y: i32) -> Option<(usize, Option<usize>)> {
    with(|s| {
        if s.page() != Page::Main || s.tab != Tab::Transfers || y < head_h(s) {
            return None;
        }
        let yy = y + s.scroll[1];
        s.trows.iter().find(|(t, b, _, _)| yy >= *t && yy < *b).map(|(_, _, j, f)| (*j, *f))
    })
    .flatten()
}

/// A context / drop-down menu at the pointer: `items` are (id, label,
/// enabled, checked); id 0 is a separator; `then` gets the chosen id.
pub(super) fn popup(items: &[(usize, String, bool, bool)], then: impl Fn(usize) + 'static) {
    let then = Rc::new(then);
    let menu: Vec<Item> = items
        .iter()
        .map(|(id, t, enabled, checked)| {
            if *id == 0 {
                return Item::sep();
            }
            let id = *id;
            let f = then.clone();
            Item::new(t.replace('&', ""), move || f(id)).enabled(*enabled).checked(*checked)
        })
        .collect();
    let (x, y) = with(|s| s.pointer).unwrap_or((0, 0));
    popup::popup(x, y, menu);
}

fn filter_changed() {
    super::save_cfg();
    super::rebuild();
}

fn click(hit: Hit) {
    match hit {
        Hit::Agree => {
            with(|s| s.agree = !s.agree);
        }
        Hit::Enable => super::accept_terms(),
        Hit::Remember => {
            with(|s| s.remember_ui = !s.remember_ui);
        }
        Hit::Login => submit_login(),
        Hit::Connect => {
            if with(|s| super::have_password(&s.cfg)).unwrap_or(false) {
                super::connect_saved();
            } else {
                super::conn::disconnect();
            }
        }
        Hit::Disconnect => super::disconnect(),
        Hit::Prefs => super::prefs::open(false),
        Hit::Tab(t) => {
            with(|s| s.tab = t);
            sync_children();
        }
        Hit::DoSearch => submit_search(),
        Hit::History => {
            let hist = with(|s| s.cfg.history.clone()).unwrap_or_default();
            let mut items: Vec<(usize, String, bool, bool)> = hist.iter().enumerate().map(|(i, h)| (i + 1, h.clone(), true, false)).collect();
            items.push((0, String::new(), false, false));
            items.push((999, "Clear Search History".into(), true, false));
            popup(&items, move |k| match k {
                999 => {
                    with(|s| s.cfg.history.clear());
                    super::save_cfg();
                    super::refresh();
                }
                k => {
                    if let Some(q) = hist.get(k - 1) {
                        with(|s| s.complete_override = None);
                        super::start_search(q, Vec::new(), String::new());
                    }
                }
            });
        }
        Hit::Lossless => {
            with(|s| s.cfg.filter.lossless = !s.cfg.filter.lossless);
            filter_changed();
        }
        Hit::FreeSlot => {
            with(|s| s.cfg.filter.free_slot = !s.cfg.filter.free_slot);
            filter_changed();
        }
        Hit::Complete => {
            // Albums <-> files; the choice is remembered (soulseek.json).
            with(|s| {
                s.cfg.filter.complete = !s.albums_mode();
                s.complete_override = None;
                s.scroll[0] = 0;
                s.hover_row = None;
            });
            filter_changed();
        }
        Hit::Bitrate => {
            let cur = with(|s| s.cfg.filter.min_bitrate).unwrap_or(0);
            let items: Vec<_> = config::BITRATES.iter().enumerate().map(|(i, b)| (i + 1, if *b == 0 { "Any bitrate".to_string() } else { format!("At least {b} kbps (lossy files)") }, true, *b == cur)).collect();
            popup(&items, |k| {
                if let Some(b) = k.checked_sub(1).and_then(|i| config::BITRATES.get(i)) {
                    with(|s| s.cfg.filter.min_bitrate = *b);
                    filter_changed();
                }
            });
        }
        Hit::Quality => {
            let cur = with(|s| s.cfg.filter.min_quality).unwrap_or(0);
            let items: Vec<_> = config::QUALITIES.iter().enumerate().map(|(i, q)| (i + 1, if i == 0 { "Any sample rate / bit depth".to_string() } else { format!("At least {} (bits/kHz)", q.0) }, true, i == cur)).collect();
            popup(&items, |k| {
                if let Some(i) = k.checked_sub(1) {
                    with(|s| s.cfg.filter.min_quality = i.min(3));
                    filter_changed();
                }
            });
        }
        Hit::Queue => {
            let cur = with(|s| s.cfg.filter.max_queue).unwrap_or(0);
            let items: Vec<_> = config::QUEUES.iter().enumerate().map(|(i, q)| (i + 1, if *q == 0 { "Any queue length".to_string() } else { format!("At most {q} waiting") }, true, *q == cur)).collect();
            popup(&items, |k| {
                if let Some(q) = k.checked_sub(1).and_then(|i| config::QUEUES.get(i)) {
                    with(|s| s.cfg.filter.max_queue = *q);
                    filter_changed();
                }
            });
        }
        Hit::Sort(o) => {
            with(|s| {
                s.cfg.sort = o.name().into();
                model::sort_cands(&mut s.cands, o);
                model::sort_files(&mut s.files, o);
                layout_rows_in(s);
            });
            super::save_cfg();
        }
        Hit::ClearWanted => {
            with(|s| {
                s.wanted.clear();
                s.wanted_label.clear();
            });
            sync_children();
            super::rebuild();
        }
        Hit::RowDownload(i) => {
            let v = with(|s| s.cands.get(i).and_then(|c| model::folder_view(&s.jobs, &c.c.user, &c.c.dir))).flatten();
            match v {
                Some(v) => dl_click(v),
                None => super::download_cand(i),
            }
        }
        Hit::FileDownload(i) => {
            let v = with(|s| s.files.get(i).and_then(|h| model::file_view(&s.jobs, &h.user, &h.file.path))).flatten();
            match v {
                Some(v) => dl_click(v),
                None => super::download_file_row(i),
            }
        }
        Hit::DownloadSelected => super::download_files_sel(),
        Hit::ClearFinished => super::clear_finished(),
        Hit::OpenDownloads => {
            if let Some(d) = with(|s| s.cfg.download_dir()) {
                super::open_path(&d);
            }
        }
        Hit::JobCancel(i) => super::job_cancel(i),
        Hit::JobRetry(i) => super::job_retry(i),
        Hit::JobOpen(i) => super::job_open_folder(i),
        Hit::BrowseBack => super::browse::back(),
        Hit::BrowseUp => super::browse::up(),
        Hit::BrowseDlSel => super::browse::download_selected(),
        Hit::BrowseDlFolder => {
            let v = with(|s| s.browse.as_ref().and_then(|b| model::folder_view(&s.jobs, &b.user, &b.sel_dir))).flatten();
            match v {
                Some(v) => dl_click(v),
                None => super::browse::download_folder(),
            }
        }
        Hit::BrowseRetry => super::browse::retry(),
        Hit::CoversLoad(i) => {
            if let Some(c) = super::cand(i) {
                let key = (c.c.user.clone(), c.c.dir.clone());
                if let Some(cl) = conn::client() {
                    cl.browse_folder(&key.0, &key.1);
                    with(|s| s.browse_req.insert(key));
                }
            }
        }
        Hit::CoverTick(i, k) => {
            if let Some(c) = super::cand(i) {
                if let Some(f) = c.c.files.get(k) {
                    super::toggle_pick(&c.c.user, &c.c.dir, &f.path, f.size);
                }
            }
        }
        Hit::CoverPreview(i, k) => {
            if let Some(c) = super::cand(i) {
                if let Some(f) = c.c.files.get(k) {
                    super::open_picker(&c.c.user, &c.c.dir, Some((f.path.clone(), f.size)));
                }
            }
        }
        Hit::FlatPreview(i) => {
            if let Some(h) = with(|s| s.files.get(i).cloned()).flatten() {
                super::open_picker(&h.user, h.dir(), Some((h.file.path.clone(), h.file.size)));
            }
        }
        Hit::BrowsePreview(i) => super::browse::preview(i),
        Hit::JobChooseCover(i) => super::job_choose_cover(i),
        Hit::PickerClose => super::close_picker(),
        Hit::PickerUse => super::picker_use(),
        Hit::PickerHidden => {}
        Hit::PickerFocus(k) => {
            let f = with(|s| s.picker.as_ref().and_then(|p| super::choices_in(s, &p.user, &p.dir).candidates.get(k).cloned())).flatten();
            if let Some(f) = f {
                super::picker_focus(f.path, f.size);
            }
        }
        Hit::JobImport(i) => {
            // The delivered folder (only checked files), else staging.
            if let Some(d) = with(|s| s.jobs.get(i).map(|j| if j.delivered { j.deliver_to.clone().unwrap_or(j.dest.clone()) } else { j.dest.clone() })).flatten() {
                super::import_folder(d);
            }
        }
        Hit::FileKeep(i, k) => super::file_keep(i, k),
        Hit::FileDelete(i, k) => super::file_delete(i, k),
        Hit::FileFindOther(i, k) => super::file_find_other(i, k),
        Hit::FileDetails(i, k) => super::file_details(i, k),
    }
    super::refresh();
}

/// A progress pill was clicked: Cancel / Show in Transfers while it runs;
/// open the folder when done; Details / Retry after a problem.
pub(super) fn dl_click(v: model::DlView) {
    if v.job == usize::MAX {
        return;
    }
    fn show(job: usize) {
        with(|s| {
            s.tab = Tab::Transfers;
            if let Some(j) = s.jobs.get_mut(job) {
                j.open = true;
            }
        });
        sync_children();
        super::refresh();
    }
    if v.active() {
        popup(&[(1, "Cancel Download".into(), true, false), (2, "Show in Transfers".into(), true, false)], move |k| match k {
            1 => match v.file {
                Some(f) => super::file_cancel(v.job, f),
                None => super::job_cancel(v.job),
            },
            2 => show(v.job),
            _ => {}
        });
        return;
    }
    match (v.kind, v.file) {
        (model::DlKind::Done, _) => super::job_open_folder(v.job),
        (_, Some(k)) => {
            let rejected = with(|s| s.jobs.get(v.job).and_then(|j| j.files.get(k)).is_some_and(|f| f.check.rejected())).unwrap_or(false);
            if rejected {
                super::file_details(v.job, k);
            } else {
                popup(&[(1, "Retry".into(), true, false), (2, "Show in Transfers".into(), true, false)], move |c| match c {
                    1 => super::file_retry(v.job, k),
                    2 => show(v.job),
                    _ => {}
                });
            }
        }
        (_, None) => {
            let failed = with(|s| s.jobs.get(v.job).is_some_and(|j| j.failed_count() > 0)).unwrap_or(false);
            let mut items = vec![(2, "Show in Transfers".to_string(), true, false)];
            if failed {
                items.insert(0, (1, "Retry Failed Files".to_string(), true, false));
            }
            popup(&items, move |c| match c {
                1 => super::job_retry(v.job),
                2 => show(v.job),
                _ => {}
            });
        }
    }
}

fn submit_search() {
    let q = get_text(Field::Search);
    // A new query typed by hand drops the missing-tracks ranking.
    let keep = with(|s| s.query == q.trim()).unwrap_or(false);
    let (wanted, label) = if keep { with(|s| (s.wanted.clone(), s.wanted_label.clone())).unwrap_or_default() } else { (Vec::new(), String::new()) };
    if !keep {
        // Back to the user's own albums/files choice.
        with(|s| s.complete_override = None);
    }
    super::start_search(&q, wanted, label);
}

fn submit_login() {
    let remember = with(|s| s.remember_ui).unwrap_or(false);
    let user = get_text(Field::User);
    let pass = get_text(Field::Pass);
    set_text(Field::Pass, "");
    super::login(user, pass, remember);
}

/// Click on a result row: select (Cmd/Ctrl toggles files), disclosure
/// toggles.
fn row_click(ri: usize, x: i32, double: bool, mods: Mods) {
    let ctrl = mods.cmd;
    let m = margin();
    let mut download = None;
    let mut cover_act: Option<(String, String, lime_slsk::FileEntry, bool)> = None;
    with(|s| {
        let Some(r) = s.rows.get(ri).copied() else { return };
        match r {
            RowRef::Flat(i) => {
                let shift = mods.shift;
                let Some(key) = s.files.get(i).map(|f| f.key()) else { return };
                let anchor = s.fanchor.as_ref().and_then(|a| s.files.iter().position(|f| &f.key() == a));
                if shift && anchor.is_some() {
                    let a = anchor.unwrap_or(i);
                    if !ctrl {
                        s.fsel.clear();
                    }
                    for f in &s.files[a.min(i)..=a.max(i)] {
                        s.fsel.insert(f.key());
                    }
                } else if ctrl {
                    if !s.fsel.remove(&key) {
                        s.fsel.insert(key.clone());
                    }
                    s.fanchor = Some(key);
                } else {
                    if !(double && s.fsel.contains(&key)) {
                        s.fsel.clear();
                        s.fsel.insert(key.clone());
                    }
                    s.fanchor = Some(key);
                }
                if double {
                    download = Some(usize::MAX / 2 - 1);
                }
                return;
            }
            RowRef::Group(i) => {
                let key = s.cands[i].key();
                if x < m + px(14.0) {
                    if !s.expanded.remove(&key) {
                        s.expanded.insert(key.clone());
                    }
                } else if double {
                    download = Some(i);
                }
                if s.sel.as_ref() != Some(&key) {
                    s.sel_files.clear();
                }
                s.sel = Some(key);
                s.sel_files.clear();
            }
            RowRef::CoversHead(_) => return,
            RowRef::Cover(i, k) => {
                let c = &s.cands[i];
                let f = c.c.files[k].clone();
                cover_act = Some((c.c.user.clone(), c.c.dir.clone(), f, double));
                return;
            }
            RowRef::File(i, k) => {
                let key = s.cands[i].key();
                let path = s.cands[i].c.files[k].path.clone();
                if s.sel.as_ref() != Some(&key) || !ctrl {
                    s.sel_files.clear();
                }
                s.sel = Some(key);
                if ctrl && s.sel_files.contains(&path) {
                    s.sel_files.remove(&path);
                } else {
                    s.sel_files.insert(path);
                }
                if double {
                    download = Some(usize::MAX - i);
                }
            }
        }
        layout_rows_in(s);
    });
    if let Some((user, dir, f, double)) = cover_act {
        // Click ticks the candidate; double-click previews it.
        if double {
            super::open_picker(&user, &dir, Some((f.path, f.size)));
        } else {
            super::toggle_pick(&user, &dir, &f.path, f.size);
        }
        super::refresh();
        return;
    }
    // Double-click on a files view cover row: preview, not download.
    if download == Some(usize::MAX / 2 - 1) {
        let cover = with(|s| s.fanchor.as_ref().and_then(|k| s.files.iter().find(|f| &f.key() == k).filter(|f| f.cover).cloned())).flatten();
        if let Some(h) = cover {
            super::open_picker(&h.user, h.dir(), Some((h.file.path.clone(), h.file.size)));
            super::refresh();
            return;
        }
    }
    match download {
        Some(i) if i == usize::MAX / 2 - 1 => super::download_files_sel(),
        Some(i) if i > usize::MAX / 2 => super::download_selected(usize::MAX - i),
        Some(i) => super::download_cand(i),
        None => {}
    }
    super::refresh();
}

/// Files view context menu.
fn flat_menu(i: usize) {
    let Some((n, user, dir)) = with(|s| {
        let h = s.files.get(i)?;
        let key = h.key();
        let (user, dir) = (h.user.clone(), h.dir().to_string());
        if !s.fsel.contains(&key) {
            s.fsel.clear();
            s.fsel.insert(key.clone());
            s.fanchor = Some(key);
        }
        Some((s.fsel.len(), user, dir))
    })
    .flatten() else {
        return;
    };
    super::refresh();
    let connected = conn::client().is_some();
    let items = vec![
        (1, if n == 1 { "Download File".to_string() } else { format!("Download {n} Files") }, connected, false),
        (2, "Download Whole Folder".to_string(), connected, false),
        (0, String::new(), false, false),
        (3, "Browse User\u{2019}s Folder".to_string(), connected, false),
        (4, if n == 1 { "Copy Path".to_string() } else { "Copy Paths".to_string() }, true, false),
    ];
    popup(&items, move |k| match k {
        1 => super::download_files_sel(),
        2 => super::download_whole_folder(&user, &dir),
        3 => super::browse::open(&user, &dir),
        4 => super::copy_file_paths(),
        _ => {}
    });
}

fn row_menu(ri: usize) {
    if let Some(RowRef::Flat(i)) = with(|s| s.rows.get(ri).copied()).flatten() {
        flat_menu(i);
        return;
    }
    if let Some(RowRef::Cover(i, k)) = with(|s| s.rows.get(ri).copied()).flatten() {
        let Some(c) = super::cand(i) else { return };
        let Some(f) = c.c.files.get(k).cloned() else { return };
        let ticked = with(|s| s.cover_pick.get(&c.key()).is_some_and(|(r, _)| *r == f.path)).unwrap_or(false);
        let items = vec![(1, "Preview".to_string(), conn::client().is_some(), false), (2, if ticked { "Don\u{2019}t Use as Cover".to_string() } else { "Use as Cover".to_string() }, true, ticked)];
        popup(&items, move |k| {
            match k {
                1 => super::open_picker(&c.c.user, &c.c.dir, Some((f.path.clone(), f.size))),
                2 => super::toggle_pick(&c.c.user, &c.c.dir, &f.path, f.size),
                _ => {}
            }
            super::refresh();
        });
        return;
    }
    let Some((ci, nsel, on_file)) = with(|s| {
        let r = s.rows.get(ri).copied()?;
        let (ci, path) = match r {
            RowRef::Group(i) | RowRef::CoversHead(i) | RowRef::Cover(i, _) => (i, None),
            RowRef::File(i, k) => (i, Some(s.cands[i].c.files[k].path.clone())),
            RowRef::Flat(_) => return None,
        };
        let key = s.cands[ci].key();
        if s.sel.as_ref() != Some(&key) {
            s.sel = Some(key);
            s.sel_files.clear();
        }
        if let Some(p) = &path {
            if !s.sel_files.contains(p) {
                s.sel_files.clear();
                s.sel_files.insert(p.clone());
            }
        }
        Some((ci, s.sel_files.len(), path.is_some()))
    })
    .flatten() else {
        return;
    };
    super::refresh();
    let connected = conn::client().is_some();
    let items = vec![
        (1, "Download Folder".to_string(), connected, false),
        (2, format!("Download Selected Files ({nsel})"), connected && on_file && nsel > 0, false),
        (0, String::new(), false, false),
        (3, "Browse User\u{2019}s Folder".to_string(), connected, false),
        (4, "Copy Path".to_string(), true, false),
    ];
    popup(&items, move |k| match k {
        1 => super::download_cand(ci),
        2 => super::download_selected(ci),
        3 => super::browse_folder(ci),
        4 => super::copy_path(ci),
        _ => {}
    });
}

fn transfer_menu(j: usize, f: Option<usize>) {
    let has_cover = with(|s| s.jobs.get(j).is_some_and(|x| x.cover.is_some())).unwrap_or(false);
    let items = vec![
        (1, "Cancel".to_string(), true, false),
        (2, "Retry".to_string(), true, false),
        (0, String::new(), false, false),
        (4, "Choose Cover\u{2026}".to_string(), has_cover, false),
        (3, "Open Folder".to_string(), true, false),
    ];
    popup(&items, move |k| {
        match (k, f) {
            (4, _) => super::job_choose_cover(j),
            (1, Some(k)) => super::file_cancel(j, k),
            (1, None) => super::job_cancel(j),
            (2, Some(k)) => super::file_retry(j, k),
            (2, None) => super::job_retry(j),
            (3, _) => super::job_open_folder(j),
            _ => {}
        }
        super::refresh();
    });
}

fn key_nav(k: u16) -> bool {
    let mut act = None;
    let handled = with(|s| {
        if s.page() != Page::Main || s.tab != Tab::Search {
            return false;
        }
        if !s.albums_mode() {
            if s.files.is_empty() {
                return false;
            }
            let n = s.files.len();
            let cur = s.fanchor.as_ref().and_then(|k| s.files.iter().position(|f| &f.key() == k));
            match k {
                vk::UP | vk::DOWN => {
                    let i = match (cur, k) {
                        (None, _) => 0,
                        (Some(i), vk::UP) => i.saturating_sub(1),
                        (Some(i), _) => (i + 1).min(n - 1),
                    };
                    let key = s.files[i].key();
                    s.fsel.clear();
                    s.fsel.insert(key.clone());
                    s.fanchor = Some(key);
                    act = Some(("flat", i));
                }
                vk::RETURN if !s.fsel.is_empty() => act = Some(("flat-download", 0)),
                _ => return false,
            }
            return true;
        }
        if s.cands.is_empty() {
            return false;
        }
        let cur = s.sel.as_ref().and_then(|k| s.cands.iter().position(|c| &c.key() == k));
        match k {
            vk::UP | vk::DOWN => {
                let n = s.cands.len();
                let i = match (cur, k) {
                    (None, _) => 0,
                    (Some(i), vk::UP) => i.saturating_sub(1),
                    (Some(i), _) => (i + 1).min(n - 1),
                };
                s.sel = Some(s.cands[i].key());
                s.sel_files.clear();
                act = Some(("show", i));
            }
            vk::RIGHT | vk::LEFT => {
                if let Some(i) = cur {
                    let key = s.cands[i].key();
                    if k == vk::RIGHT {
                        s.expanded.insert(key);
                    } else {
                        s.expanded.remove(&key);
                    }
                    layout_rows_in(s);
                }
            }
            vk::RETURN => {
                if let Some(i) = cur {
                    act = Some(("download", i));
                }
            }
            _ => return false,
        }
        true
    })
    .unwrap_or(false);
    match act {
        Some(("download", i)) => super::download_cand(i),
        Some(("flat-download", _)) => super::download_files_sel(),
        Some(("flat", i)) => ensure_visible_row(RowRef::Flat(i), px(FLAT_H)),
        Some((_, i)) => ensure_visible(i),
        None => {}
    }
    if handled {
        super::refresh();
    }
    handled
}

fn ensure_visible(ci: usize) {
    ensure_visible_row(RowRef::Group(ci), px(GROUP_H));
}

fn ensure_visible_row(row: RowRef, hgt: i32) {
    let h = client_h();
    with(|s| {
        let Some(r) = s.rows.iter().position(|r| *r == row) else { return };
        let top = s.row_y[r];
        let view = h - rows_top(s);
        if top < s.scroll[0] {
            s.scroll[0] = top;
        } else if top + hgt > s.scroll[0] + view {
            s.scroll[0] = top + hgt - view;
        }
    });
}

/// The pointer in window coordinates (menus open there).
fn remember_pointer(id: PanelId, x: i32, y: i32) {
    let r = lime_ui::rect(id);
    with(|s| s.pointer = (r.left + x, r.top + y));
}

fn browse_tab() -> bool {
    with(|s| s.tab == Tab::Browse && s.page() == Page::Main).unwrap_or(false)
}

/// The Soulseek view panel.
pub struct SlskPanel;

impl Panel for SlskPanel {
    fn paint(&mut self, c: &mut Canvas) {
        paint(c);
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        match e {
            Event::Timer(LATER_TIMER) => {
                lime_ui::kill_timer(id, LATER_TIMER);
                run_later();
            }
            Event::Timer(DL_TIMER) => {
                let rects = with(|s| std::mem::take(&mut s.dl_anim)).unwrap_or_default();
                if rects.is_empty() || !super::shown() {
                    lime_ui::kill_timer(id, DL_TIMER);
                }
                for r in &rects {
                    lime_ui::invalidate_rect(id, *r);
                }
            }
            Event::Size { .. } => {
                with(|s| s.size = (lime_ui::client_rect(id).width(), lime_ui::client_rect(id).height()));
                sync_children();
                let cur = with(|s| s.scroll()).unwrap_or(0);
                scroll_to(cur);
            }
            Event::Wheel { delta, x, .. } => {
                let line = px(22.0) as f32;
                let d = match *delta {
                    Wheel::Lines(_, y) => -(y * 3.0 * line),
                    Wheel::Pixels(_, y) => -y,
                } as i32;
                if browse_tab() && super::browse::over_tree(*x) {
                    super::browse::scroll_tree(d);
                    super::refresh();
                    return true;
                }
                let cur = with(|s| s.scroll()).unwrap_or(0);
                scroll_to(cur + d);
            }
            Event::MouseMove { x, y, .. } => {
                let (x, y) = (*x, *y);
                remember_pointer(id, x, y);
                // Dragging the scroll bar thumb.
                if let Some((y0, s0)) = with(|s| s.thumb_drag).flatten() {
                    let cr = lime_ui::client_rect(id);
                    let track = with(|s| scroll_track(s, &cr)).flatten();
                    if let Some((track, thumb)) = track {
                        let free = (track.height() - thumb.height()).max(1);
                        let max_scroll = with(|s| s.content_h - cr.bottom).unwrap_or(0).max(0);
                        scroll_to(s0 + ((y - y0) as f32 * max_scroll as f32 / free as f32) as i32);
                    }
                    return true;
                }
                let cr = lime_ui::client_rect(id);
                let over_bar = with(|s| scroll_track(s, &cr).is_some_and(|(t, _)| x >= t.left - px(4.0) && y >= t.top)).unwrap_or(false);
                let hit = if over_bar { None } else { hit_at(x, y) };
                let row = if over_picker(x, y) || over_bar {
                    None
                } else if browse_tab() {
                    super::browse::file_row_at(x, y)
                } else {
                    result_row_at(y)
                };
                let changed = with(|s| {
                    let a = std::mem::replace(&mut s.hover, hit) != hit;
                    let b = std::mem::replace(&mut s.hover_row, row) != row;
                    let c = std::mem::replace(&mut s.bar_hot, over_bar) != over_bar;
                    a || b || c
                })
                .unwrap_or(false);
                if changed {
                    lime_ui::invalidate(id);
                }
                lime_ui::set_cursor(if hit.is_some() { Cursor::Pointer } else { Cursor::Default });
            }
            Event::MouseLeave => {
                with(|s| {
                    s.hover = None;
                    s.hover_row = None;
                    s.bar_hot = false;
                });
                lime_ui::set_cursor(Cursor::Default);
                lime_ui::invalidate(id);
            }
            Event::MouseDown { button: Button::Left, x, y, clicks, mods } => {
                let (x, y) = (*x, *y);
                remember_pointer(id, x, y);
                let double = *clicks >= 2;
                // The scroll bar: drag the thumb, or page to the click.
                let cr = lime_ui::client_rect(id);
                if let Some((track, thumb)) = with(|s| scroll_track(s, &cr)).flatten() {
                    if x >= track.left - px(4.0) && y >= track.top {
                        let cur = with(|s| s.scroll()).unwrap_or(0);
                        if thumb.contains(thumb.left, y) {
                            with(|s| s.thumb_drag = Some((y, cur)));
                            lime_ui::set_capture(id);
                        } else {
                            let page = cr.height() - with(|s| head_h(s)).unwrap_or(0);
                            scroll_to(if y < thumb.top { cur - page } else { cur + page });
                        }
                        return true;
                    }
                }
                if let Some(hit) = hit_at(x, y) {
                    if !double || !matches!(hit, Hit::RowDownload(_) | Hit::FileDownload(_)) {
                        click(hit);
                    }
                    return true;
                }
                lime_ui::set_focus(id);
                if over_picker(x, y) {
                    return true;
                }
                if browse_tab() {
                    super::browse::click(x, y, double, mods.cmd, mods.shift);
                } else if let Some(r) = result_row_at(y) {
                    row_click(r, x, double, *mods);
                } else if let Some((j, None)) = transfer_row_at(y) {
                    with(|s| {
                        if let Some(job) = s.jobs.get_mut(j) {
                            job.open = !job.open;
                        }
                    });
                    super::refresh();
                } else {
                    lime_ui::invalidate(id);
                }
            }
            Event::MouseUp { button: Button::Left, .. } => {
                if with(|s| s.thumb_drag.take()).flatten().is_some() {
                    lime_ui::release_capture();
                    lime_ui::invalidate(id);
                }
            }
            Event::CaptureLost => {
                with(|s| s.thumb_drag = None);
            }
            Event::MouseDown { button: Button::Right, x, y, .. } => {
                let (x, y) = (*x, *y);
                remember_pointer(id, x, y);
                if over_picker(x, y) {
                    return true;
                }
                if browse_tab() {
                    super::browse::menu(x, y);
                } else if let Some(r) = result_row_at(y) {
                    row_menu(r);
                } else if let Some((j, f)) = transfer_row_at(y) {
                    transfer_menu(j, f);
                }
            }
            Event::KeyDown { vk: k, mods, .. } => {
                if mods.cmd && *k == 0x46 && with(|s| s.page() == Page::Main && s.tab == Tab::Search).unwrap_or(false) {
                    // Cmd/Ctrl+F: the Soulseek search field.
                    focus_field(Field::Search);
                    return true;
                }
                if key_nav(*k) {
                    return true;
                }
                let cur = with(|s| s.scroll()).unwrap_or(0);
                let y = match *k {
                    vk::PRIOR => cur - px(300.0),
                    vk::NEXT => cur + px(300.0),
                    vk::HOME => 0,
                    vk::END => i32::MAX / 2,
                    _ => return false,
                };
                scroll_to(y);
            }
            Event::Focus(_) => lime_ui::invalidate(id),
            _ => return false,
        }
        true
    }
}
