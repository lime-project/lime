//! Smart playlist editor: name, match all/any, rule rows (field → operator
//! filtered by field type → value controls), limit, only checked, live.
//! All controls are rebuilt from the model whenever the row structure
//! changes (add/remove rule, field or operator change).

use super::smart_model::{ops_for, number_hint, Model, Row, RuleRow, ValueKind, DATE_UNITS, LIMIT_UNITS};
use super::*;
use crate::app;
use lime_smart::{Field, FieldType, SelectBy, SmartPlaylist};

#[derive(Default)]
struct RowCtl {
    field: HWND,
    op: HWND,
    v1: HWND,
    v2: HWND,
    unit: HWND,
    playlist: HWND,
}

struct St {
    hwnd: HWND,
    model: Model,
    name: String,
    /// Playlists selectable in "Playlist is" rules (id, label).
    playlists: Vec<(i64, String)>,
    ctls: Vec<HWND>,
    rows: Vec<RowCtl>,
    name_edit: HWND,
    match_check: HWND,
    match_combo: HWND,
    limit_check: HWND,
    limit_value: HWND,
    limit_unit: HWND,
    select_by: HWND,
    only_checked: HWND,
    live: HWND,
    ok: bool,
    building: bool,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

const ID_ROW0: usize = 1000; // + row*10 + k
const K_FIELD: usize = 0;
const K_OP: usize = 1;
const K_UNIT: usize = 4;
const K_PL: usize = 5;
const K_REMOVE: usize = 6;
const K_ADD: usize = 7;
const ID_LIMIT: usize = 200;
const ID_MATCH_CHECK: usize = 201;
const ID_ADD_FIRST: usize = 202;

const W: i32 = 760;
const ROW_H: i32 = 32;

/// Create a new smart playlist; returns its id.
pub fn create_playlist(parent: Option<i64>) -> Option<i64> {
    let (model, name) = (Model::default(), "untitled smart playlist".to_string());
    let (model, name) = run("New Smart Playlist", model, name, None)?;
    let sp = model.to_smart().ok()?;
    match app::with(|a| a.db.create_smart_playlist(&name, parent, &sp)) {
        Some(Ok(id)) => Some(id),
        Some(Err(e)) => {
            crate::win::message_box(&format!("Could not create the smart playlist:\n{e}"));
            None
        }
        None => None,
    }
}

/// Edit an existing smart playlist; true if saved.
pub fn edit_playlist(id: i64) -> bool {
    let Some(Some(pl)) = app::with(|a| a.db.playlist(id).ok().flatten()) else { return false };
    let sp = pl.smart.clone().unwrap_or_default();
    let Some((model, name)) = run(&format!("Smart Playlist \u{201C}{}\u{201D}", pl.name), Model::from_smart(&sp), pl.name.clone(), Some(id)) else {
        return false;
    };
    let Ok(new) = model.to_smart() else { return false };
    let res = app::with(|a| {
        a.db.set_smart_rules(id, &new)?;
        if name != pl.name && pl.builtin.is_none() {
            a.db.rename_playlist(id, &name)?;
        }
        Ok::<_, lime_db::Error>(())
    });
    if let Some(Err(e)) = res {
        crate::win::message_box(&format!("Could not save the smart playlist:\n{e}"));
        return false;
    }
    true
}

/// Debug/screenshot entry: open the editor on a sample model.
pub fn demo() {
    use lime_smart::{DateUnit, Node, Op, Rule, RuleSet, Value};
    let sp = SmartPlaylist {
        rules: RuleSet::all([
            Node::Rule(Rule::new(Field::Genre, Op::Contains, Value::Text("Jazz".into()))),
            Node::Rule(Rule::new(Field::Rating, Op::Greater, Value::Int(60))),
            Node::Rule(Rule::new(Field::LastPlayed, Op::InLast, Value::Relative { n: 2, unit: DateUnit::Weeks })),
            Node::Rule(Rule::new(Field::Year, Op::InRange, Value::Range(1955, 1965))),
            Node::Rule(Rule::new(Field::Compilation, Op::Is, Value::Bool(false))),
        ]),
        limit: Some(lime_smart::Limit::new(25, lime_smart::LimitUnit::Items, SelectBy::MostPlayed)),
        ..SmartPlaylist::default()
    };
    let _ = run("New Smart Playlist", Model::from_smart(&sp), "Jazz favourites".into(), None);
}

fn run(title: &str, model: Model, name: String, editing: Option<i64>) -> Option<(Model, String)> {
    let playlists: Vec<(i64, String)> = app::with(|a| {
        a.db.playlists()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, p)| Some(p.id) != editing)
            .map(|(d, p)| (p.id, format!("{}{}", "  ".repeat(d), p.name)))
            .collect()
    })
    .unwrap_or_default();
    let h = create("LimeSmart", title, W, 200, proc_);
    ST.with(|s| {
        *s.borrow_mut() = Some(St {
            hwnd: h,
            model,
            name,
            playlists,
            ctls: Vec::new(),
            rows: Vec::new(),
            name_edit: null_mut(),
            match_check: null_mut(),
            match_combo: null_mut(),
            limit_check: null_mut(),
            limit_value: null_mut(),
            limit_unit: null_mut(),
            select_by: null_mut(),
            only_checked: null_mut(),
            live: null_mut(),
            ok: false,
            building: false,
        })
    });
    build();
    let focus = with(|s| s.name_edit);
    run_modal(h, focus);
    let st = ST.with(|s| s.borrow_mut().take())?;
    st.ok.then_some((st.model, st.name))
}

/// Copy control contents into the model.
fn harvest() {
    with(|s| {
        if s.name_edit.is_null() {
            return;
        }
        s.name = text(s.name_edit);
        s.model.any = combo_sel(s.match_combo) == Some(1);
        s.model.limit_on = checked(s.limit_check);
        s.model.limit_value = text(s.limit_value);
        s.model.limit_unit = combo_sel(s.limit_unit).unwrap_or(0);
        s.model.select_by = combo_sel(s.select_by).unwrap_or(0);
        s.model.only_checked = checked(s.only_checked);
        s.model.live = checked(s.live);
        let match_on = checked(s.match_check);
        if !match_on && s.model.rows.is_empty() {
            // nothing
        }
        for (row, c) in s.model.rows.iter_mut().zip(&s.rows) {
            let Row::Rule(r) = row else { continue };
            if !c.v1.is_null() {
                r.v1 = text(c.v1);
            }
            if !c.v2.is_null() {
                r.v2 = text(c.v2);
            }
            if !c.unit.is_null() {
                r.unit = combo_sel(c.unit).unwrap_or(0);
            }
            if !c.playlist.is_null() {
                r.playlist = combo_sel(c.playlist).and_then(|i| s.playlists.get(i)).map(|p| p.0);
            }
        }
    });
}

/// (Re)create every control from the model and resize the window.
fn build() {
    let Some((h, model, name, playlists, old)) = with(|s| {
        s.building = true;
        (s.hwnd, s.model.clone(), s.name.clone(), s.playlists.clone(), std::mem::take(&mut s.ctls))
    }) else {
        return;
    };
    for c in old {
        destroy(c);
    }
    let mut ctls = Vec::new();
    let mut keep = |c: HWND| {
        ctls.push(c);
        c
    };
    let mut y = 14;
    keep(label(h, "Name:", 14, y + 3, 50, 20));
    let name_edit = keep(edit(h, &name, 66, y, 300, 100));
    y += 36;
    let match_check = keep(check(h, "Match", 14, y + 2, 64, ID_MATCH_CHECK));
    set_checked(match_check, true);
    enable(match_check, false);
    let match_combo = keep(combo(h, &["all", "any"], 80, y, 70, 101));
    combo_set(match_combo, model.any as usize);
    keep(label(h, "of the following rules:", 158, y + 3, 200, 20));
    y += 34;
    let mut rows = Vec::new();
    let labels: Vec<&str> = Field::ALL.iter().map(|f| f.label()).collect();
    if model.rows.is_empty() {
        keep(label(h, "No rules: every song matches.", 14, y + 4, 300, 20));
        keep(button(h, "+", W - 44, y, 30, ID_ADD_FIRST));
        y += ROW_H;
    }
    for (i, row) in model.rows.iter().enumerate() {
        let id = |k: usize| ID_ROW0 + i * 10 + k;
        let mut rc = RowCtl::default();
        match row {
            Row::Kept(_) => {
                keep(label(h, "(nested rule group or unsupported rule, kept unchanged)", 14, y + 4, 520, 20));
            }
            Row::Rule(r) => {
                rc.field = keep(combo(h, &labels, 14, y, 150, id(K_FIELD)));
                combo_set(rc.field, Field::ALL.iter().position(|f| *f == r.field).unwrap_or(0));
                let ops = ops_for(r.field);
                let op_labels: Vec<&str> = ops.iter().map(|o| o.2).collect();
                rc.op = keep(combo(h, &op_labels, 170, y, 140, id(K_OP)));
                combo_set(rc.op, r.op.min(ops.len() - 1));
                let x = 318;
                match r.value_kind() {
                    ValueKind::One => {
                        rc.v1 = keep(edit(h, &r.v1, x, y, 200, id(2)));
                        cue_for(rc.v1, r.field);
                        let hint = number_hint(r.field);
                        if r.field.ty() == FieldType::Number && !hint.is_empty() {
                            keep(label(h, hint, x + 206, y + 4, 60, 20));
                        }
                    }
                    ValueKind::Two => {
                        rc.v1 = keep(edit(h, &r.v1, x, y, 150, id(2)));
                        cue_for(rc.v1, r.field);
                        keep(label(h, "to", x + 156, y + 4, 20, 20));
                        rc.v2 = keep(edit(h, &r.v2, x + 180, y, 150, id(3)));
                        cue_for(rc.v2, r.field);
                    }
                    ValueKind::Relative => {
                        rc.v1 = keep(edit(h, &r.v1, x, y, 80, id(2)));
                        let units: Vec<&str> = DATE_UNITS.iter().map(|u| u.1).collect();
                        rc.unit = keep(combo(h, &units, x + 86, y, 100, id(K_UNIT)));
                        combo_set(rc.unit, r.unit);
                    }
                    ValueKind::Playlist => {
                        let names: Vec<&str> = playlists.iter().map(|p| p.1.as_str()).collect();
                        rc.playlist = keep(combo(h, &names, x, y, 330, id(K_PL)));
                        if let Some(i) = r.playlist.and_then(|id| playlists.iter().position(|p| p.0 == id)) {
                            combo_set(rc.playlist, i);
                        }
                    }
                    ValueKind::None => {}
                }
            }
        }
        keep(button(h, "\u{2212}", W - 80, y, 30, id(K_REMOVE)));
        keep(button(h, "+", W - 44, y, 30, id(K_ADD)));
        rows.push(rc);
        y += ROW_H;
    }
    y += 8;
    let limit_check = keep(check(h, "Limit to", 14, y + 2, 80, ID_LIMIT));
    set_checked(limit_check, model.limit_on);
    let limit_value = keep(edit(h, &model.limit_value, 96, y, 60, 102));
    let units: Vec<&str> = LIMIT_UNITS.iter().map(|u| u.1).collect();
    let limit_unit = keep(combo(h, &units, 162, y, 90, 103));
    combo_set(limit_unit, model.limit_unit);
    keep(label(h, "selected by", 260, y + 4, 80, 20));
    let sel_labels: Vec<&str> = SelectBy::ALL.iter().map(|s| s.label()).collect();
    let select_by = keep(combo(h, &sel_labels, 342, y, 190, 104));
    combo_set(select_by, model.select_by);
    for c in [limit_value, limit_unit, select_by] {
        enable(c, model.limit_on);
    }
    y += 32;
    let only_checked = keep(check(h, "Match only checked items", 14, y, 260, 105));
    set_checked(only_checked, model.only_checked);
    y += 24;
    let live = keep(check(h, "Live updating", 14, y, 260, 106));
    set_checked(live, model.live);
    y += 34;
    keep(default_button(h, "OK", W - 184, y, 80, IDOK as usize));
    keep(button(h, "Cancel", W - 96, y, 80, IDCANCEL as usize));
    y += 40;
    unsafe {
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let mut r = RECT { left: 0, top: 0, right: px(W as f32), bottom: px(y as f32) };
        AdjustWindowRectEx(&mut r, style, 0, ex);
        SetWindowPos(h, null_mut(), 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER);
        InvalidateRect(h, null(), 1);
    }
    with(|s| {
        s.ctls = ctls;
        s.rows = rows;
        s.name_edit = name_edit;
        s.match_check = match_check;
        s.match_combo = match_combo;
        s.limit_check = limit_check;
        s.limit_value = limit_value;
        s.limit_unit = limit_unit;
        s.select_by = select_by;
        s.only_checked = only_checked;
        s.live = live;
        s.building = false;
    });
}

fn cue_for(h: HWND, f: Field) {
    match f.ty() {
        FieldType::Date => cue(h, "YYYY-MM-DD"),
        FieldType::Number => cue(h, number_hint(f)),
        _ => {}
    }
}

const WM_REBUILD: u32 = WM_USER + 1;

/// Controls are destroyed by a rebuild, so never rebuild inside their own
/// notification: post and do it from the dialog's queue.
fn post_rebuild() {
    if let Some(h) = with(|s| s.hwnd) {
        unsafe { PostMessageW(h, WM_REBUILD, 0, 0) };
    }
}

fn on_command(id: usize, code: usize) {
    if with(|s| s.building).unwrap_or(true) {
        return;
    }
    match id {
        ID_LIMIT => {
            let on = with(|s| checked(s.limit_check)).unwrap_or(false);
            with(|s| {
                for c in [s.limit_value, s.limit_unit, s.select_by] {
                    enable(c, on);
                }
            });
        }
        ID_ADD_FIRST => {
            harvest();
            with(|s| s.model.rows.push(Row::Rule(RuleRow::new(Field::Artist))));
            post_rebuild();
        }
        id if id >= ID_ROW0 => {
            let (i, k) = ((id - ID_ROW0) / 10, (id - ID_ROW0) % 10);
            match k {
                K_FIELD | K_OP if code == CBN_SELCHANGE as usize => {
                    harvest();
                    with(|s| {
                        let (Some(Row::Rule(r)), Some(c)) = (s.model.rows.get_mut(i), s.rows.get(i)) else { return };
                        if k == K_FIELD {
                            let f = Field::ALL[combo_sel(c.field).unwrap_or(0)];
                            if f != r.field {
                                let same_ty = f.ty() == r.field.ty();
                                r.field = f;
                                if !same_ty {
                                    *r = RuleRow::new(f);
                                }
                            }
                        } else {
                            r.op = combo_sel(c.op).unwrap_or(0);
                        }
                    });
                    post_rebuild();
                }
                K_REMOVE if code == BN_CLICKED as usize => {
                    harvest();
                    with(|s| {
                        if i < s.model.rows.len() {
                            s.model.rows.remove(i);
                        }
                    });
                    post_rebuild();
                }
                K_ADD if code == BN_CLICKED as usize => {
                    harvest();
                    with(|s| {
                        let f = match s.model.rows.get(i) {
                            Some(Row::Rule(r)) => r.field,
                            _ => Field::Artist,
                        };
                        s.model.rows.insert((i + 1).min(s.model.rows.len()), Row::Rule(RuleRow::new(f)));
                    });
                    post_rebuild();
                }
                _ => {}
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (loword(wp), hiword(wp));
            match id as i32 {
                IDOK => {
                    harvest();
                    let res = with(|s| s.model.to_smart());
                    match res {
                        Some(Ok(_)) => {
                            with(|s| {
                                if s.name.trim().is_empty() {
                                    s.name = "untitled smart playlist".into();
                                }
                                s.ok = true;
                            });
                            close(h);
                        }
                        Some(Err(e)) => {
                            let t = w(&e);
                            let c = w("Smart Playlist");
                            MessageBoxW(h, t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONWARNING);
                        }
                        None => close(h),
                    }
                }
                IDCANCEL => close(h),
                _ => on_command(id, code),
            }
            0
        }
        WM_REBUILD => {
            build();
            0
        }
        WM_CLOSE => {
            close(h);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}
