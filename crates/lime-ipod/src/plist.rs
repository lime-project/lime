//! Tiny XML property-list reader (enough for SysInfoExtended).
//!
//! Supports dict/array/key/string/integer/real/true/false/data/date and the
//! standard XML entities. Binary plists are not supported (devices hand out
//! XML for this data).

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Plist {
    Dict(BTreeMap<String, Plist>),
    Array(Vec<Plist>),
    String(String),
    Integer(i64),
    Real(f64),
    Bool(bool),
    Data(Vec<u8>),
    Date(String),
}

impl Plist {
    pub fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Plist::Dict(d) => d.get(key),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Plist::String(s) | Plist::Date(s) => Some(s),
            _ => None,
        }
    }
    /// Integers, numeric strings (decimal or 0x-hex) and bools as an integer.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Plist::Integer(i) => Some(*i),
            Plist::Real(r) => Some(*r as i64),
            Plist::Bool(b) => Some(*b as i64),
            Plist::String(s) => {
                let s = s.trim();
                if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    i64::from_str_radix(h, 16).ok()
                } else {
                    s.parse().ok()
                }
            }
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Plist::Bool(b) => Some(*b),
            Plist::Integer(i) => Some(*i != 0),
            Plist::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "1" => Some(true),
                "false" | "no" | "0" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Plist]> {
        match self {
            Plist::Array(a) => Some(a),
            _ => None,
        }
    }
}

#[derive(Debug)]
enum Tok {
    Open(String),
    Close(String),
    Empty(String),
    Text(String),
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else {
            break;
        };
        let ent = &rest[1..end];
        let rep = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match rep {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn tokenize(src: &str) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut rest = src;
    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix("<!--") {
            rest = stripped.find("-->").map(|i| &stripped[i + 3..]).unwrap_or("");
            continue;
        }
        if let Some(stripped) = rest.strip_prefix("<![CDATA[") {
            let end = stripped.find("]]>").unwrap_or(stripped.len());
            toks.push(Tok::Text(stripped[..end].to_string()));
            rest = stripped.get(end + 3..).unwrap_or("");
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            rest = rest.find('>').map(|i| &rest[i + 1..]).unwrap_or("");
            continue;
        }
        if let Some(stripped) = rest.strip_prefix('<') {
            let end = stripped.find('>').unwrap_or(stripped.len());
            let inner = stripped[..end].trim();
            rest = stripped.get(end + 1..).unwrap_or("");
            if let Some(name) = inner.strip_prefix('/') {
                toks.push(Tok::Close(name.trim().to_string()));
            } else if let Some(body) = inner.strip_suffix('/') {
                let name = body.split_whitespace().next().unwrap_or("").to_string();
                toks.push(Tok::Empty(name));
            } else {
                let name = inner.split_whitespace().next().unwrap_or("").to_string();
                toks.push(Tok::Open(name));
            }
            continue;
        }
        let end = rest.find('<').unwrap_or(rest.len());
        let text = &rest[..end];
        if !text.trim().is_empty() {
            toks.push(Tok::Text(decode_entities(text)));
        }
        rest = &rest[end..];
    }
    toks
}

/// Deepest dict/array nesting accepted; deeper documents are rejected
/// (device-supplied XML must not be able to exhaust the stack).
pub const MAX_DEPTH: usize = 64;

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    depth: usize,
    too_deep: bool,
}

impl Parser {
    fn next(&mut self) -> Option<&Tok> {
        let t = self.toks.get(self.pos);
        self.pos += 1;
        t
    }

    /// Reads text up to the matching close tag.
    fn text_until(&mut self, name: &str) -> String {
        let mut s = String::new();
        while let Some(t) = self.next() {
            match t {
                Tok::Text(x) => s.push_str(x),
                Tok::Close(n) if n == name => break,
                _ => {}
            }
        }
        s
    }

    fn value(&mut self) -> Option<Plist> {
        loop {
            let t = self.next()?;
            match t {
                Tok::Empty(n) => {
                    return Some(match n.as_str() {
                        "true" => Plist::Bool(true),
                        "false" => Plist::Bool(false),
                        "dict" => Plist::Dict(BTreeMap::new()),
                        "array" => Plist::Array(Vec::new()),
                        "string" => Plist::String(String::new()),
                        "data" => Plist::Data(Vec::new()),
                        _ => continue,
                    })
                }
                Tok::Open(n) => {
                    let n = n.clone();
                    return Some(match n.as_str() {
                        "plist" => continue,
                        "dict" | "array" => {
                            if self.depth >= MAX_DEPTH {
                                self.too_deep = true;
                                return None;
                            }
                            self.depth += 1;
                            let v = if n == "dict" { self.dict() } else { self.array() };
                            self.depth -= 1;
                            if self.too_deep {
                                return None;
                            }
                            v
                        }
                        "string" => Plist::String(self.text_until("string")),
                        "date" => Plist::Date(self.text_until("date")),
                        "integer" => {
                            let t = self.text_until("integer");
                            let t = t.trim();
                            let v = if let Some(h) = t.strip_prefix("0x") {
                                i64::from_str_radix(h, 16).unwrap_or(0)
                            } else {
                                t.parse::<i64>().or_else(|_| t.parse::<u64>().map(|u| u as i64)).unwrap_or(0)
                            };
                            Plist::Integer(v)
                        }
                        "real" => Plist::Real(self.text_until("real").trim().parse().unwrap_or(0.0)),
                        "data" => Plist::Data(base64_decode(&self.text_until("data"))),
                        "true" => {
                            self.text_until("true");
                            Plist::Bool(true)
                        }
                        "false" => {
                            self.text_until("false");
                            Plist::Bool(false)
                        }
                        other => {
                            let o = other.to_string();
                            self.text_until(&o);
                            continue;
                        }
                    });
                }
                Tok::Close(_) => return None,
                Tok::Text(_) => continue,
            }
        }
    }

    fn dict(&mut self) -> Plist {
        let mut map = BTreeMap::new();
        loop {
            match self.toks.get(self.pos) {
                None => break,
                Some(Tok::Close(n)) if n == "dict" => {
                    self.pos += 1;
                    break;
                }
                Some(Tok::Open(n)) if n == "key" => {
                    self.pos += 1;
                    let k = self.text_until("key");
                    if let Some(v) = self.value() {
                        map.insert(k.trim().to_string(), v);
                    } else if self.too_deep {
                        break;
                    }
                }
                Some(Tok::Empty(n)) if n == "key" => {
                    self.pos += 1;
                    if let Some(v) = self.value() {
                        map.insert(String::new(), v);
                    } else if self.too_deep {
                        break;
                    }
                }
                _ => self.pos += 1,
            }
        }
        Plist::Dict(map)
    }

    fn array(&mut self) -> Plist {
        let mut v = Vec::new();
        loop {
            match self.toks.get(self.pos) {
                None => break,
                Some(Tok::Close(n)) if n == "array" => {
                    self.pos += 1;
                    break;
                }
                Some(Tok::Text(_)) => self.pos += 1,
                _ => match self.value() {
                    Some(x) => v.push(x),
                    None => break,
                },
            }
        }
        Plist::Array(v)
    }
}

fn base64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Parse an XML plist document. Returns `None` when no value is found or the
/// document nests deeper than [`MAX_DEPTH`].
pub fn parse(xml: &str) -> Option<Plist> {
    let mut p = Parser { toks: tokenize(xml), pos: 0, depth: 0, too_deep: false };
    let v = p.value();
    if p.too_deep {
        return None;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "x">
<plist version="1.0"><dict>
 <key>SerialNumber</key><string>ABC&amp;123</string>
 <key>FamilyID</key><integer>11</integer>
 <key>SQLiteDB</key><false/>
 <key>AlbumArt</key><array><dict><key>FormatId</key><integer>1055</integer></dict></array>
 <key>Blob</key><data>AQID</data>
</dict></plist>"#;
        let p = parse(xml).unwrap();
        assert_eq!(p.get("SerialNumber").unwrap().as_str(), Some("ABC&123"));
        assert_eq!(p.get("FamilyID").unwrap().as_int(), Some(11));
        assert_eq!(p.get("SQLiteDB").unwrap().as_bool(), Some(false));
        assert_eq!(p.get("AlbumArt").unwrap().as_array().unwrap()[0].get("FormatId").unwrap().as_int(), Some(1055));
        assert_eq!(p.get("Blob"), Some(&Plist::Data(vec![1, 2, 3])));
    }

    /// Audit F5: 100k nested arrays must not overflow the stack.
    #[test]
    fn deep_nesting_is_rejected() {
        let mut s = String::from("<plist><dict><key>x</key>");
        for _ in 0..100_000 {
            s.push_str("<array>");
        }
        assert_eq!(parse(&s), None);
        let mut s = String::from("<plist><dict><key>x</key>");
        s.push_str(&"<array>".repeat(100_000));
        s.push_str(&"</array>".repeat(100_000));
        s.push_str("</dict></plist>");
        assert_eq!(parse(&s), None);
        // Nesting within the limit still parses.
        let n = MAX_DEPTH - 1;
        let s = format!("<plist><dict><key>x</key>{}{}<key>y</key><integer>5</integer></dict></plist>", "<array>".repeat(n - 1), "</array>".repeat(n - 1));
        let p = parse(&s).unwrap();
        assert_eq!(p.get("y").unwrap().as_int(), Some(5));
    }
}
