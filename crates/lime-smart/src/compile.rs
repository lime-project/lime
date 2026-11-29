//! Rules → SQL over `tracks t` (spec 02 §1 evaluation order, §4 limits).
//!
//! Every leaf expression is NULL-free (missing values compare as 0 / empty
//! text, missing dates never match), so `NOT (…)` behaves like the spec's
//! "inverted result" bit.

use crate::{
    Day, FieldType, LimitUnit, Match, Node, Op, Result, Rule, RuleSet, SelectBy, SmartPlaylist,
};
use crate::{Error, Value, FOLD_FN};

/// A bound parameter for a positional `?` placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlValue {
    Int(i64),
    Text(String),
}

/// SQL text plus its parameters, in placeholder order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sql {
    pub sql: String,
    pub params: Vec<SqlValue>,
}

/// What a referenced playlist ("Playlist is …") resolves to.
#[derive(Debug, Clone, PartialEq)]
pub enum PlaylistRef {
    /// Membership is the rows in `playlist_items` (manual playlists, and
    /// snapshots of non-live smart playlists).
    Manual,
    /// A live smart playlist; compiled recursively.
    Smart(Box<SmartPlaylist>),
    /// A folder: union of its children.
    Folder(Vec<i64>),
    /// Deleted / unknown: matches nothing.
    Missing,
}

fn missing(_: i64) -> PlaylistRef {
    PlaylistRef::Missing
}

/// Evaluation context.
pub struct Ctx<'a> {
    /// Current unix time (seconds), for "in the last".
    pub now: i64,
    /// Local offset from UTC in seconds (east positive), for calendar days.
    pub utc_offset: i64,
    /// Resolves playlist ids used by "Playlist is / is not" rules.
    pub resolve: &'a dyn Fn(i64) -> PlaylistRef,
    /// Id of the playlist being compiled, so a self-reference is a cycle.
    pub self_id: Option<i64>,
}

impl<'a> Ctx<'a> {
    pub fn new(now: i64, utc_offset: i64) -> Ctx<'static> {
        Ctx {
            now,
            utc_offset,
            resolve: &missing,
            self_id: None,
        }
    }

    pub fn with_resolver<'b>(self, resolve: &'b dyn Fn(i64) -> PlaylistRef) -> Ctx<'b> {
        Ctx {
            now: self.now,
            utc_offset: self.utc_offset,
            resolve,
            self_id: self.self_id,
        }
    }

    pub fn for_playlist(mut self, id: i64) -> Self {
        self.self_id = Some(id);
        self
    }
}

/// Boolean SQL expression over alias `t` that is true for members of the
/// playlist (rules, "only checked" and the limit all applied). Use it as
/// `SELECT t.id FROM tracks t WHERE <expr> ORDER BY <view sort>`.
pub fn compile_filter(sp: &SmartPlaylist, ctx: &Ctx<'_>) -> Result<Sql> {
    sp.validate()?;
    let mut c = Compiler::new(ctx);
    let sql = c.filter(sp)?;
    Ok(Sql {
        sql,
        params: c.params,
    })
}

/// `SELECT … ` statement returning member ids (one column) in "selected
/// by" order when a limit is set (unordered otherwise).
pub fn compile_select(sp: &SmartPlaylist, ctx: &Ctx<'_>) -> Result<Sql> {
    sp.validate()?;
    let mut c = Compiler::new(ctx);
    let sql = c.select(sp, true)?;
    Ok(Sql {
        sql,
        params: c.params,
    })
}

struct Compiler<'c, 'a> {
    ctx: &'c Ctx<'a>,
    stack: Vec<i64>,
    params: Vec<SqlValue>,
}

impl<'c, 'a> Compiler<'c, 'a> {
    fn new(ctx: &'c Ctx<'a>) -> Self {
        Self {
            ctx,
            stack: ctx.self_id.into_iter().collect(),
            params: Vec::new(),
        }
    }

    fn filter(&mut self, sp: &SmartPlaylist) -> Result<String> {
        if sp.limit.is_some() {
            Ok(format!("t.id IN ({})", self.select(sp, false)?))
        } else {
            self.unlimited(sp)
        }
    }

    fn unlimited(&mut self, sp: &SmartPlaylist) -> Result<String> {
        let rules = self.set(&sp.rules)?;
        Ok(if sp.only_checked {
            format!("(t.checked != 0 AND {rules})")
        } else {
            rules
        })
    }

    fn select(&mut self, sp: &SmartPlaylist, ordered: bool) -> Result<String> {
        let w = self.unlimited(sp)?;
        let Some(l) = sp.limit else {
            return Ok(format!("SELECT t.id FROM tracks t WHERE {w}"));
        };
        let order = order_sql(l.selected_by, sp.random_seed);
        let v = l.value as i64;
        let (col, max) = match l.unit {
            LimitUnit::Items => {
                return Ok(format!(
                    "SELECT t.id FROM tracks t WHERE {w} ORDER BY {order} LIMIT {v}"
                ));
            }
            LimitUnit::Minutes => ("duration_ms", v * 60_000),
            LimitUnit::Hours => ("duration_ms", v * 3_600_000),
            LimitUnit::MB => ("size", v * 1_048_576),
            LimitUnit::GB => ("size", v * 1_073_741_824),
        };
        // Longest prefix (in selection order) whose running total fits.
        let tail = if ordered { " ORDER BY rn" } else { "" };
        Ok(format!(
            "SELECT id FROM (SELECT t.id AS id, \
             SUM(coalesce(t.{col}, 0)) OVER (ORDER BY {order} ROWS UNBOUNDED PRECEDING) AS run, \
             ROW_NUMBER() OVER (ORDER BY {order}) AS rn \
             FROM tracks t WHERE {w}) WHERE run <= {max}{tail}"
        ))
    }

    fn set(&mut self, set: &RuleSet) -> Result<String> {
        let mut parts = Vec::new();
        for n in &set.rules {
            match n {
                Node::Rule(r) => parts.push(self.rule(r)?),
                Node::Group(g) => parts.push(self.set(g)?),
                Node::Unsupported(_) => {}
            }
        }
        Ok(match parts.len() {
            0 => "1".to_string(),
            1 => parts.pop().unwrap_or_default(),
            _ => {
                let j = if set.match_ == Match::All {
                    " AND "
                } else {
                    " OR "
                };
                format!("({})", parts.join(j))
            }
        })
    }

    fn rule(&mut self, r: &Rule) -> Result<String> {
        let base = match r.field.ty() {
            FieldType::Text => self.text(r),
            FieldType::Number => number(r),
            FieldType::Date => self.date(r),
            FieldType::Bool => {
                let Value::Bool(b) = r.value else {
                    unreachable!("validated")
                };
                format!(
                    "((coalesce(t.{}, 0) != 0) = {})",
                    r.field.column(),
                    b as i32
                )
            }
            FieldType::Playlist => {
                let Value::Playlist(id) = r.value else {
                    unreachable!("validated")
                };
                self.playlist(id)?
            }
        };
        Ok(if r.negate {
            format!("(NOT {base})")
        } else {
            base
        })
    }

    fn text(&mut self, r: &Rule) -> String {
        let Value::Text(v) = &r.value else {
            unreachable!("validated")
        };
        let v = crate::fold(v);
        let c = format!("{FOLD_FN}(coalesce(t.{}, ''))", r.field.column());
        if v.is_empty() && r.op != Op::Is {
            return "(1)".into(); // every string contains / starts / ends with ""
        }
        let len = v.chars().count() as i64;
        self.params.push(SqlValue::Text(v));
        match r.op {
            Op::Is => format!("({c} = ?)"),
            Op::Contains => format!("(instr({c}, ?) > 0)"),
            Op::StartsWith => format!("(instr({c}, ?) = 1)"),
            Op::EndsWith => format!("(substr({c}, -{len}) = ?)"),
            _ => unreachable!("validated"),
        }
    }

    fn date(&self, r: &Rule) -> String {
        let col = format!("t.{}", r.field.column());
        let off = self.ctx.utc_offset;
        let day = |d: &Day| d.start_unix(off);
        let cond = match (&r.op, &r.value) {
            (Op::Is, Value::Date(d)) => {
                format!("{col} >= {} AND {col} < {}", day(d), day(d) + 86_400)
            }
            (Op::Greater, Value::Date(d)) => format!("{col} >= {}", day(d) + 86_400),
            (Op::Less, Value::Date(d)) => format!("{col} < {}", day(d)),
            (Op::InRange, Value::DateRange(a, b)) => {
                let (a, b) = if a <= b { (a, b) } else { (b, a) };
                format!("{col} >= {} AND {col} < {}", day(a), day(b) + 86_400)
            }
            (Op::InLast, Value::Relative { n, unit }) => {
                format!("{col} > {}", self.ctx.now - *n as i64 * unit.seconds())
            }
            _ => unreachable!("validated"),
        };
        format!("coalesce(({cond}), 0)")
    }

    fn playlist(&mut self, id: i64) -> Result<String> {
        if self.stack.contains(&id) {
            return Err(Error::Cycle(id));
        }
        self.stack.push(id);
        let out = match (self.ctx.resolve)(id) {
            PlaylistRef::Manual => {
                self.params.push(SqlValue::Int(id));
                "(t.id IN (SELECT track_id FROM playlist_items WHERE playlist_id = ?))".to_string()
            }
            PlaylistRef::Smart(sp) => {
                sp.validate()?;
                format!("({})", self.filter(&sp)?)
            }
            PlaylistRef::Folder(children) => {
                let mut parts = Vec::new();
                for c in children {
                    parts.push(self.playlist(c)?);
                }
                if parts.is_empty() {
                    "(0)".into()
                } else {
                    format!("({})", parts.join(" OR "))
                }
            }
            PlaylistRef::Missing => "(0)".into(),
        };
        self.stack.pop();
        Ok(out)
    }
}

fn number(r: &Rule) -> String {
    let c = format!("coalesce(t.{}, 0)", r.field.column());
    match (&r.op, &r.value) {
        (Op::Is, Value::Int(n)) => format!("({c} = {n})"),
        (Op::Greater, Value::Int(n)) => format!("({c} > {n})"),
        (Op::Less, Value::Int(n)) => format!("({c} < {n})"),
        (Op::InRange, Value::Range(a, b)) => format!("({c} BETWEEN {} AND {})", a.min(b), a.max(b)),
        _ => unreachable!("validated"),
    }
}

/// ORDER BY for "selected by" (column refs qualified with `t`; `t.id` last
/// so every order is total and deterministic).
fn order_sql(by: SelectBy, seed: u64) -> String {
    match by {
        SelectBy::Random => {
            // Seeded multiplicative permutation modulo a prime: a stable
            // shuffle until the seed changes. The seed picks the multiplier,
            // so a new seed gives a different order (adding the seed to the
            // id only rotated the same cyclic order, and a small limit could
            // come out unchanged). id < 2^31 and m < 2^32 keep the product
            // inside SQLite's 64-bit integers.
            const P: u64 = 4_294_967_311;
            // splitmix64 spreads nearby seeds over the whole range, so the
            // product wraps around P even for small ids.
            let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let m = 2 + z % (P - 3);
            format!("((t.id % {P}) * {m}) % {P}, t.id")
        }
        SelectBy::Album => "t.k_album, t.k_album_artist, t.disc_no, t.track_no, t.id".into(),
        SelectBy::Artist => "t.k_artist, t.k_album, t.disc_no, t.track_no, t.id".into(),
        SelectBy::Genre => {
            "t.k_genre, t.k_album_artist, t.k_album, t.disc_no, t.track_no, t.id".into()
        }
        SelectBy::Title => "t.k_title, t.k_artist, t.id".into(),
        SelectBy::HighestRating => "t.rating DESC, t.id".into(),
        SelectBy::LowestRating => "t.rating ASC, t.id".into(),
        SelectBy::MostPlayed => "t.play_count DESC, t.last_played DESC, t.id".into(),
        SelectBy::LeastPlayed => "t.play_count ASC, t.last_played ASC, t.id".into(),
        // NULL (never played) sorts lowest in SQLite: last for DESC, first for ASC.
        SelectBy::MostRecentlyPlayed => "t.last_played DESC, t.id".into(),
        SelectBy::LeastRecentlyPlayed => "t.last_played ASC, t.id".into(),
        SelectBy::MostRecentlyAdded => "t.date_added DESC, t.id DESC".into(),
        SelectBy::LeastRecentlyAdded => "t.date_added ASC, t.id ASC".into(),
    }
}
