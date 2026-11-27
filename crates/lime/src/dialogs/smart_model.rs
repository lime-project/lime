//! Editable model of a smart playlist for the rule editor, and conversion
//! to/from [`SmartPlaylist`]. Pure logic (unit-tested); the dialog in
//! `smart.rs` only maps it onto controls.

use lime_smart::{DateUnit, Day, Field, FieldType, Limit, LimitUnit, Match, Node, Op, Rule, RuleSet, SelectBy, SmartPlaylist, Value};

/// Operator choices offered for a field type: (op, negate, label).
pub fn ops_for(field: Field) -> Vec<(Op, bool, &'static str)> {
    match field.ty() {
        FieldType::Text => vec![
            (Op::Contains, false, "contains"),
            (Op::Contains, true, "does not contain"),
            (Op::Is, false, "is"),
            (Op::Is, true, "is not"),
            (Op::StartsWith, false, "starts with"),
            (Op::EndsWith, false, "ends with"),
        ],
        FieldType::Number => vec![
            (Op::Is, false, "is"),
            (Op::Is, true, "is not"),
            (Op::Greater, false, "is greater than"),
            (Op::Less, false, "is less than"),
            (Op::InRange, false, "is in the range"),
        ],
        FieldType::Date => vec![
            (Op::Is, false, "is"),
            (Op::Is, true, "is not"),
            (Op::Greater, false, "is after"),
            (Op::Less, false, "is before"),
            (Op::InLast, false, "is in the last"),
            (Op::InLast, true, "is not in the last"),
            (Op::InRange, false, "is in the range"),
        ],
        // Bool: "is true" / "is false" are both `Is` (value decides).
        FieldType::Bool => vec![(Op::Is, false, "is true"), (Op::Is, false, "is false")],
        FieldType::Playlist => vec![(Op::Is, false, "is"), (Op::Is, true, "is not")],
    }
}

pub const DATE_UNITS: [(DateUnit, &str); 3] = [(DateUnit::Days, "days"), (DateUnit::Weeks, "weeks"), (DateUnit::Months, "months")];
pub const LIMIT_UNITS: [(LimitUnit, &str); 5] =
    [(LimitUnit::Items, "items"), (LimitUnit::Minutes, "minutes"), (LimitUnit::Hours, "hours"), (LimitUnit::MB, "MB"), (LimitUnit::GB, "GB")];

/// What value controls a rule row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    /// One edit box.
    One,
    /// Two edit boxes ("to").
    Two,
    /// Number + unit combo.
    Relative,
    /// Playlist combo.
    Playlist,
    /// Nothing (booleans).
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuleRow {
    pub field: Field,
    /// Index into `ops_for(field)`.
    pub op: usize,
    pub v1: String,
    pub v2: String,
    /// Index into [`DATE_UNITS`].
    pub unit: usize,
    pub playlist: Option<i64>,
}

impl RuleRow {
    pub fn new(field: Field) -> Self {
        Self { field, op: 0, v1: String::new(), v2: String::new(), unit: 0, playlist: None }
    }

    pub fn value_kind(&self) -> ValueKind {
        let ops = ops_for(self.field);
        let (op, _, _) = ops[self.op.min(ops.len() - 1)];
        match (self.field.ty(), op) {
            (FieldType::Bool, _) => ValueKind::None,
            (FieldType::Playlist, _) => ValueKind::Playlist,
            (_, Op::InRange) => ValueKind::Two,
            (_, Op::InLast) => ValueKind::Relative,
            _ => ValueKind::One,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Rule(RuleRow),
    /// A nested group or unsupported rule, kept as is.
    Kept(Node),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub any: bool,
    pub rows: Vec<Row>,
    pub limit_on: bool,
    pub limit_value: String,
    /// Index into [`LIMIT_UNITS`].
    pub limit_unit: usize,
    /// Index into `SelectBy::ALL`.
    pub select_by: usize,
    pub only_checked: bool,
    pub live: bool,
    pub random_seed: u64,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            any: false,
            rows: vec![Row::Rule(RuleRow::new(Field::Artist))],
            limit_on: false,
            limit_value: "25".into(),
            limit_unit: 0,
            select_by: 0,
            only_checked: false,
            live: true,
            random_seed: 0,
        }
    }
}

/// Fields whose numbers are shown in another unit than stored.
pub fn fmt_number(field: Field, v: i64) -> String {
    match field {
        Field::Rating | Field::AlbumRating => (v / 20).to_string(),
        Field::Time => format!("{}:{:02}", v / 60_000, v / 1000 % 60),
        Field::Size => {
            let mb = v as f64 / 1_048_576.0;
            if (mb - mb.round()).abs() < 1e-9 { format!("{}", mb.round() as i64) } else { format!("{mb:.2}") }
        }
        _ => v.to_string(),
    }
}

pub fn parse_number(field: Field, s: &str) -> Option<i64> {
    let s = s.trim();
    match field {
        Field::Rating | Field::AlbumRating => {
            let n: i64 = s.trim_end_matches(|c| c == '*' || c == '\u{2605}').trim().parse().ok().or_else(|| Some(s.chars().filter(|c| *c == '*' || *c == '\u{2605}').count() as i64).filter(|n| *n > 0))?;
            (0..=5).contains(&n).then_some(n * 20)
        }
        Field::Time => {
            if let Some((m, sec)) = s.split_once(':') {
                Some(m.trim().parse::<i64>().ok()? * 60_000 + sec.trim().parse::<i64>().ok()? * 1000)
            } else {
                Some(s.parse::<i64>().ok()? * 1000)
            }
        }
        Field::Size => Some((s.parse::<f64>().ok()? * 1_048_576.0).round() as i64),
        _ => s.parse().ok(),
    }
}

/// Unit hint shown after number fields.
pub fn number_hint(field: Field) -> &'static str {
    match field {
        Field::Rating | Field::AlbumRating => "stars",
        Field::Time => "m:ss",
        Field::Size => "MB",
        Field::BitRate => "kbps",
        Field::SampleRate => "Hz",
        _ => "",
    }
}

fn op_index(field: Field, op: Op, negate: bool, value: &Value) -> usize {
    let ops = ops_for(field);
    if field.ty() == FieldType::Bool {
        return if matches!(value, Value::Bool(false)) != negate { 1 } else { 0 };
    }
    ops.iter().position(|(o, n, _)| *o == op && *n == negate).or_else(|| ops.iter().position(|(o, _, _)| *o == op)).unwrap_or(0)
}

impl Model {
    pub fn from_smart(sp: &SmartPlaylist) -> Self {
        let rows = sp
            .rules
            .rules
            .iter()
            .map(|n| match n {
                Node::Rule(r) => Row::Rule(rule_row(r)),
                other => Row::Kept(other.clone()),
            })
            .collect();
        let (limit_on, limit_value, limit_unit, select_by) = match sp.limit {
            Some(l) => (
                true,
                l.value.to_string(),
                LIMIT_UNITS.iter().position(|u| u.0 == l.unit).unwrap_or(0),
                SelectBy::ALL.iter().position(|s| *s == l.selected_by).unwrap_or(0),
            ),
            None => (false, "25".into(), 0, 0),
        };
        Self { any: sp.rules.match_ == Match::Any, rows, limit_on, limit_value, limit_unit, select_by, only_checked: sp.only_checked, live: sp.live, random_seed: sp.random_seed }
    }

    /// Build the playlist definition; `Err` names the first invalid row.
    pub fn to_smart(&self) -> Result<SmartPlaylist, String> {
        let mut nodes = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            match row {
                Row::Kept(n) => nodes.push(n.clone()),
                Row::Rule(r) => nodes.push(Node::Rule(to_rule(r).map_err(|e| format!("Rule {}: {e}", i + 1))?)),
            }
        }
        let limit = if self.limit_on {
            let v: u32 = self.limit_value.trim().parse().map_err(|_| "The limit must be a whole number.".to_string())?;
            if v == 0 {
                return Err("The limit must be at least 1.".into());
            }
            Some(Limit::new(v, LIMIT_UNITS[self.limit_unit.min(LIMIT_UNITS.len() - 1)].0, SelectBy::ALL[self.select_by.min(SelectBy::ALL.len() - 1)]))
        } else {
            None
        };
        let sp = SmartPlaylist {
            rules: RuleSet { match_: if self.any { Match::Any } else { Match::All }, rules: nodes },
            limit,
            only_checked: self.only_checked,
            live: self.live,
            random_seed: self.random_seed,
        };
        sp.validate().map_err(|e| e.to_string())?;
        Ok(sp)
    }
}

fn rule_row(r: &Rule) -> RuleRow {
    let mut row = RuleRow::new(r.field);
    row.op = op_index(r.field, r.op, r.negate, &r.value);
    match &r.value {
        Value::Text(s) => row.v1 = s.clone(),
        Value::Int(n) => row.v1 = fmt_number(r.field, *n),
        Value::Range(a, b) => {
            row.v1 = fmt_number(r.field, *a);
            row.v2 = fmt_number(r.field, *b);
        }
        Value::Date(d) => row.v1 = d.to_string(),
        Value::DateRange(a, b) => {
            row.v1 = a.to_string();
            row.v2 = b.to_string();
        }
        Value::Relative { n, unit } => {
            row.v1 = n.to_string();
            row.unit = DATE_UNITS.iter().position(|u| u.0 == *unit).unwrap_or(0);
        }
        Value::Bool(_) => {}
        Value::Playlist(id) => row.playlist = Some(*id),
    }
    row
}

fn parse_day(s: &str) -> Result<Day, String> {
    s.trim().parse::<Day>().map_err(|_| format!("\"{}\" is not a date (use YYYY-MM-DD).", s.trim()))
}

fn to_rule(r: &RuleRow) -> Result<Rule, String> {
    let ops = ops_for(r.field);
    let (op, negate, _) = ops[r.op.min(ops.len() - 1)];
    let num = |s: &str| parse_number(r.field, s).ok_or_else(|| format!("\"{}\" is not a valid {} value.", s.trim(), r.field.label()));
    let value = match (r.field.ty(), op) {
        (FieldType::Text, _) => Value::Text(r.v1.clone()),
        (FieldType::Number, Op::InRange) => {
            let (a, b) = (num(&r.v1)?, num(&r.v2)?);
            Value::Range(a.min(b), a.max(b))
        }
        (FieldType::Number, _) => Value::Int(num(&r.v1)?),
        (FieldType::Date, Op::InRange) => {
            let (a, b) = (parse_day(&r.v1)?, parse_day(&r.v2)?);
            Value::DateRange(a.min(b), a.max(b))
        }
        (FieldType::Date, Op::InLast) => {
            let n: u32 = r.v1.trim().parse().map_err(|_| format!("\"{}\" is not a whole number.", r.v1.trim()))?;
            Value::Relative { n, unit: DATE_UNITS[r.unit.min(2)].0 }
        }
        (FieldType::Date, _) => Value::Date(parse_day(&r.v1)?),
        (FieldType::Bool, _) => Value::Bool(r.op == 0),
        (FieldType::Playlist, _) => Value::Playlist(r.playlist.ok_or_else(|| "choose a playlist.".to_string())?),
    };
    Ok(Rule { field: r.field, op, negate, value })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(sp: SmartPlaylist) {
        let m = Model::from_smart(&sp);
        let back = m.to_smart().expect("valid");
        assert_eq!(back, sp);
    }

    #[test]
    fn roundtrips() {
        let sp = SmartPlaylist {
            rules: RuleSet::any([
                Node::Rule(Rule::new(Field::Artist, Op::Contains, Value::Text("Bach".into()))),
                Node::Rule(Rule::not(Field::Genre, Op::Is, Value::Text("Podcast".into()))),
                Node::Rule(Rule::new(Field::Rating, Op::Greater, Value::Int(60))),
                Node::Rule(Rule::new(Field::Year, Op::InRange, Value::Range(1990, 1999))),
                Node::Rule(Rule::new(Field::Time, Op::Less, Value::Int(185_000))),
                Node::Rule(Rule::not(Field::LastPlayed, Op::InLast, Value::Relative { n: 3, unit: DateUnit::Months })),
                Node::Rule(Rule::new(Field::DateAdded, Op::Greater, Value::Date(Day::new(2024, 2, 29).unwrap()))),
                Node::Rule(Rule::new(
                    Field::DateAdded,
                    Op::InRange,
                    Value::DateRange(Day::new(2020, 1, 1).unwrap(), Day::new(2020, 12, 31).unwrap()),
                )),
                Node::Rule(Rule::new(Field::Compilation, Op::Is, Value::Bool(false))),
                Node::Rule(Rule::new(Field::HasArtwork, Op::Is, Value::Bool(true))),
                Node::Rule(Rule::not(Field::Playlist, Op::Is, Value::Playlist(7))),
                Node::Group(RuleSet::all([Node::Rule(Rule::new(Field::Plays, Op::Is, Value::Int(0)))])),
            ]),
            limit: Some(Limit::new(50, LimitUnit::Hours, SelectBy::MostPlayed)),
            only_checked: true,
            live: false,
            random_seed: 99,
        };
        roundtrip(sp);
        roundtrip(SmartPlaylist::default());
    }

    #[test]
    fn units() {
        assert_eq!(parse_number(Field::Rating, "4"), Some(80));
        assert_eq!(parse_number(Field::Rating, "6"), None);
        assert_eq!(parse_number(Field::Time, "3:05"), Some(185_000));
        assert_eq!(parse_number(Field::Time, "90"), Some(90_000));
        assert_eq!(parse_number(Field::Size, "2"), Some(2 * 1_048_576));
        assert_eq!(fmt_number(Field::Time, 185_000), "3:05");
        assert_eq!(fmt_number(Field::Size, 3 * 1_048_576), "3");
    }

    #[test]
    fn invalid_rows_are_reported() {
        let mut m = Model::default();
        m.rows = vec![Row::Rule(RuleRow { field: Field::Year, op: 0, v1: "abc".into(), ..RuleRow::new(Field::Year) })];
        let err = m.to_smart().unwrap_err();
        assert!(err.starts_with("Rule 1"), "{err}");
        m.rows = vec![Row::Rule(RuleRow { field: Field::DateAdded, op: 0, v1: "2024-13-01".into(), ..RuleRow::new(Field::DateAdded) })];
        assert!(m.to_smart().is_err());
        m.rows = vec![Row::Rule(RuleRow::new(Field::Playlist))];
        assert!(m.to_smart().is_err());
        m.rows.clear();
        m.limit_on = true;
        m.limit_value = "x".into();
        assert!(m.to_smart().is_err());
    }

    #[test]
    fn value_kinds() {
        let mut r = RuleRow::new(Field::DateAdded);
        assert_eq!(r.value_kind(), ValueKind::One);
        r.op = 4;
        assert_eq!(r.value_kind(), ValueKind::Relative);
        r.op = 6;
        assert_eq!(r.value_kind(), ValueKind::Two);
        assert_eq!(RuleRow::new(Field::Compilation).value_kind(), ValueKind::None);
        assert_eq!(RuleRow::new(Field::Playlist).value_kind(), ValueKind::Playlist);
    }
}
