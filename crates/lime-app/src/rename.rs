//! Inline renaming: a text field laid over a sidebar row. Return or a click
//! elsewhere keeps the new name, Escape keeps the old one.

use crate::edit::{Outcome, TextEdit};
use crate::skin::{self, Font};
use lime_ui::{px, Canvas, Cursor, Event, Fill, Panel, PanelId, Rect};
use std::cell::RefCell;

type Commit = Box<dyn FnOnce(String)>;

struct State {
    id: Option<PanelId>,
    edit: TextEdit,
    commit: Option<Commit>,
    back_to: Option<PanelId>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State { id: None, edit: TextEdit::default(), commit: None, back_to: None });
}

pub fn set_panel(id: PanelId) {
    ST.with(|s| s.borrow_mut().id = Some(id));
    lime_ui::show(id, false);
}

/// Edit `text` in `rect` (window pixels); `commit` gets the new name.
pub fn start(rect: Rect, text: &str, commit: impl FnOnce(String) + 'static) {
    finish(true);
    let Some(id) = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.edit.set_text(text);
        s.edit.select_all();
        s.commit = Some(Box::new(commit));
        s.back_to = lime_ui::focus();
        s.id
    }) else {
        return;
    };
    lime_ui::set_rect(id, rect);
    lime_ui::show(id, true);
    lime_ui::set_focus(id);
    lime_ui::invalidate(id);
}

/// End editing: keep (`keep`) or drop the new name.
fn finish(keep: bool) {
    let (id, commit, text, back) = ST.with(|s| {
        let mut s = s.borrow_mut();
        (s.id, s.commit.take(), s.edit.text.trim().to_string(), s.back_to.take())
    });
    let Some(commit) = commit else { return };
    if let Some(id) = id {
        lime_ui::show(id, false);
    }
    if let Some(b) = back {
        lime_ui::set_focus(b);
    }
    if keep && !text.is_empty() {
        commit(text);
    }
}

pub struct RenameField;

impl Panel for RenameField {
    fn text_input(&self) -> bool {
        true
    }

    fn paint(&mut self, c: &mut Canvas) {
        let sk = skin::cur();
        let r = c.bounds();
        let k = px(1.0) as f32;
        c.rrect(0.0, 0.0, r.width() as f32, r.height() as f32, 3.0 * k, Fill::Solid(sk.field_bg), Some(sk.accent));
        let font = skin::font(Font::Normal);
        let inner = r.inset(px(5.0), px(2.0));
        ST.with(|s| s.borrow().edit.paint(c, &inner, font, sk.field_text, sk.accent_lo, sk.accent, true));
    }

    fn event(&mut self, id: PanelId, e: &Event) -> bool {
        let font = skin::font(Font::Normal);
        let w = lime_ui::client_rect(id).width() - px(10.0);
        match e {
            Event::Focus(false) => finish(true),
            Event::MouseDown { x, mods, .. } => {
                ST.with(|s| s.borrow_mut().edit.click(*x - px(5.0), font, w, mods.shift));
                lime_ui::invalidate(id);
            }
            Event::MouseMove { .. } => lime_ui::set_cursor(Cursor::Text),
            Event::MouseLeave => lime_ui::set_cursor(Cursor::Default),
            _ => {
                let o = ST.with(|s| s.borrow_mut().edit.handle(e));
                match o {
                    Outcome::Ignored => return false,
                    Outcome::Moved | Outcome::Changed => lime_ui::invalidate(id),
                    Outcome::Commit => finish(true),
                    Outcome::Cancel => finish(false),
                }
            }
        }
        true
    }
}
