//! Smart playlist editor: name, match all / any, rule rows (field, then
//! an operator for that field's type, then the value controls it needs),
//! the limit, only checked songs, live updating. The window grows and
//! shrinks with the rules. Ported from the Win32 build's dialogs/smart.rs;
//! the model (dlg/smart_model.rs) is shared logic.

use super::smart_model::{number_hint, ops_for, Model, Row, RuleRow, ValueKind, DATE_UNITS, LIMIT_UNITS};
use super::{Dialog, Ui};
use crate::app;
use crate::edit::TextEdit;
use lime_smart::{Field, FieldType, SelectBy};

/// What to do with the result.
enum Target {
    /// A new smart playlist under this folder.
    New(Option<i64>),
    /// An existing one (its name may change unless it is built in).
    Edit { id: i64, old_name: String, builtin: bool },
}

/// Text fields of one rule row.
#[derive(Default)]
struct RowEdits {
    v1: TextEdit,
    v2: TextEdit,
}

pub struct Smart {
    title: String,
    target: Target,
    model: Model,
    name: TextEdit,
    limit: TextEdit,
    edits: Vec<RowEdits>,
    /// Playlists for "Playlist is" rules: (id, label).
    playlists: Vec<(i64, String)>,
    error: Option<String>,
    /// Rows the window was last sized for.
    sized_rows: usize,
}

const W: f32 = 780.0;
const ROW_H: f32 = 34.0;

fn height(rows: usize) -> f32 {
    // Name, match line, rules (at least one line), limit block, buttons.
    14.0 + 36.0 + 36.0 + rows.max(1) as f32 * ROW_H + 10.0 + 34.0 + 26.0 + 26.0 + 22.0 + 44.0
}

/// A new smart playlist (in `parent`, a folder).
pub fn create(parent: Option<i64>) {
    open_with("New Smart Playlist".into(), Target::New(parent), Model::default(), "untitled smart playlist".into());
}

/// Edit an existing smart playlist.
pub fn edit(id: i64) {
    let Some(Some(pl)) = app::with(|a| a.db.playlist(id).ok().flatten()) else { return };
    let sp = pl.smart.clone().unwrap_or_default();
    let title = format!("Smart Playlist \u{201C}{}\u{201D}", pl.name);
    open_with(title, Target::Edit { id, old_name: pl.name.clone(), builtin: pl.builtin.is_some() }, Model::from_smart(&sp), pl.name);
}

fn open_with(title: String, target: Target, model: Model, name: String) {
    let editing = match &target {
        Target::Edit { id, .. } => Some(*id),
        Target::New(_) => None,
    };
    let playlists: Vec<(i64, String)> = app::with(|a| {
        a.db.playlists()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, p)| Some(p.id) != editing)
            .map(|(d, p)| (p.id, format!("{}{}", "    ".repeat(d), p.name)))
            .collect()
    })
    .unwrap_or_default();
    let edits = model
        .rows
        .iter()
        .map(|r| match r {
            Row::Rule(r) => RowEdits { v1: TextEdit::new(&r.v1), v2: TextEdit::new(&r.v2) },
            Row::Kept(_) => RowEdits::default(),
        })
        .collect();
    let n = model.rows.len();
    let d = Smart { title, target, name: TextEdit::new(&name), limit: TextEdit::new(&model.limit_value), model, edits, playlists, error: None, sized_rows: n };
    super::open("smart", d, true);
}

impl Smart {
    fn add_row(&mut self, at: usize, field: Field) {
        let at = at.min(self.model.rows.len());
        self.model.rows.insert(at, Row::Rule(RuleRow::new(field)));
        self.edits.insert(at, RowEdits::default());
    }

    fn remove_row(&mut self, i: usize) {
        if i < self.model.rows.len() {
            self.model.rows.remove(i);
            self.edits.remove(i);
        }
    }

    /// One rule row at `y`; returns what its buttons asked for.
    fn rule_row(&mut self, u: &mut Ui, i: usize, y: f32) -> Option<RowAct> {
        let mut act = None;
        let labels: Vec<&str> = Field::ALL.iter().map(|f| f.label()).collect();
        let playlists = &self.playlists;
        let row = self.model.rows.get_mut(i)?;
        let e = &mut self.edits[i];
        match row {
            Row::Kept(_) => {
                let d = u.dim();
                u.text((18.0, y, 520.0, 26.0), "(a nested rule group or unsupported rule, kept unchanged)", d, crate::skin::font(crate::skin::Font::Normal), lime_ui::dt::VCENTER | lime_ui::dt::SINGLELINE);
            }
            Row::Rule(r) => {
                let mut fi = Field::ALL.iter().position(|f| *f == r.field).unwrap_or(0);
                if u.combo((18.0, y, 160.0, 26.0), &labels, &mut fi) {
                    let f = Field::ALL[fi];
                    if f.ty() == r.field.ty() {
                        r.field = f;
                    } else {
                        *r = RuleRow::new(f);
                        *e = RowEdits::default();
                    }
                }
                let ops = ops_for(r.field);
                let op_labels: Vec<&str> = ops.iter().map(|o| o.2).collect();
                r.op = r.op.min(ops.len() - 1);
                u.combo((184.0, y, 150.0, 26.0), &op_labels, &mut r.op);
                let x = 342.0;
                let cue = match r.field.ty() {
                    FieldType::Date => "YYYY-MM-DD",
                    FieldType::Number => number_hint(r.field),
                    _ => "",
                };
                match r.value_kind() {
                    ValueKind::One => {
                        if u.edit_cue((x, y, 220.0, 26.0), &mut e.v1, cue) {
                            r.v1 = e.v1.text.clone();
                        }
                        let hint = number_hint(r.field);
                        if r.field.ty() == FieldType::Number && !hint.is_empty() {
                            let d = u.dim();
                            u.text((x + 228.0, y, 80.0, 26.0), hint, d, crate::skin::font(crate::skin::Font::Normal), lime_ui::dt::VCENTER | lime_ui::dt::SINGLELINE);
                        }
                    }
                    ValueKind::Two => {
                        if u.edit_cue((x, y, 150.0, 26.0), &mut e.v1, cue) {
                            r.v1 = e.v1.text.clone();
                        }
                        u.label((x + 158.0, y, 20.0, 26.0), "to");
                        if u.edit_cue((x + 180.0, y, 150.0, 26.0), &mut e.v2, cue) {
                            r.v2 = e.v2.text.clone();
                        }
                    }
                    ValueKind::Relative => {
                        if u.edit((x, y, 80.0, 26.0), &mut e.v1) {
                            r.v1 = e.v1.text.clone();
                        }
                        let units: Vec<&str> = DATE_UNITS.iter().map(|u| u.1).collect();
                        u.combo((x + 88.0, y, 110.0, 26.0), &units, &mut r.unit);
                    }
                    ValueKind::Playlist => {
                        let names: Vec<&str> = playlists.iter().map(|p| p.1.as_str()).collect();
                        let mut pi = r.playlist.and_then(|id| playlists.iter().position(|p| p.0 == id)).unwrap_or(0);
                        u.combo((x, y, 330.0, 26.0), &names, &mut pi);
                        r.playlist = playlists.get(pi).map(|p| p.0);
                    }
                    ValueKind::None => {}
                }
            }
        }
        if u.button((W - 86.0, y, 32.0, 26.0), "\u{2212}") {
            act = Some(RowAct::Remove);
        }
        if u.button((W - 50.0, y, 32.0, 26.0), "+") {
            act = Some(RowAct::Add);
        }
        act
    }

    fn save(&mut self) -> bool {
        self.model.limit_value = self.limit.text.clone();
        let sp = match self.model.to_smart() {
            Ok(sp) => sp,
            Err(e) => {
                self.error = Some(e);
                return false;
            }
        };
        let name = if self.name.text.trim().is_empty() { "untitled smart playlist".to_string() } else { self.name.text.trim().to_string() };
        match &self.target {
            Target::New(parent) => match app::with(|a| a.db.create_smart_playlist(&name, *parent, &sp)) {
                Some(Ok(id)) => crate::sidebar::after_create_smart(id, *parent),
                Some(Err(e)) => {
                    self.error = Some(format!("Could not create the smart playlist: {e}"));
                    return false;
                }
                None => {}
            },
            Target::Edit { id, old_name, builtin } => {
                let (id, rename) = (*id, name != *old_name && !builtin);
                let res = app::with(|a| {
                    a.db.set_smart_rules(id, &sp)?;
                    if rename {
                        a.db.rename_playlist(id, &name)?;
                    }
                    Ok::<_, lime_db::Error>(())
                });
                if let Some(Err(e)) = res {
                    self.error = Some(format!("Could not save the smart playlist: {e}"));
                    return false;
                }
                crate::ui::sidebar_rebuild();
                app::reload_view(false);
            }
        }
        true
    }
}

enum RowAct {
    Add,
    Remove,
}

impl Dialog for Smart {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn size(&self) -> (f32, f32) {
        (W, height(self.model.rows.len()))
    }

    fn ui(&mut self, u: &mut Ui) {
        let mut y = 14.0;
        u.label_right((18.0, y, 50.0, 26.0), "Name");
        u.set_enabled(!matches!(self.target, Target::Edit { builtin: true, .. }));
        u.edit((76.0, y, 340.0, 26.0), &mut self.name);
        u.set_enabled(true);
        y += 36.0;
        u.label((18.0, y, 50.0, 26.0), "Match");
        let mut any = self.model.any as usize;
        if u.combo((62.0, y, 70.0, 26.0), &["all", "any"], &mut any) {
            self.model.any = any == 1;
        }
        u.label((140.0, y, 240.0, 26.0), "of the following rules:");
        y += 36.0;
        let mut act = None;
        if self.model.rows.is_empty() {
            let d = u.dim();
            u.text((18.0, y, 400.0, 26.0), "No rules: every song matches.", d, crate::skin::font(crate::skin::Font::Normal), lime_ui::dt::VCENTER | lime_ui::dt::SINGLELINE);
            if u.button((W - 50.0, y, 32.0, 26.0), "+") {
                act = Some((0, RowAct::Add));
            }
            y += ROW_H;
        }
        for i in 0..self.model.rows.len() {
            if let Some(a) = self.rule_row(u, i, y) {
                act = Some((i, a));
            }
            y += ROW_H;
        }
        match act {
            Some((i, RowAct::Add)) => {
                let f = match self.model.rows.get(i) {
                    Some(Row::Rule(r)) => r.field,
                    _ => Field::Artist,
                };
                let at = if self.model.rows.is_empty() { 0 } else { i + 1 };
                self.add_row(at, f);
                u.changed();
            }
            Some((i, RowAct::Remove)) => {
                self.remove_row(i);
                u.changed();
            }
            None => {}
        }
        y += 10.0;
        u.separator((18.0, y - 6.0, W - 36.0, 4.0));
        u.check((18.0, y + 2.0, 80.0, 22.0), "Limit to", &mut self.model.limit_on);
        u.set_enabled(self.model.limit_on);
        u.edit((100.0, y, 64.0, 26.0), &mut self.limit);
        let units: Vec<&str> = LIMIT_UNITS.iter().map(|u| u.1).collect();
        u.combo((170.0, y, 100.0, 26.0), &units, &mut self.model.limit_unit);
        u.label((280.0, y, 90.0, 26.0), "selected by");
        let sel: Vec<&str> = SelectBy::ALL.iter().map(|s| s.label()).collect();
        u.combo((366.0, y, 210.0, 26.0), &sel, &mut self.model.select_by);
        u.set_enabled(true);
        y += 34.0;
        u.check((18.0, y, 300.0, 22.0), "Match only checked songs", &mut self.model.only_checked);
        y += 26.0;
        u.check((18.0, y, 300.0, 22.0), "Live updating", &mut self.model.live);
        let h = height(self.model.rows.len());
        let by = h - 44.0;
        if let Some(e) = self.error.clone() {
            let red = lime_ui::rgb(0xFF, 0x8A, 0x80);
            u.text((18.0, by, W - 240.0, 28.0), &e, red, crate::skin::font(crate::skin::Font::Normal), lime_ui::dt::VCENTER | lime_ui::dt::WORDBREAK);
        }
        if u.default_button((W - 202.0, by, 88.0, 28.0), "OK") && self.save() {
            u.close();
        }
        if u.button((W - 106.0, by, 88.0, 28.0), "Cancel") {
            u.close();
        }
        // The window follows the number of rules.
        if self.sized_rows != self.model.rows.len() {
            self.sized_rows = self.model.rows.len();
            super::resize("smart", W, height(self.sized_rows));
        }
    }
}
