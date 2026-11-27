//! Built-in functions (spec 09 §5).

use crate::{atoll, Eval, Node};

type Args<'a> = &'a [Vec<Node>];

pub fn call(ev: &Eval, name: &str, args: Args, out: &mut String) -> bool {
    // Control-flow functions get unevaluated arguments.
    match name {
        "if" => return f_if(ev, args, out),
        "if2" => {
            if args.len() != 2 {
                out.push_str("[INVALID $IF2 SYNTAX]");
                return false;
            }
            let (a, t) = ev.arg(&args[0]);
            if t {
                out.push_str(&a);
                return true;
            }
            return ev.seq(&args[1], out);
        }
        "if3" => {
            if args.len() < 2 {
                return false;
            }
            for a in &args[..args.len() - 1] {
                let (s, t) = ev.arg(a);
                if t {
                    out.push_str(&s);
                    return true;
                }
            }
            return ev.seq(&args[args.len() - 1], out);
        }
        "ifequal" | "ifgreater" | "iflonger" => {
            if args.len() != 4 {
                out.push_str(&format!("[INVALID ${} SYNTAX]", name.to_ascii_uppercase()));
                return false;
            }
            let (x, _) = ev.arg(&args[0]);
            let (y, _) = ev.arg(&args[1]);
            let cond = match name {
                "ifequal" => atoll(&x) == atoll(&y),
                "ifgreater" => atoll(&x) > atoll(&y),
                _ => clen(&x) as i64 > atoll(&y),
            };
            return ev.seq(&args[if cond { 2 } else { 3 }], out);
        }
        "select" => {
            if args.len() < 2 {
                return false;
            }
            let n = atoll(&ev.arg(&args[0]).0);
            if n >= 1 && (n as usize) < args.len() {
                return ev.seq(&args[n as usize], out);
            }
            return false;
        }
        "null" => return false,
        _ => {}
    }

    let v: Vec<(String, bool)> = args.iter().map(|a| ev.arg(a)).collect();
    let any = v.iter().any(|a| a.1);
    let t0 = v.first().map(|a| a.1).unwrap_or(false);
    let s = |i: usize| v.get(i).map(|a| a.0.as_str()).unwrap_or("");
    let n = |i: usize| atoll(s(i));
    let argc = v.len();

    macro_rules! emit {
        ($text:expr, $truth:expr) => {{
            out.push_str(&$text);
            return $truth;
        }};
    }

    match name {
        // ---- boolean ----
        "and" => v.iter().all(|a| a.1),
        "or" => any,
        "xor" => v.iter().filter(|a| a.1).count() % 2 == 1,
        "not" => !t0,
        "greater" => n(0) > n(1),
        "longer" => clen(s(0)) > clen(s(1)),
        "strcmp" | "stricmp" => {
            let eq = if name == "strcmp" { s(0) == s(1) } else { s(0).to_lowercase() == s(1).to_lowercase() };
            if eq {
                out.push('1');
            }
            eq
        }

        // ---- arithmetic ----
        "add" => emit!(v.iter().fold(0i64, |a, x| a.wrapping_add(atoll(&x.0))).to_string(), any),
        "mul" => emit!(v.iter().fold(1i64, |a, x| a.wrapping_mul(atoll(&x.0))).to_string(), any),
        "sub" | "div" | "mod" | "min" | "max" => {
            if argc == 0 {
                return false;
            }
            let mut acc = n(0);
            for x in &v[1..] {
                let b = atoll(&x.0);
                acc = match name {
                    "sub" => acc.wrapping_sub(b),
                    "div" if b != 0 => acc.wrapping_div(b),
                    "mod" if b != 0 => acc.wrapping_rem(b),
                    "min" => acc.min(b),
                    "max" => acc.max(b),
                    _ => acc,
                };
            }
            emit!(acc.to_string(), any)
        }
        "muldiv" => {
            if argc != 3 {
                return false;
            }
            let c = n(2);
            let r = if c == 0 { -1 } else { n(0).wrapping_mul(n(1)).wrapping_div(c) };
            emit!(r.to_string(), true)
        }

        // ---- strings ----
        "len" => emit!(clen(s(0)).to_string(), t0),
        "left" | "cut" => emit!(take(s(0), n(1)), t0),
        "right" => {
            let c: Vec<char> = s(0).chars().collect();
            let k = n(1).clamp(0, c.len() as i64) as usize;
            emit!(c[c.len() - k..].iter().collect::<String>(), t0)
        }
        "substr" => {
            let c: Vec<char> = s(0).chars().collect();
            let a = (n(1).max(1) - 1) as usize;
            let b = n(2).clamp(0, c.len() as i64) as usize;
            emit!(if a < b { c[a..b].iter().collect() } else { String::new() }, t0)
        }
        "insert" => {
            let c: Vec<char> = s(0).chars().collect();
            let k = n(2).clamp(0, c.len() as i64) as usize;
            let mut r: String = c[..k].iter().collect();
            r.push_str(s(1));
            r.extend(&c[k..]);
            emit!(r, t0)
        }
        "pad" | "pad_right" | "padcut" | "padcut_right" => {
            let width = n(1).max(0) as usize;
            let fill = s(2).chars().next().unwrap_or(' ');
            let mut base = s(0).to_string();
            if name.starts_with("padcut") {
                base = take(&base, width as i64);
            }
            let padding: String = std::iter::repeat(fill).take(width.saturating_sub(clen(&base))).collect();
            emit!(if name.ends_with("right") { padding + &base } else { base + &padding }, t0)
        }
        "repeat" => emit!(s(0).repeat(n(1).max(0) as usize), t0),
        "replace" => {
            let pairs: Vec<(&str, &str)> = (1..argc).step_by(2).map(|i| (s(i), s(i + 1))).collect();
            emit!(replace_multi(s(0), &pairs), t0)
        }
        "trim" => emit!(s(0).trim_matches(' ').to_string(), t0),
        "upper" => emit!(s(0).to_uppercase(), t0),
        "lower" => emit!(s(0).to_lowercase(), t0),
        "caps" | "caps2" => emit!(caps(s(0), name == "caps"), t0),
        "abbr" => {
            if argc == 0 || argc > 2 {
                return false;
            }
            if argc == 2 && (clen(s(0)) as i64) < n(1) {
                emit!(s(0).to_string(), t0)
            }
            emit!(abbr(s(0)), t0)
        }
        "num" | "dec" => {
            if argc != 2 {
                return false;
            }
            let x = n(0);
            let width = n(1).clamp(0, 32) as usize;
            let digits = x.unsigned_abs().to_string();
            let sign = if x < 0 { "-" } else { "" };
            let zeros = width.saturating_sub(digits.len() + sign.len());
            emit!(format!("{sign}{}{digits}", "0".repeat(zeros)), t0)
        }
        "hex" => {
            let w = n(1).clamp(0, 32) as usize;
            emit!(format!("{:0w$X}", n(0)), t0)
        }
        "roman" => emit!(roman(n(0)), t0),
        "strchr" | "strlchr" | "strrchr" => {
            let Some(needle) = s(1).chars().next() else { emit!("0".to_string(), t0) };
            let chars: Vec<char> = s(0).chars().collect();
            let pos = if name == "strrchr" {
                chars.iter().rposition(|&c| c == needle)
            } else {
                chars.iter().position(|&c| c == needle)
            };
            emit!(pos.map_or(0, |p| p + 1).to_string(), t0)
        }
        "strstr" => {
            let r = match s(0).find(s(1)) {
                Some(b) if !s(1).is_empty() => clen(&s(0)[..b]) + 1,
                _ => 0,
            };
            emit!(r.to_string(), t0)
        }
        "longest" | "shortest" => {
            let pick = if name == "longest" {
                v.iter().rev().max_by_key(|a| clen(&a.0))
            } else {
                v.iter().rev().min_by_key(|a| clen(&a.0))
            };
            match pick {
                Some((txt, t)) => emit!(txt.clone(), *t),
                None => false,
            }
        }
        "char" => emit!(u32::try_from(n(0)).ok().and_then(char::from_u32).map(String::from).unwrap_or_default(), false),
        "crlf" => emit!("\r\n".to_string(), false),
        "tab" => emit!("\t".repeat(if argc == 0 { 1 } else { n(0).max(0) as usize }), false),
        "rot13" => emit!(s(0).chars().map(rot13).collect::<String>(), t0),
        "crc32" => emit!(crc32(s(0).as_bytes()).to_string(), t0),
        "fix_eol" => {
            let ind = if argc >= 2 { s(1) } else { " (...)" };
            match s(0).find(['\r', '\n']) {
                Some(p) => emit!(format!("{}{ind}", &s(0)[..p]), t0),
                None => emit!(s(0).to_string(), t0),
            }
        }
        "stripprefix" | "swapprefix" => {
            let defaults = ["A", "The"];
            let prefixes: Vec<&str> = if argc > 1 { (1..argc).map(s).collect() } else { defaults.to_vec() };
            let text = s(0);
            for p in prefixes {
                let plen = p.len();
                if text.len() > plen + 1
                    && text.is_char_boundary(plen)
                    && text[..plen].eq_ignore_ascii_case(p)
                    && text.as_bytes()[plen] == b' '
                {
                    let rest = &text[plen + 1..];
                    emit!(
                        if name == "stripprefix" { rest.to_string() } else { format!("{rest}, {}", &text[..plen]) },
                        t0
                    )
                }
            }
            emit!(text.to_string(), t0)
        }
        "peak_to_db" => {
            let x: f64 = s(0).trim().parse().unwrap_or(0.0);
            if x <= 0.0 {
                return false;
            }
            emit!(format!("{:.2} dB", 20.0 * x.log10()), t0)
        }

        // ---- paths ----
        "directory" => {
            let levels = if argc >= 2 { n(1).max(1) as usize } else { 1 };
            let parts = path_parts(s(0));
            let idx = parts.len().checked_sub(levels + 1);
            emit!(idx.map(|i| parts[i].to_string()).unwrap_or_default(), t0)
        }
        "directory_path" => {
            let p = strip_scheme(s(0));
            emit!(p.rfind(['\\', '/']).map(|i| p[..i].to_string()).unwrap_or_default(), t0)
        }
        "ext" => {
            let f = path_parts(s(0)).last().copied().unwrap_or("");
            emit!(f.rfind('.').map(|i| f[i + 1..].to_string()).unwrap_or_default(), t0)
        }
        "filename" => {
            let f = path_parts(s(0)).last().copied().unwrap_or("");
            emit!(f.rfind('.').map(|i| f[..i].to_string()).unwrap_or_else(|| f.to_string()), t0)
        }

        // ---- date/time: positional extraction from "YYYY-MM-DD HH:MM:SS" ----
        "year" | "month" | "day_of_month" | "date" | "time" => {
            let t = s(0);
            let (range, pat) = match name {
                "year" => (0..4, "0000"),
                "month" => (5..7, "0000-00"),
                "day_of_month" => (8..10, "0000-00-00"),
                "date" => (0..10, "0000-00-00"),
                _ => {
                    if matches_pat(t, "0000-00-00 00:00:00") {
                        (11..19, "0000-00-00 00:00:00")
                    } else {
                        (11..16, "0000-00-00 00:00")
                    }
                }
            };
            if matches_pat(t, pat) {
                emit!(t[range].to_string(), t0)
            }
            false
        }

        // ---- context ----
        "meta" | "meta_sep" | "meta_num" => {
            let field = s(0).to_ascii_lowercase();
            let Some(vals) = ev.ctx.meta(&field).filter(|v| !v.is_empty()) else {
                if name == "meta_num" {
                    out.push('0');
                }
                return false;
            };
            let text = match name {
                "meta_num" => vals.len().to_string(),
                "meta" if argc >= 2 => match vals.get(n(1).max(0) as usize) {
                    Some(x) => x.clone(),
                    None => return false,
                },
                "meta" => vals.join(", "),
                _ => {
                    let sep = s(1);
                    let last = if argc >= 3 { s(2) } else { sep };
                    let mut r = String::new();
                    for (i, x) in vals.iter().enumerate() {
                        if i > 0 {
                            r.push_str(if i + 1 == vals.len() { last } else { sep });
                        }
                        r.push_str(x);
                    }
                    r
                }
            };
            emit!(text, true)
        }
        "meta_test" => (0..argc).all(|i| ev.ctx.meta(&s(i).to_ascii_lowercase()).is_some_and(|v| !v.is_empty())),
        "info" => match ev.ctx.info(&s(0).to_ascii_lowercase()) {
            Some(x) => emit!(x, true),
            None => false,
        },
        "channels" => match ev.ctx.field("channels") {
            Some(x) => emit!(x, true),
            None => false,
        },

        // ---- variables ----
        "put" | "puts" => {
            if argc != 2 {
                return false;
            }
            ev.vars.borrow_mut().insert(s(0).to_string(), s(1).to_string());
            if name == "put" {
                out.push_str(s(1));
            }
            v[1].1
        }
        "get" => match ev.vars.borrow().get(s(0)) {
            Some(x) => {
                out.push_str(x);
                !x.is_empty()
            }
            None => false,
        },

        _ => {
            out.push_str("[UNKNOWN FUNCTION]");
            false
        }
    }
}

fn f_if(ev: &Eval, args: Args, out: &mut String) -> bool {
    match args.len() {
        2 | 3 => {
            let (_, c) = ev.arg(&args[0]);
            if c {
                ev.seq(&args[1], out)
            } else if args.len() == 3 {
                ev.seq(&args[2], out)
            } else {
                false
            }
        }
        _ => {
            out.push_str("[INVALID $IF SYNTAX]");
            false
        }
    }
}

fn clen(s: &str) -> usize {
    s.chars().count()
}

fn take(s: &str, n: i64) -> String {
    s.chars().take(n.max(0) as usize).collect()
}

fn replace_multi(s: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    'outer: while !rest.is_empty() {
        for (a, b) in pairs {
            if !a.is_empty() && rest.starts_with(a) {
                out.push_str(b);
                rest = &rest[a.len()..];
                continue 'outer;
            }
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

const WORD_SEPS: [char; 8] = [' ', '\t', '(', ')', ',', '/', '|', '\\'];

fn caps(s: &str, lower_rest: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if WORD_SEPS.contains(&c) {
            start = true;
            out.push(c);
        } else if start {
            out.extend(c.to_uppercase());
            start = false;
        } else if lower_rest {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn abbr(s: &str) -> String {
    let mut out = String::new();
    for w in s.split(|c| WORD_SEPS.contains(&c)).filter(|w| !w.is_empty()) {
        let keep = w.chars().all(|c| c.is_ascii_digit())
            || w.chars().all(|c| "IVXLCDM".contains(c))
            || w.eq_ignore_ascii_case("ost")
            || w.eq_ignore_ascii_case("rpg");
        if keep {
            out.push_str(w);
        } else {
            out.push(w.chars().next().unwrap());
        }
    }
    out
}

fn roman(mut n: i64) -> String {
    const T: [(i64, &str); 13] = [
        (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"),
        (50, "L"), (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
    ];
    let mut out = String::new();
    if n <= 0 || n > 100_000 {
        return out;
    }
    for (v, sym) in T {
        while n >= v {
            out.push_str(sym);
            n -= v;
        }
    }
    out
}

fn rot13(c: char) -> char {
    match c {
        'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
        'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
        _ => c,
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

pub(crate) fn strip_scheme(p: &str) -> &str {
    p.strip_prefix("file://").unwrap_or(p)
}

fn path_parts(p: &str) -> Vec<&str> {
    strip_scheme(p).split(['\\', '/']).filter(|x| !x.is_empty()).collect()
}

/// `0` in the pattern = ASCII digit; other chars must match exactly; the
/// text may be longer than the pattern.
fn matches_pat(t: &str, pat: &str) -> bool {
    t.len() >= pat.len()
        && t.bytes().zip(pat.bytes()).all(|(a, p)| if p == b'0' { a.is_ascii_digit() } else { a == p })
}
