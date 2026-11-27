//! Smart playlist blobs (`Smart Info`, `Smart Criteria`) <-> neutral rule model (spec 02 §5).
//!
//! All multi-byte integers in the blobs are big-endian. Unknown field ids or operators are
//! kept verbatim as [`RuleNode::Unsupported`] (with a warning) so they can be re-encoded.

use crate::value::{base64_serde, PersistentId, PlistDate, MAC_EPOCH_OFFSET};
use serde::{Deserialize, Serialize};

/// Size of the `Smart Info` blob in library XML files.
pub const SMART_INFO_LEN: usize = 112;
/// Size of the `Smart Criteria` header.
pub const CRITERIA_HEADER_LEN: usize = 136;
/// Size of a rule record before its value.
pub const RULE_HEADER_LEN: usize = 56;
/// Size of a numeric value block.
pub const NUMERIC_BLOCK_LEN: usize = 68;
/// Slot-0 marker for relative ("in the last") dates.
pub const RELATIVE_DATE_MARKER: i64 = 0x2DAE_2DAE_2DAE_2DAE;
/// Operator bit: invert the comparison.
pub const OP_NOT: u32 = 0x0200_0000;
/// Operator bit set on text rules in the format (ignored on read, set on write).
pub const OP_TEXT: u32 = 0x0100_0000;

const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SmartError {
    #[error("Smart Info too short ({0} bytes)")]
    InfoTooShort(usize),
    #[error("Smart Criteria too short ({0} bytes)")]
    CriteriaTooShort(usize),
    #[error("Smart Criteria has bad magic")]
    BadMagic,
    #[error("Smart Criteria truncated at offset {0}")]
    Truncated(usize),
    #[error("Smart Criteria nesting deeper than {MAX_DEPTH}")]
    TooDeep,
}

/// A decoded smart playlist definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmartPlaylist {
    /// Live updating.
    pub live_update: bool,
    /// "Match the following rules" checkbox.
    pub rules_enabled: bool,
    /// Match only checked items.
    pub only_checked: bool,
    /// Limit settings (present even when disabled, to round-trip the UI state).
    pub limit: Option<Limit>,
    /// Rule set; `None` when no `Smart Criteria` blob exists.
    pub criteria: Option<RuleGroup>,
    /// `Smart Info` byte 14 (unknown meaning), preserved.
    #[serde(default)]
    pub info_flag14: u8,
}

impl Default for SmartPlaylist {
    fn default() -> Self {
        SmartPlaylist {
            live_update: true,
            rules_enabled: true,
            only_checked: false,
            limit: None,
            criteria: None,
            info_flag14: 0,
        }
    }
}

impl SmartPlaylist {
    /// True if any rule (at any depth) could not be decoded.
    pub fn has_unsupported(&self) -> bool {
        fn walk(g: &RuleGroup) -> bool {
            g.rules.iter().any(|r| match r {
                RuleNode::Unsupported(_) => true,
                RuleNode::Group { group, .. } => walk(group),
                RuleNode::Condition(_) => false,
            })
        }
        self.criteria.as_ref().is_some_and(walk)
    }

    /// Persistent ids of playlists referenced by `Playlist is …` rules.
    pub fn referenced_playlists(&self) -> Vec<PersistentId> {
        fn walk(g: &RuleGroup, out: &mut Vec<PersistentId>) {
            for r in &g.rules {
                match r {
                    RuleNode::Condition(Rule { value: RuleValue::Playlist(p), .. }) => out.push(*p),
                    RuleNode::Group { group, .. } => walk(group, out),
                    _ => {}
                }
            }
        }
        let mut v = Vec::new();
        if let Some(g) = &self.criteria {
            walk(g, &mut v);
        }
        v
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub enabled: bool,
    pub unit: LimitUnit,
    pub value: u32,
    pub selected_by: SelectedBy,
    /// "lowest"/"least" variants.
    pub reverse: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitUnit {
    Items,
    Minutes,
    Hours,
    Megabytes,
    Gigabytes,
}

impl LimitUnit {
    /// Stored code (spec 02 §5.1, [I]: 1=minutes, 2=MB, 3=items, 4=hours, 5=GB).
    pub fn code(self) -> u8 {
        match self {
            LimitUnit::Minutes => 1,
            LimitUnit::Megabytes => 2,
            LimitUnit::Items => 3,
            LimitUnit::Hours => 4,
            LimitUnit::Gigabytes => 5,
        }
    }

    pub fn from_code(c: u8) -> Option<Self> {
        Some(match c {
            1 => LimitUnit::Minutes,
            2 => LimitUnit::Megabytes,
            3 => LimitUnit::Items,
            4 => LimitUnit::Hours,
            5 => LimitUnit::Gigabytes,
            _ => return None,
        })
    }
}

/// "Selected by" order. Highest/most variants; `Limit::reverse` gives lowest/least.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectedBy {
    Random,
    Name,
    Album,
    Artist,
    Genre,
    DateAdded,
    PlayCount,
    LastPlayed,
    Rating,
    /// Unrecognised stored code.
    Other(u32),
}

impl SelectedBy {
    pub fn code(self) -> u32 {
        match self {
            SelectedBy::Random => 2,
            SelectedBy::Name => 5,
            SelectedBy::Album => 6,
            SelectedBy::Artist => 7,
            SelectedBy::Genre => 9,
            SelectedBy::DateAdded => 0x15,
            SelectedBy::PlayCount => 0x19,
            SelectedBy::LastPlayed => 0x1a,
            SelectedBy::Rating => 0x1c,
            SelectedBy::Other(c) => c,
        }
    }

    pub fn from_code(c: u32) -> Self {
        match c {
            2 => SelectedBy::Random,
            5 => SelectedBy::Name,
            6 => SelectedBy::Album,
            7 => SelectedBy::Artist,
            9 => SelectedBy::Genre,
            0x15 => SelectedBy::DateAdded,
            0x19 => SelectedBy::PlayCount,
            0x1a => SelectedBy::LastPlayed,
            0x1c => SelectedBy::Rating,
            o => SelectedBy::Other(o),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conjunction {
    All,
    Any,
}

/// A rule set (top level or nested group).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleGroup {
    #[serde(rename = "match")]
    pub conjunction: Conjunction,
    pub rules: Vec<RuleNode>,
    /// Header byte 14 (unknown meaning), preserved.
    #[serde(default)]
    pub flag14: u8,
}

impl RuleGroup {
    pub fn new(conjunction: Conjunction, rules: Vec<RuleNode>) -> Self {
        RuleGroup { conjunction, rules, flag14: 0 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuleNode {
    Condition(Rule),
    Group {
        group: RuleGroup,
        enabled: bool,
        /// Field id / operator word stored on the group record (meaning unknown), preserved.
        #[serde(default)]
        raw_field: u32,
        #[serde(default)]
        raw_op: u32,
    },
    Unsupported(RawRule),
}

/// One condition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub field: Field,
    pub op: Operator,
    /// NOT bit ("does not contain", "is not", "is false", "is not in the last").
    pub negate: bool,
    pub value: RuleValue,
    /// Rule record byte 9 (stored inverted from an internal "disabled" flag; normally true).
    pub enabled: bool,
}

/// A rule in the file that this decoder does not understand, kept verbatim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawRule {
    pub field_id: u32,
    pub operator: u32,
    pub flag9: u8,
    #[serde(with = "base64_serde")]
    pub value: Vec<u8>,
    pub reason: String,
}

/// Value class of a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Number,
    Date,
    Boolean,
    Playlist,
    MediaKind,
}

macro_rules! fields {
    ($($id:literal => $name:ident : $kind:ident),* $(,)?) => {
        /// Rule fields with known stored ids (spec 02 §2.2).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum Field { $($name),* }

        impl Field {
            pub fn id(self) -> u32 { match self { $(Field::$name => $id),* } }
            pub fn from_id(id: u32) -> Option<Self> { match id { $($id => Some(Field::$name),)* _ => None } }
            pub fn kind(self) -> FieldKind { match self { $(Field::$name => FieldKind::$kind),* } }
            pub const ALL: &'static [Field] = &[$(Field::$name),*];
        }
    };
}

fields! {
    0x02 => Name: Text,
    0x03 => Album: Text,
    0x04 => Artist: Text,
    0x05 => BitRate: Number,
    0x06 => SampleRate: Number,
    0x07 => Year: Number,
    0x08 => Genre: Text,
    0x09 => Kind: Text,
    0x0a => DateModified: Date,
    0x0b => TrackNumber: Number,
    0x0c => Size: Number,
    0x0d => Time: Number,
    0x0e => Comments: Text,
    0x10 => DateAdded: Date,
    0x12 => Composer: Text,
    0x16 => Plays: Number,
    0x17 => LastPlayed: Date,
    0x18 => DiscNumber: Number,
    0x19 => Rating: Number,
    0x1d => Checked: Boolean,
    0x1f => Compilation: Boolean,
    0x23 => Bpm: Number,
    0x27 => Grouping: Text,
    0x28 => Playlist: Playlist,
    0x36 => Description: Text,
    0x37 => Category: Text,
    0x3c => MediaKind: MediaKind,
    0x3e => Show: Text,
    0x3f => Season: Number,
    0x44 => Skips: Number,
    0x45 => LastSkipped: Date,
    0x47 => AlbumArtist: Text,
    0x4e => SortName: Text,
    0x4f => SortAlbum: Text,
    0x50 => SortArtist: Text,
    0x51 => SortAlbumArtist: Text,
    0x52 => SortComposer: Text,
    0x53 => SortShow: Text,
    0x5a => AlbumRating: Number,
}

/// Base comparison (low 24 bits of the operator word), plus the derived `InTheLast`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operator {
    Is,
    Contains,
    StartsWith,
    EndsWith,
    GreaterThan,
    GreaterOrEqual,
    LessThan,
    LessOrEqual,
    /// Inclusive range.
    InRange,
    /// Strictly between.
    Between,
    /// Relative date: within the last N units (stored as `Between` + relative value).
    InTheLast,
    /// `v & mask != 0`.
    MaskAny,
    /// `v & mask == value`.
    MaskEqual,
}

impl Operator {
    pub fn base_code(self) -> u32 {
        match self {
            Operator::Is => 0x001,
            Operator::Contains => 0x002,
            Operator::StartsWith => 0x004,
            Operator::EndsWith => 0x008,
            Operator::GreaterThan => 0x010,
            Operator::GreaterOrEqual => 0x020,
            Operator::LessThan => 0x040,
            Operator::LessOrEqual => 0x080,
            Operator::InRange => 0x100,
            Operator::Between | Operator::InTheLast => 0x200,
            Operator::MaskAny => 0x400,
            Operator::MaskEqual => 0x800,
        }
    }

    pub fn from_base(code: u32) -> Option<Self> {
        Some(match code {
            0x001 => Operator::Is,
            0x002 => Operator::Contains,
            0x004 => Operator::StartsWith,
            0x008 => Operator::EndsWith,
            0x010 => Operator::GreaterThan,
            0x020 => Operator::GreaterOrEqual,
            0x040 => Operator::LessThan,
            0x080 => Operator::LessOrEqual,
            0x100 => Operator::InRange,
            0x200 => Operator::Between,
            0x400 => Operator::MaskAny,
            0x800 => Operator::MaskEqual,
            _ => return None,
        })
    }

    fn is_range(self) -> bool {
        matches!(self, Operator::InRange | Operator::Between)
    }

    fn is_text_op(self) -> bool {
        !matches!(self, Operator::MaskAny | Operator::MaskEqual | Operator::InTheLast)
    }
}

/// Unit of a relative date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateUnit {
    Days,
    Weeks,
    Months,
    /// Any other unit, as seconds per unit.
    Seconds(i64),
}

impl DateUnit {
    pub fn seconds(self) -> i64 {
        match self {
            DateUnit::Days => 86_400,
            DateUnit::Weeks => 604_800,
            DateUnit::Months => 2_628_000,
            DateUnit::Seconds(s) => s,
        }
    }

    pub fn from_seconds(s: i64) -> Self {
        match s {
            86_400 => DateUnit::Days,
            604_800 => DateUnit::Weeks,
            2_628_000 => DateUnit::Months,
            o => DateUnit::Seconds(o),
        }
    }
}

/// Rule operand(s). Dates are Unix seconds (UTC); sizes bytes; time ms; ratings 0–100.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum RuleValue {
    Text(String),
    Number(i64),
    NumberRange { from: i64, to: i64 },
    Date(i64),
    DateRange { from: i64, to: i64 },
    Relative { count: i64, unit: DateUnit },
    Bool(bool),
    Playlist(PersistentId),
    Mask { value: i64, mask: i64 },
}

// ---------------------------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------------------------

fn be_u32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes(b[off..off + 4].try_into().unwrap())
}

fn be_i64(b: &[u8], off: usize) -> i64 {
    i64::from_be_bytes(b[off..off + 8].try_into().unwrap())
}

/// Decodes the two blobs. Missing `Smart Info` yields defaults (live, rules enabled).
/// Returns the playlist plus warnings (unsupported rules, odd values).
pub fn decode_smart(
    info: Option<&[u8]>,
    criteria: Option<&[u8]>,
) -> Result<(SmartPlaylist, Vec<String>), SmartError> {
    let mut warnings = Vec::new();
    let mut sp = SmartPlaylist::default();
    if let Some(info) = info {
        decode_info(info, &mut sp, &mut warnings)?;
    }
    if let Some(c) = criteria {
        sp.criteria = Some(decode_criteria(c, 0, &mut warnings)?);
    }
    Ok((sp, warnings))
}

fn decode_info(b: &[u8], sp: &mut SmartPlaylist, warnings: &mut Vec<String>) -> Result<(), SmartError> {
    if b.len() < 15 {
        return Err(SmartError::InfoTooShort(b.len()));
    }
    sp.live_update = b[0] != 0;
    sp.rules_enabled = b[1] != 0;
    let limit_enabled = b[2] != 0;
    let unit = LimitUnit::from_code(b[3]);
    let selected_by = SelectedBy::from_code(be_u32(b, 4));
    let value = be_u32(b, 8);
    sp.only_checked = b[12] != 0;
    let reverse = b[13] != 0;
    sp.info_flag14 = b[14];
    sp.limit = match unit {
        Some(unit) => Some(Limit { enabled: limit_enabled, unit, value, selected_by, reverse }),
        None => {
            if limit_enabled {
                warnings.push(format!("limit enabled with unknown unit code {}; limit ignored", b[3]));
            }
            None
        }
    };
    if let SelectedBy::Other(c) = selected_by {
        if limit_enabled {
            warnings.push(format!("unknown limit 'selected by' code {c:#x}"));
        }
    }
    Ok(())
}

fn decode_criteria(b: &[u8], depth: usize, warnings: &mut Vec<String>) -> Result<RuleGroup, SmartError> {
    if depth > MAX_DEPTH {
        return Err(SmartError::TooDeep);
    }
    if b.len() < CRITERIA_HEADER_LEN {
        return Err(SmartError::CriteriaTooShort(b.len()));
    }
    if &b[0..4] != b"SLst" {
        return Err(SmartError::BadMagic);
    }
    let count = be_u32(b, 8) as usize;
    let flag14 = b[14];
    let conjunction = if b[15] & 1 != 0 { Conjunction::Any } else { Conjunction::All };
    let mut rules = Vec::with_capacity(count.min(256));
    let mut off = CRITERIA_HEADER_LEN;
    for _ in 0..count {
        if off + RULE_HEADER_LEN > b.len() {
            return Err(SmartError::Truncated(off));
        }
        let rec = &b[off..];
        let field_id = be_u32(rec, 0);
        let op_word = be_u32(rec, 4);
        let is_group = rec[8] == 1;
        let flag9 = rec[9];
        let len = be_u32(rec, 52) as usize;
        let start = off + RULE_HEADER_LEN;
        let end = start.checked_add(len).ok_or(SmartError::Truncated(off))?;
        if end > b.len() {
            return Err(SmartError::Truncated(off));
        }
        let value = &b[start..end];
        off = end + (len & 1);
        if is_group {
            let group = decode_criteria(value, depth + 1, warnings)?;
            rules.push(RuleNode::Group { group, enabled: flag9 != 0, raw_field: field_id, raw_op: op_word });
            continue;
        }
        rules.push(match decode_rule(field_id, op_word, flag9, value) {
            Ok(r) => RuleNode::Condition(r),
            Err(reason) => {
                warnings.push(format!("unsupported smart rule (field {field_id:#x}, op {op_word:#x}): {reason}"));
                RuleNode::Unsupported(RawRule { field_id, operator: op_word, flag9, value: value.to_vec(), reason })
            }
        });
    }
    if off < b.len() && b[off..].iter().any(|&x| x != 0) {
        warnings.push(format!("{} trailing bytes after smart criteria", b.len() - off));
    }
    Ok(RuleGroup { conjunction, rules, flag14 })
}

fn decode_rule(field_id: u32, op_word: u32, flag9: u8, value: &[u8]) -> Result<Rule, String> {
    let field = Field::from_id(field_id).ok_or_else(|| "unknown field id".to_string())?;
    let negate = op_word & OP_NOT != 0;
    let extra_bits = op_word & !(OP_NOT | OP_TEXT | 0x00FF_FFFF);
    if extra_bits != 0 {
        return Err(format!("unknown operator bits {extra_bits:#x}"));
    }
    let mut op = Operator::from_base(op_word & 0x00FF_FFFF).ok_or_else(|| "unknown operator".to_string())?;
    let enabled = flag9 != 0;
    let kind = field.kind();
    let value = if kind == FieldKind::Text {
        if !op.is_text_op() || op.is_range() {
            return Err("operator not valid for text".into());
        }
        let (pairs, rest) = value.as_chunks::<2>();
        if !rest.is_empty() {
            return Err("odd UTF-16 length".into());
        }
        let units: Vec<u16> = pairs.iter().map(|c| u16::from_be_bytes(*c)).collect();
        RuleValue::Text(String::from_utf16(&units).map_err(|_| "invalid UTF-16".to_string())?)
    } else {
        if value.len() != NUMERIC_BLOCK_LEN {
            return Err(format!("numeric block has {} bytes", value.len()));
        }
        let s: [i64; 6] = std::array::from_fn(|i| be_i64(value, i * 8));
        match (kind, op) {
            (_, Operator::Contains | Operator::StartsWith | Operator::EndsWith) => {
                return Err("text operator on numeric field".into())
            }
            (FieldKind::Date, _) if s[0] == RELATIVE_DATE_MARKER => {
                if !op.is_range() {
                    return Err("relative date with non-range operator".into());
                }
                op = Operator::InTheLast;
                RuleValue::Relative { count: -s[1], unit: DateUnit::from_seconds(s[2]) }
            }
            (_, Operator::MaskAny | Operator::MaskEqual) => RuleValue::Mask { value: s[0], mask: s[3] },
            (FieldKind::Date, o) if o.is_range() => {
                RuleValue::DateRange { from: s[0] - MAC_EPOCH_OFFSET, to: s[3] - MAC_EPOCH_OFFSET }
            }
            (FieldKind::Date, _) => RuleValue::Date(s[0] - MAC_EPOCH_OFFSET),
            (FieldKind::Number | FieldKind::MediaKind, o) if o.is_range() => {
                RuleValue::NumberRange { from: s[0], to: s[3] }
            }
            (FieldKind::Number | FieldKind::MediaKind, _) => RuleValue::Number(s[0]),
            (FieldKind::Boolean, Operator::Is) => RuleValue::Bool(s[0] != 0),
            (FieldKind::Playlist, Operator::Is) => RuleValue::Playlist(PersistentId(s[0] as u64)),
            (FieldKind::Boolean | FieldKind::Playlist, _) => return Err("operator not valid for field".into()),
            (FieldKind::Text, _) => unreachable!(),
        }
    };
    Ok(Rule { field, op, negate, value, enabled })
}

// ---------------------------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------------------------

/// Encodes to (`Smart Info`, `Smart Criteria`) blobs in the format's layout.
pub fn encode_smart(sp: &SmartPlaylist) -> (Vec<u8>, Option<Vec<u8>>) {
    let mut info = vec![0u8; SMART_INFO_LEN];
    info[0] = sp.live_update as u8;
    info[1] = sp.rules_enabled as u8;
    if let Some(l) = &sp.limit {
        info[2] = l.enabled as u8;
        info[3] = l.unit.code();
        info[4..8].copy_from_slice(&l.selected_by.code().to_be_bytes());
        info[8..12].copy_from_slice(&l.value.to_be_bytes());
        info[13] = l.reverse as u8;
    }
    info[12] = sp.only_checked as u8;
    info[14] = sp.info_flag14;
    (info, sp.criteria.as_ref().map(encode_criteria))
}

/// Encodes one rule group as a complete `Smart Criteria` blob.
pub fn encode_criteria(g: &RuleGroup) -> Vec<u8> {
    let mut out = vec![0u8; CRITERIA_HEADER_LEN];
    out[0..4].copy_from_slice(b"SLst");
    out[4..6].copy_from_slice(&1u16.to_be_bytes());
    out[6..8].copy_from_slice(&1u16.to_be_bytes());
    out[8..12].copy_from_slice(&(g.rules.len() as u32).to_be_bytes());
    out[14] = g.flag14;
    out[15] = matches!(g.conjunction, Conjunction::Any) as u8;
    for r in &g.rules {
        let (field_id, op_word, group, flag9, value) = match r {
            RuleNode::Group { group, enabled, raw_field, raw_op } => {
                (*raw_field, *raw_op, true, *enabled as u8, encode_criteria(group))
            }
            RuleNode::Unsupported(raw) => (raw.field_id, raw.operator, false, raw.flag9, raw.value.clone()),
            RuleNode::Condition(rule) => {
                let mut op = rule.op.base_code();
                if rule.negate {
                    op |= OP_NOT;
                }
                if rule.field.kind() == FieldKind::Text {
                    op |= OP_TEXT;
                }
                (rule.field.id(), op, false, rule.enabled as u8, encode_value(&rule.value))
            }
        };
        let mut rec = [0u8; RULE_HEADER_LEN];
        rec[0..4].copy_from_slice(&field_id.to_be_bytes());
        rec[4..8].copy_from_slice(&op_word.to_be_bytes());
        rec[8] = group as u8;
        rec[9] = flag9;
        rec[52..56].copy_from_slice(&(value.len() as u32).to_be_bytes());
        out.extend_from_slice(&rec);
        out.extend_from_slice(&value);
        if value.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

fn numeric_block(slots: [i64; 6]) -> Vec<u8> {
    let mut v = Vec::with_capacity(NUMERIC_BLOCK_LEN);
    for s in slots {
        v.extend_from_slice(&s.to_be_bytes());
    }
    v.resize(NUMERIC_BLOCK_LEN, 0);
    v
}

fn encode_value(v: &RuleValue) -> Vec<u8> {
    let single = |x: i64| numeric_block([x, 0, 1, x, 0, 1]);
    match v {
        RuleValue::Text(s) => s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect(),
        RuleValue::Number(n) => single(*n),
        RuleValue::NumberRange { from, to } => numeric_block([*from, 0, 1, *to, 0, 1]),
        RuleValue::Date(d) => single(d + MAC_EPOCH_OFFSET),
        RuleValue::DateRange { from, to } => {
            numeric_block([from + MAC_EPOCH_OFFSET, 0, 1, to + MAC_EPOCH_OFFSET, 0, 1])
        }
        RuleValue::Relative { count, unit } => {
            let u = unit.seconds();
            numeric_block([RELATIVE_DATE_MARKER, -count, u, RELATIVE_DATE_MARKER, 0, u])
        }
        RuleValue::Bool(b) => single(*b as i64),
        RuleValue::Playlist(p) => single(p.0 as i64),
        RuleValue::Mask { value, mask } => numeric_block([*value, 0, 1, *mask, 0, 1]),
    }
}

/// Convenience: a date value from a [`PlistDate`].
pub fn date_value(d: PlistDate) -> RuleValue {
    RuleValue::Date(d.unix())
}
