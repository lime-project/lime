//! A single-line text editor: caret, selection, word / line movement,
//! clipboard. Used by the search field and inline renaming; the panel that
//! owns it draws the frame and calls [`TextEdit::paint`].
//!
//! Keys follow the platform: Option (Alt) moves by words, Cmd (Ctrl on
//! Linux, as Home / End) to the line ends, Shift extends the selection.

use lime_ui::{dt, vk, Canvas, ColorRef, Event, Fill, FontId, Rect};

/// What an event did to the text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// Not a text-editing event.
    Ignored,
    /// Caret or selection moved.
    Moved,
    /// The text changed.
    Changed,
    /// Return.
    Commit,
    /// Escape.
    Cancel,
}

#[derive(Clone, Debug, Default)]
pub struct TextEdit {
    pub text: String,
    /// Caret, a byte index on a char boundary.
    caret: usize,
    /// The other end of the selection, when there is one.
    anchor: Option<usize>,
}

fn prev_char(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

fn next_char(s: &str, i: usize) -> usize {
    s[i..].chars().next().map_or(i, |c| i + c.len_utf8())
}

/// Start of the word before `i` (skips spaces first).
fn prev_word(s: &str, mut i: usize) -> usize {
    while i > 0 && s[..i].ends_with(char::is_whitespace) {
        i = prev_char(s, i);
    }
    while i > 0 && !s[..i].ends_with(char::is_whitespace) {
        i = prev_char(s, i);
    }
    i
}

/// End of the word after `i`.
fn next_word(s: &str, mut i: usize) -> usize {
    while i < s.len() && s[i..].starts_with(char::is_whitespace) {
        i = next_char(s, i);
    }
    while i < s.len() && !s[i..].starts_with(char::is_whitespace) {
        i = next_char(s, i);
    }
    i
}

impl TextEdit {
    pub fn new(text: &str) -> TextEdit {
        TextEdit { text: text.to_string(), caret: text.len(), anchor: None }
    }

    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_string();
        self.caret = self.text.len();
        self.anchor = None;
    }

    /// The same field with every character shown as a bullet (password
    /// fields), caret and selection in place.
    pub fn masked(&self) -> TextEdit {
        let map = |i: usize| self.text[..i].chars().count() * '\u{2022}'.len_utf8();
        TextEdit { text: "\u{2022}".repeat(self.text.chars().count()), caret: map(self.caret), anchor: self.anchor.map(map) }
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.text.len();
    }

    /// The selected byte range (empty when there is no selection).
    pub fn selection(&self) -> std::ops::Range<usize> {
        match self.anchor {
            Some(a) if a != self.caret => a.min(self.caret)..a.max(self.caret),
            _ => self.caret..self.caret,
        }
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    fn delete_selection(&mut self) -> bool {
        let r = self.selection();
        self.anchor = None;
        if r.is_empty() {
            return false;
        }
        self.text.replace_range(r.clone(), "");
        self.caret = r.start;
        true
    }

    /// Type or paste `t` over the selection (line breaks become spaces).
    pub fn insert(&mut self, t: &str) {
        let t: String = t.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect();
        self.delete_selection();
        self.text.insert_str(self.caret, &t);
        self.caret += t.len();
    }

    pub fn cut(&mut self) -> Option<String> {
        let s = self.selected_text().to_string();
        if s.is_empty() {
            return None;
        }
        self.delete_selection();
        Some(s)
    }

    fn move_to(&mut self, to: usize, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
        } else {
            self.anchor = None;
        }
        self.caret = to;
    }

    /// Handle a key or typed text.
    pub fn handle(&mut self, e: &Event) -> Outcome {
        match e {
            Event::Char(t) => {
                self.insert(t);
                Outcome::Changed
            }
            Event::KeyDown { vk: k, mods, .. } => {
                let (word, line, shift) = (mods.alt, mods.cmd, mods.shift);
                let s = &self.text;
                let c = self.caret;
                match *k {
                    vk::RETURN => Outcome::Commit,
                    vk::ESCAPE => Outcome::Cancel,
                    vk::LEFT => {
                        let r = self.selection();
                        let to = if line {
                            0
                        } else if word {
                            prev_word(s, c)
                        } else if !shift && !r.is_empty() {
                            r.start
                        } else {
                            prev_char(s, c)
                        };
                        self.move_to(to, shift);
                        Outcome::Moved
                    }
                    vk::RIGHT => {
                        let r = self.selection();
                        let to = if line {
                            s.len()
                        } else if word {
                            next_word(s, c)
                        } else if !shift && !r.is_empty() {
                            r.end
                        } else {
                            next_char(s, c)
                        };
                        self.move_to(to, shift);
                        Outcome::Moved
                    }
                    vk::HOME | vk::UP => {
                        self.move_to(0, shift);
                        Outcome::Moved
                    }
                    vk::END => {
                        let n = s.len();
                        self.move_to(n, shift);
                        Outcome::Moved
                    }
                    vk::BACK => {
                        if !self.delete_selection() {
                            let from = if line {
                                0
                            } else if word {
                                prev_word(&self.text, c)
                            } else {
                                prev_char(&self.text, c)
                            };
                            self.text.replace_range(from..c, "");
                            self.caret = from;
                        }
                        Outcome::Changed
                    }
                    vk::DELETE => {
                        if !self.delete_selection() {
                            let to = if word { next_word(&self.text, c) } else { next_char(&self.text, c) };
                            self.text.replace_range(c..to, "");
                        }
                        Outcome::Changed
                    }
                    _ => Outcome::Ignored,
                }
            }
            _ => Outcome::Ignored,
        }
    }

    /// Width of `s` as drawn (trailing spaces count).
    fn width(s: &str, font: FontId) -> i32 {
        if s.is_empty() {
            return 0;
        }
        lime_ui::measure(&format!("{s}|"), font).0 - lime_ui::measure("|", font).0
    }

    /// Horizontal scroll that keeps the caret inside `w` pixels.
    fn scroll(&self, font: FontId, w: i32) -> i32 {
        let cx = Self::width(&self.text[..self.caret], font);
        (cx + 2 - w).max(0)
    }

    /// Put the caret at pixel `x` (relative to the text's left edge);
    /// `extend` keeps the selection's anchor (Shift-click, drags).
    pub fn click(&mut self, x: i32, font: FontId, w: i32, extend: bool) {
        let x = x + self.scroll(font, w);
        let mut best = (0usize, i32::MAX);
        let mut idx: Vec<usize> = self.text.char_indices().map(|(i, _)| i).collect();
        idx.push(self.text.len());
        for i in idx {
            let d = (Self::width(&self.text[..i], font) - x).abs();
            if d < best.1 {
                best = (i, d);
            }
        }
        self.move_to(best.0, extend);
    }

    /// Draw the text in `r` (clipped): selection, text, caret.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&self, c: &mut Canvas, r: &Rect, font: FontId, color: ColorRef, sel_bg: ColorRef, caret: ColorRef, focused: bool) {
        let shift = if focused { self.scroll(font, r.width()) } else { 0 };
        c.clip_rect(r);
        let sel = self.selection();
        if focused && !sel.is_empty() {
            let x0 = r.left - shift + Self::width(&self.text[..sel.start], font);
            let x1 = r.left - shift + Self::width(&self.text[..sel.end], font);
            c.rect(x0 as f32, r.top as f32, (x1 - x0) as f32, r.height() as f32, Fill::Solid(sel_bg));
        }
        let tw = Self::width(&self.text, font);
        let mut tr = Rect::new(r.left - shift, r.top, (r.left - shift + tw + 8).max(r.right), r.bottom);
        c.text(&self.text, &mut tr, color, font, dt::SINGLELINE | dt::VCENTER | dt::NOPREFIX | dt::NOCLIP);
        if focused && sel.is_empty() {
            let x = (r.left - shift + Self::width(&self.text[..self.caret], font)) as f32;
            let k = lime_ui::px(1.0).max(1) as f32;
            c.rect(x, r.top as f32 + r.height() as f32 * 0.15, k, r.height() as f32 * 0.7, Fill::Solid(caret));
        }
        c.unclip();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lime_ui::Mods;

    fn key(k: u16, mods: Mods) -> Event {
        Event::KeyDown { vk: k, mods, repeat: false }
    }

    #[test]
    fn typing_selection_and_words() {
        let mut t = TextEdit::new("hello world");
        assert_eq!(t.handle(&Event::Char("!".into())), Outcome::Changed);
        assert_eq!(t.text, "hello world!");
        // Option+Backspace deletes a word.
        let alt = Mods { alt: true, ..Default::default() };
        t.handle(&key(vk::BACK, alt));
        assert_eq!(t.text, "hello ");
        // Shift+Left x3 then typing replaces the selection.
        let shift = Mods { shift: true, ..Default::default() };
        t.set_text("café au lait");
        for _ in 0..4 {
            t.handle(&key(vk::LEFT, shift));
        }
        assert_eq!(t.selected_text(), "lait");
        t.handle(&Event::Char("thé".into()));
        assert_eq!(t.text, "café au thé");
        // Cmd+Left to the start, Option+Right over a word.
        let cmd = Mods { cmd: true, ..Default::default() };
        t.handle(&key(vk::LEFT, cmd));
        t.handle(&key(vk::RIGHT, alt));
        t.handle(&Event::Char("!".into()));
        assert_eq!(t.text, "café! au thé");
        // Select all + cut empties it.
        t.select_all();
        assert_eq!(t.cut().as_deref(), Some("café! au thé"));
        assert_eq!(t.text, "");
        // Multi-byte safety: backspace removes whole characters.
        t.set_text("坂本龍一");
        t.handle(&key(vk::BACK, Mods::default()));
        assert_eq!(t.text, "坂本龍");
        // Pasted line breaks become spaces.
        t.set_text("");
        t.insert("a\nb");
        assert_eq!(t.text, "a b");
        assert_eq!(t.handle(&key(vk::RETURN, Mods::default())), Outcome::Commit);
        assert_eq!(t.handle(&key(vk::ESCAPE, Mods::default())), Outcome::Cancel);
    }
}
