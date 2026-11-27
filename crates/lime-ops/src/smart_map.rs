//! Library XML smart-playlist rules ([`lime_libxml::smart`]) → Lime rules
//! ([`lime_smart`]).
//!
//! Rules Lime cannot express (media kind, video fields, bit masks, odd
//! operators) become [`lime_smart::Node::Unsupported`] carrying the
//! original rule as JSON: they are ignored when evaluating, flagged in the
//! UI, and the count is reported.

use lime_libxml::smart as it;
use lime_libxml::PersistentId;
use lime_smart as sm;

/// Result of a conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct Converted {
    pub smart: sm::SmartPlaylist,
    /// Rules kept as `Unsupported` (not evaluated).
    pub unsupported: usize,
    /// Human-readable notes (approximations, dropped settings).
    pub notes: Vec<String>,
}

/// Convert one decoded library XML smart playlist. `playlist` maps a library XML
/// playlist persistent id to the Lime playlist id (for "Playlist is"
/// rules); `utc_offset` (seconds east) turns absolute dates into local days.
pub fn convert(
    src: &it::SmartPlaylist,
    playlist: &dyn Fn(PersistentId) -> Option<i64>,
    utc_offset: i64,
) -> Converted {
    let mut c = Conv { playlist, utc_offset, unsupported: 0, notes: Vec::new() };
    let rules = match (&src.criteria, src.rules_enabled) {
        (Some(g), true) => c.group(g),
        (Some(_), false) => {
            c.notes.push("rules are switched off in the file; list matches every track".into());
            sm::RuleSet::default()
        }
        (None, _) => sm::RuleSet::default(),
    };
    let limit = src.limit.as_ref().filter(|l| l.enabled).and_then(|l| c.limit(l));
    let smart = sm::SmartPlaylist {
        rules,
        limit,
        only_checked: src.only_checked,
        live: src.live_update,
        random_seed: 0,
    };
    Converted { smart, unsupported: c.unsupported, notes: c.notes }
}

struct Conv<'a> {
    playlist: &'a dyn Fn(PersistentId) -> Option<i64>,
    utc_offset: i64,
    unsupported: usize,
    notes: Vec<String>,
}

fn field(f: it::Field) -> Option<sm::Field> {
    use it::Field as I;
    use sm::Field as A;
    Some(match f {
        I::Name => A::Title,
        I::Album => A::Album,
        I::Artist => A::Artist,
        I::BitRate => A::BitRate,
        I::SampleRate => A::SampleRate,
        I::Year => A::Year,
        I::Genre => A::Genre,
        I::Kind => A::Kind,
        I::DateModified => A::DateModified,
        I::TrackNumber => A::TrackNumber,
        I::Size => A::Size,
        I::Time => A::Time,
        I::Comments => A::Comments,
        I::DateAdded => A::DateAdded,
        I::Composer => A::Composer,
        I::Plays => A::Plays,
        I::LastPlayed => A::LastPlayed,
        I::DiscNumber => A::DiscNumber,
        I::Rating => A::Rating,
        I::Checked => A::Checked,
        I::Compilation => A::Compilation,
        I::Bpm => A::Bpm,
        I::Grouping => A::Grouping,
        I::Playlist => A::Playlist,
        I::Skips => A::Skips,
        I::LastSkipped => A::LastSkipped,
        I::AlbumArtist => A::AlbumArtist,
        I::SortName => A::SortTitle,
        I::SortAlbum => A::SortAlbum,
        I::SortArtist => A::SortArtist,
        I::SortAlbumArtist => A::SortAlbumArtist,
        I::SortComposer => A::SortComposer,
        I::AlbumRating => A::AlbumRating,
        I::Description | I::Category | I::MediaKind | I::Show | I::Season | I::SortShow => return None,
    })
}

impl Conv<'_> {
    fn day(&self, unix: i64) -> sm::Day {
        sm::Day::from_days((unix + self.utc_offset).div_euclid(86_400))
    }

    fn unsupported(&mut self, raw: serde_json::Value) -> sm::Node {
        self.unsupported += 1;
        sm::Node::Unsupported(raw)
    }

    fn group(&mut self, g: &it::RuleGroup) -> sm::RuleSet {
        let mut out = sm::RuleSet {
            match_: match g.conjunction {
                it::Conjunction::All => sm::Match::All,
                it::Conjunction::Any => sm::Match::Any,
            },
            rules: Vec::new(),
        };
        for n in &g.rules {
            match n {
                it::RuleNode::Condition(r) if !r.enabled => {
                    self.notes.push(format!("disabled rule on {:?} skipped", r.field));
                }
                it::RuleNode::Condition(r) => {
                    let node = self.rule(r);
                    out.rules.push(node);
                }
                it::RuleNode::Group { group, enabled, .. } => {
                    if *enabled {
                        let sub = self.group(group);
                        out.rules.push(sm::Node::Group(sub));
                    } else {
                        self.notes.push("disabled rule group skipped".into());
                    }
                }
                it::RuleNode::Unsupported(raw) => {
                    let v = serde_json::to_value(raw).unwrap_or(serde_json::Value::Null);
                    let node = self.unsupported(serde_json::json!({ "xml_raw": v }));
                    out.rules.push(node);
                }
            }
        }
        out
    }

    fn rule(&mut self, r: &it::Rule) -> sm::Node {
        match self.try_rule(r) {
            Some(rule) if rule.validate().is_ok() => sm::Node::Rule(rule),
            _ => {
                let v = serde_json::to_value(r).unwrap_or(serde_json::Value::Null);
                self.unsupported(serde_json::json!({ "xml": v }))
            }
        }
    }

    fn try_rule(&mut self, r: &it::Rule) -> Option<sm::Rule> {
        use it::Operator as O;
        use it::RuleValue as V;
        let f = field(r.field)?;
        let neg = r.negate;
        let mk = |op: sm::Op, value: sm::Value, negate: bool| sm::Rule { field: f, op, negate, value };
        match f.ty() {
            sm::FieldType::Text => {
                let V::Text(s) = &r.value else { return None };
                let op = match r.op {
                    O::Is => sm::Op::Is,
                    O::Contains => sm::Op::Contains,
                    O::StartsWith if !neg => sm::Op::StartsWith,
                    O::EndsWith if !neg => sm::Op::EndsWith,
                    _ => return None,
                };
                Some(mk(op, sm::Value::Text(s.clone()), neg))
            }
            sm::FieldType::Number => match (&r.value, r.op) {
                (V::Number(n), O::Is) => Some(mk(sm::Op::Is, sm::Value::Int(*n), neg)),
                (V::Number(n), O::GreaterThan) if !neg => Some(mk(sm::Op::Greater, sm::Value::Int(*n), false)),
                (V::Number(n), O::LessThan) if !neg => Some(mk(sm::Op::Less, sm::Value::Int(*n), false)),
                (V::Number(n), O::GreaterOrEqual) if !neg => Some(mk(sm::Op::Greater, sm::Value::Int(n - 1), false)),
                (V::Number(n), O::LessOrEqual) if !neg => Some(mk(sm::Op::Less, sm::Value::Int(n + 1), false)),
                (V::NumberRange { from, to }, O::InRange) if !neg => {
                    Some(mk(sm::Op::InRange, sm::Value::Range(*from.min(to), *from.max(to)), false))
                }
                (V::NumberRange { from, to }, O::Between) if !neg => {
                    Some(mk(sm::Op::InRange, sm::Value::Range(from.min(to) + 1, from.max(to) - 1), false))
                }
                _ => None,
            },
            sm::FieldType::Date => match (&r.value, r.op) {
                (V::Date(t), O::Is) if !neg => Some(mk(sm::Op::Is, sm::Value::Date(self.day(*t)), false)),
                (V::Date(t), O::GreaterThan) if !neg => Some(mk(sm::Op::Greater, sm::Value::Date(self.day(*t)), false)),
                (V::Date(t), O::LessThan) if !neg => Some(mk(sm::Op::Less, sm::Value::Date(self.day(*t)), false)),
                (V::DateRange { from, to }, O::InRange | O::Between) if !neg => {
                    let (a, b) = (self.day(*from.min(to)), self.day(*from.max(to)));
                    Some(mk(sm::Op::InRange, sm::Value::DateRange(a, b), false))
                }
                (V::Relative { count, unit }, O::InTheLast | O::Between) => {
                    let (n, unit) = match unit {
                        it::DateUnit::Days => (*count, sm::DateUnit::Days),
                        it::DateUnit::Weeks => (*count, sm::DateUnit::Weeks),
                        it::DateUnit::Months => (*count, sm::DateUnit::Months),
                        it::DateUnit::Seconds(s) if *s > 0 && (count * s) % 86_400 == 0 => {
                            self.notes.push(format!("relative date of {count}×{s}s converted to days"));
                            (count * s / 86_400, sm::DateUnit::Days)
                        }
                        it::DateUnit::Seconds(_) => return None,
                    };
                    let n = u32::try_from(n.abs()).ok()?;
                    Some(mk(sm::Op::InLast, sm::Value::Relative { n, unit }, neg))
                }
                _ => None,
            },
            sm::FieldType::Bool => match (&r.value, r.op) {
                (V::Bool(b), O::Is) => Some(mk(sm::Op::Is, sm::Value::Bool(*b != neg), false)),
                // The format stores some flags as numbers / masks.
                (V::Number(n), O::Is) => Some(mk(sm::Op::Is, sm::Value::Bool((*n != 0) != neg), false)),
                (V::Mask { value, mask }, O::MaskEqual | O::MaskAny) if *mask != 0 => {
                    Some(mk(sm::Op::Is, sm::Value::Bool((value & mask != 0) != neg), false))
                }
                _ => None,
            },
            sm::FieldType::Playlist => match &r.value {
                V::Playlist(pid) if r.op == O::Is => {
                    let local = (self.playlist)(*pid)?;
                    Some(mk(sm::Op::Is, sm::Value::Playlist(local), neg))
                }
                _ => None,
            },
        }
    }

    fn limit(&mut self, l: &it::Limit) -> Option<sm::Limit> {
        let unit = match l.unit {
            it::LimitUnit::Items => sm::LimitUnit::Items,
            it::LimitUnit::Minutes => sm::LimitUnit::Minutes,
            it::LimitUnit::Hours => sm::LimitUnit::Hours,
            it::LimitUnit::Megabytes => sm::LimitUnit::MB,
            it::LimitUnit::Gigabytes => sm::LimitUnit::GB,
        };
        use sm::SelectBy as S;
        let rev = l.reverse;
        let by = match l.selected_by {
            it::SelectedBy::Random => S::Random,
            it::SelectedBy::Name => S::Title,
            it::SelectedBy::Album => S::Album,
            it::SelectedBy::Artist => S::Artist,
            it::SelectedBy::Genre => S::Genre,
            it::SelectedBy::DateAdded => if rev { S::LeastRecentlyAdded } else { S::MostRecentlyAdded },
            it::SelectedBy::PlayCount => if rev { S::LeastPlayed } else { S::MostPlayed },
            it::SelectedBy::LastPlayed => if rev { S::LeastRecentlyPlayed } else { S::MostRecentlyPlayed },
            it::SelectedBy::Rating => if rev { S::LowestRating } else { S::HighestRating },
            it::SelectedBy::Other(code) => {
                self.notes.push(format!("limit \"selected by\" code {code} unknown; using random"));
                S::Random
            }
        };
        if rev && matches!(by, S::Title | S::Album | S::Artist | S::Genre) {
            self.notes.push(format!("reverse order for \"selected by {}\" not supported", by.label()));
        }
        Some(sm::Limit::new(l.value, unit, by))
    }
}
