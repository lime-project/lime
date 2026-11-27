//! Natural, case-insensitive sort keys (spec 01 §2).
//!
//! * An explicit sort field from the tags wins when non-empty.
//! * Otherwise a leading article ("the ", "a ", "an ") is ignored.
//! * Digit runs are zero-padded so "Track 2" < "Track 10" with plain
//!   byte-wise comparison (which lets SQLite use ordinary indexes).

const ARTICLES: [&str; 3] = ["the ", "a ", "an "];
const DIGITS: usize = 10;

pub fn sort_key(explicit: Option<&str>, value: &str) -> String {
    let base = match explicit.map(str::trim).filter(|s| !s.is_empty()) {
        Some(e) => e.to_lowercase(),
        None => {
            let lower = value.trim().to_lowercase();
            ARTICLES
                .iter()
                .find_map(|a| {
                    lower
                        .strip_prefix(a)
                        .filter(|rest| !rest.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or(lower)
        }
    };
    let mut out = String::with_capacity(base.len() + 8);
    let mut digits = String::new();
    let flush = |digits: &mut String, out: &mut String| {
        if !digits.is_empty() {
            let trimmed = digits.trim_start_matches('0');
            let trimmed = if trimmed.is_empty() { "0" } else { trimmed };
            for _ in trimmed.len()..DIGITS {
                out.push('0');
            }
            out.push_str(trimmed);
            digits.clear();
        }
    };
    for c in base.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            flush(&mut digits, &mut out);
            out.push(c);
        }
    }
    flush(&mut digits, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::sort_key;

    #[test]
    fn articles_and_case() {
        assert_eq!(sort_key(None, "The Beatles"), "beatles");
        assert_eq!(sort_key(None, "A Tribe Called Quest"), "tribe called quest");
        assert_eq!(sort_key(None, "An Horse"), "horse");
        assert_eq!(sort_key(None, "Theory"), "theory"); // whole word only
        assert_eq!(sort_key(None, "The"), "the"); // nothing left → keep
        assert_eq!(
            sort_key(Some("Beatles, The"), "The Beatles"),
            "beatles, the"
        );
    }

    #[test]
    fn natural_numbers() {
        let mut v = vec!["Track 10", "Track 2", "Track 1"];
        v.sort_by_key(|s| sort_key(None, s));
        assert_eq!(v, ["Track 1", "Track 2", "Track 10"]);
        assert!(sort_key(None, "007") < sort_key(None, "08"));
    }
}
