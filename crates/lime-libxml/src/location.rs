//! `file://` URL <-> local path conversion (spec 03 §1.1).
//!
//! Paths are handled as strings so behaviour is identical on every host:
//! drive-letter and UNC paths come back with `\` separators; anything else
//! (e.g. a macOS `/Users/...` path) keeps `/`.

/// Decodes a `Location` / `Music Folder` URL to a local path.
///
/// Handles `file://localhost/C:/…`, `file:///C:/…`, `file://C:/…`, legacy `C|`,
/// UNC as `file://server/share/…`, `file://localhost//server/share/…` and
/// `file:////server/share/…`, and percent-escapes (UTF-8). Returns `None` for
/// non-file URLs (`http:` streams etc.).
pub fn url_to_path(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = strip_prefix_ci(url, "file:")?;
    let decoded = percent_decode(rest);
    let s = decoded.as_str();

    // Authority handling.
    let (host, path): (Option<&str>, &str) = if let Some(after) = s.strip_prefix("//") {
        if let Some(p) = after.strip_prefix('/') {
            // file:///path  or  file:////server/share
            (None, if p.starts_with('/') { after } else { &after[1..] })
        } else {
            let end = after.find('/').unwrap_or(after.len());
            let host = &after[..end];
            let path = after[end..].trim_start_matches('/');
            let leading = after[end..].len() - path.len();
            if host.eq_ignore_ascii_case("localhost") || host.is_empty() {
                // file://localhost//server/share -> UNC
                if leading >= 2 {
                    return Some(unc(path));
                }
                (None, path)
            } else if is_drive(host) {
                // file://C:/x  (malformed but seen in the wild)
                return Some(drive_path(&format!("{host}/{path}")));
            } else {
                (Some(host), path)
            }
        }
    } else {
        // file:/C:/x or file:C:/x
        (None, s.trim_start_matches('/'))
    };

    if let Some(host) = host {
        return Some(unc(&format!("{host}/{path}")));
    }
    if path.starts_with("//") {
        return Some(unc(path.trim_start_matches('/')));
    }
    let trimmed = path.trim_start_matches('/');
    if is_drive_prefix(trimmed) {
        return Some(drive_path(trimmed));
    }
    // POSIX-style path: keep a single leading slash.
    Some(format!("/{trimmed}"))
}

/// Encodes a local path as a `file://localhost/…` URL (library XML style).
/// Directories should be passed with a trailing separator to get a trailing `/`.
pub fn path_to_url(path: &str) -> String {
    let p = path.replace('\\', "/");
    let body = if let Some(unc) = p.strip_prefix("//") {
        format!("/{}", unc)
    } else {
        p.trim_start_matches('/').to_string()
    };
    let mut out = String::with_capacity(body.len() + 20);
    out.push_str("file://localhost/");
    percent_encode_into(&body, &mut out);
    out
}

fn unc(rest: &str) -> String {
    format!(r"\\{}", rest.replace('/', "\\"))
}

fn drive_path(p: &str) -> String {
    let mut s = p.replace('/', "\\");
    // Legacy `C|` drive syntax.
    if s.as_bytes().get(1) == Some(&b'|') {
        s.replace_range(1..2, ":");
    }
    if s.len() == 2 {
        s.push('\\');
    }
    s
}

fn is_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && (b[1] == b':' || b[1] == b'|')
}

fn is_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && (b[1] == b':' || b[1] == b'|')
        && (b.len() == 2 || b[2] == b'/')
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Percent-decodes into UTF-8 (invalid sequences replaced). Invalid escapes are kept literally.
pub fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn percent_encode_into(s: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(c as char);
        } else {
            out.push('%');
            out.push(HEX[(c >> 4) as usize] as char);
            out.push(HEX[(c & 15) as usize] as char);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_variants() {
        let cases = [
            ("file://localhost/C:/Users/me/Music/A%20B.mp3", r"C:\Users\me\Music\A B.mp3"),
            ("file:///C:/x/y.m4a", r"C:\x\y.m4a"),
            ("file://localhost/D:/", r"D:\"),
            ("file://C:/x", r"C:\x"),
            ("file:///C|/x", r"C:\x"),
            ("file://localhost//server/share/m.mp3", r"\\server\share\m.mp3"),
            ("file://server/share/m%C3%A9.mp3", r"\\server\share\mé.mp3"),
            ("file:////server/share/a.mp3", r"\\server\share\a.mp3"),
            ("file://localhost/Users/me/Music/a.mp3", "/Users/me/Music/a.mp3"),
            ("FILE://LOCALHOST/C:/a%25b.mp3", r"C:\a%b.mp3"),
            ("file://localhost/C:/bad%zzescape", r"C:\bad%zzescape"),
            ("file://localhost/C:/trailing%2", r"C:\trailing%2"),
        ];
        for (url, want) in cases {
            assert_eq!(url_to_path(url).as_deref(), Some(want), "{url}");
        }
        assert_eq!(url_to_path("http://example.com/stream"), None);
    }

    #[test]
    fn encode_roundtrip() {
        for p in [r"C:\Users\me\Music\A B & C #1 (é).mp3", r"\\nas\music\x y.flac", r"D:\"] {
            let u = path_to_url(p);
            assert!(u.starts_with("file://localhost/"));
            assert_eq!(url_to_path(&u).as_deref(), Some(p), "{u}");
        }
        assert_eq!(path_to_url(r"C:\A B\"), "file://localhost/C:/A%20B/");
        assert_eq!(path_to_url(r"\\nas\m\a.mp3"), "file://localhost//nas/m/a.mp3");
    }
}
